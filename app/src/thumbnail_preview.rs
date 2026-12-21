use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, Weak},
    time::Instant,
};

use crate::MainWindow;
use playback_mpv::{
    MpvError, ThumbnailController, ThumbnailEvent, ThumbnailFrame, ThumbnailQuality,
    ThumbnailRequest, ThumbnailRuntime, ThumbnailSource, ThumbnailUnavailableReason,
};

const LEGACY_SCRIPT_HEADER: &str =
    "-- thumbfast.lua: Thumbnail preview generator for libmpv embeddings";

/// The event sink a [`ThumbnailRuntime`] calls from its worker thread.
pub type ThumbnailEventSink = Arc<dyn Fn(ThumbnailEvent) + Send + Sync>;

/// Factory that builds the timeline thumbnail decoder. Invoked lazily, at most
/// once per active player session (the runtime is released again on unload).
pub type ThumbnailRuntimeStarter =
    Arc<dyn Fn(ThumbnailEventSink) -> Result<ThumbnailRuntime, MpvError> + Send + Sync>;

struct ThumbnailShared {
    coordinator: Mutex<ThumbnailCoordinator>,
    controller: Mutex<Option<ThumbnailController>>,
    /// On-demand decoder runtime. Its worker sink only keeps a
    /// `Weak<ThumbnailShared>` so this does not form a reference cycle.
    runtime: Mutex<Option<ThumbnailRuntime>>,
    starter: ThumbnailRuntimeStarter,
    ui: slint::Weak<MainWindow>,
}

#[derive(Clone)]
pub struct ThumbnailPreview {
    shared: Arc<ThumbnailShared>,
}

impl ThumbnailPreview {
    pub fn new(
        enabled: bool,
        ui: slint::Weak<MainWindow>,
        starter: ThumbnailRuntimeStarter,
    ) -> Self {
        Self {
            shared: Arc::new(ThumbnailShared {
                coordinator: Mutex::new(ThumbnailCoordinator::new(enabled)),
                controller: Mutex::new(None),
                runtime: Mutex::new(None),
                starter,
                ui,
            }),
        }
    }

