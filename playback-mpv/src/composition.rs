//! Silent Windows verification helpers and live Direct3D 11 DirectComposition
//! integration tests for `playback-mpv`.
//!
//! Everything here runs headless: `d3d11-output-mode=composition` never binds
//! libmpv to a visible window, and the tests only inspect COM swap-chain
//! pointers, loaded modules, process counters and GPU performance counters.

#![cfg(all(test, target_os = "windows"))]

use std::ffi::{OsStr, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::audio_engine::AudiophileAudioConfig;
use crate::{
    PlaybackCommand, PlaybackEvent, PlaybackRuntime, PlaybackState, PlayerConfig,
    VideoOutputMode, VideoQualityPreset,
};




/// Optional environment variable pointing to a local 4K (3840x2160) 10-bit
/// HEVC HDR10 clip for the live composition benchmark. The test skips
/// gracefully when unset or when the clip is absent so CI stays green.
const LIVE_4K_HDR10_CLIP_ENV: &str = "RUSTYSTREAMS_TEST_4K_CLIP";

/// Serializes the heavier GPU/composition tests so VRAM and thread-count
/// measurements are not polluted by another libmpv instance in this process.
static GPU_TEST_LOCK: Mutex<()> = Mutex::new(());

fn gpu_test_lock() -> MutexGuard<'static, ()> {
    GPU_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ---------------------------------------------------------------------------
// Raw Win32 diagnostics (no extra crate dependencies needed)
// ---------------------------------------------------------------------------

type Handle = *mut c_void;

fn wide(value: &str) -> Vec<u16> {
    OsStr::new(value)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[repr(C)]
struct ProcessMemoryCounters {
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
}

#[repr(C)]
struct ThreadEntry32 {
    dw_size: u32,
    cnt_usage: u32,
    th32_thread_id: u32,
    th32_owner_process_id: u32,
    tp_base_pri: i32,
    tp_base_pri_delta: i32,
    dw_flags: u32,
}

#[repr(C)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

#[repr(C)]
struct IUnknownVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> Handle;
    fn GetCurrentProcessId() -> u32;
    fn K32GetProcessMemoryInfo(
        process: Handle,
        counters: *mut ProcessMemoryCounters,
        cb: u32,
    ) -> i32;
    fn GetModuleHandleW(module_name: *const u16) -> Handle;
    fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> Handle;
    fn Thread32First(snapshot: Handle, entry: *mut ThreadEntry32) -> i32;
    fn Thread32Next(snapshot: Handle, entry: *mut ThreadEntry32) -> i32;
    fn CloseHandle(handle: Handle) -> i32;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn EnumWindows(
        callback: unsafe extern "system" fn(isize, isize) -> i32,
        lparam: isize,
    ) -> i32;
    fn GetWindowThreadProcessId(hwnd: isize, process_id: *mut u32) -> u32;
    fn IsWindowVisible(hwnd: isize) -> i32;
}

const TH32CS_SNAPTHREAD: u32 = 0x0000_0004;
const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;

/// `IID_IDXGISwapChain1` (`{790a45f7-0d42-4876-983a-0a55cfe6f4aa}`), verified
/// against the `windows` crate metadata.
const IID_IDXGISWAPCHAIN1: Guid = Guid {
    data1: 0x790a_45f7,
    data2: 0x0d42,
    data3: 0x4876,
    data4: [0x98, 0x3a, 0x0a, 0x55, 0xcf, 0xe6, 0xf4, 0xaa],
};

/// `IID_IDXGISwapChain3` (`{94d99bdb-f1f8-4ab0-b236-7da0170edab1}`).
const IID_IDXGISWAPCHAIN3: Guid = Guid {
    data1: 0x94d9_9bdb,
    data2: 0xf1f8,
    data3: 0x4ab0,
    data4: [0xb2, 0x36, 0x7d, 0xa0, 0x17, 0x0e, 0xda, 0xb1],
};

fn module_loaded(name: &str) -> bool {
    let name = wide(name);
    // SAFETY: `name` is a valid NUL-terminated UTF-16 string.
    !unsafe { GetModuleHandleW(name.as_ptr()) }.is_null()
}

fn retained_modules() -> Vec<&'static str> {
    ["d3d11.dll", "d3d12.dll", "dxgi.dll", "dcomp.dll", "opengl32.dll", "nvcuda64.dll", "nvoglv64.dll", "libmpv-2.dll"]
        .into_iter()
        .filter(|name| module_loaded(name))
        .collect()
}

