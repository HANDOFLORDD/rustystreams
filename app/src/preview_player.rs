//! Drives the muted hover trailer preview behind the floating catalog popup.
//!
//! Ownership mirrors [`crate::thumbnail_preview`]: this type holds the UI
//! projection and the session bookkeeping, while `playback_mpv::PreviewRuntime`
//! owns the decoder thread. The runtime is created lazily on the first hover
//! over a card that has a trailer and is released again when the popup closes,
//! so no preview decoder memory stays resident while browsing. Every session
//! carries a generation so frames from a trailer the pointer already left are
//! dropped instead of flashing into the popup of the next card.

use std::{
    sync::{Arc, Mutex, MutexGuard, Weak},
    time::Duration,
};

const PREVIEW_IDLE_RELEASE_DELAY: Duration = Duration::from_secs(6);

use playback_mpv::{
    MpvError, PreviewController, PreviewEvent, PreviewFrame, PreviewRuntime, PreviewSource,
    PreviewUnavailableReason,
};
use slint::ComponentHandle;

use crate::{MainWindow, playback::TrailerPreview};

/// Trailers open a few seconds in: the first frames are usually a distributor
/// bumper or black, which reads as a broken preview in a card this small.
const TRAILER_START_SECONDS: f64 = 3.0;

/// The event sink a [`PreviewRuntime`] calls from its worker thread.
pub type PreviewEventSink = Arc<dyn Fn(PreviewEvent) + Send + Sync>;

/// Factory that builds the hover trailer decoder. Invoked lazily, at most once
/// per hover session.
pub type PreviewRuntimeStarter =
    Arc<dyn Fn(PreviewEventSink) -> Result<PreviewRuntime, MpvError> + Send + Sync>;

struct PreviewShared {
    state: Mutex<PreviewState>,
    controller: Mutex<Option<PreviewController>>,
    /// On-demand decoder runtime. Its worker sink only keeps a
    /// `Weak<PreviewShared>` so this does not form a reference cycle.
    runtime: Mutex<Option<PreviewRuntime>>,
    /// Delayed release of an idle decoder after the popup closes, so quickly
    /// moving across cards never joins a worker thread on the UI thread.
    runtime_handle: Option<tokio::runtime::Handle>,
    idle_release_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    starter: PreviewRuntimeStarter,
    ui: slint::Weak<MainWindow>,
}

#[derive(Clone)]
pub struct PreviewPlayer {
    shared: Arc<PreviewShared>,
}

impl PreviewPlayer {
    pub fn new(
        enabled: bool,
        ui: slint::Weak<MainWindow>,
        starter: PreviewRuntimeStarter,
    ) -> Self {
        Self {
            shared: Arc::new(PreviewShared {
                state: Mutex::new(PreviewState::new(enabled)),
                controller: Mutex::new(None),
                runtime: Mutex::new(None),
                runtime_handle: tokio::runtime::Handle::try_current().ok(),
                idle_release_task: Mutex::new(None),
                starter,
                ui,
            }),
        }
    }

    fn controller(&self) -> Option<PreviewController> {
        lock_controller(&self.shared.controller).clone()
    }

    /// Starts the hover-preview decoder worker on first demand.
    fn ensure_runtime(&self) -> Result<PreviewController, String> {
        if let Some(controller) = self.controller() {
            return Ok(controller);
        }
        let mut runtime_slot = self
            .shared
            .runtime
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Re-check under the runtime mutex: a concurrent hover may have
        // finished starting the decoder while this thread waited for the lock.
        if let Some(controller) = lock_controller(&self.shared.controller).clone() {
            return Ok(controller);
        }
        if let Some(runtime) = runtime_slot.as_ref() {
            let controller = runtime.controller();
            *lock_controller(&self.shared.controller) = Some(controller.clone());
            return Ok(controller);
        }
        let weak: Weak<PreviewShared> = Arc::downgrade(&self.shared);
        let sink: PreviewEventSink = Arc::new(move |event| {
            if let Some(shared) = weak.upgrade() {
                shared.handle_event(event);
            }
        });
        let runtime = (self.shared.starter)(sink).map_err(|error| error.to_string())?;
        let controller = runtime.controller();
        *runtime_slot = Some(runtime);
        *lock_controller(&self.shared.controller) = Some(controller.clone());
        drop(runtime_slot);
        lock_state(&self.shared.state).worker_ready = true;
        tracing::info!(worker = "mpv-preview", "hover preview decoder started on demand");
        Ok(controller)
    }

