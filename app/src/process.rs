//! Shared subprocess helpers and process memory reclamation utilities.
//!
//! RustyStreams is a GUI-subsystem (`windows_subsystem = "windows"`) process.
//! Any console child it launches (ffmpeg, ffprobe, yt-dlp, the crash monitor,
//! an installer, ...) must be created with `CREATE_NO_WINDOW`; otherwise
//! Windows flashes a black console window for every invocation.
//!
//! This module also owns the process-wide RAM reclamation primitives used at
//! playback transitions: mimalloc arena collection, Win32 heap compaction,
//! working-set trimming and `PROCESS_MEMORY_COUNTERS_EX` diagnostics.

/// Windows `CREATE_NO_WINDOW` process creation flag.
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Applies `CREATE_NO_WINDOW` to a standard-library [`std::process::Command`].
#[allow(dead_code)]
pub fn hide_console_window(_command: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        _command.creation_flags(CREATE_NO_WINDOW);
    }
}

/// Applies `CREATE_NO_WINDOW` to a Tokio [`tokio::process::Command`].
#[allow(dead_code)]
pub fn hide_tokio_console_window(_command: &mut tokio::process::Command) {
    #[cfg(windows)]
    {
        _command.creation_flags(CREATE_NO_WINDOW);
    }
}

/// Returns a [`std::process::Command`] that never opens a console window.
#[allow(dead_code)]
pub fn hidden_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    hide_console_window(&mut command);
    command
}

/// Snapshot of the current process's memory counters, in bytes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ProcessMemorySnapshot {
    /// Current working set (`WorkingSetSize`, comparable to Task Manager's
    /// "Memory (active private working set)" ballpark but including shared).
    pub working_set_bytes: u64,
    /// Peak working set since process start (`PeakWorkingSetSize`).
    pub peak_working_set_bytes: u64,
    /// Private committed bytes (`PrivateUsage` / "Private Working Set" commit
    /// equivalent, i.e. Commit Size minus shared pages).
    pub private_bytes: u64,
    /// Total commit charged to the process (`PagefileUsage`).
    pub pagefile_bytes: u64,
}

impl ProcessMemorySnapshot {
    /// Working set in whole MiB.
    pub const fn working_set_mib(self) -> u64 {
        self.working_set_bytes / (1024 * 1024)
    }

    /// Peak working set in whole MiB.
    pub const fn peak_working_set_mib(self) -> u64 {
        self.peak_working_set_bytes / (1024 * 1024)
    }

    /// Private bytes in whole MiB.
    pub const fn private_mib(self) -> u64 {
        self.private_bytes / (1024 * 1024)
    }

    /// Committed bytes in whole MiB.
    pub const fn pagefile_mib(self) -> u64 {
        self.pagefile_bytes / (1024 * 1024)
    }
}

/// Returns `(working_set_bytes, private_bytes)` for the current process.
#[cfg(windows)]
pub fn current_process_memory() -> Option<(u64, u64)> {
    memory_snapshot().map(|snapshot| (snapshot.working_set_bytes, snapshot.private_bytes))
}

/// Returns a full `PROCESS_MEMORY_COUNTERS_EX` snapshot for the current
/// process, or `None` if the query fails on this platform.
#[cfg(windows)]
pub fn memory_snapshot() -> Option<ProcessMemorySnapshot> {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let mut counters = std::mem::MaybeUninit::<PROCESS_MEMORY_COUNTERS_EX>::zeroed();
    // SAFETY: `counters` is a correctly sized PROCESS_MEMORY_COUNTERS_EX buffer
    // whose `cb` field advertises its size, and the pseudo handle returned by
    // `GetCurrentProcess` always refers to this process and must not be closed.
    // `GetProcessMemoryInfo` takes the base struct pointer plus the byte count,
    // which is the documented way to receive the extended `PrivateUsage` field.
    unsafe {
        let ptr = counters.as_mut_ptr();
        (*ptr).cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        let ok = GetProcessMemoryInfo(
            GetCurrentProcess(),
            ptr.cast::<PROCESS_MEMORY_COUNTERS>(),
            (*ptr).cb,
        );
        if ok == 0 {
            return None;
        }
        let counters = counters.assume_init();
        Some(ProcessMemorySnapshot {
            working_set_bytes: counters.WorkingSetSize as u64,
            peak_working_set_bytes: counters.PeakWorkingSetSize as u64,
            private_bytes: counters.PrivateUsage as u64,
            pagefile_bytes: counters.PagefileUsage as u64,
        })
    }
}

/// Returns `(working_set_bytes, private_bytes)` for the current process.
#[cfg(not(windows))]
pub fn current_process_memory() -> Option<(u64, u64)> {
    None
}

/// Returns a memory snapshot for the current process. Non-Windows builds do
/// not expose `PROCESS_MEMORY_COUNTERS_EX`, so diagnostics are a no-op there.
#[cfg(not(windows))]
pub fn memory_snapshot() -> Option<ProcessMemorySnapshot> {
    None
}