    fn coordinator(&self) -> MutexGuard<'_, ThumbnailCoordinator> {
        lock_coordinator(&self.shared.coordinator)
    }

    fn controller(&self) -> Option<ThumbnailController> {
        lock_controller(&self.shared.controller).clone()
    }

    /// Starts the thumbnail decoder worker on first demand. Nothing is
    /// allocated until the user actually hovers the timeline.
    fn ensure_runtime(&self) -> Result<ThumbnailController, String> {
        if let Some(controller) = self.controller() {
            return Ok(controller);
        }
        let mut runtime_slot = self
            .shared
            .runtime
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Re-check under the runtime mutex: a concurrent first hover may have
        // started the worker between the fast-path check and taking the lock.
        if let Some(controller) = lock_controller(&self.shared.controller).clone() {
            return Ok(controller);
        }
        if let Some(runtime) = runtime_slot.as_ref() {
            let controller = runtime.controller();
            *lock_controller(&self.shared.controller) = Some(controller.clone());
            return Ok(controller);
        }
        let weak: Weak<ThumbnailShared> = Arc::downgrade(&self.shared);
        let sink: ThumbnailEventSink = Arc::new(move |event| {
            if let Some(shared) = weak.upgrade() {
                shared.handle_event(event);
            }
        });
        let runtime = (self.shared.starter)(sink).map_err(|error| error.to_string())?;
        let controller = runtime.controller();
        *runtime_slot = Some(runtime);
        *lock_controller(&self.shared.controller) = Some(controller.clone());
        drop(runtime_slot);
        lock_coordinator(&self.shared.coordinator).worker_ready = true;
        tracing::info!(worker = "mpv-thumbnail", "thumbnail decoder started on demand");
        Ok(controller)
    }

    /// Stops and joins the thumbnail decoder worker, returning its memory.
    fn release_runtime(&self) {
        let runtime = self
            .shared
            .runtime
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        *lock_controller(&self.shared.controller) = None;
        if let Some(runtime) = runtime {
            if let Err(error) = runtime.shutdown() {
                tracing::debug!(%error, "thumbnail worker did not stop cleanly");
            }
        }
        let mut coordinator = self.coordinator();
        coordinator.worker_ready = false;
        coordinator.desired_source = None;
        coordinator.hover = None;
        coordinator.loading = false;
        coordinator.has_frame = false;
        coordinator.warming_started = None;
        coordinator.source_state = SourceState::Idle;
    }

    /// Releases the decoder worker and its buffers (used on app shutdown).
    pub fn shutdown(&self) {
        self.release_runtime();
    }

    fn fail_worker(&self, message: String) {
        let projection = {
            let mut coordinator = self.coordinator();
            coordinator.worker_ready = false;
            coordinator.source_state = SourceState::Unavailable;
            coordinator.hover = None;
            coordinator.has_frame = false;
            coordinator.loading = false;
            coordinator.warming_started = None;
            coordinator.desired_source = None;
            coordinator.status = format!("Thumbnail decoder unavailable: {message}");
            coordinator.next_projection(true)
        };
        self.shared.schedule_projection(projection);
    }

    #[cfg_attr(feature = "profiling", hotpath::measure)]
    pub fn begin_load(&self, generation: u64) {
        let projection = {
            let mut coordinator = self.coordinator();
            coordinator.generation = generation;
            coordinator.source_state = SourceState::Idle;
            coordinator.warming_started = None;
            coordinator.desired_source = None;
            coordinator.hover = None;
            coordinator.has_frame = false;
            coordinator.loading = false;
            coordinator.aspect_ratio = 16.0 / 9.0;
            coordinator.last_quality = None;
            coordinator.status = if coordinator.enabled {
                "Waiting for the video to load…".to_owned()
            } else {
                "Timeline previews are off.".to_owned()
            };
            coordinator.next_projection(true)
        };
        if let Some(controller) = self.controller() {
            log_worker_command(controller.unload());
        }
        self.shared.schedule_projection(projection);
    }

    /// Records the freshly loaded video so the first timeline hover can start
    /// the decoder on demand. Deliberately starts nothing yet.
    #[cfg_attr(feature = "profiling", hotpath::measure)]
    pub fn prewarm(&self, source: ThumbnailSource) {
        let projection = {
            let mut coordinator = self.coordinator();
            if !coordinator.enabled || source.generation != coordinator.generation {
                return;
            }
            coordinator.desired_source = Some(source);
            if coordinator.source_state != SourceState::Ready {
                coordinator.source_state = SourceState::Deferred;
                coordinator.status = "Hover the timeline to load previews…".to_owned();
            }
            coordinator.next_projection(false)
        };
        self.shared.schedule_projection(projection);
    }

    pub fn hover(&self, progress: f32, duration: f64) {
        {
            let coordinator = self.coordinator();
            if !coordinator.enabled
                || !duration.is_finite()
                || duration <= 0.0
                || matches!(
                    coordinator.source_state,
                    SourceState::Idle | SourceState::Unavailable
                )
                || (coordinator.desired_source.is_none() && !coordinator.worker_ready)
            {
                return;
            }
        }
        // Lazily start the decoder the first time the user hovers the timeline.
        let controller = match self.ensure_runtime() {
            Ok(controller) => controller,
            Err(error) => {
                tracing::warn!(%error, "timeline thumbnail decoder could not be started");
                self.fail_worker(error);
                return;
            }
        };
        let (request, projection, source_to_load) = {
            let mut coordinator = self.coordinator();
            if !coordinator.enabled
                || !duration.is_finite()
                || duration <= 0.0
                || matches!(
                    coordinator.source_state,
                    SourceState::Idle | SourceState::Unavailable
                )
            {
                return;
            }
            let source_to_load = if coordinator.source_state == SourceState::Deferred {
                coordinator.warming_started = Some(Instant::now());
                coordinator.source_state = SourceState::Warming;
                coordinator.desired_source.clone()
            } else {
                None
            };
            let progress = progress.clamp(0.0, 1.0);
            let seconds = (duration * f64::from(progress)).clamp(0.0, (duration - 0.001).max(0.0));
            coordinator.next_request_id = coordinator.next_request_id.wrapping_add(1).max(1);
            let request_id = coordinator.next_request_id;
            coordinator.hover = Some(HoverState {
                request_id,
                requested_at: Instant::now(),
            });
            coordinator.loading = true;
            coordinator.hover_x = progress;
            coordinator.time_label = format_timestamp(seconds);
            let request = ThumbnailRequest {
                generation: coordinator.generation,
                request_id,
                seconds,
            };
            tracing::debug!(
                generation = request.generation,
                request_id,
                requested_seconds = seconds,
                "thumbnail requested"
            );
            (
                request,
                coordinator.next_projection(false),
                source_to_load,
            )
        };
        self.shared.apply_projection_now(projection);
        if let Some(source) = source_to_load {
            log_worker_command(controller.load_source(source));
        }
        log_worker_command(controller.request(request));
    }

    pub fn leave(&self) {
        let projection = {
            let mut coordinator = self.coordinator();
            coordinator.hover = None;
            coordinator.loading = false;
            coordinator.next_projection(false)
        };
        self.shared.apply_projection_now(projection);
        if let Some(controller) = self.controller() {
            log_worker_command(controller.clear());
        }
    }

    /// Releases the decoder worker when the player closes so no thumbnail
    /// buffers stay resident while browsing.
    pub fn unload(&self, generation: u64) {
        self.release_runtime();
        let projection = {
            let mut coordinator = self.coordinator();
            coordinator.generation = generation;
            coordinator.source_state = SourceState::Idle;
            coordinator.warming_started = None;
            coordinator.desired_source = None;
            coordinator.hover = None;
            coordinator.loading = false;
            coordinator.has_frame = false;
            coordinator.last_quality = None;
            coordinator.status = if coordinator.enabled {
                "Waiting for a video…".to_owned()
            } else {
                "Timeline previews are off.".to_owned()
            };
            coordinator.next_projection(true)
        };
        self.shared.schedule_projection(projection);
    }

    pub fn set_enabled(&self, enabled: bool, current_source: Option<ThumbnailSource>) {
        if !enabled {
            self.release_runtime();
        }
        let projection = {
            let mut coordinator = self.coordinator();
            coordinator.enabled = enabled;
            coordinator.hover = None;
            coordinator.loading = false;
            coordinator.has_frame = false;
            coordinator.last_quality = None;
            coordinator.warming_started = None;
            if enabled {
                if let Some(source) = current_source
                    && source.generation == coordinator.generation
                {
                    coordinator.desired_source = Some(source);
                    coordinator.source_state = SourceState::Deferred;
                    coordinator.status = "Hover the timeline to load previews…".to_owned();
                } else {
                    coordinator.desired_source = None;
                    coordinator.source_state = SourceState::Idle;
                    coordinator.status = "Waiting for a video…".to_owned();
                }
            } else {
                coordinator.desired_source = None;
                coordinator.source_state = SourceState::Idle;
                coordinator.status = "Timeline previews are off.".to_owned();
            }
            coordinator.next_projection(true)
        };
        self.shared.apply_projection_now(projection);
    }
}