    /// Stops and joins the hover-preview decoder worker, returning its memory.
    /// Must only run off the UI thread when a worker may still be alive.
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
                tracing::debug!(%error, "hover preview worker did not stop cleanly");
            }
            crate::process::trim_memory_aggressive();
        }
        lock_state(&self.shared.state).worker_ready = false;
    }

    fn cancel_idle_release(&self) {
        if let Some(task) = self
            .shared
            .idle_release_task
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            task.abort();
        }
    }

    /// Releases the decoder worker and its buffers (used on app shutdown).
    pub fn shutdown(&self) {
        self.cancel_idle_release();
        self.release_runtime();
    }

    pub fn is_enabled(&self) -> bool {
        lock_state(&self.shared.state).enabled
    }

    pub fn active_id(&self) -> Option<String> {
        lock_state(&self.shared.state).active_id.clone()
    }

    /// Opens a session for the hovered item and projects its metadata.
    ///
    /// Runs on the UI thread, so the popup's text is populated in the same
    /// frame the popup becomes visible even when no trailer can be decoded.
    pub fn begin(&self, ui: &MainWindow, trailer: &TrailerPreview) {
        // Mark a session active (and invalidate any pending idle release)
        // before the slower runtime start so an in-flight grace timer can
        // never tear down the decoder we are about to use.
        self.cancel_idle_release();
        {
            let mut state = lock_state(&self.shared.state);
            state.generation = state.generation.wrapping_add(1);
            state.active_id = Some(trailer.meta_id.clone());
            state.has_frame = false;
            state.loading = false;
        }
        let enabled = lock_state(&self.shared.state).enabled;
        let mut decoder_error = None;
        if enabled
            && trailer.stream_url.is_some()
            && self.controller().is_none()
            && let Err(error) = self.ensure_runtime()
        {
            decoder_error = Some(error);
        }
        let (source, projection) = {
            let mut state = lock_state(&self.shared.state);
            let playable = state.enabled && state.worker_ready && trailer.stream_url.is_some();
            state.loading = playable;
            state.status = if !state.enabled {
                "Hover previews are off.".to_owned()
            } else if trailer.stream_url.is_none() {
                "No trailer available for this title.".to_owned()
            } else if let Some(error) = decoder_error.as_ref() {
                format!("Preview decoder unavailable: {error}")
            } else if !state.worker_ready {
                "The preview decoder is unavailable.".to_owned()
            } else {
                String::new()
            };
            let source = playable.then(|| PreviewSource {
                generation: state.generation,
                url: trailer.stream_url.clone().unwrap_or_default(),
                start_seconds: TRAILER_START_SECONDS,
                muted: state.muted,
            });
            (source, state.projection())
        };

        apply_metadata(ui, trailer);
        apply_projection(ui, &projection);
        ui.set_hover_preview_frame(slint::Image::default());

        if let Some(controller) = self.controller() {
            let result = match source {
                Some(source) => controller.play(source),
                None => controller.stop(),
            };
            log_worker_command(result);
        }
    }

    /// Ends the session and stops playback immediately. The decoder worker is
    /// kept warm briefly so moving the pointer across cards stays smooth, then
    /// released off the UI thread if no new session opened in the meantime.
    pub fn dismiss(&self) {
        let (generation, projection) = {
            let mut state = lock_state(&self.shared.state);
            state.generation = state.generation.wrapping_add(1);
            state.active_id = None;
            state.loading = false;
            state.has_frame = false;
            state.status = String::new();
            (state.generation, state.projection())
        };
        if let Some(controller) = self.controller() {
            log_worker_command(controller.stop());
        }
        self.schedule_idle_release(generation);
        self.schedule_projection_with_clear(projection);
    }

    fn schedule_idle_release(&self, generation: u64) {
        self.cancel_idle_release();
        let weak = Arc::downgrade(&self.shared);
        if let Some(handle) = self.shared.runtime_handle.clone() {
            let task = handle.spawn(async move {
                tokio::time::sleep(PREVIEW_IDLE_RELEASE_DELAY).await;
                let Some(shared) = weak.upgrade() else {
                    return;
                };
                let still_dismissed = {
                    let state = lock_state(&shared.state);
                    state.active_id.is_none() && state.generation == generation
                };
                if !still_dismissed {
                    return;
                }
                let _ = tokio::task::spawn_blocking(move || {
                    let player = PreviewPlayer { shared };
                    if player.release_runtime_if_idle(generation) {
                        tracing::debug!(
                            generation,
                            "released idle hover preview decoder after grace period"
                        );
                    }
                })
                .await;
            });
            *self
                .shared
                .idle_release_task
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(task);
        } else {
            let _ = std::thread::Builder::new()
                .name("mpv-preview-idle".to_owned())
                .spawn(move || {
                    std::thread::sleep(PREVIEW_IDLE_RELEASE_DELAY);
                    if let Some(shared) = weak.upgrade() {
                        let player = PreviewPlayer { shared };
                        if player.release_runtime_if_idle(generation) {
                            tracing::debug!(
                                generation,
                                "released idle hover preview decoder after grace period"
                            );
                        }
                    }
                });
        }
    }

    /// Takes and shuts down the runtime only if the session that scheduled the
    /// release is still the dismissed, inactive one.
    fn release_runtime_if_idle(&self, generation: u64) -> bool {
        let mut runtime_slot = self
            .shared
            .runtime
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        {
            let state = lock_state(&self.shared.state);
            if state.active_id.is_some() || state.generation != generation {
                return false;
            }
        }
        let runtime = runtime_slot.take();
        *lock_controller(&self.shared.controller) = None;
        let Some(runtime) = runtime else {
            return false;
        };
        // Keep holding the runtime slot until the old worker is joined and
        // `worker_ready` reflects the shutdown, so a concurrent `begin` can
        // only start a fresh worker after this release completes.
        if let Err(error) = runtime.shutdown() {
            tracing::debug!(%error, "hover preview worker did not stop cleanly");
        }
        lock_state(&self.shared.state).worker_ready = false;
        drop(runtime_slot);
        crate::process::trim_memory_aggressive();
        true
    }

    /// Flips the mute state and returns the new value.
    pub fn toggle_muted(&self) -> bool {
        let (muted, projection) = {
            let mut state = lock_state(&self.shared.state);
            state.muted = !state.muted;
            (state.muted, state.projection())
        };
        if let Some(controller) = self.controller() {
            log_worker_command(controller.set_muted(muted));
        }
        self.schedule_projection(projection);
        muted
    }

    fn schedule_projection(&self, projection: UiProjection) {
        dispatch_projection(&self.shared, projection, false);
    }

    fn schedule_projection_with_clear(&self, projection: UiProjection) {
        dispatch_projection(&self.shared, projection, true);
    }
}