/// Forces mimalloc (the active global allocator of the app binary) to collect
/// and decommit free pages back to the OS. No-op under `profiling`, where the
/// global allocator is replaced by the profiler's tracking allocator.
#[cfg(not(feature = "profiling"))]
fn collect_allocator_arenas() {
    // SAFETY: `mi_collect(true)` only asks mimalloc to collect free pages and
    // decommit unused segments; it is safe to call from any thread and never
    // invalidates live allocations.
    unsafe extern "C" {
        fn mi_collect(force: bool);
    }
    unsafe {
        mi_collect(true);
    }
}

#[cfg(feature = "profiling")]
fn collect_allocator_arenas() {}

/// Returns freed allocator arenas and working-set pages to the OS.
///
/// Cheap enough for playback transitions (parking libmpv, releasing the
/// pre-warm GPU device, releasing an idle thumbnail worker): mimalloc
/// decommits free arenas, then `K32EmptyWorkingSet` and
/// `SetProcessWorkingSetSizeEx(usize::MAX, usize::MAX, 0)` trim the working set.
/// Live pages are faulted back in on demand, so no data is lost.
#[cfg(windows)]
pub fn trim_working_set() {
    use windows_sys::Win32::System::Memory::SetProcessWorkingSetSizeEx;
    use windows_sys::Win32::System::ProcessStatus::K32EmptyWorkingSet;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    collect_allocator_arenas();

    // SAFETY: the pseudo handle returned by `GetCurrentProcess` always refers
    // to this process and must not be closed; passing `usize::MAX` for both
    // sizes is the documented "trim the working set now" request.
    unsafe {
        let process = GetCurrentProcess();
        let _ = K32EmptyWorkingSet(process);
        let _ = SetProcessWorkingSetSizeEx(process, usize::MAX, usize::MAX, 0);
    }
}

#[cfg(not(windows))]
pub fn trim_working_set() {
    collect_allocator_arenas();
}

/// Aggressive reclamation for large one-shot releases (closing the player,
/// tearing down the thumbnail worker, leaving a heavy screen): compacts the
/// default process heap, forces mimalloc to decommit free arenas and then
/// trims the working set. Every step is best-effort and never frees live data.
pub fn trim_memory_aggressive() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapCompact};

        // SAFETY: `GetProcessHeap` returns this process's default heap handle
        // without transferring ownership, and `HeapCompact(heap, 0)` only
        // coalesces and commits-free blocks inside that heap.
        unsafe {
            let heap = GetProcessHeap();
            if !heap.is_null() {
                let _ = HeapCompact(heap, 0);
            }
        }
    }
    trim_working_set();
}

/// Optional memory checkpoints: set `RUSTYSTREAMS_MEM_TRACE=1` to log the
/// process working set and private bytes at startup milestones. Zero cost when
/// the environment variable is unset.
pub fn trace_memory(checkpoint: &str) {
    if std::env::var_os("RUSTYSTREAMS_MEM_TRACE").is_none() {
        return;
    }
    if let Some(snapshot) = memory_snapshot() {
        tracing::info!(
            checkpoint,
            working_set_mb = snapshot.working_set_mib(),
            private_mb = snapshot.private_mib(),
            peak_working_set_mb = snapshot.peak_working_set_mib(),
            pagefile_mb = snapshot.pagefile_mib(),
            "memory trace"
        );
    }
}

/// Logs an exact MiB snapshot at `INFO` level. Intended for playback
/// transitions (player open/close, playback start, fullscreen toggle) so the
/// before/after RAM of every reclamation step is visible in the log.
pub fn log_memory_snapshot(checkpoint: &str) {
    if let Some(snapshot) = memory_snapshot() {
        tracing::info!(
            checkpoint,
            working_set_mib = snapshot.working_set_mib(),
            peak_working_set_mib = snapshot.peak_working_set_mib(),
            private_mib = snapshot.private_mib(),
            pagefile_mib = snapshot.pagefile_mib(),
            "process memory snapshot"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_converts_bytes_to_whole_mib() {
        let snapshot = ProcessMemorySnapshot {
            working_set_bytes: 96 * 1024 * 1024,
            peak_working_set_bytes: 160 * 1024 * 1024,
            private_bytes: 64 * 1024 * 1024 + 1023,
            pagefile_bytes: 128 * 1024 * 1024,
        };
        assert_eq!(snapshot.working_set_mib(), 96);
        assert_eq!(snapshot.peak_working_set_mib(), 160);
        assert_eq!(snapshot.private_mib(), 64);
        assert_eq!(snapshot.pagefile_mib(), 128);
    }

    #[cfg(windows)]
    #[test]
    fn memory_snapshot_reports_plausible_process_counters() {
        let snapshot = memory_snapshot().expect("GetProcessMemoryInfo should succeed");
        assert!(snapshot.working_set_bytes > 0);
        assert!(snapshot.private_bytes > 0);
        assert!(snapshot.peak_working_set_bytes >= snapshot.working_set_bytes);
        let (working_set, private) =
            current_process_memory().expect("legacy tuple accessor should succeed");
        assert!(working_set > 0);
        assert!(private > 0);
    }

    #[cfg(windows)]
    #[test]
    fn trim_helpers_are_best_effort_and_do_not_break_the_test_process() {
        trim_working_set();
        trim_memory_aggressive();
        let snapshot = memory_snapshot().expect("counters remain readable after trimming");
        assert!(snapshot.working_set_bytes > 0);
    }
}
