//! Cinema-grade video quality engine for RustyStreams' `libmpv` playback.
//!
//! This module is a pure, self-contained description of everything RustyStreams
//! feeds `libmpv-2.dll` (v0.42, `vo=libmpv`, desktop OpenGL 3.3+, render API)
//! to deliver reference-grade 4K HDR10 / Dolby Vision / HLG and 1080p/720p SDR
//! picture quality while keeping both system RAM and VRAM tiny.
//!
//! It intentionally separates three concerns so the actor can wire each one in
//! a few lines:
//!
//! 1. **Startup baseline options** ([`baseline_video_options`] /
//!    [`baseline_video_options_with_config`] / [`apply_baseline_options`]):
//!    applied with `mpv_set_option_string` *before* `mpv_initialize()`.
//!    Covers FBO precision, reference scalers, zero-banding (fruit / ordered
//!    dithering + tuned deband), seek snappiness, bounded reversal buffers and
//!    static HDR tuning.
//! 2. **HDR pipeline switching** ([`hdr_option_chain`], [`hdr_tuning_options`],
//!    [`apply_hdr_mode`]): applied as properties *after* initialization and
//!    whenever `HdrMode` changes. Upgrades the old static `bt.2446a` to a
//!    best-effort `spline -> bt.2446a -> hable -> auto` chain plus cinema HDR
//!    tuning.
//! 3. **Per-content deband** ([`should_enable_deband`],
//!    [`DebandController`], [`apply_content_deband`]): disables deband on 4K
//!    HDR masters (no wasted GPU time, no smeared film grain) while keeping
//!    8-bit SDR streams band-free at every resolution.
//!
//! ## Verified against the pinned mpv runtime (v0.42.0-269)
//!
//! The option names, value ranges and defaults below were checked against the
//! exact mpv revision pinned in `mpv.lock.json` (`afd386480c27e8556e9fdef503a9ca82ab754d4f`):
//!
//! * `vo=libmpv` selects the render backend in the order `gpu-next` ->
//!   `gpu` -> `sw`. On Slint's desktop OpenGL 3.3+ context `gpu-next`
//!   (libplacebo) is normally active; on older GL it falls back to classic
//!   `gpu`. Everything here is applied best-effort so both renderers work:
//!   `gpu-next`-only options (`gamut-mapping-mode=perceptual`,
//!   `hdr-peak-percentile`, `hdr-contrast-recovery`, `target-contrast`, the
//!   dynamic peak detection pass) are accepted silently by classic `gpu` and
//!   simply unused there, while classic `gpu`-specific options
//!   (`fbo-format`, `dither`, deband, scalers) are shared by both renderers
//!   through mpv's `gl_video_conf` option table. `CinemaReference` /
//!   `UltraCrisp` use `rgb10_a2` + `fruit`, while `Efficiency` uses `rgba8` +
//!   `ordered` + `bilinear` scalers for the lowest possible VRAM footprint.
//! * `hdr-compute-peak`: on `gpu-next`, `auto`/`yes` both enable libplacebo's
//!   per-frame histogram peak-detection pass (there is no difference between
//!   `auto` and `yes` on `gpu-next`); on classic `gpu` it is enabled only when
//!   compute shaders + SSBOs exist and content is HDR that actually needs tone
//!   mapping. The pass costs one extra frame-sized GPU pass per HDR frame plus
//!   a tiny buffer (24 bytes SSBO on `gpu`; a small histogram buffer in
//!   libplacebo) - negligible VRAM, moderate GPU time on low-end GPUs. Use
//!   [`HdrComputePeak::Disabled`] (default for [`VideoQualityPreset::Efficiency`])
//!   to skip it entirely.
//! * `icc-profile-auto` is intentionally **off** by default: libmpv's render
//!   API requires the host to forward the display ICC profile via
//!   `MPV_RENDER_PARAM_ICC_PROFILE` (RustyStreams does not today), and when a
//!   profile is supplied it generates a 3D LUT texture plus an extra lookup
//!   pass. Opt in through [`VideoQualityConfig::icc_profile_auto`] only when
//!   the host forwards the profile.
//! * `demuxer-hysteresis-secs` is intentionally **0** (disabled) by default:
//!   the actor already bounds the remote-stream cache (`cache-secs=10`,
//!   `demuxer-max-bytes=24 MiB`, `demuxer-readahead-secs=8`); burst refilling
//!   adds rebuffer risk on variable-bitrate CDN streams for negligible power
//!   savings. Set [`VideoQualityConfig::demuxer_hysteresis_secs`] to e.g. `2.0`
//!   for local-file playback if desired.
//! * `video-reversal-buffer` / `audio-reversal-buffer` are only filled during
//!   backward decoding (not normal forward playback), so capping them from
//!   mpv's defaults (1 GiB / 64 MiB) to 128 MiB / 16 MiB costs nothing during
//!   playback and bounds worst-case RAM.
//! * `interpolation` is deliberately not enabled: `vo=libmpv` is host-driven
//!   and RustyStreams does not call `mpv_render_context_report_swap`, so
//!   `video-sync=display-*` modes are unreliable; keep the default
//!   `video-sync=audio` and rely on `hr-seek=yes` + `hr-seek-framedrop=yes` for
//!   accurate, snappy seeks.

use crate::actor::HdrMode;
use crate::ffi::{MpvClient, MpvError};

/// Number of [`VideoQualityPreset`] variants.
pub const VIDEO_QUALITY_PRESET_COUNT: usize = 3;

/// Cap for mpv's backward-decoding video buffer (mpv default: 1 GiB).
/// Only used during backward playback / reversal; zero cost in normal playback.
pub const VIDEO_REVERSAL_BUFFER_BYTES: u64 = 128 * 1024 * 1024;

/// Cap for mpv's backward-decoding audio buffer (mpv default: 64 MiB).
pub const AUDIO_REVERSAL_BUFFER_BYTES: u64 = 16 * 1024 * 1024;

/// Width (pixels) from which 10-bit HDR masters skip debanding.
/// 3840 covers 4K UHD (3840x2160), 4096 DCI and 8K.
pub const DEBAND_HDR_DISABLE_WIDTH: u32 = 3840;

// ---------------------------------------------------------------------------
// Presets
// ---------------------------------------------------------------------------

/// User-selectable video quality profile.
///
/// Stored as a stable `u8` index (0..=2); [`Default`] is
/// [`VideoQualityPreset::CinemaReference`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
#[repr(u8)]
pub enum VideoQualityPreset {
    /// Reference cinema profile: `spline36` luma upscaling, `mitchell` chroma
    /// and downscaling, 10-bit `rgb10_a2` FBOs, fruit dithering, tuned deband
    /// and full cinema HDR tuning. Bounded VRAM and GPU cost.
    #[default]
    CinemaReference = 0,
    /// Maximum perceived detail on capable GPUs: `ewa_lanczossharp` polar luma
    /// upscaling (roughly 2.5-3.5x the ALU of `spline36`) with the same
    /// anti-ringing, chroma and banding pipeline as [`Self::CinemaReference`].
    UltraCrisp = 1,
    /// Ultra-low-VRAM profile for low-end / integrated GPUs (2 GB iGPUs
    /// playing 4K/8K): `rgba8` render targets, `bilinear` luma/chroma/scale
    /// filters, `ordered` dithering (tiny static matrix), single-iteration
    /// deband, no per-frame HDR peak-detection pass and no HDR contrast
    /// recovery pass. Zero extra intermediate FBOs keeps the 4K HDR10
    /// footprint at the ~617 MB floor while retaining the cinema HDR curve
    /// chain.
    Efficiency = 2,
}

/// Error returned when an integer does not map to a [`VideoQualityPreset`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidVideoQualityPreset(pub i32);

impl VideoQualityPreset {
    /// All presets in stored-index order.
    pub const ALL: [Self; VIDEO_QUALITY_PRESET_COUNT] =
        [Self::CinemaReference, Self::UltraCrisp, Self::Efficiency];

