//! Shared subprocess helpers.
//!
//! RustyStreams is a GUI-subsystem (`windows_subsystem = "windows"`) process.
//! Any console child it launches (ffmpeg, ffprobe, yt-dlp, the crash monitor,
//! an installer, ...) must be created with `CREATE_NO_WINDOW`; otherwise
//! Windows flashes a black console window for every invocation.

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

/// Returns `(working_set_bytes, private_bytes)` for the current process.
#[cfg(windows)]
pub fn current_process_memory() -> Option<(u64, u64)> {
    #[repr(C)]
    struct ProcessMemoryCountersEx {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
        private_usage: usize,
    }
    #[link(name = "psapi")]
    unsafe extern "system" {
        fn GetProcessMemoryInfo(
            process: *mut core::ffi::c_void,
            counters: *mut ProcessMemoryCountersEx,
            cb: u32,
        ) -> i32;
    }
    let mut counters = std::mem::MaybeUninit::<ProcessMemoryCountersEx>::zeroed();
    // SAFETY: `counters` is a valid, correctly sized PROCESS_MEMORY_COUNTERS_EX
    // buffer and the pseudo handle (-1) always refers to this process.
    unsafe {
        let ptr = counters.as_mut_ptr();
        (*ptr).cb = std::mem::size_of::<ProcessMemoryCountersEx>() as u32;
        let current = usize::MAX as *mut core::ffi::c_void;
        if GetProcessMemoryInfo(current, ptr, (*ptr).cb) == 0 {
            return None;
        }
        let counters = counters.assume_init();
        Some((
            counters.working_set_size as u64,
            counters.private_usage as u64,
        ))
    }
}

#[cfg(windows)]
pub fn trim_working_set() {
    use windows_sys::Win32::System::Memory::SetProcessWorkingSetSizeEx;
    use windows_sys::Win32::System::ProcessStatus::K32EmptyWorkingSet;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    // Force mimalloc to decommit freed OS arenas back to Windows first so both
    // Private Commit and Task Manager's Working Set - Private drop immediately.
    #[cfg(not(feature = "profiling"))]
    {
        unsafe extern "C" {
            fn mi_collect(force: bool);
        }
        // SAFETY: `mi_collect(true)` is safe to invoke from any thread when
        // mimalloc is the active global allocator.
        unsafe {
            mi_collect(true);
        }
    }

    // SAFETY: the pseudo handle (-1) always refers to this process; passing
    // `usize::MAX` for both sizes is the documented "trim now" request.
    unsafe {
        let process = GetCurrentProcess();
        let _ = K32EmptyWorkingSet(process);
        let _ = SetProcessWorkingSetSizeEx(process, usize::MAX, usize::MAX, 0);
    }
}

#[cfg(not(windows))]
pub fn trim_working_set() {}

#[cfg(not(windows))]
pub fn current_process_memory() -> Option<(u64, u64)> {
    None
}

/// Optional memory checkpoints: set `RUSTYSTREAMS_MEM_TRACE=1` to log the
/// process working set and private bytes at startup milestones. Zero cost when
/// the environment variable is unset.
pub fn trace_memory(checkpoint: &str) {
    if std::env::var_os("RUSTYSTREAMS_MEM_TRACE").is_none() {
        return;
    }
    if let Some((working_set, private)) = current_process_memory() {
        tracing::info!(
            checkpoint,
            working_set_mb = working_set / (1024 * 1024),
            private_mb = private / (1024 * 1024),
            "memory trace"
        );
    }
}
