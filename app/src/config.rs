use serde::{Deserialize, Serialize};
use std::sync::{OnceLock, RwLock};

static APP_CONFIG: OnceLock<RwLock<AppConfig>> = OnceLock::new();

/// How long the pointer must rest on a card before its trailer opens.
///
/// Shared with the migration below so the shipped default and the value an
/// existing profile is moved to cannot drift apart.
pub const DEFAULT_HOVER_PREVIEW_DELAY_MS: u32 = 1200;

/// The threshold this shipped with originally. It fires while the pointer is
/// still crossing a grid, so profiles still holding it are moved forward.
const LEGACY_HOVER_PREVIEW_DELAY_MS: u32 = 500;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub config_version: u32,
    pub server_url: String,
    pub active_tab: i32,
    pub auto_launch_player: bool,
    pub torrent_port: u16,
    pub hardware_acceleration: bool,
    pub theme: ThemeConfig,
    pub tidb_api_key: String,
    pub tidb_show_intro: bool,
    pub tidb_show_recap: bool,
    pub tidb_show_credits: bool,
    pub tidb_show_preview: bool,
    pub shaders_enabled: bool,
    pub active_shader_preset: u8,
    /// Cinema video quality profile index (`0 = Cinema Reference`, `1 = Ultra Crisp`, `2 = Efficiency`).
    pub video_quality_preset: u8,
    /// Audiophile DSP profile id (`"studio-reference"`, `"cinema-clarity"`, `"night-mode"`, `"headphone-studio"`).
    pub audio_profile: String,
    /// Opt-in Windows WASAPI exclusive mode for bit-perfect hardware output.
    pub wasapi_exclusive: bool,
    /// Opt-in HDMI bitstream passthrough (`ac3,eac3,dts-hd,truehd`); bypasses DSP when active.
    pub bitstream_passthrough: bool,
    #[serde(alias = "thumbfast_enabled")]
    pub thumbnail_previews_enabled: bool,
    pub hover_trailer_previews_enabled: bool,
    /// How long the pointer must rest on a card before its trailer opens.
    pub hover_trailer_preview_delay_ms: u32,
    pub onboarding_completed: bool,
    pub download_bandwidth_limit_bps: u64,
    pub region: String,
    pub home_row_order: Vec<String>,
    /// When false, the embedded stream-server (libtorrent / archive / YouTube
    /// backend) is never started: only direct HTTP(S) stream URLs are played.
    pub local_torrent_engine_enabled: bool,
    /// Opt-in notification-area icon. Disabled by default: with no tray icon,
    /// closing the main window exits the application cleanly.
    pub show_tray_icon: bool,
    /// Strictly local, zero-telemetry GitHub Star reminder state.
    pub star_prompt_starred: bool,
    /// Next eligible Unix timestamp (seconds) for the 4–5h non-annoying reminder.
    pub star_prompt_next_at_unix: u64,
}

