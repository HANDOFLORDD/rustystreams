//! Background GPU-driver pre-warm.
//!
//! On a cold Windows driver, libmpv's render-context creation can stall for
//! many seconds because creating the first D3D11 device loads the driver
//! runtime synchronously on the UI thread. This module owns a dedicated
//! background worker thread that creates a throwaway D3D11 device before
//! libmpv's render context is created, then drops the device again when the
//! player closes so the driver's worker threads and private memory are
//! returned to the OS while browsing.
//!
//! The worker thread is spawned once at startup (before any libmpv DLL load
//! can hold the OS loader lock), and requests are queued through a channel so
//! the UI thread never blocks creating threads or touching the GPU driver.
//! The MPV render context must be *gated* on [`is_ready`]: warming only helps
//! if it finishes before that synchronous call runs.

use std::sync::atomic::{AtomicBool, Ordering};

/// Set once warming has finished (or been skipped/failed). Non-Windows targets
/// have nothing to warm and start ready.
static READY: AtomicBool = AtomicBool::new(!cfg!(target_os = "windows"));

/// Whether libmpv may create its render context yet. Gate the (synchronous,
/// UI-thread) creation on this so it runs against a warm driver.
pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

/// Starts the idle pre-warm worker thread at application startup. Calling it
/// again is a no-op. It does not touch the GPU until the first [`spawn`].
pub fn init_worker() {
    #[cfg(target_os = "windows")]
    {
        windows_impl::init();
    }
}

/// Queues driver warming on the background worker. `on_complete` runs once
/// warming finishes — used to nudge a redraw so the now-unblocked render
/// context is created promptly. Never blocks the calling thread.
#[cfg(target_os = "windows")]
pub fn spawn(on_complete: impl FnOnce() + Send + 'static) {
    windows_impl::request_warm(on_complete);
}

/// Releases the pre-warm device (called when the player closes or the render
/// surface is torn down) so driver resources don't stay resident forever.
#[cfg(target_os = "windows")]
pub fn release() {
    windows_impl::request_release(false);
}

/// Drops the throwaway pre-warm `ID3D11Device` once libmpv has already warmed
/// and created its own render context, reclaiming ~27 NVIDIA driver threads and
/// >100 MB of private RAM *during* active playback while keeping `is_ready()` true.
#[cfg(target_os = "windows")]
pub fn release_device_keep_ready() {
    windows_impl::request_release(true);
}

#[cfg(not(target_os = "windows"))]
pub fn spawn(on_complete: impl FnOnce() + Send + 'static) {
    // Nothing to warm; `READY` is already true.
    on_complete();
}

#[cfg(not(target_os = "windows"))]
pub fn release() {}

#[cfg(not(target_os = "windows"))]
pub fn release_device_keep_ready() {}

#[cfg(target_os = "windows")]
mod windows_impl {
    use std::{
        sync::{Mutex, OnceLock, atomic::Ordering, mpsc, mpsc::Sender},
        time::Instant,
    };

    use windows::Win32::{
        Foundation::HMODULE,
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL},
            Direct3D11::{
                D3D11_CREATE_DEVICE_FLAG, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
            },
        },
    };

    enum Command {
        Warm(Box<dyn FnOnce() + Send>),
        Release { keep_ready: bool },
    }

    static WORKER: OnceLock<Mutex<Sender<Command>>> = OnceLock::new();

    pub(super) fn init() {
        let _ = worker();
    }

    fn worker() -> &'static Mutex<Sender<Command>> {
        WORKER.get_or_init(|| {
            let (sender, receiver) = mpsc::channel::<Command>();
            let spawn_result = std::thread::Builder::new()
                .name("gpu-prewarm".to_owned())
                .spawn(move || worker_loop(receiver));
            if spawn_result.is_err() {
                super::READY.store(true, std::sync::atomic::Ordering::Release);
                tracing::warn!("could not spawn the GPU pre-warm thread");
            }
            Mutex::new(sender)
        })
    }

    fn send(command: Command) -> Result<(), mpsc::SendError<Command>> {
        let worker = worker();
        let sender = worker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        sender.send(command)
    }

    pub(super) fn request_warm(on_complete: impl FnOnce() + Send + 'static) {
        match send(Command::Warm(Box::new(on_complete))) {
            Ok(()) => {}
            Err(mpsc::SendError(Command::Warm(callback))) => {
                // Worker died: never leave the renderer gated forever.
                super::READY.store(true, std::sync::atomic::Ordering::Release);
                callback();
            }
            Err(mpsc::SendError(Command::Release { .. })) => {}
        }
    }

    pub(super) fn request_release(keep_ready: bool) {
        if WORKER.get().is_some() {
            let _ = send(Command::Release { keep_ready });
        }
    }

    fn worker_loop(receiver: mpsc::Receiver<Command>) {
        let mut device: Option<ID3D11Device> = None;
        while let Ok(command) = receiver.recv() {
            match command {
                Command::Warm(callback) => {
                    if device.is_none() {
                        let start = Instant::now();
                        match create_device() {
                            Ok(created) => {
                                tracing::info!(
                                    elapsed_ms = start.elapsed().as_millis(),
                                    "GPU driver pre-warm complete"
                                );
                                device = Some(created);
                            }
                            Err(error) => {
                                tracing::warn!(%error, "GPU driver pre-warm skipped");
                            }
                        }
                    }
                    super::READY.store(true, Ordering::Release);
                    callback();
                }
                Command::Release { keep_ready } => {
                    // Dropping the throwaway device releases the D3D11 driver
                    // runtime's worker threads and private allocations.
                    if device.take().is_some() {
                        tracing::debug!(keep_ready, "GPU driver pre-warm device released");
                    }
                    if !keep_ready {
                        super::READY.store(false, Ordering::Release);
                    }
                    crate::process::trim_working_set();
                }
            }
        }
    }

    fn create_device() -> Result<ID3D11Device, String> {
        let mut device: Option<ID3D11Device> = None;
        // SAFETY: a standard hardware device creation with default parameters;
        // all output pointers are valid for the call.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE(std::ptr::null_mut()),
                D3D11_CREATE_DEVICE_FLAG(0),
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut D3D_FEATURE_LEVEL::default()),
                None,
            )
        }
        .map_err(|error| format!("D3D11CreateDevice: {error}"))?;
        device.ok_or_else(|| "D3D11CreateDevice returned no device".to_owned())
    }
}