impl PreviewShared {
    fn handle_event(self: &Arc<Self>, event: PreviewEvent) {
        match event {
            PreviewEvent::WorkerReady => {
                tracing::info!(worker = "mpv-preview", "hover preview worker ready");
            }
            PreviewEvent::Buffering { generation } => {
                let Some(projection) = self.update_if_current(generation, |state| {
                    state.loading = true;
                    state.status = String::new();
                }) else {
                    return;
                };
                dispatch_projection(self, projection, false);
            }
            PreviewEvent::Playing {
                generation,
                duration,
            } => {
                tracing::debug!(generation, duration, "hover trailer preview playing");
            }
            PreviewEvent::Frame(frame) => self.handle_frame(frame),
            PreviewEvent::Unavailable { generation, reason } => {
                let Some(projection) = self.update_if_current(generation, |state| {
                    state.loading = false;
                    state.has_frame = false;
                    state.status = unavailable_status(&reason);
                }) else {
                    return;
                };
                dispatch_projection(self, projection, true);
            }
            PreviewEvent::Finished { generation } => {
                let Some(projection) = self.update_if_current(generation, |state| {
                    state.loading = false;
                }) else {
                    return;
                };
                dispatch_projection(self, projection, false);
            }
            PreviewEvent::Shutdown => {
                tracing::info!(worker = "mpv-preview", "hover preview worker stopped");
            }
        }
    }

    fn handle_frame(self: &Arc<Self>, frame: PreviewFrame) {
        let Some(projection) = self.update_if_current(frame.generation, |state| {
            state.loading = false;
            state.has_frame = true;
        }) else {
            return;
        };
        let ui = self.ui.clone();
        let shared = self.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if lock_state(&shared.state).generation != frame.generation {
                return;
            }
            let Some(ui) = ui.upgrade() else {
                return;
            };
            let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                frame.rgba.as_ref(),
                frame.width,
                frame.height,
            );
            ui.set_hover_preview_frame(slint::Image::from_rgba8(buffer));
            apply_projection(&ui, &projection);
        });
    }

    /// Mutates the session state only while `generation` is still the live one.
    fn update_if_current(
        &self,
        generation: u64,
        mutate: impl FnOnce(&mut PreviewState),
    ) -> Option<UiProjection> {
        let mut state = lock_state(&self.state);
        if state.generation != generation || state.active_id.is_none() {
            return None;
        }
        mutate(&mut state);
        Some(state.projection())
    }
}