    /// Stable index used for config persistence (`0..=2`).
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Canonical lowercase config token (`"cinema-reference"`, ...).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CinemaReference => "cinema-reference",
            Self::UltraCrisp => "ultra-crisp",
            Self::Efficiency => "efficiency",
        }
    }

    /// Human-readable profile name for settings UI / logs.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::CinemaReference => "Cinema Reference",
            Self::UltraCrisp => "Ultra Crisp",
            Self::Efficiency => "Efficiency",
        }
    }

    /// One-line summary of what the profile trades off.
    pub const fn description(self) -> &'static str {
        match self {
            Self::CinemaReference => {
                "Reference-grade scaling, 10-bit FBOs, zero-banding and full HDR tuning at low VRAM"
            }
            Self::UltraCrisp => "EWA Lanczos-sharp upscaling and full HDR tuning for capable GPUs",
            Self::Efficiency => {
                "Ultra-low-VRAM profile: 8-bit FBOs, bilinear scaling, ordered dither, no HDR peak pass"
            }
        }
    }

    /// Tolerant parser for config tokens (case-insensitive, accepts aliases).
    pub fn parse(value: &str) -> Option<Self> {
        let normalized = value.trim().to_ascii_lowercase().replace(['_', ' '], "-");
        match normalized.as_str() {
            "cinema-reference" | "cinema" | "reference" | "default" => Some(Self::CinemaReference),
            "ultra-crisp" | "ultracrisp" | "crisp" | "sharp" => Some(Self::UltraCrisp),
            "efficiency" | "efficient" | "low-end" | "low-end-gpu" | "lowend" => {
                Some(Self::Efficiency)
            }
            _ => None,
        }
    }
}

impl TryFrom<u8> for VideoQualityPreset {
    type Error = InvalidVideoQualityPreset;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        Self::try_from(i32::from(value))
    }
}

impl TryFrom<i32> for VideoQualityPreset {
    type Error = InvalidVideoQualityPreset;

    fn try_from(value: i32) -> Result<Self, Self::Error> {
        Self::ALL
            .get(value as usize)
            .copied()
            .ok_or(InvalidVideoQualityPreset(value))
    }
}

/// Reads a persisted preset byte, falling back to [`VideoQualityPreset::CinemaReference`].
pub fn preset_from_config(value: u8) -> VideoQualityPreset {
    VideoQualityPreset::try_from(value).unwrap_or_else(|InvalidVideoQualityPreset(value)| {
        tracing::warn!(
            value,
            "invalid stored video quality preset; falling back to Cinema Reference"
        );
        VideoQualityPreset::CinemaReference
    })
}

/// Reads a UI-selected preset index, falling back to [`VideoQualityPreset::CinemaReference`].
pub fn preset_from_ui(value: i32) -> VideoQualityPreset {
    VideoQualityPreset::try_from(value).unwrap_or_else(|InvalidVideoQualityPreset(value)| {
        tracing::warn!(
            value,
            "invalid video quality preset selected by UI; falling back to Cinema Reference"
        );
        VideoQualityPreset::CinemaReference
    })
}

// ---------------------------------------------------------------------------
// MPV option primitives
// ---------------------------------------------------------------------------

/// One `libmpv` option / property assignment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MpvOption {
    pub name: &'static str,
    pub value: String,
}

impl MpvOption {
    pub fn new(name: &'static str, value: impl Into<String>) -> Self {
        Self {
            name,
            value: value.into(),
        }
    }

    pub fn flag(name: &'static str, enabled: bool) -> Self {
        Self::new(name, if enabled { "yes" } else { "no" })
    }
}

/// Policy for mpv's `hdr-compute-peak` (per-frame HDR peak histogram pass).
///
/// * [`Self::Auto`] maps to `hdr-compute-peak=auto`: enabled on `gpu-next`
///   (libplacebo) and on classic `gpu` only when compute shaders + SSBOs are
///   available. Recommended default: dynamic highlight roll-off without any
///   VRAM growth (tiny buffer, one extra HDR-only pass).
/// * [`Self::Enabled`] maps to `hdr-compute-peak=yes` (same as `auto` on
///   `gpu-next`, forces the pass with a warning if unsupported on `gpu`).
/// * [`Self::Disabled`] maps to `hdr-compute-peak=no`: saves one frame-sized
///   pass per HDR frame on low-end GPUs; libplacebo then tone-maps from the
///   container's static mastering metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum HdrComputePeak {
    #[default]
    Auto,
    Enabled,
    Disabled,
}

impl HdrComputePeak {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Enabled => "yes",
            Self::Disabled => "no",
        }
    }
}

/// Cinema HDR tone-mapping tuning.
///
/// All numeric fields are sanitised/clamped into mpv's accepted ranges before
/// being emitted, so an out-of-range custom value can never make an option
/// invalid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HdrTuning {
    /// Whether to run the per-frame HDR peak-detection pass.
    pub compute_peak: HdrComputePeak,
    /// `gamut-mapping-mode` (`gpu-next` only; best-effort on `gpu`).
    pub gamut_mapping_mode: &'static str,
    /// `tone-mapping-max-boost` (1.0 = never over-expose; range 1.0..=10.0).
    pub tone_mapping_max_boost: f64,
    /// `hdr-peak-percentile` (0..=100; excludes isolated specular outliers).
    pub peak_percentile: f64,
    /// `hdr-peak-decay-rate` (0..=1000; IIR smoothing time constant).
    pub peak_decay_rate: f64,
    /// `hdr-scene-threshold-low` in dB (0..=20).
    pub scene_threshold_low: f64,
    /// `hdr-scene-threshold-high` in dB (0..=20, kept >= low).
    pub scene_threshold_high: f64,
    /// `hdr-contrast-recovery` (0..=2; 0 disables, 0.3 restores punch on SDR
    /// displays without crushing blacks; `gpu-next` only).
    pub contrast_recovery: f64,
    /// `target-contrast` (`"auto"` = 1000:1 SDR assumption / display-reported).
    pub target_contrast: &'static str,
}

impl HdrTuning {
    /// Reference cinema HDR profile (also used by [`VideoQualityPreset::UltraCrisp`]).
    pub const fn for_preset(preset: VideoQualityPreset) -> Self {
        let (compute_peak, contrast_recovery) = match preset {
            VideoQualityPreset::CinemaReference | VideoQualityPreset::UltraCrisp => {
                (HdrComputePeak::Auto, 0.30)
            }
            VideoQualityPreset::Efficiency => (HdrComputePeak::Disabled, 0.0),
        };
        Self {
            compute_peak,
            gamut_mapping_mode: "perceptual",
            tone_mapping_max_boost: 1.0,
            peak_percentile: 99.995,
            peak_decay_rate: 20.0,
            scene_threshold_low: 1.0,
            scene_threshold_high: 3.0,
            contrast_recovery,
            target_contrast: "auto",
        }
    }

    /// Mode-independent tuning options (includes `hdr-compute-peak`).
    ///
    /// `gamut-mapping-mode=perceptual`, `hdr-peak-percentile`,
    /// `hdr-contrast-recovery` and `target-contrast` are `gpu-next` features:
    /// on the classic `gpu` backend mpv accepts the options and ignores them
    /// at render time, so no fallback handling is needed for them.
    pub fn options(&self) -> Vec<MpvOption> {
        let max_boost = clamp_finite(self.tone_mapping_max_boost, 1.0, 10.0, 1.0);
        let peak_percentile = clamp_finite(self.peak_percentile, 0.0, 100.0, 99.995);
        let peak_decay_rate = clamp_finite(self.peak_decay_rate, 0.0, 1000.0, 20.0);
        let scene_low = clamp_finite(self.scene_threshold_low, 0.0, 20.0, 1.0);
        let scene_high = clamp_finite(self.scene_threshold_high, 0.0, 20.0, 3.0).max(scene_low);
        let contrast_recovery = clamp_finite(self.contrast_recovery, 0.0, 2.0, 0.30);
        vec![
            MpvOption::new("hdr-compute-peak", self.compute_peak.as_str()),
            MpvOption::new("gamut-mapping-mode", self.gamut_mapping_mode),
            MpvOption::new("tone-mapping-max-boost", format_number(max_boost)),
            MpvOption::new("hdr-peak-percentile", format_number(peak_percentile)),
            MpvOption::new("hdr-peak-decay-rate", format_number(peak_decay_rate)),
            MpvOption::new("hdr-scene-threshold-low", format_number(scene_low)),
            MpvOption::new("hdr-scene-threshold-high", format_number(scene_high)),
            MpvOption::new("hdr-contrast-recovery", format_number(contrast_recovery)),
            MpvOption::new("target-contrast", self.target_contrast),
        ]
    }
}