fn default_font_family() -> String {
    "Plus Jakarta Sans".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeConfig {
    pub active_preset_idx: i32,
    #[serde(default = "default_font_family")]
    pub font_family: String,
    pub background: String,
    pub secondary_background: String,
    pub sidebar_background: String,
    pub modal_background: String,
    pub drawer_background: String,
    pub control_background: String,
    pub overlay: String,
    pub overlay_hover: String,
    pub overlay_pressed: String,
    pub divider: String,
    pub scrim: String,
    pub accent: String,
    pub accent_hover: String,
    pub success: String,
    pub warning: String,
    pub info: String,
    pub danger: String,
    pub focus: String,
    pub title_bar: String,
    pub card_background: String,
    pub card_border: String,
    pub text_primary: String,
    pub text_secondary: String,
    pub text_muted: String,
    pub skeleton_base: String,
    pub skeleton_shimmer: String,
    /// Palette the colour picker's "Saved" row offers, newest last.
    pub saved_colors: Vec<String>,
    pub saved_gradients: Vec<SavedGradientConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedGradientConfig {
    pub angle: f32,
    pub start: String,
    pub end: String,
}

fn saved_gradient(angle: f32, start: &str, end: &str) -> SavedGradientConfig {
    SavedGradientConfig {
        angle,
        start: start.to_string(),
        end: end.to_string(),
    }
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            active_preset_idx: 0,
            font_family: "Plus Jakarta Sans".to_string(),
            background: "#050507".to_string(),
            secondary_background: "#0b0a0e".to_string(),
            sidebar_background: "#08080be6".to_string(),
            modal_background: "#101014".to_string(),
            drawer_background: "#08080be6".to_string(),
            control_background: "#ffffff0e".to_string(),
            overlay: "#ffffff0e".to_string(),
            overlay_hover: "#ffffff16".to_string(),
            overlay_pressed: "#ffffff24".to_string(),
            divider: "#ffffff14".to_string(),
            scrim: "#00000099".to_string(),
            accent: "#f97316".to_string(),
            accent_hover: "#fb923c".to_string(),
            success: "#22c55e".to_string(),
            warning: "#f59e0b".to_string(),
            info: "#38bdf8".to_string(),
            danger: "#ef4444".to_string(),
            focus: "#f97316".to_string(),
            title_bar: "#08080b".to_string(),
            card_background: "#101014".to_string(),
            card_border: "#1f1f26".to_string(),
            text_primary: "#f4f4f6".to_string(),
            text_secondary: "#f4f4f6a6".to_string(),
            text_muted: "#f4f4f66b".to_string(),
            skeleton_base: "#14141a".to_string(),
            skeleton_shimmer: "#22222c".to_string(),
            saved_colors: [
                "#f97316", "#fb923c", "#ffffff", "#22c55e", "#38bdf8", "#f59e0b", "#ef4444",
                "#a855f7", "#7b5bf5",
            ]
            .iter()
            .map(|hex| hex.to_string())
            .collect(),
            saved_gradients: vec![
                saved_gradient(145.0, "#050507", "#0b0a0e"),
                saved_gradient(135.0, "#f97316", "#431407"),
                saved_gradient(145.0, "#000000", "#0a0a0c"),
                saved_gradient(135.0, "#7b5bf5", "#1a173e"),
                saved_gradient(135.0, "#3b82f6", "#1c2541"),
                saved_gradient(135.0, "#10b981", "#047857"),
            ],
        }
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            config_version: 4,
            server_url: "http://127.0.0.1:11470".to_string(),
            active_tab: 0,
            auto_launch_player: true,
            torrent_port: 11470,
            hardware_acceleration: true,
            theme: ThemeConfig::default(),
            tidb_api_key: String::new(),
            tidb_show_intro: true,
            tidb_show_recap: true,
            tidb_show_credits: true,
            tidb_show_preview: true,
            shaders_enabled: true,
            active_shader_preset: 0,
            video_quality_preset: 0,
            audio_profile: "studio-reference".to_string(),
            wasapi_exclusive: false,
            bitstream_passthrough: false,
            thumbnail_previews_enabled: true,
            hover_trailer_previews_enabled: true,
            hover_trailer_preview_delay_ms: DEFAULT_HOVER_PREVIEW_DELAY_MS,
            onboarding_completed: false,
            download_bandwidth_limit_bps: 0,
            region: "US".to_owned(),
            home_row_order: Vec::new(),
            local_torrent_engine_enabled: true,
            show_tray_icon: false,
            star_prompt_starred: false,
            star_prompt_next_at_unix: 0,
        }
    }
}

/// Returns current Unix timestamp in whole seconds (0 if system clock predates epoch).
pub fn current_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Computes the next eligible Unix timestamp for the GitHub Star reminder, randomized
/// uniformly between 4 hours (`14_400s`) and 5 hours (`18_000s`) from `now_unix`.
pub fn next_star_prompt_unix(now_unix: u64, entropy_seed: u64) -> u64 {
    const MIN_COOLDOWN_SECS: u64 = 4 * 3600;
    const SPAN_SECS: u64 = 3600 + 1;
    let mut z = entropy_seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    now_unix.saturating_add(MIN_COOLDOWN_SECS + (z % SPAN_SECS))
}

/// Returns true only when the user has not starred yet, at least 60 seconds of calm
/// active non-player browsing have elapsed, and any persisted 4–5h cooldown has passed.
pub fn is_star_prompt_due(
    starred: bool,
    next_at_unix: u64,
    now_unix: u64,
    active_cycle_secs: u64,
) -> bool {
    if starred || active_cycle_secs < 60 {
        return false;
    }
    next_at_unix == 0 || now_unix >= next_at_unix
}

