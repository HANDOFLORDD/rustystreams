//! On-demand host for the embedded `stream-server` (libtorrent / archive /
//! YouTube backend).
//!
//! Historically the embedded server was started eagerly during application
//! startup, which booted libtorrent, the disk-backed download engine, FFmpeg
//! probing, yt-dlp refresh and a small tower of background tasks even for
//! users who only ever play direct HTTP(S) streams. That alone accounted for a
//! large share of the idle memory footprint.
//!
//! [`LocalServerHost`] never starts anything on its own. Direct `http://` and
//! `https://` stream URLs are handed straight to libmpv; the server is only
//! started when a torrent / magnet / archive / proxy-header stream actually
//! needs a local URL (see [`crate::mpv_integration`]), and is never started
//! when the user disabled the local torrent engine in settings.

use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail};

const START_TIMEOUT: Duration = Duration::from_secs(20);
const DEFAULT_STOP_TIMEOUT: Duration = Duration::from_millis(1500);
/// How long the embedded server may stay idle after playback stops before it
/// parks itself and returns libtorrent's memory to the OS. Overridable for
/// verification via `RUSTYSTREAMS_SERVER_IDLE_SECONDS` (0 disables auto-park).
const DEFAULT_IDLE_SHUTDOWN_SECONDS: u64 = 180;

/// Whether any embedded stream-server instance currently has a live handle.
/// Used by the Board to suppress its "streaming server offline" banner while
/// the engine is intentionally stopped in lazy / direct-only mode.
static LOCAL_SERVER_RUNNING: AtomicBool = AtomicBool::new(false);

pub fn local_server_running() -> bool {
    LOCAL_SERVER_RUNNING.load(Ordering::Acquire)
}