fn process_thread_count() -> u32 {
    // SAFETY: Toolhelp thread snapshot with a filter on our own PID.
    unsafe {
        let pid = GetCurrentProcessId();
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
            return 0;
        }
        let mut entry = ThreadEntry32 {
            dw_size: std::mem::size_of::<ThreadEntry32>() as u32,
            cnt_usage: 0,
            th32_thread_id: 0,
            th32_owner_process_id: 0,
            tp_base_pri: 0,
            tp_base_pri_delta: 0,
            dw_flags: 0,
        };
        let mut count = 0u32;
        if Thread32First(snapshot, &mut entry) != 0 {
            loop {
                if entry.th32_owner_process_id == pid {
                    count += 1;
                }
                entry.dw_size = std::mem::size_of::<ThreadEntry32>() as u32;
                if Thread32Next(snapshot, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snapshot);
        count
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct ProcessMemory {
    working_set_mb: f64,
    private_commit_mb: f64,
    threads: u32,
}

fn process_memory() -> ProcessMemory {
    let mut counters = ProcessMemoryCounters {
        cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
        page_fault_count: 0,
        peak_working_set_size: 0,
        working_set_size: 0,
        quota_peak_paged_pool_usage: 0,
        quota_paged_pool_usage: 0,
        quota_peak_non_paged_pool_usage: 0,
        quota_non_paged_pool_usage: 0,
        pagefile_usage: 0,
        peak_pagefile_usage: 0,
    };
    // SAFETY: `counters` is a valid PROCESS_MEMORY_COUNTERS buffer.
    let ok = unsafe {
        K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) != 0
    };
    let mib = 1024.0 * 1024.0;
    ProcessMemory {
        working_set_mb: if ok {
            counters.working_set_size as f64 / mib
        } else {
            0.0
        },
        private_commit_mb: if ok {
            counters.pagefile_usage as f64 / mib
        } else {
            0.0
        },
        threads: process_thread_count(),
    }
}

static WINDOW_COUNTS: AtomicUsize = AtomicUsize::new(0);
static VISIBLE_WINDOW_COUNTS: AtomicUsize = AtomicUsize::new(0);

unsafe extern "system" fn enum_process_window(hwnd: isize, _lparam: isize) -> i32 {
    let mut pid = 0u32;
    // SAFETY: Called by EnumWindows with a valid HWND.
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == GetCurrentProcessId() {
            WINDOW_COUNTS.fetch_add(1, Ordering::SeqCst);
            if IsWindowVisible(hwnd) != 0 {
                VISIBLE_WINDOW_COUNTS.fetch_add(1, Ordering::SeqCst);
            }
        }
    }
    1
}

/// Returns `(top_level_windows, visible_windows)` owned by this process.
fn process_windows() -> (usize, usize) {
    WINDOW_COUNTS.store(0, Ordering::SeqCst);
    VISIBLE_WINDOW_COUNTS.store(0, Ordering::SeqCst);
    // SAFETY: Callback only reads HWND metadata.
    unsafe {
        EnumWindows(enum_process_window, 0);
    }
    (
        WINDOW_COUNTS.load(Ordering::SeqCst),
        VISIBLE_WINDOW_COUNTS.load(Ordering::SeqCst),
    )
}

/// COM-safe `QueryInterface` check on a raw borrowed COM pointer. The
/// returned interface is released immediately; the caller's reference is
/// untouched.
fn query_interface(ptr: usize, iid: &Guid) -> bool {
    if ptr == 0 {
        return false;
    }
    // SAFETY: `ptr` is a live COM object pointer (mpv's `display-swapchain`);
    // the vtable layout starts with IUnknown::QueryInterface/AddRef/Release.
    unsafe {
        let vtable = *(ptr as *const *const IUnknownVtbl);
        if vtable.is_null() {
            return false;
        }
        let mut queried: *mut c_void = std::ptr::null_mut();
        let hr = ((*vtable).query_interface)(ptr as *mut c_void, iid, &mut queried);
        if hr < 0 || queried.is_null() {
            return false;
        }
        let queried_vtable = *(queried as *const *const IUnknownVtbl);
        let _ = ((*queried_vtable).release)(queried);
        true
    }
}

fn is_idxgi_swapchain1(ptr: usize) -> bool {
    query_interface(ptr, &IID_IDXGISWAPCHAIN1)
}

/// Samples per-process dedicated GPU memory through the Windows GPU Process
/// Memory performance counter (returns `(instance_name, MiB)` pairs).
fn gpu_dedicated_memory_samples() -> Vec<(String, f64)> {
    let pid = std::process::id();
    let script = format!(
        "(Get-Counter '\\GPU Process Memory(*)\\Dedicated Usage' -ErrorAction SilentlyContinue).CounterSamples | Where-Object {{ $_.InstanceName -like 'pid_{pid}_*' }} | ForEach-Object {{ \"$($_.InstanceName)|$([math]::Round($_.CookedValue / 1MB, 2))\" }}"
    );
    let output = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let (name, value) = line.trim().split_once('|')?;
            let value = value.trim().parse::<f64>().ok()?;
            Some((name.to_owned(), value))
        })
        .collect()
}