impl ThumbnailShared {
    fn handle_event(self: &Arc<Self>, event: ThumbnailEvent) {
        match event {
            ThumbnailEvent::WorkerReady => {
                tracing::info!(worker = "mpv-thumbnail", "thumbnail worker ready");
            }
            ThumbnailEvent::SourceReady {
                generation,
                duration,
            } => {
                let projection = {
                    let mut coordinator = lock_coordinator(&self.coordinator);
                    if generation != coordinator.generation {
                        return;
                    }
                    let readiness_ms = coordinator
                        .warming_started
                        .map(|started| started.elapsed().as_millis());
                    tracing::info!(
                        generation,
                        duration_seconds = duration,
                        ?readiness_ms,
                        "thumbnail source ready"
                    );
                    coordinator.source_state = SourceState::Ready;
                    coordinator.warming_started = None;
                    coordinator.status = "Timeline previews ready.".to_owned();
                    coordinator.next_projection(false)
                };
                self.schedule_projection(projection);
            }
            ThumbnailEvent::SourceUnavailable { generation, reason } => {
                let projection = {
                    let mut coordinator = lock_coordinator(&self.coordinator);
                    if generation != coordinator.generation {
                        return;
                    }
                    tracing::warn!(generation, reason = ?reason, "thumbnail source unavailable");
                    coordinator.source_state = SourceState::Unavailable;
                    coordinator.warming_started = None;
                    coordinator.hover = None;
                    coordinator.has_frame = false;
                    coordinator.loading = false;
                    coordinator.desired_source = None;
                    coordinator.status = reason_status(&reason);
                    coordinator.next_projection(true)
                };
                self.schedule_projection(projection);
            }
            ThumbnailEvent::Frame(frame) => self.handle_frame(frame),
            ThumbnailEvent::RequestFailed {
                generation,
                request_id,
                reason,
            } => {
                let projection = {
                    let mut coordinator = lock_coordinator(&self.coordinator);
                    let Some(hover) = coordinator.hover.as_ref() else {
                        return;
                    };
                    if generation != coordinator.generation || request_id != hover.request_id {
                        return;
                    }
                    tracing::debug!(
                        generation,
                        request_id,
                        reason = ?reason,
                        "thumbnail request failed"
                    );
                    coordinator.loading = false;
                    coordinator.status =
                        format!("Preview unavailable: {}", reason_summary(&reason));
                    coordinator.next_projection(false)
                };
                self.schedule_projection(projection);
            }
            ThumbnailEvent::Shutdown => {
                tracing::info!(worker = "mpv-thumbnail", "thumbnail worker stopped");
            }
        }
    }