fn dispatch_projection(shared: &Arc<PreviewShared>, projection: UiProjection, clear_image: bool) {
    let ui = shared.ui.clone();
    let shared = shared.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if lock_state(&shared.state).generation != projection.generation {
            return;
        }
        let Some(ui) = ui.upgrade() else {
            return;
        };
        if clear_image {
            ui.set_hover_preview_frame(slint::Image::default());
        }
        apply_projection(&ui, &projection);
    });
}

struct PreviewState {
    enabled: bool,
    worker_ready: bool,
    generation: u64,
    active_id: Option<String>,
    muted: bool,
    loading: bool,
    has_frame: bool,
    status: String,
}

impl PreviewState {
    fn new(enabled: bool) -> Self {
        Self {
            enabled,
            worker_ready: false,
            generation: 0,
            active_id: None,
            muted: true,
            loading: false,
            has_frame: false,
            status: String::new(),
        }
    }

    fn projection(&self) -> UiProjection {
        UiProjection {
            generation: self.generation,
            loading: self.loading,
            has_frame: self.has_frame,
            muted: self.muted,
            status: self.status.clone(),
        }
    }
}

struct UiProjection {
    generation: u64,
    loading: bool,
    has_frame: bool,
    muted: bool,
    status: String,
}

fn apply_projection(ui: &MainWindow, projection: &UiProjection) {
    ui.set_hover_preview_loading(projection.loading);
    ui.set_hover_preview_has_frame(projection.has_frame);
    ui.set_hover_preview_muted(projection.muted);
    ui.set_hover_preview_status(projection.status.as_str().into());
}

fn apply_metadata(ui: &MainWindow, trailer: &TrailerPreview) {
    let ui_weak = ui.as_weak();
    ui.set_hover_preview_title(trailer.title.as_str().into());
    ui.set_hover_preview_year(trailer.year.as_str().into());
    ui.set_hover_preview_runtime(trailer.runtime.as_str().into());
    ui.set_hover_preview_rating(trailer.rating.as_str().into());
    ui.set_hover_preview_description(trailer.description.as_str().into());
    ui.set_hover_preview_in_library(trailer.in_library);
    ui.set_hover_preview_genres(slint::ModelRc::new(slint::VecModel::from(
        trailer
            .genres
            .iter()
            .map(|genre| slint::SharedString::from(genre.as_str()))
            .collect::<Vec<_>>(),
    )));
    ui.set_hover_preview_poster(crate::image_cache::get_poster_image(
        &trailer.poster,
        &ui_weak,
    ));
}

fn unavailable_status(reason: &PreviewUnavailableReason) -> String {
    match reason {
        PreviewUnavailableReason::NoVideo => "This trailer has no video track.".to_owned(),
        other => format!("Preview unavailable: {}", other.summary()),
    }
}

fn lock_state(state: &Mutex<PreviewState>) -> MutexGuard<'_, PreviewState> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_controller(
    controller: &Mutex<Option<PreviewController>>,
) -> MutexGuard<'_, Option<PreviewController>> {
    controller
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn log_worker_command(result: Result<(), playback_mpv::MpvError>) {
    if let Err(error) = result {
        tracing::debug!(%error, "hover preview worker command was not accepted");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_with_session() -> PreviewState {
        let mut state = PreviewState::new(true);
        state.worker_ready = true;
        state.generation = 4;
        state.active_id = Some("tt0000001".to_owned());
        state
    }

    #[test]
    fn projection_carries_the_current_generation() {
        let state = state_with_session();
        assert_eq!(state.projection().generation, 4);
    }

    #[test]
    fn a_dismissed_session_has_no_active_item() {
        let mut state = state_with_session();
        state.active_id = None;
        assert!(state.active_id.is_none());
    }

    #[test]
    fn previews_start_muted() {
        assert!(PreviewState::new(true).muted);
    }

    #[test]
    fn missing_video_tracks_get_a_dedicated_message() {
        assert_eq!(
            unavailable_status(&PreviewUnavailableReason::NoVideo),
            "This trailer has no video track."
        );
        assert_eq!(
            unavailable_status(&PreviewUnavailableReason::LoadFailed(
                "timed out".to_owned()
            )),
            "Preview unavailable: timed out"
        );
    }
}