/// Sum of dedicated GPU memory for this process across all adapters. Uses the
/// adapter with the largest usage (the GPU running composition) when there are
/// multiple, and also returns the total.
fn sample_gpu_memory_mb() -> (f64, f64) {
    let samples = gpu_dedicated_memory_samples();
    let total: f64 = samples.iter().map(|(_, mb)| *mb).sum();
    let max = samples
        .iter()
        .map(|(_, mb)| *mb)
        .fold(0.0_f64, f64::max);
    (max, total)
}

// ---------------------------------------------------------------------------
// Test harness helpers
// ---------------------------------------------------------------------------

fn test_config(
    video_output: VideoOutputMode,
    preset: VideoQualityPreset,
    hardware_decoding: bool,
) -> PlayerConfig {
    PlayerConfig {
        config_dir: None,
        hardware_decoding,
        spatial_audio_sofa_path: None,
        omniphony_config_path: None,
        ytdl_path: None,
        video_quality: preset,
        audio: AudiophileAudioConfig::default(),
        video_output,
    }
}

fn start_runtime(config: PlayerConfig) -> (PlaybackRuntime, Receiver<PlaybackEvent>) {
    let (sender, receiver) = std::sync::mpsc::channel();
    let runtime = PlaybackRuntime::start(config, move |event| {
        let _ = sender.send(event);
    })
    .expect("playback runtime should start");
    (runtime, receiver)
}

fn drain_events(
    receiver: &Receiver<PlaybackEvent>,
    mut on_event: impl FnMut(PlaybackEvent),
) {
    while let Ok(event) = receiver.try_recv() {
        on_event(event);
    }
}

fn wait_until(
    receiver: &Receiver<PlaybackEvent>,
    timeout: Duration,
    mut on_event: impl FnMut(PlaybackEvent) -> bool,
) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        match receiver.recv_timeout(remaining) {
            Ok(event) => {
                if on_event(event) {
                    return true;
                }
            }
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return false,
        }
    }
}

// ---------------------------------------------------------------------------
// Self-contained runtime start/stop test (runs everywhere on Windows)
// ---------------------------------------------------------------------------

#[test]
fn composition_runtime_starts_emits_swapchain_and_shuts_down_silently() {
    let _guard = gpu_test_lock();
    let (runtime, receiver) = start_runtime(test_config(
        VideoOutputMode::Direct3D11Composition {
            initial_width: 1280,
            initial_height: 720,
        },
        VideoQualityPreset::CinemaReference,
        true,
    ));

    let mut swapchain_ptr = None;
    let found = wait_until(&receiver, Duration::from_secs(5), |event| {
        if let PlaybackEvent::CompositionSwapChainChanged(Some(ptr)) = event {
            swapchain_ptr = Some(ptr);
            true
        } else {
            false
        }
    });
    assert!(
        found,
        "D3D11 composition runtime must publish display-swapchain right after initialize()"
    );
    let ptr = swapchain_ptr.expect("non-zero swap chain pointer");
    assert!(ptr != 0, "swap chain pointer must be non-zero");
    assert!(
        is_idxgi_swapchain1(ptr),
        "display-swapchain ({ptr:#x}) must support QueryInterface(IDXGISwapChain1)"
    );

    // The composition output must initialize without showing any Win32 window.
    let (total_windows, visible_windows) = process_windows();
    assert_eq!(
        visible_windows, 0,
        "D3D11 composition output must not create visible windows (total owned: {total_windows})"
    );

    // Zero CUDA / zero OpenGL driver modules must be loaded.
    assert!(
        !module_loaded("nvcuda64.dll"),
        "nvcuda64.dll must never be loaded in D3D11 composition mode"
    );
    assert!(
        !module_loaded("nvoglv64.dll"),
        "nvoglv64.dll must never be loaded in D3D11 composition mode"
    );
    assert!(
        module_loaded("d3d11.dll"),
        "d3d11.dll should be loaded by the D3D11 composition output"
    );

    // Clear the swap chain before shutdown (normally done by the UI thread)
    // and assert clean, fast teardown with None-before-Shutdown ordering.
    let shutdown_started = Instant::now();
    runtime.shutdown().expect("composition runtime should shut down cleanly");
    let shutdown_elapsed = shutdown_started.elapsed();
    assert!(
        shutdown_elapsed < Duration::from_secs(1),
        "composition shutdown took {shutdown_elapsed:?}, expected < 1s"
    );

    let mut saw_none = false;
    let mut saw_shutdown = false;
    drain_events(&receiver, |event| match event {
        PlaybackEvent::CompositionSwapChainChanged(None) => {
            assert!(!saw_shutdown, "None must be emitted before Shutdown");
            saw_none = true;
        }
        PlaybackEvent::Shutdown => saw_shutdown = true,
        _ => {}
    });
    assert!(saw_none, "shutdown must emit CompositionSwapChainChanged(None)");
    assert!(saw_shutdown, "shutdown must emit PlaybackEvent::Shutdown");
}