    fn handle_frame(self: &Arc<Self>, frame: ThumbnailFrame) {
        let update = {
            let mut coordinator = lock_coordinator(&self.coordinator);
            let Some(hover) = coordinator.hover.as_ref() else {
                return;
            };
            if !coordinator.accepts_frame(frame.generation, frame.request_id) {
                return;
            }
            let latency_ms = hover.requested_at.elapsed().as_millis();
            tracing::debug!(
                generation = frame.generation,
                request_id = frame.request_id,
                requested_seconds = frame.requested_seconds,
                decoded_seconds = frame.decoded_seconds,
                quality = ?frame.quality,
                width = frame.width,
                height = frame.height,
                bytes = frame.rgba.len(),
                latency_ms,
                "thumbnail frame decoded"
            );
            coordinator.has_frame = true;
            coordinator.loading = false;
            coordinator.aspect_ratio = frame.width as f32 / frame.height.max(1) as f32;
            coordinator.last_quality = Some(frame.quality);
            coordinator.status = "Timeline previews ready.".to_owned();
            let projection = coordinator.next_projection(false);
            FrameUpdate {
                token: projection.token,
                generation: frame.generation,
                request_id: frame.request_id,
                width: frame.width,
                height: frame.height,
                rgba: frame.rgba,
                projection,
            }
        };
        self.schedule_frame(update);
    }

    fn apply_projection_now(self: &Arc<Self>, projection: UiProjection) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        if self.token_is_current(projection.token) {
            apply_projection(&ui, &projection);
        }
    }

    fn schedule_projection(self: &Arc<Self>, projection: UiProjection) {
        let ui = self.ui.clone();
        let shared = self.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if lock_coordinator(&shared.coordinator).ui_token != projection.token {
                return;
            }
            if let Some(ui) = ui.upgrade() {
                apply_projection(&ui, &projection);
            }
        });
    }

    fn schedule_frame(self: &Arc<Self>, update: FrameUpdate) {
        let ui = self.ui.clone();
        let shared = self.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let current = {
                let coordinator = lock_coordinator(&shared.coordinator);
                coordinator.ui_token == update.token
                    && coordinator.generation == update.generation
                    && coordinator
                        .hover
                        .as_ref()
                        .is_some_and(|hover| hover.request_id == update.request_id)
            };
            if !current {
                return;
            }
            let Some(ui) = ui.upgrade() else {
                return;
            };
            let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                update.rgba.as_ref(),
                update.width,
                update.height,
            );
            ui.set_player_thumbnail_preview(slint::Image::from_rgba8(buffer));
            apply_projection(&ui, &update.projection);
        });
    }

    fn token_is_current(&self, token: u64) -> bool {
        lock_coordinator(&self.coordinator).ui_token == token
    }
}