impl Default for HdrTuning {
    fn default() -> Self {
        Self::for_preset(VideoQualityPreset::CinemaReference)
    }
}

/// Debanding parameters (mpv `deband*` options).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DebandSettings {
    /// Whether deband should be enabled (subject to per-content override).
    pub enabled: bool,
    /// `deband-iterations` (0..=16).
    pub iterations: u8,
    /// `deband-threshold` (0..=4096; lower preserves more fine detail).
    pub threshold: u16,
    /// `deband-range` (1..=64; initial search radius in pixels).
    pub range: u8,
    /// `deband-grain` (0..=4096; extra noise to hide residual banding).
    pub grain: u16,
}

impl DebandSettings {
    /// Tuned deband values per preset.
    ///
    /// `CinemaReference` / `UltraCrisp`: 2 iterations, threshold 35 (lower
    /// than mpv's 48 to keep film grain and fine texture), range 16, grain 8
    /// (subtle - 4x less than mpv's default 32 so dark scenes never look noisy).
    /// `Efficiency`: single iteration, threshold 30, grain 6.
    pub const fn for_preset(preset: VideoQualityPreset) -> Self {
        match preset {
            VideoQualityPreset::CinemaReference | VideoQualityPreset::UltraCrisp => Self {
                enabled: true,
                iterations: 2,
                threshold: 35,
                range: 16,
                grain: 8,
            },
            VideoQualityPreset::Efficiency => Self {
                enabled: true,
                iterations: 1,
                threshold: 30,
                range: 16,
                grain: 6,
            },
        }
    }

    /// Same tuning parameters, with debanding switched off.
    pub const fn disabled(self) -> Self {
        Self {
            enabled: false,
            iterations: self.iterations,
            threshold: self.threshold,
            range: self.range,
            grain: self.grain,
        }
    }

    /// Emits `deband=yes/no` plus the tuning options (values stay in range
    /// even when deband is off, so turning it on at runtime needs no re-tune).
    pub fn options(self, enabled: bool) -> Vec<MpvOption> {
        vec![
            MpvOption::flag("deband", enabled),
            MpvOption::new(
                "deband-iterations",
                self.iterations.clamp(0, 16).to_string(),
            ),
            MpvOption::new(
                "deband-threshold",
                self.threshold.clamp(0, 4096).to_string(),
            ),
            MpvOption::new("deband-range", self.range.clamp(1, 64).to_string()),
            MpvOption::new("deband-grain", self.grain.clamp(0, 4096).to_string()),
        ]
    }
}

impl Default for DebandSettings {
    fn default() -> Self {
        Self::for_preset(VideoQualityPreset::CinemaReference)
    }
}

/// Returns whether debanding should be enabled for a given source width and
/// HDR flag.
///
/// * **SDR (8-bit) at any width**: `true`. Sky gradients, fog and dark-scene
///   shadows in 8-bit SDR streams are the worst banding offenders, and the
///   tuned deband settings are gentle enough to preserve detail.
/// * **HDR below 4K** (e.g. 1080p HLG broadcast): `true` - 10-bit streams can
///   still band after tone mapping.
/// * **HDR at 4K and above** (e.g. 3840x2160 HDR10 / Dolby Vision / HLG
///   masters): `false`. 10-bit 4K masters do not need debanding; skipping it
///   preserves fine film grain and avoids a full-frame GPU pass.
/// * `width == 0` (not yet known): HDR defaults to `true` (safe against
///   banding; it is corrected as soon as the real width is known).
pub const fn should_enable_deband(width: u32, is_hdr: bool) -> bool {
    if is_hdr {
        width < DEBAND_HDR_DISABLE_WIDTH
    } else {
        true
    }
}

/// Returns `base` when deband should run for this content, otherwise the same
/// tuning with `enabled = false`.
pub const fn deband_settings_for(width: u32, is_hdr: bool, base: DebandSettings) -> DebandSettings {
    if should_enable_deband(width, is_hdr) {
        base
    } else {
        base.disabled()
    }
}

/// The `deband` property value for a given source width / HDR flag.
pub fn deband_runtime_option(width: u32, is_hdr: bool) -> MpvOption {
    MpvOption::flag("deband", should_enable_deband(width, is_hdr))
}

/// Tracks the currently applied per-content deband state so the actor only
/// reconfigures mpv when the desired state actually changes.
///
/// Toggling `deband` updates the video pipeline; calling it once per file
/// (and only on state transitions) avoids needless re-initialisation.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DebandController {
    applied: Option<bool>,
}

impl DebandController {
    /// Unknown state: the first [`Self::update`] always reports the desired
    /// state so it gets written to mpv.
    pub const fn new() -> Self {
        Self { applied: None }
    }

    /// Assumes the startup baseline already set `deband=yes` (the default for
    /// every [`VideoQualityPreset`]).
    pub const fn assuming_enabled() -> Self {
        Self {
            applied: Some(true),
        }
    }

    /// Last state successfully written to mpv, if any.
    pub const fn applied(self) -> Option<bool> {
        self.applied
    }

    /// Forgets the applied state (e.g. after the runtime was recreated).
    pub fn reset(&mut self) {
        self.applied = None;
    }

    /// Desired state for this content.
    pub const fn desired(&self, width: u32, is_hdr: bool) -> bool {
        should_enable_deband(width, is_hdr)
    }

    /// Returns `Some(enabled)` when the desired state differs from the last
    /// applied state.
    pub fn desired_change(&self, width: u32, is_hdr: bool) -> Option<bool> {
        let desired = self.desired(width, is_hdr);
        (self.applied != Some(desired)).then_some(desired)
    }

    /// Records that `enabled` is now applied.
    pub fn mark_applied(&mut self, enabled: bool) {
        self.applied = Some(enabled);
    }

    /// Convenience wrapper around [`Self::desired_change`] + [`Self::mark_applied`].
    pub fn update(&mut self, width: u32, is_hdr: bool) -> Option<bool> {
        let desired = self.desired_change(width, is_hdr)?;
        self.applied = Some(desired);
        Some(desired)
    }
}

// ---------------------------------------------------------------------------
// HDR pipeline modes and chains
// ---------------------------------------------------------------------------

/// HDR output pipeline mode (mirrors the actor's `HdrMode` for standalone use).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum HdrPipelineMode {
    /// Prefer HDR passthrough via `target-colorspace-hint`, tone-map otherwise.
    #[default]
    Auto,
    /// Signal HDR to the display when supported.
    Passthrough,
    /// Always tone-map HDR content to the SDR output surface.
    ToneMap,
    /// Disable tone mapping (`tone-mapping=clip`), e.g. debug / forced clip.
    Disabled,
}

impl From<HdrMode> for HdrPipelineMode {
    fn from(mode: HdrMode) -> Self {
        match mode {
            HdrMode::Auto => Self::Auto,
            HdrMode::Passthrough => Self::Passthrough,
            HdrMode::ToneMap => Self::ToneMap,
            HdrMode::Disabled => Self::Disabled,
        }
    }
}

/// Best-effort HDR tone-mapping curve priority for mpv 0.42.
///
/// `spline` (perceptually linear single-pivot polynomial; supported on both
/// `gpu-next`/libplacebo and classic `vo_gpu`) -> `bt.2390` (ITU-R EETF,
/// supported natively on both `vo_gpu` and `gpu-next` with zero fallback
/// warnings) -> `bt.2446a` (ITU-R BT.2446 method A) -> `hable` -> `auto`.
pub const HDR_TONE_MAPPING_CHAIN: &[&str] = &["spline", "bt.2390", "bt.2446a", "hable", "auto"];

/// Hard-clip chain used by [`HdrPipelineMode::Disabled`].
const HDR_CLIP_CHAIN: &[&str] = &["clip"];