// ---------------------------------------------------------------------------
// Verification-only tracing capture (counts handled EVENT_PLAYBACK_RESTARTs)
// ---------------------------------------------------------------------------

static PLAYBACK_RESTART_EVENTS: AtomicUsize = AtomicUsize::new(0);
static TRACING_INIT: std::sync::OnceLock<()> = std::sync::OnceLock::new();
static NEXT_SPAN_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

struct RestartEventCollector;

struct RestartFieldVisitor {
    matched: bool,
}

impl tracing::field::Visit for RestartFieldVisitor {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "mpv_event" && format!("{value:?}").contains("playback_restart") {
            self.matched = true;
        }
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "mpv_event" && value.contains("playback_restart") {
            self.matched = true;
        }
    }
}

impl tracing::Subscriber for RestartEventCollector {
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(NEXT_SPAN_ID.fetch_add(1, Ordering::Relaxed))
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut visitor = RestartFieldVisitor { matched: false };
        event.record(&mut visitor);
        if visitor.matched {
            PLAYBACK_RESTART_EVENTS.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

fn playback_restart_event_count() -> usize {
    TRACING_INIT.get_or_init(|| {
        let _ = tracing::subscriber::set_global_default(RestartEventCollector);
    });
    PLAYBACK_RESTART_EVENTS.load(Ordering::SeqCst)
}

// ---------------------------------------------------------------------------
// Raw IDXGISwapChain1::GetDesc1 probe (validates composition swap-chain size)
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Default)]
struct SwapChainDesc1Raw {
    width: u32,
    height: u32,
    format: i32,
    stereo: i32,
    sample_count: u32,
    sample_quality: u32,
    buffer_usage: u32,
    buffer_count: u32,
    scaling: i32,
    swap_effect: i32,
    alpha_mode: i32,
    flags: u32,
}

/// `IDXGISwapChain1` vtable: 18 base entries (IUnknown + IDXGIObject +
/// IDXGIDeviceSubObject + IDXGISwapChain) followed by `GetDesc1`.
#[repr(C)]
struct IDXGISwapChain1VtblRaw {
    base: [usize; 18],
    get_desc1: unsafe extern "system" fn(*mut c_void, *mut SwapChainDesc1Raw) -> i32,
}

fn swapchain_desc1(ptr: usize) -> Option<(u32, u32, i32, u32)> {
    if ptr == 0 {
        return None;
    }
    // SAFETY: `ptr` is a live IDXGISwapChain1 pointer borrowed from mpv.
    unsafe {
        let vtable = *(ptr as *const *const IDXGISwapChain1VtblRaw);
        if vtable.is_null() {
            return None;
        }
        let mut desc = SwapChainDesc1Raw::default();
        let hr = ((*vtable).get_desc1)(ptr as *mut c_void, &mut desc);
        (hr >= 0).then_some((desc.width, desc.height, desc.format, desc.buffer_count))
    }
}

// ---------------------------------------------------------------------------
// Live 4K 10-bit HEVC HDR10 DirectComposition benchmark
// ---------------------------------------------------------------------------

struct LiveBenchmarkResult {
    label: &'static str,
    hardware_decoder: Option<String>,
    video_width: u32,
    hdr_content: bool,
    swapchain_ptrs: Vec<usize>,
    initial_desc: (u32, u32),
    resized_desc: (u32, u32),
    resize_restarts: usize,
    peak_dedicated_mb: f64,
    peak_dedicated_total_mb: f64,
    working_set_mb: f64,
    private_commit_mb: f64,
    threads: u32,
    capture_bytes: u64,
    shutdown_ms: f64,
    reloads: usize,
}