struct ThumbnailCoordinator {
    enabled: bool,
    worker_ready: bool,
    generation: u64,
    source_state: SourceState,
    desired_source: Option<ThumbnailSource>,
    warming_started: Option<Instant>,
    hover: Option<HoverState>,
    next_request_id: u64,
    ui_token: u64,
    loading: bool,
    has_frame: bool,
    aspect_ratio: f32,
    hover_x: f32,
    time_label: String,
    status: String,
    last_quality: Option<ThumbnailQuality>,
}

impl ThumbnailCoordinator {
    fn new(enabled: bool) -> Self {
        Self {
            enabled,
            worker_ready: false,
            generation: 0,
            source_state: SourceState::Idle,
            desired_source: None,
            warming_started: None,
            hover: None,
            next_request_id: 0,
            ui_token: 0,
            loading: false,
            has_frame: false,
            aspect_ratio: 16.0 / 9.0,
            hover_x: 0.0,
            time_label: "00:00".to_owned(),
            status: if enabled {
                "Hover the timeline to load previews…".to_owned()
            } else {
                "Timeline previews are off.".to_owned()
            },
            last_quality: None,
        }
    }

    fn next_projection(&mut self, clear_image: bool) -> UiProjection {
        self.ui_token = self.ui_token.wrapping_add(1);
        UiProjection {
            token: self.ui_token,
            visible: self.enabled && self.hover.is_some(),
            loading: self.loading,
            has_frame: self.has_frame,
            aspect_ratio: self.aspect_ratio,
            hover_x: self.hover_x,
            time_label: self.time_label.clone(),
            status: self.status.clone(),
            clear_image,
        }
    }

