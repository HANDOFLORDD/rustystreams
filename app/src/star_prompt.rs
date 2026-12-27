use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use slint::ComponentHandle;
use tokio::task::JoinHandle;

use crate::{config, MainWindow};

pub const GITHUB_REPO_URL: &str = "https://github.com/HANDOFLORDD/rustystreams";

/// Minimum seconds of calm, active non-player browsing before the non-intrusive
/// GitHub Star pill slides up on first run or after a 4–5h cooldown.
const DEFAULT_ACTIVE_SECS_REQUIRED: u64 = 60;
const POLL_INTERVAL_SECS: u64 = 2;

pub struct StarPromptHandle {
    task: JoinHandle<()>,
}

impl StarPromptHandle {
    pub fn shutdown(&self) {
        self.task.abort();
    }
}

impl Drop for StarPromptHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn entropy_seed(now_unix: u64) -> u64 {
    let pid = u64::from(std::process::id());
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    now_unix
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(pid << 17)
        .wrapping_add(nanos)
}

pub(crate) fn setup(ui: &MainWindow) -> StarPromptHandle {
    let preview_mode = std::env::var_os("RUSTYSTREAMS_PREVIEW_STAR_PROMPT").is_some();

    let open_ui = ui.as_weak();
    ui.on_star_prompt_open_github(move || {
        let mut cfg = config::load_config();
        cfg.star_prompt_starred = true;
        config::save_config(&cfg);

        if let Some(ui) = open_ui.upgrade() {
            ui.set_star_prompt_celebrating(true);
            ui.set_star_prompt_open(true);
        }

        tokio::task::spawn_blocking(|| {
            if let Err(error) = open::that(GITHUB_REPO_URL) {
                tracing::warn!(%error, url = GITHUB_REPO_URL, "failed to open GitHub repository");
            }
        });
    });

    let dismiss_ui = ui.as_weak();
    ui.on_star_prompt_dismiss(move || {
        let now = config::current_unix_secs();
        let mut cfg = config::load_config();
        if !cfg.star_prompt_starred {
            cfg.star_prompt_next_at_unix = config::next_star_prompt_unix(now, entropy_seed(now));
            config::save_config(&cfg);
        }
        if let Some(ui) = dismiss_ui.upgrade() {
            ui.set_star_prompt_open(false);
            ui.set_star_prompt_celebrating(false);
        }
    });

    let ui_weak = ui.as_weak();
    let task = tokio::spawn(async move {
        let required_secs = if preview_mode {
            2
        } else {
            DEFAULT_ACTIVE_SECS_REQUIRED
        };
        let mut active_browse_secs: u64 = 0;

        loop {
            tokio::time::sleep(Duration::from_secs(POLL_INTERVAL_SECS)).await;

            let cfg = config::load_config();
            if cfg.star_prompt_starred && !preview_mode {
                break;
            }

            let eligible = Arc::new(AtomicBool::new(false));
            let check_flag = eligible.clone();
            let weak_for_probe = ui_weak.clone();
            let (tx, rx) = tokio::sync::oneshot::channel::<bool>();

            let dispatched = slint::invoke_from_event_loop(move || {
                let alive = if let Some(ui) = weak_for_probe.upgrade() {
                    let calm_browsing = !ui.get_loading()
                        && !ui.get_show_player()
                        && !ui.get_show_profile_picker()
                        && !ui.get_onboarding_dialog_open()
                        && !ui.get_update_dialog_open()
                        && !ui.get_star_prompt_open();
                    check_flag.store(calm_browsing, Ordering::Release);
                    true
                } else {
                    false
                };
                let _ = tx.send(alive);
            });

            if dispatched.is_err() {
                break;
            }
            let Ok(alive) = rx.await else {
                break;
            };
            if !alive {
                break;
            }

            if !eligible.load(Ordering::Acquire) {
                continue;
            }

            active_browse_secs = active_browse_secs.saturating_add(POLL_INTERVAL_SECS);
            let now = config::current_unix_secs();

            let due = if preview_mode {
                active_browse_secs >= required_secs
            } else {
                config::is_star_prompt_due(
                    cfg.star_prompt_starred,
                    cfg.star_prompt_next_at_unix,
                    now,
                    active_browse_secs,
                )
            };

            if due {
                active_browse_secs = 0;
                if !preview_mode {
                    let mut updated = config::load_config();
                    updated.star_prompt_next_at_unix =
                        config::next_star_prompt_unix(now, entropy_seed(now));
                    config::save_config(&updated);
                }

                let weak_show = ui_weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak_show.upgrade()
                        && !ui.get_show_player()
                        && !ui.get_show_profile_picker()
                        && !ui.get_onboarding_dialog_open()
                        && !ui.get_update_dialog_open()
                    {
                        ui.set_star_prompt_celebrating(false);
                        ui.set_star_prompt_open(true);
                    }
                });

                if preview_mode {
                    break;
                }
            }
        }
    });

    StarPromptHandle { task }
}
