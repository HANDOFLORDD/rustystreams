use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, Weak,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use crate::MainWindow;
use playback_mpv::{
    MpvError, ThumbnailController, ThumbnailEvent, ThumbnailFrame, ThumbnailQuality,
    ThumbnailRequest, ThumbnailRuntime, ThumbnailSource, ThumbnailUnavailableReason,
};

const LEGACY_SCRIPT_HEADER: &str =
    "-- thumbfast.lua: Thumbnail preview generator for libmpv embeddings";

/// How long the thumbnail decoder may stay warm after the pointer leaves the
/// timeline. Long enough to survive brief back-and-forth scrubbing, short
/// enough that normal watching keeps **zero** thumbnail-worker RAM resident:
/// when it expires the worker, its secondary libmpv client, decode pools and
/// frame cache are torn down off the UI thread and the working set is trimmed.
/// `desired_source` stays in [`SourceState::Deferred`], so the next hover
/// transparently re-warms a fresh worker on demand.
const THUMBNAIL_IDLE_RELEASE_DELAY: Duration = Duration::from_secs(12);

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
    /// Monotonic epoch identifying the live decoder worker. Bumped whenever a
    /// worker is created or detached, so late events from a worker that is
    /// being reaped can never mutate the state of a newer one.
    worker_epoch: AtomicU64,
    /// Runtime handle used to arm the idle-release timer without parking a
    /// sleeping thread. `None` outside a Tokio context (e.g. unit tests).
    runtime_handle: Option<tokio::runtime::Handle>,
    /// Pending delayed release of an idle decoder after `leave()`.
    idle_release_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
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
                worker_epoch: AtomicU64::new(0),
                runtime_handle: tokio::runtime::Handle::try_current().ok(),
                idle_release_task: Mutex::new(None),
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

    fn runtime_slot(&self) -> MutexGuard<'_, Option<ThumbnailRuntime>> {
        lock_runtime(&self.shared.runtime)
    }

    fn cancel_idle_release(&self) {
        if let Some(task) = lock_idle_release(&self.shared.idle_release_task).take() {
            task.abort();
        }
    }

    /// Starts the thumbnail decoder worker on first demand. Nothing is
    /// allocated until the user actually hovers the timeline.
    ///
    /// Lock order (global to this module): `runtime` → `coordinator` →
    /// `controller`. Holding the runtime lock across worker creation and the
    /// coordinator update guarantees that a concurrent idle release either
    /// observes the invalidated idle generation (see [`Self::hover`]) and backs
    /// off, or has already detached its worker before this fresh one is
    /// installed.
    fn ensure_runtime(&self) -> Result<ThumbnailController, String> {
        if let Some(controller) = self.controller() {
            return Ok(controller);
        }
        let mut runtime_slot = self.runtime_slot();
        // Re-check under the runtime mutex: a concurrent first hover may have
        // started the worker between the fast-path check and taking the lock.
        if let Some(controller) = lock_controller(&self.shared.controller).clone() {
            return Ok(controller);
        }
        if let Some(runtime) = runtime_slot.as_ref() {
            let controller = runtime.controller();
            *lock_controller(&self.shared.controller) = Some(controller.clone());
            lock_coordinator(&self.shared.coordinator).worker_ready = true;
            return Ok(controller);
        }
        let epoch = self
            .shared
            .worker_epoch
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        let weak: Weak<ThumbnailShared> = Arc::downgrade(&self.shared);
        let sink: ThumbnailEventSink = Arc::new(move |event| {
            if let Some(shared) = weak.upgrade() {
                shared.handle_event(epoch, event);
            }
        });
        let runtime = (self.shared.starter)(sink).map_err(|error| error.to_string())?;
        let controller = runtime.controller();
        *runtime_slot = Some(runtime);
        *lock_controller(&self.shared.controller) = Some(controller.clone());
        lock_coordinator(&self.shared.coordinator).worker_ready = true;
        drop(runtime_slot);
        tracing::info!(
            worker = "mpv-thumbnail",
            "thumbnail decoder started on demand"
        );
        Ok(controller)
    }

    /// Detaches the live worker runtime (if any) under the module lock order,
    /// invalidates its event epoch, clears the controller handle and applies
    /// `mutate` to the coordinator before releasing all locks. The detached
    /// runtime is returned for shutdown outside the locks.
    fn take_runtime(
        &self,
        mutate: impl FnOnce(&mut ThumbnailCoordinator),
    ) -> Option<ThumbnailRuntime> {
        let mut runtime_slot = self.runtime_slot();
        let mut coordinator = self.coordinator();
        let runtime = runtime_slot.take();
        self.shared.worker_epoch.fetch_add(1, Ordering::AcqRel);
        *lock_controller(&self.shared.controller) = None;
        coordinator.worker_ready = false;
        mutate(&mut coordinator);
        drop(coordinator);
        drop(runtime_slot);
        runtime
    }

    /// Stops the thumbnail decoder worker, returning its memory. The worker
    /// join runs on the shared background reaper thread so callers (including
    /// the UI thread) never block on libmpv teardown.
    fn release_runtime(&self) {
        let runtime = self.take_runtime(ThumbnailCoordinator::reset_after_release);
        if let Some(runtime) = runtime {
            reap_runtime(runtime, "release");
        }
    }

    /// Releases the decoder worker and its buffers, joining the worker inline
    /// so application shutdown stays deterministic.
    pub fn shutdown(&self) {
        self.cancel_idle_release();
        let runtime = self.take_runtime(ThumbnailCoordinator::reset_after_release);
        if let Some(runtime) = runtime {
            shutdown_runtime_inline(runtime, "shutdown");
        }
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
        self.cancel_idle_release();
        let (projection, idle_generation, has_runtime) = {
            let mut coordinator = self.coordinator();
            coordinator.idle_generation = coordinator.idle_generation.wrapping_add(1);
            let idle_generation = coordinator.idle_generation;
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
            (
                coordinator.next_projection(true),
                idle_generation,
                coordinator.worker_ready,
            )
        };
        if let Some(controller) = self.controller() {
            log_worker_command(controller.unload());
        }
        self.shared.schedule_projection(projection);
        // Switching sources resets the pointer state. If a warm worker from
        // the previous item is still alive, start its idle countdown now so
        // it cannot linger for a whole next video when nobody hovers.
        if has_runtime {
            self.schedule_idle_release(idle_generation);
        }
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
            if !coordinator.accepts_hover(duration) {
                return;
            }
        }
        // Any hover invalidates a pending or already-waking idle release
        // *before* the runtime is touched, and aborts the timer task. The idle
        // release validates this generation under the runtime lock, so once
        // we pass this point it can no longer detach a live worker we reuse.
        {
            let mut coordinator = self.coordinator();
            coordinator.idle_generation = coordinator.idle_generation.wrapping_add(1);
        }
        self.cancel_idle_release();
        // Lazily start (or re-warm after an idle release) the decoder worker.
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
            if !coordinator.accepts_hover(duration) {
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
            (request, coordinator.next_projection(false), source_to_load)
        };
        self.shared.apply_projection_now(projection);
        if let Some(source) = source_to_load {
            log_worker_command(controller.load_source(source));
        }
        log_worker_command(controller.request(request));
    }

    pub fn leave(&self) {
        let (projection, idle_generation, has_runtime) = {
            let mut coordinator = self.coordinator();
            coordinator.hover = None;
            coordinator.loading = false;
            coordinator.idle_generation = coordinator.idle_generation.wrapping_add(1);
            (
                coordinator.next_projection(false),
                coordinator.idle_generation,
                coordinator.worker_ready,
            )
        };
        self.shared.apply_projection_now(projection);
        if let Some(controller) = self.controller() {
            log_worker_command(controller.clear());
        }
        if has_runtime {
            // Keep the worker warm for quick re-hovers, then release it (and
            // trim the working set) after `THUMBNAIL_IDLE_RELEASE_DELAY`.
            self.schedule_idle_release(idle_generation);
        }
    }

    /// Releases the decoder worker when the player closes so no thumbnail
    /// buffers stay resident while browsing. The libmpv worker join runs on
    /// the background reaper thread, so closing the player never hitches.
    pub fn unload(&self, generation: u64) {
        self.cancel_idle_release();
        let mut projection = None;
        let runtime = self.take_runtime(|coordinator| {
            coordinator.idle_generation = coordinator.idle_generation.wrapping_add(1);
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
            projection = Some(coordinator.next_projection(true));
        });
        if let Some(runtime) = runtime {
            reap_runtime(runtime, "unload");
        }
        if let Some(projection) = projection {
            self.shared.schedule_projection(projection);
        }
    }

    pub fn set_enabled(&self, enabled: bool, current_source: Option<ThumbnailSource>) {
        self.cancel_idle_release();
        if !enabled {
            self.release_runtime();
        }
        let projection = {
            let mut coordinator = self.coordinator();
            coordinator.idle_generation = coordinator.idle_generation.wrapping_add(1);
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

    /// Arms the delayed idle release for the worker. Callers must already
    /// have bumped `coordinator.idle_generation` and must hold no lock.
    fn schedule_idle_release(&self, idle_generation: u64) {
        self.cancel_idle_release();
        let weak = Arc::downgrade(&self.shared);
        if let Some(handle) = self.shared.runtime_handle.clone() {
            let task = handle.spawn(async move {
                tokio::time::sleep(THUMBNAIL_IDLE_RELEASE_DELAY).await;
                let Some(shared) = weak.upgrade() else {
                    return;
                };
                let player = ThumbnailPreview { shared };
                player.release_runtime_if_idle(idle_generation);
            });
            *lock_idle_release(&self.shared.idle_release_task) = Some(task);
        } else {
            // Outside a Tokio context (unit tests / early startup) fall back
            // to a detached sleeping thread with the same generation guard.
            let _ = thread::Builder::new()
                .name("mpv-thumbnail-idle".to_owned())
                .spawn(move || {
                    thread::sleep(THUMBNAIL_IDLE_RELEASE_DELAY);
                    if let Some(shared) = weak.upgrade() {
                        let player = ThumbnailPreview { shared };
                        player.release_runtime_if_idle(idle_generation);
                    }
                });
        }
    }

    /// Releases the worker only when the idle window that fired is still the
    /// newest one, nothing is hovered and previews are enabled. Detaches the
    /// runtime, keeps `desired_source` as [`SourceState::Deferred`] so the
    /// next hover re-warms on demand, and hands the join to the background
    /// reaper so neither the UI thread nor the Tokio timer task blocks.
    fn release_runtime_if_idle(&self, idle_generation: u64) -> bool {
        let (runtime, projection) = {
            let mut runtime_slot = self.runtime_slot();
            let Some(runtime) = runtime_slot.take() else {
                return false;
            };
            let mut coordinator = self.coordinator();
            if !coordinator.apply_idle_release(idle_generation) {
                // Stale timer (hovered again, disabled, or superseded): put
                // the still-live runtime back untouched while holding the
                // runtime lock so no hover can observe an empty slot.
                *runtime_slot = Some(runtime);
                return false;
            }
            self.shared.worker_epoch.fetch_add(1, Ordering::AcqRel);
            *lock_controller(&self.shared.controller) = None;
            let projection = coordinator.next_projection(true);
            (runtime, projection)
        };
        self.shared.schedule_projection(projection);
        tracing::debug!(
            idle_generation,
            "releasing idle timeline thumbnail decoder after grace period"
        );
        reap_runtime(runtime, "idle");
        true
    }
}

impl ThumbnailShared {
    /// Whether `epoch` still identifies the live worker. A worker that was
    /// detached for release (idle timeout, unload, disable) has a stale epoch
    /// from the moment the runtime is taken, so its in-flight `SourceReady`,
    /// `Frame` or `SourceUnavailable` events can never touch coordinator state
    /// that now belongs to a newer worker or to `Deferred`.
    fn worker_is_current(&self, epoch: u64) -> bool {
        self.worker_epoch.load(Ordering::Acquire) == epoch
    }

    fn handle_event(self: &Arc<Self>, epoch: u64, event: ThumbnailEvent) {
        match event {
            ThumbnailEvent::WorkerReady => {
                if self.worker_is_current(epoch) {
                    tracing::info!(worker = "mpv-thumbnail", "thumbnail worker ready");
                }
            }
            ThumbnailEvent::SourceReady {
                generation,
                duration,
            } => {
                let projection = {
                    let mut coordinator = lock_coordinator(&self.coordinator);
                    if !self.worker_is_current(epoch) || generation != coordinator.generation {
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
                    if !self.worker_is_current(epoch) || generation != coordinator.generation {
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
            ThumbnailEvent::Frame(frame) => self.handle_frame(epoch, frame),
            ThumbnailEvent::RequestFailed {
                generation,
                request_id,
                reason,
            } => {
                let projection = {
                    let mut coordinator = lock_coordinator(&self.coordinator);
                    if !self.worker_is_current(epoch) {
                        return;
                    }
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

    fn handle_frame(self: &Arc<Self>, epoch: u64, frame: ThumbnailFrame) {
        let update = {
            let mut coordinator = lock_coordinator(&self.coordinator);
            if !self.worker_is_current(epoch) {
                return;
            }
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
    /// Monotonic token for the armed idle-release window. Bumped by every
    /// hover, leave, load, unload and enable-change so a timer that wakes up
    /// late can never release a worker that became active again.
    idle_generation: u64,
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
            idle_generation: 0,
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

    /// Whether a hover at `duration` may start/warm the decoder. `Deferred`
    /// is accepted because that is exactly the state an idle release leaves
    /// behind for re-warming on the next hover.
    fn accepts_hover(&self, duration: f64) -> bool {
        self.enabled
            && duration.is_finite()
            && duration > 0.0
            && !matches!(
                self.source_state,
                SourceState::Idle | SourceState::Unavailable
            )
            && (self.desired_source.is_some() || self.worker_ready)
    }

    /// Applies the bookkeeping half of an idle worker release. Returns `false`
    /// without touching any field when `idle_generation` is stale, the pointer
    /// is hovering, or previews are disabled.
    ///
    /// When the released worker had a loaded/warming source, the state falls
    /// back to [`SourceState::Deferred`] with `desired_source` intact so the
    /// next hover re-warms cleanly on demand. A previously `Unavailable`
    /// source keeps its status and stays unavailable.
    fn apply_idle_release(&mut self, idle_generation: u64) -> bool {
        if self.idle_generation != idle_generation || self.hover.is_some() || !self.enabled {
            return false;
        }
        self.worker_ready = false;
        self.loading = false;
        self.has_frame = false;
        self.warming_started = None;
        match self.source_state {
            SourceState::Warming | SourceState::Ready => {
                if self.desired_source.is_some() {
                    self.source_state = SourceState::Deferred;
                    self.status = "Hover the timeline to load previews…".to_owned();
                } else {
                    self.source_state = SourceState::Idle;
                    self.status = "Waiting for the video to load…".to_owned();
                }
            }
            SourceState::Idle | SourceState::Deferred | SourceState::Unavailable => {}
        }
        true
    }

    /// Full coordinator reset used when the runtime is torn down without a
    /// new source to defer to (player close, previews disabled, app exit).
    fn reset_after_release(&mut self) {
        self.idle_generation = self.idle_generation.wrapping_add(1);
        self.worker_ready = false;
        self.desired_source = None;
        self.hover = None;
        self.loading = false;
        self.has_frame = false;
        self.warming_started = None;
        self.source_state = SourceState::Idle;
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

fn lock_runtime(
    runtime: &Mutex<Option<ThumbnailRuntime>>,
) -> MutexGuard<'_, Option<ThumbnailRuntime>> {
    runtime
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_idle_release(
    task: &Mutex<Option<tokio::task::JoinHandle<()>>>,
) -> MutexGuard<'_, Option<tokio::task::JoinHandle<()>>> {
    task.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct ReapJob {
    runtime: ThumbnailRuntime,
    reason: &'static str,
}

/// Single background reaper for detached thumbnail runtimes. Torn-down
/// workers are joined one at a time off the UI thread, after which the freed
/// libmpv arenas and working-set pages are returned to the OS.
static REAPER: OnceLock<Option<mpsc::Sender<ReapJob>>> = OnceLock::new();

fn reaper_sender() -> Option<&'static mpsc::Sender<ReapJob>> {
    REAPER
        .get_or_init(|| {
            let (sender, receiver) = mpsc::channel::<ReapJob>();
            thread::Builder::new()
                .name("mpv-thumbnail-reaper".to_owned())
                .spawn(move || {
                    while let Ok(job) = receiver.recv() {
                        finish_reap(job);
                    }
                })
                .ok()
                .map(|_| sender)
        })
        .as_ref()
}

fn finish_reap(job: ReapJob) {
    let ReapJob { runtime, reason } = job;
    if let Err(error) = runtime.shutdown() {
        tracing::debug!(%error, reason, "thumbnail worker did not stop cleanly");
    }
    // The worker owned a separate libmpv client, decode pools and frame
    // cache. Once it is joined, decommit freed arenas, compact the process
    // heap and return the pages to the OS instead of leaving them resident in
    // the process working set. This runs on the reaper thread, never the UI.
    crate::process::trim_memory_aggressive();
    crate::process::log_memory_snapshot(reason);
}

/// Hands a detached runtime to the background reaper. Falls back to an inline
/// shutdown only if the reaper thread cannot be started.
fn reap_runtime(runtime: ThumbnailRuntime, reason: &'static str) {
    let job = ReapJob { runtime, reason };
    match reaper_sender() {
        Some(sender) => {
            if let Err(mpsc::SendError(job)) = sender.send(job) {
                finish_reap(job);
            }
        }
        None => finish_reap(job),
    }
}

/// Deterministic inline shutdown used only for application exit.
fn shutdown_runtime_inline(runtime: ThumbnailRuntime, reason: &'static str) {
    finish_reap(ReapJob { runtime, reason });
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

    fn ready_coordinator(idle_generation: u64) -> ThumbnailCoordinator {
        let mut coordinator = ThumbnailCoordinator::new(true);
        coordinator.worker_ready = true;
        coordinator.generation = 7;
        coordinator.source_state = SourceState::Ready;
        coordinator.desired_source = Some(ThumbnailSource {
            generation: 7,
            url: "file:///video.mkv".to_owned(),
            initial_position: 0.0,
        });
        coordinator.has_frame = true;
        coordinator.loading = true;
        coordinator.idle_generation = idle_generation;
        coordinator
    }

    #[test]
    fn idle_release_defers_the_source_and_keeps_next_hover_valid() {
        let mut coordinator = ready_coordinator(4);
        assert!(coordinator.apply_idle_release(4));
        assert!(!coordinator.worker_ready);
        assert_eq!(coordinator.source_state, SourceState::Deferred);
        assert!(coordinator.desired_source.is_some());
        assert!(!coordinator.has_frame && !coordinator.loading);
        assert!(coordinator.warming_started.is_none());
        assert!(coordinator.status.contains("Hover the timeline"));
        // The next hover must be accepted so it can re-warm on demand.
        assert!(coordinator.accepts_hover(90.0));
    }

    #[test]
    fn idle_release_is_ignored_while_hovering_or_when_disabled() {
        let mut hovering = ready_coordinator(2);
        hovering.hover = Some(HoverState {
            request_id: 9,
            requested_at: Instant::now(),
        });
        assert!(!hovering.apply_idle_release(2));
        assert!(hovering.worker_ready);
        assert_eq!(hovering.source_state, SourceState::Ready);

        let mut disabled = ready_coordinator(2);
        disabled.enabled = false;
        assert!(!disabled.apply_idle_release(2));
        assert!(disabled.worker_ready);
    }

    #[test]
    fn stale_idle_timer_cannot_release_a_newer_hover_window() {
        let mut coordinator = ready_coordinator(2);
        // A newer hover bumped the generation to 3, so the timer for 2 is stale.
        coordinator.idle_generation = 3;
        assert!(!coordinator.apply_idle_release(2));
        assert!(coordinator.worker_ready);
        assert_eq!(coordinator.source_state, SourceState::Ready);
        assert!(!coordinator.accepts_hover(f64::NAN));
        assert!(!coordinator.accepts_hover(0.0));
        assert!(!coordinator.accepts_hover(-5.0));
    }

    #[test]
    fn idle_release_without_a_desired_source_returns_to_idle() {
        let mut coordinator = ready_coordinator(1);
        coordinator.desired_source = None;
        assert!(coordinator.apply_idle_release(1));
        assert_eq!(coordinator.source_state, SourceState::Idle);
        assert!(!coordinator.worker_ready);
        assert!(!coordinator.accepts_hover(60.0));
    }

    #[test]
    fn idle_release_preserves_an_unavailable_reason() {
        let mut coordinator = ThumbnailCoordinator::new(true);
        coordinator.worker_ready = true;
        coordinator.source_state = SourceState::Unavailable;
        coordinator.status = "Timeline previews require a seekable video.".to_owned();
        assert!(coordinator.apply_idle_release(0));
        assert!(!coordinator.worker_ready);
        assert_eq!(coordinator.source_state, SourceState::Unavailable);
        assert_eq!(
            coordinator.status,
            "Timeline previews require a seekable video."
        );
        assert!(!coordinator.accepts_hover(60.0));
    }

    #[test]
    fn full_release_reset_drops_the_desired_source() {
        let mut coordinator = ready_coordinator(5);
        coordinator.reset_after_release();
        assert!(!coordinator.worker_ready);
        assert_eq!(coordinator.source_state, SourceState::Idle);
        assert!(coordinator.desired_source.is_none());
        assert!(coordinator.hover.is_none());
        assert_eq!(coordinator.idle_generation, 6);
        assert!(!coordinator.accepts_hover(60.0));
    }

    #[test]
    fn idle_release_window_survives_short_scrubs_but_not_normal_watching() {
        assert!(THUMBNAIL_IDLE_RELEASE_DELAY >= Duration::from_secs(8));
        assert!(THUMBNAIL_IDLE_RELEASE_DELAY <= Duration::from_secs(20));
    }
}