    fn accepts_frame(&self, generation: u64, request_id: u64) -> bool {
        self.enabled
            && generation == self.generation
            && self
                .hover
                .as_ref()
                .is_some_and(|hover| hover.request_id == request_id)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SourceState {
    Idle,
    /// A source is known (the file has loaded) but the decoder has not been
    /// started yet; it starts on the first timeline hover.
    Deferred,
    Warming,
    Ready,
    Unavailable,
}

struct HoverState {
    request_id: u64,
    requested_at: Instant,
}

struct UiProjection {
    token: u64,
    visible: bool,
    loading: bool,
    has_frame: bool,
    aspect_ratio: f32,
    hover_x: f32,
    time_label: String,
    status: String,
    clear_image: bool,
}

struct FrameUpdate {
    token: u64,
    generation: u64,
    request_id: u64,
    width: u32,
    height: u32,
    rgba: Arc<[u8]>,
    projection: UiProjection,
}

fn apply_projection(ui: &MainWindow, projection: &UiProjection) {
    ui.set_player_thumbnail_visible(projection.visible);
    ui.set_player_thumbnail_loading(projection.loading);
    ui.set_player_thumbnail_has_frame(projection.has_frame);
    ui.set_player_thumbnail_aspect_ratio(projection.aspect_ratio);
    ui.set_player_thumbnail_hover_x(projection.hover_x);
    ui.set_player_thumbnail_time_label(projection.time_label.clone().into());
    ui.set_settings_thumbnail_preview_status(projection.status.clone().into());
    if projection.clear_image {
        ui.set_player_thumbnail_preview(slint::Image::default());
    }
}

fn lock_coordinator(
    coordinator: &Mutex<ThumbnailCoordinator>,
) -> MutexGuard<'_, ThumbnailCoordinator> {
    coordinator
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_controller(
    controller: &Mutex<Option<ThumbnailController>>,
) -> MutexGuard<'_, Option<ThumbnailController>> {
    controller
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn log_worker_command(result: Result<(), playback_mpv::MpvError>) {
    if let Err(error) = result {
        tracing::debug!(%error, "thumbnail worker command was not accepted");
    }
}

fn format_timestamp(seconds: f64) -> String {
    let seconds = seconds.max(0.0).floor() as u64;
    let hours = seconds / 3_600;
    let minutes = (seconds / 60) % 60;
    let seconds = seconds % 60;
    if hours > 0 {
        format!("{hours:02}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

fn reason_status(reason: &ThumbnailUnavailableReason) -> String {
    match reason {
        ThumbnailUnavailableReason::NoVideo => {
            "Timeline previews are unavailable for audio-only media.".to_owned()
        }
        ThumbnailUnavailableReason::NotSeekable => {
            "Timeline previews require a seekable video.".to_owned()
        }
        _ => format!("Timeline previews unavailable: {}", reason_summary(reason)),
    }
}

fn reason_summary(reason: &ThumbnailUnavailableReason) -> &str {
    match reason {
        ThumbnailUnavailableReason::NoVideo => "no video track",
        ThumbnailUnavailableReason::NotSeekable => "the stream is not seekable",
        ThumbnailUnavailableReason::LoadFailed(message)
        | ThumbnailUnavailableReason::SeekFailed(message)
        | ThumbnailUnavailableReason::ScreenshotFailed(message)
        | ThumbnailUnavailableReason::InvalidFrame(message) => message,
    }
}

/// Renames only the legacy script generated by this application.
pub fn disable_legacy_script(config_dir: &Path) -> anyhow::Result<Option<PathBuf>> {
    let script = config_dir.join("scripts").join("thumbfast.lua");
    if !script.is_file() {
        return Ok(None);
    }
    let contents = fs::read_to_string(&script)?;
    if !contents.starts_with(LEGACY_SCRIPT_HEADER) {
        tracing::info!(path = %script.display(), "leaving user-managed ThumbFast script enabled");
        return Ok(None);
    }
    let preferred = script.with_extension("lua.legacy-disabled");
    let destination = if preferred.exists() {
        script.with_extension(format!("lua.legacy-disabled-{}", std::process::id()))
    } else {
        preferred
    };
    fs::rename(&script, &destination)?;
    tracing::info!(
        from = %script.display(),
        to = %destination.display(),
        "disabled the obsolete app-generated ThumbFast script"
    );
    Ok(Some(destination))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coordinator_rejects_frames_from_stale_requests() {
        let mut coordinator = ThumbnailCoordinator::new(true);
        coordinator.worker_ready = true;
        coordinator.generation = 7;
        coordinator.source_state = SourceState::Ready;
        coordinator.hover = Some(HoverState {
            request_id: 3,
            requested_at: Instant::now(),
        });
        assert!(!coordinator.accepts_frame(7, 2));
    }

    #[test]
    fn coordinator_rejects_frames_from_stale_generations() {
        let mut coordinator = ThumbnailCoordinator::new(true);
        coordinator.worker_ready = true;
        coordinator.generation = 7;
        coordinator.source_state = SourceState::Ready;
        coordinator.hover = Some(HoverState {
            request_id: 3,
            requested_at: Instant::now(),
        });
        assert!(!coordinator.accepts_frame(6, 3));
    }

    #[test]
    fn newer_ui_projection_invalidates_an_already_queued_projection() {
        let mut coordinator = ThumbnailCoordinator::new(true);
        let stale = coordinator.next_projection(false);
        let current = coordinator.next_projection(false);
        assert_ne!(stale.token, current.token);
    }

    #[test]
    fn timestamp_includes_hours_when_needed() {
        assert_eq!(format_timestamp(3_661.9), "01:01:01");
    }
}