/// Returns the tone-mapping curve fallback chain for an HDR pipeline mode.
///
/// Accepts either [`HdrPipelineMode`] or the actor's [`HdrMode`]. The caller
/// applies candidates in order and keeps the first one `libmpv` accepts
/// (see [`apply_hdr_mode`]).
pub fn hdr_option_chain(mode: impl Into<HdrPipelineMode>) -> &'static [&'static str] {
    match mode.into() {
        HdrPipelineMode::Auto | HdrPipelineMode::Passthrough | HdrPipelineMode::ToneMap => {
            HDR_TONE_MAPPING_CHAIN
        }
        HdrPipelineMode::Disabled => HDR_CLIP_CHAIN,
    }
}

/// Whether the mode asks mpv to signal the output colorspace to the display
/// (`target-colorspace-hint=yes`), i.e. HDR passthrough availability.
pub const fn hdr_target_colorspace_hint(mode: HdrPipelineMode) -> bool {
    matches!(mode, HdrPipelineMode::Auto | HdrPipelineMode::Passthrough)
}

/// HDR tuning options for a mode. [`HdrPipelineMode::Disabled`] emits nothing
/// beyond `tone-mapping=clip` (handled by [`apply_hdr_mode`]).
pub fn hdr_tuning_options(mode: impl Into<HdrPipelineMode>, tuning: &HdrTuning) -> Vec<MpvOption> {
    if mode.into() == HdrPipelineMode::Disabled {
        Vec::new()
    } else {
        tuning.options()
    }
}

// ---------------------------------------------------------------------------
// Full configuration + baseline builder
// ---------------------------------------------------------------------------

/// Complete video quality configuration.
///
/// [`Default`] is the Cinema Reference profile with dynamic per-content deband
/// and every expensive opt-in disabled.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoQualityConfig {
    pub preset: VideoQualityPreset,
    pub hdr: HdrTuning,
    pub deband: DebandSettings,
    /// When true (default), the actor toggles deband per file through
    /// [`DebandController`] / [`apply_content_deband`] using
    /// [`should_enable_deband`]. The startup baseline enables deband.
    pub dynamic_deband: bool,
    /// Opt-in `icc-profile-auto=yes`. Off by default: libmpv's render API needs
    /// the host to forward `MPV_RENDER_PARAM_ICC_PROFILE`, and the generated
    /// 3D LUT adds VRAM + an extra lookup pass + startup time.
    pub icc_profile_auto: bool,
    /// Optional `demuxer-hysteresis-secs` (0.0 = disabled). Kept off for
    /// remote streaming; 1.5-3.0 s can be used for local files.
    pub demuxer_hysteresis_secs: f64,
    /// `temporal-dither=yes` rotates the dither matrix every frame. Off by
    /// default: LCD panels can flicker with temporal dithering and the static
    /// 64x64 fruit matrix is already visually clean.
    pub temporal_dither: bool,
}

impl Default for VideoQualityConfig {
    fn default() -> Self {
        Self::for_preset(VideoQualityPreset::CinemaReference)
    }
}

impl VideoQualityConfig {
    /// Builds a configuration for `preset` with recommended defaults.
    pub fn for_preset(preset: VideoQualityPreset) -> Self {
        Self {
            preset,
            hdr: HdrTuning::for_preset(preset),
            deband: DebandSettings::for_preset(preset),
            dynamic_deband: true,
            icc_profile_auto: false,
            demuxer_hysteresis_secs: 0.0,
            temporal_dither: false,
        }
    }

    /// Baseline option list for this configuration.
    pub fn baseline_options(&self) -> Vec<MpvOption> {
        baseline_video_options_with_config(self)
    }
}

/// Chooses the `scale` (luma upscaler) filter for a preset.
pub const fn scale_filter(preset: VideoQualityPreset) -> &'static str {
    match preset {
        VideoQualityPreset::CinemaReference => "spline36",
        VideoQualityPreset::UltraCrisp => "ewa_lanczossharp",
        VideoQualityPreset::Efficiency => "bilinear",
    }
}

/// Chooses the `dscale` (downscaler) filter for a preset.
pub const fn downscale_filter(preset: VideoQualityPreset) -> &'static str {
    match preset {
        VideoQualityPreset::CinemaReference | VideoQualityPreset::UltraCrisp => "mitchell",
        VideoQualityPreset::Efficiency => "bilinear",
    }
}

/// Chooses the `fbo-format` (intermediate render target format) for a preset.
pub const fn fbo_format(preset: VideoQualityPreset) -> &'static str {
    match preset {
        VideoQualityPreset::CinemaReference | VideoQualityPreset::UltraCrisp => "rgb10_a2",
        VideoQualityPreset::Efficiency => "rgba8",
    }
}

/// Chooses the `dither` pattern for a preset.
pub const fn dither_pattern(preset: VideoQualityPreset) -> &'static str {
    match preset {
        VideoQualityPreset::CinemaReference | VideoQualityPreset::UltraCrisp => "fruit",
        VideoQualityPreset::Efficiency => "ordered",
    }
}

/// Startup baseline options (before `mpv_initialize()`) for a preset.
///
/// The list is deterministic, duplicate-free and contains only options valid
/// for `vo=libmpv` on mpv 0.42. The mode-dependent HDR options
/// (`tone-mapping` curve, `target-colorspace-hint`) are applied by
/// [`apply_hdr_mode`] after initialization; static HDR tuning is included here.
pub fn baseline_video_options(preset: VideoQualityPreset) -> Vec<MpvOption> {
    baseline_video_options_with_config(&VideoQualityConfig::for_preset(preset))
}