struct LiveSession {
    label: &'static str,
    clip_url: String,
    runtime: Option<PlaybackRuntime>,
    controller: crate::PlaybackController,
    receiver: Receiver<PlaybackEvent>,
    state: PlaybackState,
    swapchain_ptr: usize,
    swapchain_ptrs: Vec<usize>,
    initial_desc: (u32, u32),
    ended_events: usize,
    reloads: usize,
    warnings: Vec<String>,
}

impl LiveSession {
    fn start(clip: &Path, preset: VideoQualityPreset, label: &'static str) -> Self {
        let restarts_at_start = playback_restart_event_count();
        let (runtime, receiver) = start_runtime(test_config(
            VideoOutputMode::Direct3D11Composition {
                initial_width: 1280,
                initial_height: 720,
            },
            preset,
            true,
        ));
        let controller = runtime.controller();
        let mut session = Self {
            label,
            clip_url: clip.to_string_lossy().into_owned(),
            runtime: Some(runtime),
            controller,
            receiver,
            state: PlaybackState::default(),
            swapchain_ptr: 0,
            swapchain_ptrs: Vec::new(),
            initial_desc: (0, 0),
            ended_events: 0,
            reloads: 0,
            warnings: Vec::new(),
        };

        // 1. Initial idle composition swap chain (created during initialize()).
        let found = session.wait_for(Duration::from_secs(5), |s| s.swapchain_ptr != 0);
        assert!(
            found,
            "[{label}] initial display-swapchain was not published"
        );
        let ptr = session.swapchain_ptr;
        assert!(is_idxgi_swapchain1(ptr));
        assert!(query_interface(ptr, &IID_IDXGISWAPCHAIN3));
        let initial_desc = swapchain_desc1(ptr).expect("GetDesc1 on initial swapchain");
        assert_eq!(
            (initial_desc.0, initial_desc.1),
            (1280, 720),
            "[{label}] initial composition swapchain must be 1280x720"
        );
        assert!(
            matches!(initial_desc.2, 24 | 87),
            "[{label}] initial swapchain format should be RGB10A2 (24) or BGRA8 (87), got {}",
            initial_desc.2
        );
        assert!(
            (2..=4).contains(&initial_desc.3),
            "[{label}] unexpected composition swapchain buffer count {}",
            initial_desc.3
        );
        session.initial_desc = (initial_desc.0, initial_desc.1);
        let _ = restarts_at_start;
        session
    }

    fn reload(&mut self) {
        self.reloads += 1;
        self.controller
            .send(PlaybackCommand::Load {
                url: self.clip_url.clone(),
                start_at: None,
            })
            .expect("Load command should enqueue");
    }

    fn handle_event(&mut self, event: PlaybackEvent) {
        match event {
            PlaybackEvent::State(next) => self.state = (*next).clone(),
            PlaybackEvent::CompositionSwapChainChanged(Some(ptr)) => {
                assert!(
                    is_idxgi_swapchain1(ptr),
                    "[{}] swapchain {ptr:#x} must QI to IDXGISwapChain1",
                    self.label
                );
                self.swapchain_ptr = ptr;
                if !self.swapchain_ptrs.contains(&ptr) {
                    self.swapchain_ptrs.push(ptr);
                }
            }
            PlaybackEvent::CompositionSwapChainChanged(None) => {}
            PlaybackEvent::Ended { reason, error } => {
                self.ended_events += 1;
                let _ = (reason, error);
                // The 5-second test clip loops automatically so benchmark
                // sampling always measures active 4K HDR10 playback.
                if self.state.loaded || self.state.time > 0.0 {
                    self.reload();
                }
            }
            PlaybackEvent::Warning(message) => self.warnings.push(message),
            PlaybackEvent::Error(message) => panic!("[{}] mpv error: {message}", self.label),
            _ => {}
        }
    }