impl AppConfig {
    fn migrate(&mut self) -> bool {
        let original_version = self.config_version;

        if self.config_version < 1 {
            // Version zero was generated with a palette that predates the
            // official stremio-web tokens. Only replace it when all legacy
            // values still match, preserving genuinely customized themes.
            let legacy_theme = self.theme.background.eq_ignore_ascii_case("#08070d")
                && self
                    .theme
                    .sidebar_background
                    .eq_ignore_ascii_case("#13111f")
                && self.theme.accent.eq_ignore_ascii_case("#7b5bf5")
                && self.theme.card_background.eq_ignore_ascii_case("#1a1829")
                && self.theme.card_border.eq_ignore_ascii_case("#2c2842")
                && self.theme.text_primary.eq_ignore_ascii_case("#ffffff")
                && self.theme.text_secondary.eq_ignore_ascii_case("#8d8a9f");

            if legacy_theme {
                self.theme = ThemeConfig::default();
            }
            self.config_version = 1;
        }
        if self.config_version < 2 {
            self.config_version = 2;
        }
        if self.config_version < 3 {
            // The delay is persisted, so raising the shipped default alone
            // leaves every existing profile on the old threshold. Only the
            // value this used to ship with is moved, which keeps a delay the
            // user picked deliberately.
            if self.hover_trailer_preview_delay_ms == LEGACY_HOVER_PREVIEW_DELAY_MS {
                self.hover_trailer_preview_delay_ms = DEFAULT_HOVER_PREVIEW_DELAY_MS;
            }
            self.config_version = 3;
        }
        if self.config_version < 4 {
            // Upgrade an untouched legacy Stremio-purple default palette to
            // RustyStreams' Obsidian Forge default while preserving any
            // user-customized palette.
            let legacy_purple_default = self.theme.background.eq_ignore_ascii_case("#0c0b11")
                && self.theme.secondary_background.eq_ignore_ascii_case("#1a173e")
                && self.theme.accent.eq_ignore_ascii_case("#7b5bf5")
                && self.theme.card_background.eq_ignore_ascii_case("#151320");
            if legacy_purple_default {
                self.theme = ThemeConfig::default();
            }
            self.config_version = 4;
        }
        self.config_version != original_version
    }
}

pub async fn init_config() {
    let mut config = AppConfig::default();

    // 1. Try to load from database settings table
    let mut loaded_from_db = false;
    if let Ok(conn) = crate::db::get_conn().await
        && let Ok(mut rows) = conn
            .query("SELECT value FROM settings WHERE key = 'app_config'", ())
            .await
        && let Ok(Some(row)) = rows.next().await
        && let Ok(val_str) = row.get::<String>(0)
        && let Ok(parsed) = serde_json::from_str::<AppConfig>(&val_str)
    {
        config = parsed;
        loaded_from_db = true;
    }

    // A clean install starts from database-backed defaults. Legacy working-
    // directory files are intentionally left untouched for manual recovery.
    if !loaded_from_db
        && let Ok(conn) = crate::db::get_conn().await
        && let Ok(serialized) = serde_json::to_string(&config)
    {
        let _ = conn
            .execute(
                "INSERT OR REPLACE INTO settings (key, value) VALUES ('app_config', ?)",
                [serialized],
            )
            .await;
    }

    let migrated = config.migrate();
    if migrated
        && loaded_from_db
        && let Ok(conn) = crate::db::get_conn().await
        && let Ok(serialized) = serde_json::to_string(&config)
    {
        let _ = conn
            .execute(
                "INSERT OR REPLACE INTO settings (key, value) VALUES ('app_config', ?)",
                [serialized],
            )
            .await;
    }

    let _ = APP_CONFIG.set(RwLock::new(config));
}

pub fn load_config() -> AppConfig {
    if let Some(lock) = APP_CONFIG.get()
        && let Ok(guard) = lock.read()
    {
        return guard.clone();
    }
    AppConfig::default()
}

pub fn with_config<R>(read: impl FnOnce(&AppConfig) -> R) -> R {
    if let Some(lock) = APP_CONFIG.get()
        && let Ok(config) = lock.read()
    {
        return read(&config);
    }
    read(&AppConfig::default())
}

pub fn save_config(config: &AppConfig) {
    if let Some(lock) = APP_CONFIG.get()
        && let Ok(mut guard) = lock.write()
    {
        *guard = config.clone();
    }

    let config_cloned = config.clone();
    tokio::spawn(async move {
        if let Ok(conn) = crate::db::get_conn().await
            && let Ok(serialized) = serde_json::to_string(&config_cloned)
        {
            let _ = conn
                .execute(
                    "INSERT OR REPLACE INTO settings (key, value) VALUES ('app_config', ?)",
                    [serialized],
                )
                .await;
        }
    });
}

pub async fn save_config_async(config: &AppConfig) -> anyhow::Result<()> {
    if let Some(lock) = APP_CONFIG.get()
        && let Ok(mut guard) = lock.write()
    {
        *guard = config.clone();
    }
    let serialized = serde_json::to_string(config)?;
    let conn = crate::db::get_conn().await?;
    conn.execute(
        "INSERT OR REPLACE INTO settings (key, value) VALUES ('app_config', ?)",
        [serialized],
    )
    .await?;
    Ok(())
}