/// Startup baseline options for a full [`VideoQualityConfig`].
pub fn baseline_video_options_with_config(config: &VideoQualityConfig) -> Vec<MpvOption> {
    let preset = config.preset;
    let mut options = Vec::with_capacity(40);

    // ---- Intermediate FBOs + scaler strategy ------------------------------
    // Cinema / Ultra Crisp: `rgb10_a2` (4 bytes/px) keeps 10-bit precision at
    // half the VRAM of `rgba16f` (8 bytes/px): 14.06 MiB vs 28.13 MiB per
    // 2560x1440 FBO. Efficiency: `rgba8` avoids 10-bit FBO/sample overhead and
    // any extra intermediate FBOs on 2 GB iGPUs.
    options.push(MpvOption::new("fbo-format", fbo_format(preset)));
    // Luma upscaling: spline36 (fast 6/6-tap separable) / ewa_lanczossharp
    // (polar, sharper, expensive) / bilinear (cheapest for low-end GPUs).
    options.push(MpvOption::new("scale", scale_filter(preset)));
    // Chroma upscaling: 4:2:0 video has 1/4 density chroma planes, so Mitchell
    // bicubic is a noticeable sharpness upgrade over bilinear for Cinema /
    // Ultra Crisp; Efficiency uses bilinear so classic vo_gpu folds chroma
    // scaling into the main sampling pass without a 4K chroma FBO (~33 MiB).
    let cscale = match preset {
        VideoQualityPreset::CinemaReference | VideoQualityPreset::UltraCrisp => "mitchell",
        VideoQualityPreset::Efficiency => "bilinear",
    };
    options.push(MpvOption::new("cscale", cscale));
    // Downscaling (e.g. 4K -> 1440p): Mitchell without ringing for the cinema
    // profiles, bilinear for the zero-extra-FBO Efficiency profile.
    options.push(MpvOption::new("dscale", downscale_filter(preset)));
    let (scale_antiring, cscale_antiring, dscale_antiring) = match preset {
        VideoQualityPreset::CinemaReference | VideoQualityPreset::UltraCrisp => {
            ("0.6", "0.6", "0.5")
        }
        VideoQualityPreset::Efficiency => ("0.5", "0.5", "0.4"),
    };
    options.push(MpvOption::new("scale-antiring", scale_antiring));
    options.push(MpvOption::new("cscale-antiring", cscale_antiring));
    options.push(MpvOption::new("dscale-antiring", dscale_antiring));
    // Native-resolution frames skip scaling (pixel-perfect identity, and keeps
    // user shaders that already upscaled to OUTPUT from being resampled again).
    options.push(MpvOption::flag("scaler-resizes-only", true));
    // Extends the downscaling kernel by the scale factor: prevents aliasing
    // and shimmer when 4K sources are displayed at 1440p / 1080p.
    options.push(MpvOption::flag("correct-downscaling", true));
    // Skip linear-light / sigmoid scaling passes: each one forces an extra
    // full-resolution FBO (14.06 MiB at 1440p with rgb10_a2) and a read+write
    // pass. Anti-ringing above already removes scaling halos; HDR is scaled in
    // gamma space by mpv anyway.
    options.push(MpvOption::flag("linear-downscaling", false));
    options.push(MpvOption::flag("linear-upscaling", false));
    options.push(MpvOption::flag("sigmoid-upscaling", false));

    // ---- Zero banding: dithering (near-zero VRAM) -------------------------
    // The host render target is 8-bit RGBA, so `auto` resolves to 8 bpc for
    // the 1440p frame (10 bpc automatically if a future 10-bit target is used).
    options.push(MpvOption::new("dither-depth", "auto"));
    // Cinema / Ultra Crisp: `fruit` high-precision void-and-cluster blue-noise
    // matrix (64x64, 8 KiB texture). If an old mpv build rejects `fruit`, the
    // applier falls back to `ordered`. Efficiency: `ordered` uses the tiny
    // built-in matrix with the lowest per-frame cost.
    options.push(MpvOption::new("dither", dither_pattern(preset)));
    options.push(MpvOption::new("dither-size-fruit", "6"));
    options.push(MpvOption::flag("temporal-dither", config.temporal_dither));

    // ---- Zero banding: tuned deband --------------------------------------
    let deband_enabled = config.dynamic_deband || config.deband.enabled;
    options.extend(config.deband.options(deband_enabled));

    // ---- Frame pacing, seeking, RAM bounds, software-scaler fallback ------
    // Accurate frame-exact seeking; `framedrop` lets the decoder discard
    // pre-target frames so precise seeks stay snappy.
    options.push(MpvOption::flag("hr-seek", true));
    options.push(MpvOption::flag("hr-seek-framedrop", true));
    // Bound backward-decoding buffers (zero cost in normal forward playback;
    // mpv defaults are 1 GiB video / 64 MiB audio).
    options.push(MpvOption::new(
        "video-reversal-buffer",
        VIDEO_REVERSAL_BUFFER_BYTES.to_string(),
    ));
    options.push(MpvOption::new(
        "audio-reversal-buffer",
        AUDIO_REVERSAL_BUFFER_BYTES.to_string(),
    ));
    // Only used if libswscale is ever invoked (e.g. fallback paths); keeps the
    // software scaler high-quality instead of fast/bilinear.
    options.push(MpvOption::flag("sws-fast", false));
    options.push(MpvOption::new("sws-scaler", "lanczos"));
    if config.demuxer_hysteresis_secs.is_finite() && config.demuxer_hysteresis_secs > 0.0 {
        options.push(MpvOption::new(
            "demuxer-hysteresis-secs",
            format_number(config.demuxer_hysteresis_secs),
        ));
    }
    if config.icc_profile_auto {
        options.push(MpvOption::flag("icc-profile-auto", true));
    }

    // ---- Static cinema HDR tuning (mode-independent part) ----------------
    options.extend(config.hdr.options());
    options
}

// ---------------------------------------------------------------------------
// Applying options to libmpv
// ---------------------------------------------------------------------------

/// Outcome of applying the baseline options to a `MpvClient`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VideoApplyReport {
    /// Options accepted by libmpv, with the value actually applied (a fallback
    /// such as `dither=ordered` is recorded with the substituted value).
    pub applied: Vec<MpvOption>,
    /// Option names rejected by libmpv (skipped best-effort).
    pub skipped: Vec<&'static str>,
}

impl VideoApplyReport {
    /// Value actually applied for `name`, if any.
    pub fn applied_value(&self, name: &str) -> Option<&str> {
        self.applied
            .iter()
            .rev()
            .find(|option| option.name == name)
            .map(|option| option.value.as_str())
    }

    /// Whether `name` was rejected by libmpv.
    pub fn was_skipped(&self, name: &str) -> bool {
        self.skipped.contains(&name)
    }
}

/// Applies the startup baseline for `preset` with best-effort error handling.
///
/// Must be called *before* `mpv_initialize()` (uses `mpv_set_option_string`,
/// like the actor's existing `set_best_effort_option`). Unsupported options are
/// logged at debug level and collected in [`VideoApplyReport::skipped`].
pub fn apply_baseline_options(client: &MpvClient, preset: VideoQualityPreset) -> VideoApplyReport {
    apply_baseline_options_with_config(client, &VideoQualityConfig::for_preset(preset))
}

/// Applies the startup baseline for `config` with best-effort error handling.
pub fn apply_baseline_options_with_config(
    client: &MpvClient,
    config: &VideoQualityConfig,
) -> VideoApplyReport {
    let mut report = VideoApplyReport::default();
    for option in baseline_video_options_with_config(config) {
        match apply_option_with_fallback(client, &option) {
            Ok(applied) => report.applied.push(applied),
            Err(error) => {
                tracing::debug!(
                    option = option.name,
                    value = %option.value,
                    %error,
                    "skipping unsupported libmpv video option"
                );
                report.skipped.push(option.name);
            }
        }
    }
    report
}

fn apply_option_with_fallback(
    client: &MpvClient,
    option: &MpvOption,
) -> Result<MpvOption, MpvError> {
    match client.set_option(option.name, &option.value) {
        Ok(()) => Ok(option.clone()),
        // `dither=fruit` exists on mpv 0.42; if an older build rejects it,
        // fall back to the ordered matrix instead of leaving dithering off.
        Err(error) if option.name == "dither" && option.value == "fruit" => {
            tracing::debug!(%error, "dither=fruit rejected; falling back to ordered dithering");
            client.set_option(option.name, "ordered")?;
            Ok(MpvOption::new(option.name, "ordered"))
        }
        Err(error) => Err(error),
    }
}

/// Applies an HDR mode to a running `MpvClient` (after `mpv_initialize()`).
///
/// * `target-colorspace-hint`: required to succeed when the mode asks for HDR
///   passthrough (`Auto` / `Passthrough`); a rejection is returned so the
///   caller can fall back to `ToneMap` with `passthrough_available = false`
///   (matching the actor's existing `apply_hdr_mode` contract). When disabling
///   the hint (`ToneMap` / `Disabled`) failure is non-fatal.
/// * `tone-mapping`: tries [`hdr_option_chain`] in priority order and keeps
///   the first accepted curve; returns the last error only if every candidate
///   is rejected.
/// * Cinema HDR tuning options are applied best-effort afterwards.
pub fn apply_hdr_mode(
    client: &MpvClient,
    mode: impl Into<HdrPipelineMode>,
    tuning: &HdrTuning,
) -> Result<(), MpvError> {
    let mode = mode.into();
    if hdr_target_colorspace_hint(mode) {
        client.set_flag("target-colorspace-hint", true)?;
    } else if let Err(error) = client.set_flag("target-colorspace-hint", false) {
        tracing::debug!(%error, "skipping unsupported target-colorspace-hint");
    }

    let mut applied_curve = None;
    let mut last_error = None;
    for &candidate in hdr_option_chain(mode) {
        match client.set_string("tone-mapping", candidate) {
            Ok(()) => {
                applied_curve = Some(candidate);
                break;
            }
            Err(error) => last_error = Some(error),
        }
    }
    match (applied_curve, last_error) {
        (Some(curve), _) => {
            tracing::debug!(tone_mapping = curve, hdr_mode = ?mode, "applied HDR tone mapping");
        }
        (None, Some(error)) => return Err(error),
        (None, None) => {}
    }

    for option in hdr_tuning_options(mode, tuning) {
        if let Err(error) = client.set_string(option.name, &option.value) {
            tracing::debug!(
                option = option.name,
                value = %option.value,
                %error,
                "skipping unsupported libmpv HDR tuning option"
            );
        }
    }
    Ok(())
}