fn idle_shutdown_delay() -> Duration {
    let seconds = std::env::var("RUSTYSTREAMS_SERVER_IDLE_SECONDS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_IDLE_SHUTDOWN_SECONDS);
    Duration::from_secs(seconds)
}

#[derive(Clone)]
struct LaunchConfig {
    http_addr: SocketAddr,
    config_dir: PathBuf,
    cache_dir: PathBuf,
}

struct Inner {
    enabled: AtomicBool,
    start_in_flight: AtomicBool,
    config: RwLock<Option<LaunchConfig>>,
    handle: Mutex<Option<stream_server::ServerHandle>>,
    base_url: RwLock<Option<String>>,
    start_lock: tokio::sync::Mutex<()>,
    /// Playback currently owns a local stream; the idle timer must not fire.
    playback_active: AtomicBool,
    /// Monotonic token so stale idle timers become no-ops.
    idle_generation: AtomicU64,
    idle_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

/// Clonable handle to the lazily started embedded stream-server.
#[derive(Clone)]
pub struct LocalServerHost {
    inner: Arc<Inner>,
}

impl LocalServerHost {
    pub fn new(enabled: bool) -> Self {
        core_env::set_local_server_available(false);
        Self {
            inner: Arc::new(Inner {
                enabled: AtomicBool::new(enabled),
                start_in_flight: AtomicBool::new(false),
                config: RwLock::new(None),
                handle: Mutex::new(None),
                base_url: RwLock::new(None),
                start_lock: tokio::sync::Mutex::new(()),
                playback_active: AtomicBool::new(false),
                idle_generation: AtomicU64::new(0),
                idle_task: Mutex::new(None),
            }),
        }
    }

    /// Sets where the server will be bound and which directories it may use.
    /// Does not start anything.
    pub fn configure(&self, http_addr: SocketAddr, config_dir: PathBuf, cache_dir: PathBuf) {
        *self
            .inner
            .config
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(LaunchConfig {
            http_addr,
            config_dir,
            cache_dir,
        });
    }

    pub fn is_enabled(&self) -> bool {
        self.inner.enabled.load(Ordering::Acquire)
    }

    /// Enables or disables the local torrent engine. Disabling an already
    /// running server tears it down in the background so its memory is
    /// returned while browsing.
    pub fn set_enabled(&self, enabled: bool) {
        let was_enabled = self.inner.enabled.swap(enabled, Ordering::AcqRel);
        if !enabled {
            self.cancel_idle_timer();
        }
        if !enabled && was_enabled && self.is_running() {
            let host = self.clone();
            let _ = std::thread::Builder::new()
                .name("stream-server-stop".to_owned())
                .spawn(move || {
                    if let Err(error) = host.shutdown_blocking(DEFAULT_STOP_TIMEOUT) {
                        tracing::warn!(%error, "could not stop the local stream engine");
                    }
                });
        }
    }

    /// Marks a local stream as actively playing: cancels any pending idle
    /// shutdown so the torrent engine stays resident while the player uses it.
    pub fn note_playback_active(&self) {
        self.inner.playback_active.store(true, Ordering::Release);
        self.cancel_idle_timer();
    }

    /// Arms the idle auto-park timer after playback stops or the player
    /// closes. If nothing starts playing before the delay elapses, the
    /// embedded server is shut down and libtorrent's memory is released.
    pub fn mark_playback_idle(&self) {
        self.inner.playback_active.store(false, Ordering::Release);
        self.cancel_idle_timer();
        let delay = idle_shutdown_delay();
        if delay.is_zero() || !self.is_running() {
            return;
        }
        let generation = self.inner.idle_generation.load(Ordering::Acquire);
        let weak = Arc::downgrade(&self.inner);
        let host = self.clone();
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                let task = runtime.spawn(async move {
                    tokio::time::sleep(delay).await;
                    let Some(inner) = weak.upgrade() else {
                        return;
                    };
                    if inner.idle_generation.load(Ordering::Acquire) != generation
                        || inner.playback_active.load(Ordering::Acquire)
                    {
                        return;
                    }
                    let _ = tokio::task::spawn_blocking(move || {
                        host.stop_if_still_idle(generation);
                    })
                    .await;
                });
                *self
                    .inner
                    .idle_task
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(task);
            }
            Err(_) => {
                // Outside a Tokio context (rare, e.g. unit tests): fall back
                // to a detached sleep thread with the same generation guard.
                let _ = std::thread::Builder::new()
                    .name("stream-server-idle".to_owned())
                    .spawn(move || {
                        std::thread::sleep(delay);
                        host.stop_if_still_idle(generation);
                    });
            }
        }
    }

    fn cancel_idle_timer(&self) {
        self.inner.idle_generation.fetch_add(1, Ordering::AcqRel);
        if let Some(task) = self
            .inner
            .idle_task
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            task.abort();
        }
    }

    fn stop_if_still_idle(&self, generation: u64) {
        let (handle, idle_seconds) = {
            let mut guard = self
                .inner
                .handle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if self.inner.idle_generation.load(Ordering::Acquire) != generation
                || self.inner.playback_active.load(Ordering::Acquire)
            {
                return;
            }
            let Some(handle) = guard.take() else {
                return;
            };
            *self
                .inner
                .base_url
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
            LOCAL_SERVER_RUNNING.store(false, Ordering::Release);
            core_env::set_local_server_available(false);
            (handle, idle_shutdown_delay().as_secs())
        };
        tracing::info!(
            idle_seconds,
            "stopping idle embedded stream-server after playback inactivity"
        );
        if let Err(error) = Self::join_shutdown(handle, DEFAULT_STOP_TIMEOUT) {
            tracing::warn!(%error, "idle embedded stream-server did not stop cleanly");
        }
        // libtorrent's stopped server frees its private mappings; return the
        // now-unused pages to the OS as well.
        crate::process::trim_working_set();
    }

    fn join_shutdown(handle: stream_server::ServerHandle, timeout: Duration) -> Result<()> {
        if let Err(error) = handle.shutdown() {
            // It may have stopped on its own; joining below still reaps it.
            tracing::debug!(%error, "stream-server was already stopping");
        }
        let (done_tx, done_rx) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("stream-server-reap".to_owned())
            .spawn(move || {
                let _ = done_tx.send(handle.join().map(|_| ()).map_err(|error| anyhow!("{error}")));
            })
            .context("could not spawn the stream-server reaper")?;
        match done_rx.recv_timeout(timeout) {
            Ok(result) => result,
            Err(_) => bail!(
                "stream-server did not stop within {} ms; detaching",
                timeout.as_millis()
            ),
        }
    }

    pub fn is_running(&self) -> bool {
        self.inner
            .handle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
    }

    pub fn base_url(&self) -> Option<String> {
        self.inner
            .base_url
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Whether the flag that debounces concurrent on-demand start requests is
    /// currently set.
    pub fn try_begin_start(&self) -> bool {
        self.inner
            .start_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    pub fn finish_start(&self) {
        self.inner.start_in_flight.store(false, Ordering::Release);
    }

    /// Port the configured HTTP listener binds to (if configured).
    pub fn configured_port(&self) -> Option<u16> {
        self.inner
            .config
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .map(|config| config.http_addr.port())
    }

    /// True when `url` points at the local stream-server listener rather than
    /// at a remote CDN. Only those URLs need the embedded engine.
    pub fn is_local_url(&self, url: &str) -> bool {
        let Some(port) = self.configured_port() else {
            return false;
        };
        let Ok(parsed) = url::Url::parse(url) else {
            return false;
        };
        let Some(host) = parsed.host_str() else {
            return false;
        };
        let loopback = host.eq_ignore_ascii_case("localhost")
            || host == "127.0.0.1"
            || host == "::1"
            || host == "[::1]";
        loopback && parsed.port().or(Some(if parsed.scheme() == "https" { 443 } else { 80 })) == Some(port)
    }

    /// Starts the embedded stream-server if it is not running yet and returns
    /// its base URL. Safe to call concurrently: startup is serialized.
    pub async fn ensure_started(&self) -> Result<String> {
        if !self.is_enabled() {
            bail!("the local torrent engine is disabled in settings (direct HTTP(S) only)");
        }
        let _guard = self.inner.start_lock.lock().await;
        if self.is_running()
            && let Some(url) = self.base_url()
        {
            return Ok(url);
        }
        let Some(config) = self
            .inner
            .config
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
        else {
            bail!("the local stream engine is not configured");
        };

        tracing::info!(
            addr = %config.http_addr,
            "starting embedded stream-server on demand"
        );
        let started = tokio::time::timeout(
            START_TIMEOUT,
            tokio::task::spawn_blocking(move || {
                let mut server_cfg = stream_server::ServerConfig::embedded();
                server_cfg.http_addr = config.http_addr;
                server_cfg.config_dir = Some(config.config_dir);
                server_cfg.cache_dir = Some(config.cache_dir);
                server_cfg.print_startup = false;
                server_cfg.init_logging = false;
                // Keep shutdown bounded so closing the app never hangs on
                // libtorrent's session teardown.
                server_cfg.graceful_shutdown_timeout = Duration::from_millis(800);
                stream_server::start(server_cfg)
            }),
        )
        .await
        .map_err(|_| anyhow!("the local stream engine took too long to start"))?
        .context("stream-server startup task stopped")?
        .context("failed to start the embedded stream-server")?;

        let url = format!("http://{}", started.http_addr());
        *self
            .inner
            .handle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(started);
        *self
            .inner
            .base_url
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(url.clone());
        LOCAL_SERVER_RUNNING.store(true, Ordering::Release);
        core_env::set_local_server_available(true);
        tracing::info!(%url, "embedded stream-server is ready");
        Ok(url)
    }

    /// Signals the server to stop and joins its thread with a hard timeout so
    /// application shutdown can never hang on a stuck torrent engine.
    pub fn shutdown_blocking(&self, timeout: Duration) -> Result<()> {
        self.cancel_idle_timer();
        let handle = self
            .inner
            .handle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        *self
            .inner
            .base_url
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        LOCAL_SERVER_RUNNING.store(false, Ordering::Release);
        core_env::set_local_server_available(false);
        let Some(handle) = handle else {
            return Ok(());
        };
        Self::join_shutdown(handle, timeout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host_with_port(port: u16) -> LocalServerHost {
        let host = LocalServerHost::new(true);
        host.configure(
            SocketAddr::from(([127, 0, 0, 1], port)),
            PathBuf::from("config"),
            PathBuf::from("cache"),
        );
        host
    }

    #[test]
    fn recognizes_loopback_urls_on_the_configured_port_only() {
        let host = host_with_port(11470);
        assert!(host.is_local_url("http://127.0.0.1:11470/abcdef/0"));
        assert!(host.is_local_url("http://localhost:11470/rar/create?lz=x"));
        assert!(!host.is_local_url("https://cdn.example.com/video.mp4"));
        assert!(!host.is_local_url("http://127.0.0.1:8080/other"));
        assert!(!host.is_local_url("not a url"));
    }

    #[test]
    fn starts_idle_and_refuses_to_start_when_disabled() {
        let host = host_with_port(11470);
        assert!(!host.is_running());
        assert!(host.base_url().is_none());
        host.set_enabled(false);
        let result = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(host.ensure_started());
        assert!(result.is_err());
        assert!(!host.is_running());
    }

    #[test]
    fn shutdown_of_an_idle_host_is_a_no_op() {
        let host = host_with_port(11470);
        assert!(host.shutdown_blocking(Duration::from_millis(50)).is_ok());
    }
}