    fn pump(&mut self, duration: Duration) {
        let deadline = Instant::now() + duration;
        loop {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return;
            };
            let slice = remaining.min(Duration::from_millis(50));
            match self.receiver.recv_timeout(slice) {
                Ok(event) => self.handle_event(event),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn wait_for(&mut self, timeout: Duration, mut predicate: impl FnMut(&Self) -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if predicate(self) {
                return true;
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return predicate(self);
            };
            let slice = remaining.min(Duration::from_millis(50));
            match self.receiver.recv_timeout(slice) {
                Ok(event) => self.handle_event(event),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return predicate(self),
            }
        }
    }

    /// Waits until the clip is loaded and playing past `min_time`. Re-issues
    /// the load if a short clip ended right before this call.
    fn ensure_playing(&mut self, min_time: f64, timeout: Duration) -> bool {
        let started = Instant::now();
        let deadline = started + timeout;
        loop {
            if self.state.loaded && !self.state.loading && self.state.time >= min_time {
                return true;
            }
            // Idle after an end-of-file: kick off another loop iteration.
            if !self.state.loaded
                && !self.state.loading
                && self.ended_events > 0
                && started.elapsed() > Duration::from_millis(150)
                && self.state.time == 0.0
            {
                self.reload();
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let slice = remaining.min(Duration::from_millis(50));
            match self.receiver.recv_timeout(slice) {
                Ok(event) => self.handle_event(event),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return false,
            }
        }
    }

    fn shutdown(mut self) -> (f64, bool, bool) {
        let runtime = self.runtime.take().expect("runtime still present");
        let started = Instant::now();
        runtime
            .shutdown()
            .expect("composition runtime should shut down cleanly");
        let shutdown_ms = started.elapsed().as_secs_f64() * 1_000.0;
        let mut saw_none = false;
        let mut saw_shutdown = false;
        while let Ok(event) = self.receiver.try_recv() {
            match event {
                PlaybackEvent::CompositionSwapChainChanged(None) => {
                    assert!(
                        !saw_shutdown,
                        "[{}] None must precede Shutdown",
                        self.label
                    );
                    saw_none = true;
                }
                PlaybackEvent::Shutdown => saw_shutdown = true,
                PlaybackEvent::Warning(message) => self.warnings.push(message),
                _ => {}
            }
        }
        (shutdown_ms, saw_none, saw_shutdown)
    }
}

fn run_live_benchmark(
    clip: &Path,
    preset: VideoQualityPreset,
    label: &'static str,
) -> LiveBenchmarkResult {
    let restarts_before_playback = playback_restart_event_count();
    let mut session = LiveSession::start(clip, preset, label);

    // 2. Load the 4K HDR10 clip and start resizing as soon as it is playing.
    session.reload();
    assert!(
        session.ensure_playing(0.15, Duration::from_secs(30)),
        "[{label}] 4K clip did not start playing within 30s (state: time={:.2} loaded={} loading={} warnings={:?})",
        session.state.time,
        session.state.loaded,
        session.state.loading,
        session.warnings
    );
    assert_eq!(
        session.state.video_width, 3840,
        "[{label}] expected 4K source width"
    );
    assert!(session.state.hdr_content, "[{label}] expected HDR10 source metadata");
    assert_eq!(
        session.state.hardware_decoder.as_deref(),
        Some("d3d11va"),
        "[{label}] expected zero-copy hwdec-current=d3d11va, got {:?}",
        session.state.hardware_decoder
    );
    assert!(
        playback_restart_event_count() > restarts_before_playback,
        "[{label}] EVENT_PLAYBACK_RESTART must fire on first playback"
    );

    // Runtime invariants while decoding 4K HDR10.
    assert_eq!(
        process_windows().1,
        0,
        "[{label}] composition playback must never create visible windows"
    );
    assert!(
        !module_loaded("nvcuda64.dll"),
        "[{label}] nvcuda64.dll must NOT be loaded"
    );
    assert!(
        !module_loaded("nvoglv64.dll"),
        "[{label}] nvoglv64.dll must NOT be loaded"
    );
    assert!(module_loaded("d3d11.dll"), "[{label}] d3d11.dll must be loaded");

    // 3. Resize the composition swap chain while playing and verify that mpv
    //    reconfigures, handles EVENT_PLAYBACK_RESTART and keeps playing.
    let restarts_before_resize = playback_restart_event_count();
    let time_at_resize = session.state.time;
    let ended_at_resize = session.ended_events;
    session
        .controller
        .send(PlaybackCommand::SetCompositionSize {
            width: 2560,
            height: 1440,
        })
        .expect("SetCompositionSize command should enqueue");
    let resize_deadline = Instant::now() + Duration::from_secs(10);
    let mut resized_desc = None;
    while Instant::now() < resize_deadline {
        let restarts = playback_restart_event_count();
        let desc = swapchain_desc1(session.swapchain_ptr);
        resized_desc = desc;
        let time_progressed = session.state.time > time_at_resize + 0.2
            || session.ended_events > ended_at_resize;
        if restarts > restarts_before_resize
            && desc.is_some_and(|(width, height, _, _)| width == 2560 && height == 1440)
            && time_progressed
        {
            break;
        }
        // Pump a single event without blocking long.
        match session.receiver.recv_timeout(Duration::from_millis(50)) {
            Ok(event) => session.handle_event(event),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let restarts_after_resize = playback_restart_event_count();
    assert!(
        restarts_after_resize > restarts_before_resize,
        "[{label}] EVENT_PLAYBACK_RESTART must fire after SetCompositionSize (before={restarts_before_resize}, after={restarts_after_resize})"
    );
    let resize_restarts = restarts_after_resize - restarts_before_resize;
    let resized_desc = resized_desc.expect("GetDesc1 after resize");
    assert_eq!(
        (resized_desc.0, resized_desc.1),
        (2560, 1440),
        "[{label}] composition swapchain must resize to 2560x1440, got {:?}",
        (resized_desc.0, resized_desc.1)
    );
    assert!(
        matches!(resized_desc.2, 24 | 87),
        "[{label}] resized swapchain format should be RGB10A2 (24) or BGRA8 (87), got {}",
        resized_desc.2
    );
    assert!(
        (2..=4).contains(&resized_desc.3),
        "[{label}] unexpected resized swapchain buffer count {}",
        resized_desc.3
    );
    assert!(
        session.state.time > time_at_resize + 0.2 || session.ended_events > ended_at_resize,
        "[{label}] playback must continue after SetCompositionSize (time {:.2} -> {:.2}, ended {} -> {})",
        time_at_resize,
        session.state.time,
        ended_at_resize,
        session.ended_events
    );
    // The resized swap chain must still be a live IDXGISwapChain1.
    assert!(is_idxgi_swapchain1(session.swapchain_ptr));

    // 4. Measure steady-state VRAM / RAM / commit / threads over 3 samples.
    let mut peak_dedicated_mb = 0.0_f64;
    let mut peak_dedicated_total_mb = 0.0_f64;
    let mut peak_working_set_mb = 0.0_f64;
    let mut peak_private_commit_mb = 0.0_f64;
    let mut peak_threads = 0u32;
    // Start from a fresh playthrough so all samples land while 4K HDR10 video
    // is actively decoding/presenting.
    session.reload();
    assert!(
        session.ensure_playing(0.25, Duration::from_secs(15)),
        "[{label}] playback did not resume for benchmark sampling"
    );
    eprintln!(
        "[dcomp-bench] {label} modules while playing: {:?}",
        retained_modules()
    );
    for sample in 0..3 {
        session.pump(Duration::from_millis(450));
        let (dedicated_mb, dedicated_total_mb) = sample_gpu_memory_mb();
        let memory = process_memory();
        eprintln!(
            "[dcomp-bench] {label} sample {sample}: dedicated={dedicated_mb:.1} MiB (sum {dedicated_total_mb:.1} MiB), working_set={:.1} MiB, private_commit={:.1} MiB, threads={}, time={:.2}s, hwdec={:?}",
            memory.working_set_mb,
            memory.private_commit_mb,
            memory.threads,
            session.state.time,
            session.state.hardware_decoder
        );
        peak_dedicated_mb = peak_dedicated_mb.max(dedicated_mb);
        peak_dedicated_total_mb = peak_dedicated_total_mb.max(dedicated_total_mb);
        peak_working_set_mb = peak_working_set_mb.max(memory.working_set_mb);
        peak_private_commit_mb = peak_private_commit_mb.max(memory.private_commit_mb);
        peak_threads = peak_threads.max(memory.threads);
    }

    // 5. Frame capture (`screenshot-to-file`) must work in composition mode.
    assert!(
        session.ensure_playing(0.1, Duration::from_secs(10)),
        "[{label}] playback not active before CaptureFrame"
    );
    let capture_path = std::env::temp_dir().join(format!(
        "rustystreams_dcomp_capture_{}_{}.png",
        std::process::id(),
        preset.index()
    ));
    let _ = std::fs::remove_file(&capture_path);
    session
        .controller
        .send(PlaybackCommand::CaptureFrame {
            request_id: 4242,
            path: capture_path.clone(),
            include_subtitles: false,
        })
        .expect("CaptureFrame command should enqueue");
    let mut capture_bytes = 0u64;
    // Drain specifically for the capture reply (FrameCaptured / FrameCaptureFailed).
    let capture_deadline = Instant::now() + Duration::from_secs(10);
    let mut capture_received = false;
    while Instant::now() < capture_deadline {
        match session.receiver.recv_timeout(Duration::from_millis(50)) {
            Ok(PlaybackEvent::FrameCaptured {
                request_id: 4242,
                path,
            }) => {
                assert_eq!(path, capture_path);
                capture_bytes = std::fs::metadata(&capture_path).map(|m| m.len()).unwrap_or(0);
                capture_received = true;
                break;
            }
            Ok(PlaybackEvent::FrameCaptureFailed {
                request_id: 4242,
                message,
                ..
            }) => {
                panic!("[{label}] screenshot-to-file failed: {message}");
            }
            Ok(event) => session.handle_event(event),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    assert!(capture_received, "[{label}] CaptureFrame reply did not arrive");
    assert!(
        capture_bytes > 1024,
        "[{label}] screenshot-to-file must write a non-trivial PNG ({capture_bytes} bytes)"
    );
    let _ = std::fs::remove_file(&capture_path);

    let hardware_decoder = session.state.hardware_decoder.clone();
    let video_width = session.state.video_width;
    let hdr_content = session.state.hdr_content;
    let swapchain_ptrs = session.swapchain_ptrs.clone();
    let initial_desc = session.initial_desc;
    let reloads = session.reloads;

    // 6. Clean, fast shutdown: None must be emitted before Shutdown.
    let (shutdown_ms, saw_none, saw_shutdown) = session.shutdown();
    assert!(
        shutdown_ms < 1_000.0,
        "[{label}] shutdown took {shutdown_ms:.1} ms, expected < 1000 ms"
    );
    assert!(saw_none, "[{label}] shutdown must emit CompositionSwapChainChanged(None)");
    assert!(saw_shutdown, "[{label}] shutdown must emit PlaybackEvent::Shutdown");

    LiveBenchmarkResult {
        label,
        hardware_decoder,
        video_width,
        hdr_content,
        swapchain_ptrs,
        initial_desc,
        resized_desc: (resized_desc.0, resized_desc.1),
        resize_restarts,
        peak_dedicated_mb,
        peak_dedicated_total_mb,
        working_set_mb: peak_working_set_mb,
        private_commit_mb: peak_private_commit_mb,
        threads: peak_threads,
        capture_bytes,
        shutdown_ms,
        reloads,
    }
}

fn log_live_result(result: &LiveBenchmarkResult) {
    eprintln!(
        "[dcomp-bench] SUMMARY {}: hwdec={:?} width={} hdr={} swapchains={:?} initial={:?} resized={:?} resize_restarts={} peak_dedicated={:.1} MiB (sum {:.1} MiB) working_set={:.1} MiB private_commit={:.1} MiB threads={} capture={} bytes shutdown={:.1} ms reloads={}",
        result.label,
        result.hardware_decoder,
        result.video_width,
        result.hdr_content,
        result.swapchain_ptrs,
        result.initial_desc,
        result.resized_desc,
        result.resize_restarts,
        result.peak_dedicated_mb,
        result.peak_dedicated_total_mb,
        result.working_set_mb,
        result.private_commit_mb,
        result.threads,
        result.capture_bytes,
        result.shutdown_ms,
        result.reloads,
    );
}

fn live_benchmark_for(preset: VideoQualityPreset, label: &'static str) {
    let _guard = gpu_test_lock();
    let Some(clip) = std::env::var_os(LIVE_4K_HDR10_CLIP_ENV).map(PathBuf::from) else {
        eprintln!(
            "skipping live 4K HDR10 DirectComposition test: {LIVE_4K_HDR10_CLIP_ENV} is not set"
        );
        return;
    };
    if !clip.is_file() {
        eprintln!(
            "skipping live 4K HDR10 DirectComposition test: clip not found at {}",
            clip.display()
        );
        return;
    }

    let result = run_live_benchmark(&clip, preset, label);
    log_live_result(&result);

    eprintln!(
        "[dcomp-bench] {} windows owned by process (total, visible): {:?}",
        label,
        process_windows()
    );
    // All per-playback module/window assertions run while the runtime is
    // alive inside `run_live_benchmark` (libmpv and its D3D11 dependencies are
    // unloaded as soon as the runtime is dropped). Re-check visible windows
    // after teardown as well.
    assert_eq!(
        process_windows().1,
        0,
        "[{label}] no visible windows may be created during composition playback"
    );
}

#[test]
fn live_4k_hdr10_direct3d11_composition_cinema_reference() {
    live_benchmark_for(VideoQualityPreset::CinemaReference, "CinemaReference");
}

#[test]
fn live_4k_hdr10_direct3d11_composition_efficiency() {
    live_benchmark_for(VideoQualityPreset::Efficiency, "Efficiency");
}