/// Applies the per-content deband decision to a running `MpvClient`.
///
/// Call when the source width or HDR classification becomes known (e.g. on
/// `video-params/w` / `video-params/gamma` property changes or `FileLoaded`).
/// Only writes the `deband` property when the desired state differs from the
/// controller's last applied state. Returns `Some(enabled)` when a property
/// write succeeded.
pub fn apply_content_deband(
    client: &MpvClient,
    controller: &mut DebandController,
    width: u32,
    is_hdr: bool,
) -> Option<bool> {
    let desired = controller.desired_change(width, is_hdr)?;
    let value = if desired { "yes" } else { "no" };
    match client.set_string("deband", value) {
        Ok(()) => {
            controller.mark_applied(desired);
            tracing::debug!(
                enabled = desired,
                width,
                is_hdr,
                "deband tuned for current content"
            );
            Some(desired)
        }
        Err(error) => {
            tracing::debug!(%error, enabled = desired, "could not tune deband for current content");
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Clamps a finite float into `min..=max`; non-finite values use `fallback`.
fn clamp_finite(value: f64, min: f64, max: f64, fallback: f64) -> f64 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}

/// Compact float formatting accepted by mpv's option parser (`1`, `0.3`, `99.995`).
fn format_number(value: f64) -> String {
    format!("{value}")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    fn option_value<'a>(options: &'a [MpvOption], name: &str) -> Option<&'a str> {
        options
            .iter()
            .find(|option| option.name == name)
            .map(|option| option.value.as_str())
    }

    fn numeric(options: &[MpvOption], name: &str) -> f64 {
        option_value(options, name)
            .unwrap_or_else(|| panic!("missing option {name}"))
            .parse()
            .unwrap_or_else(|_| panic!("option {name} is not numeric"))
    }

    #[test]
    fn presets_round_trip_through_index_token_and_aliases() {
        assert_eq!(
            VideoQualityPreset::default(),
            VideoQualityPreset::CinemaReference
        );
        assert_eq!(VideoQualityPreset::ALL.len(), VIDEO_QUALITY_PRESET_COUNT);
        for (index, preset) in VideoQualityPreset::ALL.into_iter().enumerate() {
            assert_eq!(preset.index(), index);
            assert_eq!(VideoQualityPreset::try_from(index as i32), Ok(preset));
            assert_eq!(VideoQualityPreset::try_from(index as u8), Ok(preset));
            assert_eq!(VideoQualityPreset::parse(preset.as_str()), Some(preset));
            assert_eq!(
                VideoQualityPreset::parse(&preset.as_str().to_ascii_uppercase()),
                Some(preset)
            );
            assert!(!preset.display_name().is_empty());
            assert!(!preset.description().is_empty());
        }
        assert_eq!(
            VideoQualityPreset::parse("Cinema_Reference"),
            Some(VideoQualityPreset::CinemaReference)
        );
        assert_eq!(
            VideoQualityPreset::parse("low-end"),
            Some(VideoQualityPreset::Efficiency)
        );
        assert_eq!(
            VideoQualityPreset::parse("crisp"),
            Some(VideoQualityPreset::UltraCrisp)
        );
        assert_eq!(VideoQualityPreset::parse("unknown"), None);
    }

    #[test]
    fn invalid_presets_are_rejected_and_fall_back_to_cinema_reference() {
        assert!(VideoQualityPreset::try_from(-1).is_err());
        assert!(VideoQualityPreset::try_from(VIDEO_QUALITY_PRESET_COUNT as i32).is_err());
        assert!(VideoQualityPreset::try_from(255_u8).is_err());
        assert_eq!(preset_from_config(255), VideoQualityPreset::CinemaReference);
        assert_eq!(preset_from_ui(99), VideoQualityPreset::CinemaReference);
        assert_eq!(preset_from_ui(-3), VideoQualityPreset::CinemaReference);
        assert_eq!(
            preset_from_config(VideoQualityPreset::UltraCrisp as u8),
            VideoQualityPreset::UltraCrisp
        );
        assert_eq!(
            preset_from_ui(VideoQualityPreset::Efficiency.index() as i32),
            VideoQualityPreset::Efficiency
        );
    }

    #[test]
    fn cinema_reference_baseline_has_reference_grade_video_options() {
        let options = baseline_video_options(VideoQualityPreset::CinemaReference);
        let reversal_video = VIDEO_REVERSAL_BUFFER_BYTES.to_string();
        let reversal_audio = AUDIO_REVERSAL_BUFFER_BYTES.to_string();
        let expected: &[(&str, &str)] = &[
            ("fbo-format", "rgb10_a2"),
            ("scale", "spline36"),
            ("cscale", "mitchell"),
            ("dscale", "mitchell"),
            ("scale-antiring", "0.6"),
            ("cscale-antiring", "0.6"),
            ("dscale-antiring", "0.5"),
            ("scaler-resizes-only", "yes"),
            ("correct-downscaling", "yes"),
            ("linear-downscaling", "no"),
            ("linear-upscaling", "no"),
            ("sigmoid-upscaling", "no"),
            ("dither-depth", "auto"),
            ("dither", "fruit"),
            ("dither-size-fruit", "6"),
            ("temporal-dither", "no"),
            ("deband", "yes"),
            ("deband-iterations", "2"),
            ("deband-threshold", "35"),
            ("deband-range", "16"),
            ("deband-grain", "8"),
            ("hr-seek", "yes"),
            ("hr-seek-framedrop", "yes"),
            ("video-reversal-buffer", reversal_video.as_str()),
            ("audio-reversal-buffer", reversal_audio.as_str()),
            ("sws-fast", "no"),
            ("sws-scaler", "lanczos"),
            ("hdr-compute-peak", "auto"),
            ("gamut-mapping-mode", "perceptual"),
            ("target-contrast", "auto"),
        ];
        for (name, value) in expected {
            assert_eq!(option_value(&options, name), Some(*value), "option {name}");
        }

        // Mode-dependent HDR options are applied by `apply_hdr_mode`, and the
        // expensive opt-ins stay off unless requested.
        assert_eq!(option_value(&options, "tone-mapping"), None);
        assert_eq!(option_value(&options, "target-colorspace-hint"), None);
        assert_eq!(option_value(&options, "icc-profile-auto"), None);
        assert_eq!(option_value(&options, "demuxer-hysteresis-secs"), None);
        assert_eq!(option_value(&options, "interpolation"), None);
        assert_eq!(option_value(&options, "video-sync"), None);
    }

    #[test]
    fn preset_scalers_and_hdr_profiles_match_contract() {
        let ultra = baseline_video_options(VideoQualityPreset::UltraCrisp);
        assert_eq!(option_value(&ultra, "scale"), Some("ewa_lanczossharp"));
        assert_eq!(option_value(&ultra, "cscale"), Some("mitchell"));
        assert_eq!(option_value(&ultra, "dscale"), Some("mitchell"));
        assert_eq!(option_value(&ultra, "scale-antiring"), Some("0.6"));
        assert_eq!(option_value(&ultra, "hdr-compute-peak"), Some("auto"));
        assert_eq!(numeric(&ultra, "hdr-contrast-recovery"), 0.30);

        let efficiency = baseline_video_options(VideoQualityPreset::Efficiency);
        assert_eq!(option_value(&efficiency, "fbo-format"), Some("rgba8"));
        assert_eq!(option_value(&efficiency, "scale"), Some("bilinear"));
        assert_eq!(option_value(&efficiency, "cscale"), Some("bilinear"));
        assert_eq!(option_value(&efficiency, "dscale"), Some("bilinear"));
        assert_eq!(
            option_value(&efficiency, "correct-downscaling"),
            Some("yes")
        );
        assert_eq!(option_value(&efficiency, "dither"), Some("ordered"));
        assert_eq!(option_value(&efficiency, "deband"), Some("yes"));
        assert_eq!(option_value(&efficiency, "deband-iterations"), Some("1"));
        assert_eq!(option_value(&efficiency, "deband-grain"), Some("6"));
        assert_eq!(option_value(&efficiency, "hdr-compute-peak"), Some("no"));
        assert_eq!(numeric(&efficiency, "hdr-contrast-recovery"), 0.0);

        assert_eq!(
            scale_filter(VideoQualityPreset::CinemaReference),
            "spline36"
        );
        assert_eq!(
            scale_filter(VideoQualityPreset::UltraCrisp),
            "ewa_lanczossharp"
        );
        assert_eq!(scale_filter(VideoQualityPreset::Efficiency), "bilinear");
        assert_eq!(fbo_format(VideoQualityPreset::Efficiency), "rgba8");
        assert_eq!(downscale_filter(VideoQualityPreset::Efficiency), "bilinear");
        assert_eq!(dither_pattern(VideoQualityPreset::Efficiency), "ordered");
    }

    #[test]
    fn baseline_options_are_unique_in_range_and_non_contradictory() {
        for preset in VideoQualityPreset::ALL {
            let options = baseline_video_options(preset);
            let mut names = BTreeSet::new();
            for option in &options {
                assert!(
                    names.insert(option.name),
                    "duplicate option {} for {preset:?}",
                    option.name
                );
                assert!(!option.value.is_empty(), "empty value for {}", option.name);
            }

            // No conflicting scaling / dithering modes.
            let expected_dither = if preset == VideoQualityPreset::Efficiency {
                "ordered"
            } else {
                "fruit"
            };
            assert_eq!(option_value(&options, "dither"), Some(expected_dither));
            assert_eq!(option_value(&options, "linear-upscaling"), Some("no"));
            assert_eq!(option_value(&options, "sigmoid-upscaling"), Some("no"));
            assert_eq!(option_value(&options, "linear-downscaling"), Some("no"));
            assert_eq!(option_value(&options, "correct-downscaling"), Some("yes"));
            assert_eq!(option_value(&options, "sws-fast"), Some("no"));
            assert_eq!(option_value(&options, "sws-scaler"), Some("lanczos"));
            assert_eq!(option_value(&options, "hr-seek"), Some("yes"));
            assert_eq!(option_value(&options, "hr-seek-framedrop"), Some("yes"));

            // All numeric tuning stays inside mpv's accepted ranges.
            let antiring = numeric(&options, "scale-antiring");
            assert!((0.0..=1.0).contains(&antiring));
            let cscale_antiring = numeric(&options, "cscale-antiring");
            assert!((0.0..=1.0).contains(&cscale_antiring));
            let dscale_antiring = numeric(&options, "dscale-antiring");
            assert!((0.0..=1.0).contains(&dscale_antiring));
            let iterations: u32 = option_value(&options, "deband-iterations")
                .unwrap()
                .parse()
                .unwrap();
            assert!(iterations <= 16);
            let threshold: u32 = option_value(&options, "deband-threshold")
                .unwrap()
                .parse()
                .unwrap();
            assert!(threshold <= 4096);
            let range: u32 = option_value(&options, "deband-range")
                .unwrap()
                .parse()
                .unwrap();
            assert!((1..=64).contains(&range));
            let grain: u32 = option_value(&options, "deband-grain")
                .unwrap()
                .parse()
                .unwrap();
            assert!(grain <= 4096);

            let max_boost = numeric(&options, "tone-mapping-max-boost");
            assert!((1.0..=10.0).contains(&max_boost));
            let percentile = numeric(&options, "hdr-peak-percentile");
            assert!((0.0..=100.0).contains(&percentile));
            let decay = numeric(&options, "hdr-peak-decay-rate");
            assert!((0.0..=1000.0).contains(&decay));
            let low = numeric(&options, "hdr-scene-threshold-low");
            let high = numeric(&options, "hdr-scene-threshold-high");
            assert!((0.0..=20.0).contains(&low));
            assert!((0.0..=20.0).contains(&high));
            assert!(low <= high);
            let recovery = numeric(&options, "hdr-contrast-recovery");
            assert!((0.0..=2.0).contains(&recovery));
        }
    }

    #[test]
    fn hdr_chain_prefers_spline_then_falls_back_to_cinema_safe_curves() {
        assert_eq!(
            hdr_option_chain(HdrPipelineMode::Auto),
            HDR_TONE_MAPPING_CHAIN
        );
        assert_eq!(
            hdr_option_chain(HdrPipelineMode::Auto),
            &["spline", "bt.2390", "bt.2446a", "hable", "auto"][..]
        );
        assert_eq!(
            hdr_option_chain(HdrPipelineMode::Passthrough),
            HDR_TONE_MAPPING_CHAIN
        );
        assert_eq!(hdr_option_chain(HdrMode::ToneMap), HDR_TONE_MAPPING_CHAIN);
        assert_eq!(hdr_option_chain(HdrPipelineMode::Disabled), &["clip"][..]);
        assert_eq!(hdr_option_chain(HdrMode::Disabled), &["clip"][..]);

        assert_eq!(HdrPipelineMode::from(HdrMode::Auto), HdrPipelineMode::Auto);
        assert_eq!(
            HdrPipelineMode::from(HdrMode::Passthrough),
            HdrPipelineMode::Passthrough
        );
        assert_eq!(
            HdrPipelineMode::from(HdrMode::ToneMap),
            HdrPipelineMode::ToneMap
        );
        assert_eq!(
            HdrPipelineMode::from(HdrMode::Disabled),
            HdrPipelineMode::Disabled
        );

        assert!(hdr_target_colorspace_hint(HdrPipelineMode::Auto));
        assert!(hdr_target_colorspace_hint(HdrPipelineMode::Passthrough));
        assert!(!hdr_target_colorspace_hint(HdrPipelineMode::ToneMap));
        assert!(!hdr_target_colorspace_hint(HdrPipelineMode::Disabled));
    }

    #[test]
    fn hdr_tuning_matches_cinema_profile_and_clamps_custom_values() {
        let tuning = HdrTuning::default();
        let options = hdr_tuning_options(HdrPipelineMode::Auto, &tuning);
        assert_eq!(option_value(&options, "hdr-compute-peak"), Some("auto"));
        assert_eq!(
            option_value(&options, "gamut-mapping-mode"),
            Some("perceptual")
        );
        assert_eq!(option_value(&options, "target-contrast"), Some("auto"));
        assert_eq!(numeric(&options, "tone-mapping-max-boost"), 1.0);
        assert_eq!(numeric(&options, "hdr-peak-percentile"), 99.995);
        assert_eq!(numeric(&options, "hdr-peak-decay-rate"), 20.0);
        assert_eq!(numeric(&options, "hdr-scene-threshold-low"), 1.0);
        assert_eq!(numeric(&options, "hdr-scene-threshold-high"), 3.0);
        assert!((numeric(&options, "hdr-contrast-recovery") - 0.30).abs() < 1e-12);

        // Disabled means hard clip: no tone-mapping tuning is emitted.
        assert!(hdr_tuning_options(HdrPipelineMode::Disabled, &tuning).is_empty());
        assert!(hdr_tuning_options(HdrMode::Disabled, &tuning).is_empty());
        assert_eq!(
            hdr_tuning_options(HdrMode::ToneMap, &tuning),
            tuning.options()
        );

        assert_eq!(HdrComputePeak::Auto.as_str(), "auto");
        assert_eq!(HdrComputePeak::Enabled.as_str(), "yes");
        assert_eq!(HdrComputePeak::Disabled.as_str(), "no");

        let wild = HdrTuning {
            compute_peak: HdrComputePeak::Enabled,
            tone_mapping_max_boost: 999.0,
            peak_percentile: -5.0,
            peak_decay_rate: f64::NAN,
            scene_threshold_low: 100.0,
            scene_threshold_high: -1.0,
            contrast_recovery: 9.0,
            ..tuning
        };
        let clamped = hdr_tuning_options(HdrPipelineMode::ToneMap, &wild);
        assert_eq!(option_value(&clamped, "hdr-compute-peak"), Some("yes"));
        assert_eq!(numeric(&clamped, "tone-mapping-max-boost"), 10.0);
        assert_eq!(numeric(&clamped, "hdr-peak-percentile"), 0.0);
        assert_eq!(numeric(&clamped, "hdr-peak-decay-rate"), 20.0);
        assert_eq!(numeric(&clamped, "hdr-scene-threshold-low"), 20.0);
        assert_eq!(numeric(&clamped, "hdr-scene-threshold-high"), 20.0);
        assert_eq!(numeric(&clamped, "hdr-contrast-recovery"), 2.0);
    }

    #[test]
    fn should_enable_deband_skips_4k_hdr_and_keeps_8bit_gradients_band_free() {
        // 8-bit SDR can band at every resolution, so deband always runs.
        for width in [0, 640, 1280, 1920, 2560, 3840, 7680] {
            assert!(should_enable_deband(width, false), "SDR width {width}");
        }
        // HDR below 4K keeps gentle deband; 4K+ HDR masters skip it.
        assert!(should_enable_deband(0, true));
        assert!(should_enable_deband(1280, true));
        assert!(should_enable_deband(1920, true));
        assert!(should_enable_deband(3839, true));
        assert!(!should_enable_deband(3840, true));
        assert!(!should_enable_deband(4096, true));
        assert!(!should_enable_deband(7680, true));

        let base = DebandSettings::for_preset(VideoQualityPreset::CinemaReference);
        let kept = deband_settings_for(1920, false, base);
        assert!(kept.enabled);
        assert_eq!(kept.iterations, 2);
        assert_eq!(kept.threshold, 35);
        assert_eq!(kept.range, 16);
        assert_eq!(kept.grain, 8);

        let skipped = deband_settings_for(3840, true, base);
        assert!(!skipped.enabled);
        // Tuning values stay intact so enabling deband later needs no retune.
        assert_eq!(skipped.iterations, 2);
        assert_eq!(skipped.threshold, 35);

        assert_eq!(
            deband_runtime_option(3840, true),
            MpvOption::flag("deband", false)
        );
        assert_eq!(
            deband_runtime_option(1920, false),
            MpvOption::flag("deband", true)
        );
    }

    #[test]
    fn deband_controller_reports_only_state_transitions() {
        let mut controller = DebandController::assuming_enabled();
        assert_eq!(controller.applied(), Some(true));

        // First 4K HDR file switches deband off once, then stays quiet.
        assert_eq!(controller.update(3840, true), Some(false));
        assert_eq!(controller.update(3840, true), None);
        assert_eq!(controller.update(4096, true), None);
        assert_eq!(controller.applied(), Some(false));

        // A 1080p SDR file switches it back on once.
        assert_eq!(controller.update(1920, false), Some(true));
        assert_eq!(controller.update(2560, false), None);

        // 1080p HDR should keep deband on; it already is.
        assert_eq!(controller.update(1920, true), None);

        // Reset forces the next update to be emitted again.
        controller.reset();
        assert_eq!(controller.applied(), None);
        assert_eq!(controller.update(1920, false), Some(true));

        // Unknown initial state writes on first update.
        let mut fresh = DebandController::new();
        assert_eq!(fresh.update(1920, false), Some(true));

        // A failed apply must not commit state: desired_change stays pending.
        assert_eq!(fresh.desired_change(3840, true), Some(false));
        assert_eq!(fresh.desired_change(3840, true), Some(false));
        fresh.mark_applied(false);
        assert_eq!(fresh.desired_change(3840, true), None);
        assert_eq!(fresh.update(3840, true), None);
        assert_eq!(fresh.applied(), Some(false));
    }

    #[test]
    fn config_knobs_control_opt_in_options() {
        let default_config = VideoQualityConfig::default();
        assert_eq!(default_config.preset, VideoQualityPreset::CinemaReference);
        assert!(default_config.dynamic_deband);
        assert!(!default_config.icc_profile_auto);
        assert!(!default_config.temporal_dither);
        assert_eq!(default_config.demuxer_hysteresis_secs, 0.0);

        let defaults = baseline_video_options_with_config(&default_config);
        assert_eq!(
            defaults,
            baseline_video_options(VideoQualityPreset::CinemaReference)
        );
        assert_eq!(default_config.baseline_options(), defaults);
        assert_eq!(option_value(&defaults, "icc-profile-auto"), None);
        assert_eq!(option_value(&defaults, "demuxer-hysteresis-secs"), None);
        assert_eq!(option_value(&defaults, "temporal-dither"), Some("no"));

        let opted_in = VideoQualityConfig {
            icc_profile_auto: true,
            demuxer_hysteresis_secs: 2.5,
            temporal_dither: true,
            ..VideoQualityConfig::default()
        };
        let options = baseline_video_options_with_config(&opted_in);
        assert_eq!(option_value(&options, "icc-profile-auto"), Some("yes"));
        assert_eq!(
            option_value(&options, "demuxer-hysteresis-secs"),
            Some("2.5")
        );
        assert_eq!(option_value(&options, "temporal-dither"), Some("yes"));

        // Non-finite / non-positive hysteresis is ignored.
        let bad_hysteresis = VideoQualityConfig {
            demuxer_hysteresis_secs: f64::NAN,
            ..VideoQualityConfig::default()
        };
        assert_eq!(
            option_value(
                &baseline_video_options_with_config(&bad_hysteresis),
                "demuxer-hysteresis-secs"
            ),
            None
        );
        let negative_hysteresis = VideoQualityConfig {
            demuxer_hysteresis_secs: -1.0,
            ..VideoQualityConfig::default()
        };
        assert_eq!(
            option_value(
                &baseline_video_options_with_config(&negative_hysteresis),
                "demuxer-hysteresis-secs"
            ),
            None
        );

        // Disabling both dynamic and static deband emits `deband=no`.
        let no_deband = VideoQualityConfig {
            dynamic_deband: false,
            deband: DebandSettings {
                enabled: false,
                ..DebandSettings::default()
            },
            ..VideoQualityConfig::default()
        };
        let options = baseline_video_options_with_config(&no_deband);
        assert_eq!(option_value(&options, "deband"), Some("no"));
        // Dynamic deband keeps the baseline enabled: the controller decides per file.
        let dynamic = VideoQualityConfig {
            deband: DebandSettings {
                enabled: false,
                ..DebandSettings::default()
            },
            ..VideoQualityConfig::default()
        };
        assert_eq!(
            option_value(&baseline_video_options_with_config(&dynamic), "deband"),
            Some("yes")
        );
    }

    #[test]
    fn config_for_preset_tracks_preset_profiles() {
        let cinema = VideoQualityConfig::for_preset(VideoQualityPreset::CinemaReference);
        assert_eq!(cinema.preset, VideoQualityPreset::CinemaReference);
        assert_eq!(
            cinema.hdr,
            HdrTuning::for_preset(VideoQualityPreset::CinemaReference)
        );
        assert_eq!(
            cinema.deband,
            DebandSettings::for_preset(VideoQualityPreset::CinemaReference)
        );

        let ultra = VideoQualityConfig::for_preset(VideoQualityPreset::UltraCrisp);
        assert_eq!(ultra.hdr.compute_peak, HdrComputePeak::Auto);
        assert_eq!(ultra.deband.iterations, 2);

        let efficiency = VideoQualityConfig::for_preset(VideoQualityPreset::Efficiency);
        assert_eq!(efficiency.hdr.compute_peak, HdrComputePeak::Disabled);
        assert_eq!(efficiency.hdr.contrast_recovery, 0.0);
        assert_eq!(efficiency.deband.iterations, 1);
        assert_eq!(
            option_value(&efficiency.baseline_options(), "scale"),
            Some("bilinear")
        );
        assert_eq!(
            option_value(&efficiency.baseline_options(), "dither"),
            Some("ordered")
        );
    }

    #[test]
    fn reversal_buffers_are_capped_well_below_mpv_defaults() {
        // mpv defaults: 1 GiB video (1073741824) / 64 MiB audio (67108864).
        assert_eq!(VIDEO_REVERSAL_BUFFER_BYTES, 134_217_728);
        assert_eq!(AUDIO_REVERSAL_BUFFER_BYTES, 16_777_216);
    }

    #[test]
    fn option_helpers_behave_as_documented() {
        let report = VideoApplyReport {
            applied: vec![
                MpvOption::new("dither", "ordered"),
                MpvOption::new("scale", "spline36"),
            ],
            skipped: vec!["icc-profile-auto"],
        };
        assert_eq!(report.applied_value("dither"), Some("ordered"));
        assert_eq!(report.applied_value("scale"), Some("spline36"));
        assert_eq!(report.applied_value("missing"), None);
        assert!(report.was_skipped("icc-profile-auto"));
        assert!(!report.was_skipped("scale"));

        assert_eq!(
            MpvOption::flag("deband", true),
            MpvOption::new("deband", "yes")
        );
        assert_eq!(
            MpvOption::flag("deband", false),
            MpvOption::new("deband", "no")
        );
        assert_eq!(format_number(1.0), "1");
        assert_eq!(format_number(0.3), "0.3");
        assert_eq!(format_number(99.995), "99.995");
        assert_eq!(format_number(20.0), "20");
    }
}