pub fn parse_color(hex: &str) -> Option<slint::Color> {
    let hex = hex.trim_start_matches('#');
    if hex.len() == 6 {
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        Some(slint::Color::from_rgb_u8(r, g, b))
    } else if hex.len() == 8 {
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
        Some(slint::Color::from_argb_u8(a, r, g, b))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn legacy_config() -> AppConfig {
        let mut config = AppConfig {
            config_version: 0,
            ..Default::default()
        };
        config.theme.background = "#08070d".to_string();
        config.theme.sidebar_background = "#13111f".to_string();
        config.theme.accent = "#7B5BF5".to_string();
        config.theme.card_background = "#1a1829".to_string();
        config.theme.card_border = "#2c2842".to_string();
        config.theme.text_primary = "#ffffff".to_string();
        config.theme.text_secondary = "#8d8a9f".to_string();
        config
    }

    #[test]
    fn migrates_generated_legacy_theme_to_official_defaults() {
        let mut config = legacy_config();

        assert!(config.migrate());
        assert_eq!(config.config_version, 4);
        assert_eq!(config.theme.background, "#050507");
        assert_eq!(config.theme.secondary_background, "#0b0a0e");
        assert_eq!(config.theme.accent, "#f97316");
        assert_eq!(config.theme.success, "#22c55e");
    }

    #[test]
    fn preserves_custom_theme_during_version_migration() {
        let mut config = legacy_config();
        config.theme.accent = "#ff3366".to_string();

        assert!(config.migrate());
        assert_eq!(config.config_version, 4);
        assert_eq!(config.theme.background, "#08070d");
        assert_eq!(config.theme.accent, "#ff3366");
    }

    #[test]
    fn migration_moves_the_shipped_hover_delay_forward() {
        // A stored value shadows the default, so without this the threshold
        // stays at 500ms however the default is edited.
        let mut config = AppConfig {
            config_version: 2,
            hover_trailer_preview_delay_ms: LEGACY_HOVER_PREVIEW_DELAY_MS,
            ..Default::default()
        };

        assert!(config.migrate());
        assert_eq!(config.config_version, 4);
        assert_eq!(
            config.hover_trailer_preview_delay_ms,
            DEFAULT_HOVER_PREVIEW_DELAY_MS
        );
    }

    #[test]
    fn migration_keeps_a_deliberately_chosen_hover_delay() {
        let mut config = AppConfig {
            config_version: 2,
            hover_trailer_preview_delay_ms: 250,
            ..Default::default()
        };

        assert!(config.migrate());
        assert_eq!(config.hover_trailer_preview_delay_ms, 250);
    }

    #[test]
    fn system_tray_icon_is_opt_in_for_new_and_existing_configs() {
        assert!(!AppConfig::default().show_tray_icon);
        let parsed: AppConfig = serde_json::from_str(r#"{"config_version":3}"#)
            .expect("minimal config should still deserialize");
        assert!(!parsed.show_tray_icon);
        let enabled: AppConfig =
            serde_json::from_str(r#"{"show_tray_icon":true}"#).expect("explicit opt-in parses");
        assert!(enabled.show_tray_icon);
    }

    #[test]
    fn fills_new_semantic_theme_slots_when_reading_old_json() {
        let config: AppConfig = serde_json::from_str(
            r##"{
                "server_url": "http://127.0.0.1:11470",
                "theme": {
                    "background": "#111111",
                    "accent": "#abcdef"
                }
            }"##,
        )
        .expect("old config should deserialize with semantic defaults");

        assert_eq!(config.theme.background, "#111111");
        assert_eq!(config.theme.accent, "#abcdef");
        assert_eq!(config.theme.drawer_background, "#08080be6");
        assert_eq!(config.theme.text_muted, "#f4f4f66b");
    }

    #[test]
    fn old_thumbfast_setting_deserializes_under_the_new_name() {
        let config: AppConfig = serde_json::from_str(r#"{"thumbfast_enabled":false}"#)
            .expect("legacy thumbnail setting should deserialize");
        assert!(!config.thumbnail_previews_enabled);
    }

    #[test]
    fn thumbnail_setting_serializes_only_the_new_name() {
        let serialized = serde_json::to_string(&AppConfig::default()).expect("serialize config");
        assert!(serialized.contains("thumbnail_previews_enabled"));
        assert!(!serialized.contains("thumbfast_enabled"));
    }

    #[test]
    fn star_prompt_waits_60s_then_respects_randomized_4_to_5h_cooldown() {
        let t0 = 1_800_000_000_u64;
        assert!(!is_star_prompt_due(false, 0, t0, 58));
        assert!(is_star_prompt_due(false, 0, t0, 60));

        for seed in 0..64 {
            let next = next_star_prompt_unix(t0, seed);
            assert!(next >= t0 + 4 * 3600);
            assert!(next <= t0 + 5 * 3600);
        }

        let next = next_star_prompt_unix(t0, 42);
        assert!(!is_star_prompt_due(false, next, t0 + 7200, 300));
        assert!(!is_star_prompt_due(false, next, t0 + 21_600, 30));
        assert!(is_star_prompt_due(false, next, t0 + 21_600, 60));
        assert!(!is_star_prompt_due(true, 0, t0 + 99_999, 600));
        assert!(!is_star_prompt_due(true, next, t0 + 99_999, 600));
    }
}
