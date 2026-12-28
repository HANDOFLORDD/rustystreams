//! Audiophile cinema audio engine for RustyStreams' libmpv playback backend.
//!
//! This module is pure: it owns no threads and no persistent audio buffers. It
//! produces best-effort libmpv options, FFmpeg `lavfi` filter graphs and an
//! ordered `af` chain that the playback actor applies on the libmpv actor
//! thread. All signal processing runs on libmpv's existing audio filter thread
//! in float32, so steady-state RAM overhead is effectively zero (a few hundred
//! KiB of per-filter lookahead state) and CPU stays well under 0.5 % of one
//! core on a modern desktop CPU.
//!
//! # Signal chain
//!
//! ```text
//! decoder (native 5.1 / 7.1 channels, float32)
//!   -> base_af (existing user filters, verbatim)
//!   -> cinema downmix (pan: 5.1 / 7.1 / quad -> stereo, center +2 dB, LFE -6 dB)
//!   -> profile DSP (Cinema Clarity / Night Mode / Headphone Studio crossfeed)
//!   -> spatial filter (SOFA HRTF sofalizer / 7.1 surround matrix)
//!   -> safety limiter (alimiter, 0.98 ceiling, auto make-up gain disabled)
//!   -> scaletempo2 (only while speed != 1.0; must stay after every lavfi stage)
//!   -> mpv output conversion (libswresample with SoX on Windows) -> WASAPI
//! ```
//!
//! `scaletempo2` is deliberately the very last user filter: libmpv rejects
//! libavfilter processing after a speed-changing filter ("speed changing
//! filters before libavfilter are not supported and can cause desyncs"), so
//! every `lavfi=[...]` stage must run before it.
//!
//! [`SpatialAudioMode::OmniphonySpatial`] (`orender` decoder) and
//! `bitstream_passthrough` bypass every audiophile DSP stage because in both
//! cases the decoder or the audio sink owns the final signal.
//!
//! # Verification notes (bundled Windows `libmpv-2.dll`)
//!
//! The filter syntax and parameter ranges below were checked against the pinned
//! runtime (`mpv v0.42.0-269-gafd386480`, FFmpeg `N-129782` / libavcodec
//! `63.3.100`, linked with libsoxr and libbs2b). The following audio filters
//! and options are compiled into that binary: `alimiter`, `acompressor`,
//! `dynaudnorm`, `bs2b`, `crossfeed`, `equalizer`, `lowshelf`, `highpass`,
//! `pan`, `surround`, `sofalizer`, `aformat`, `aresample`, `scaletempo2`,
//! `resampler=soxr`, `audio-exclusive`, `audio-spdif`, `audio-swresample-o`,
//! `audio-buffer`, `audio-wait-open`, `audio-stream-silence`, `audio-format`,
//! `ad-lavc-downmix` and `audio-normalize-downmix`.

use std::path::Path;

use crate::SpatialAudioMode;

/// Upper bound of the application's volume slider (`volume-max=200`).
pub const MAX_VOLUME_PERCENT: f64 = 200.0;
/// Unity gain. Volumes above this are treated as a boost and force the safety
/// limiter into the chain even when the user disabled it.
pub const UNITY_VOLUME_PERCENT: f64 = 100.0;
/// Tight low-latency audio output buffer in seconds (mpv default is `0.2`).
/// Saves ~40 KiB of filter/AO buffer memory and trims A/V sync latency.
pub const AUDIO_BUFFER_SECONDS: f64 = 0.1;
/// Safety limiter ceiling (-0.175 dBFS): reserves ~0.18 dB of headroom so
/// inter-sample peaks and DSP gain sums never reach digital full scale.
pub const LIMITER_CEILING: f64 = 0.98;
/// Options for `audio-swresample-o` on the bundled Windows libmpv (libsoxr is
/// linked in): 28-bit precision linear-phase SoX resampling (`cheby=0` keeps
/// the rational, linear-phase passband; `precision` range is 15..=33).
pub const SOXR_RESAMPLE_OPTIONS: &str = "resampler=soxr,precision=28,cheby=0";
/// HDMI / S-PDIF compressed formats enabled by `bitstream_passthrough`. mpv
/// switches WASAPI to exclusive mode automatically for passthrough formats.
pub const BITSTREAM_PASSTHROUGH_CODECS: &str = "ac3,eac3,dts-hd,truehd";
/// Preferred low-latency output driver on Windows.
pub const WINDOWS_AUDIO_DRIVER: &str = "wasapi";

/// Limiter stage used by every profile and forced after a cinema downmix.
///
/// `alimiter` is a 5 ms lookahead limiter with a 0.98 ceiling (-0.175 dBFS) and
/// `level=disabled` so it only attenuates peaks and never applies automatic
/// make-up gain. The 0.98 ceiling is the practical inter-sample ("true peak")
/// headroom guard for 44.1/48 kHz output.
pub const TRUE_PEAK_LIMITER_FILTER: &str =
    "lavfi=[alimiter=limit=0.98:attack=5:release=50:level=disabled]";

/// Cinema Clarity dialogue presence lift: +1.8 dB peaking EQ at 3 kHz, Q 1.1.
pub const DIALOGUE_PRESENCE_EQ_FILTER: &str = "lavfi=[equalizer=f=3000:t=q:w=1.1:g=1.8]";
/// Cinema Clarity rumble / boom control: gentle -2 dB low shelf at 60 Hz.
pub const CINEMA_RUMBLE_CONTROL_FILTER: &str = "lavfi=[lowshelf=f=60:t=q:w=0.7:g=-2]";
/// Night Mode sub-bass roll-off: second-order Butterworth high-pass at 45 Hz.
pub const NIGHT_SUBBASS_ROLLOFF_FILTER: &str = "lavfi=[highpass=f=45]";
/// Night Mode dialogue warmth (+1.2 dB at 200 Hz) and low-volume presence
/// compensation (+1.0 dB at 3 kHz, countering equal-loudness loss at low SPL).
pub const NIGHT_WARMTH_EQ_FILTER: &str =
    "lavfi=[equalizer=f=200:t=q:w=0.8:g=1.2,equalizer=f=3000:t=q:w=1.1:g=1.0]";
/// Night Mode loudness normalizer. Short 150 ms frames, tight 15-tap Gaussian
/// gain smoothing, 0.90 peak ceiling, max 6x amplification, `n=1` couples all
/// channels so the stereo image never wanders, `c=1` removes DC offset.
pub const NIGHT_DYNAUDNORM_FILTER: &str =
    "lavfi=[dynaudnorm=f=150:g=15:p=0.90:m=6.0:r=0.8:n=1:c=1]";

/// Headphone Studio preferred crossfeed: Jan Meier preset of libbs2b (Bauer
/// stereo-to-binaural), zero external files.
pub const HEADPHONE_BS2B_FILTER: &str = "lavfi=[bs2b=profile=jmeier]";
/// Headphone Studio fallback: FFmpeg's native analog-model crossfeed.
pub const HEADPHONE_CROSSFEED_FILTER: &str =
    "lavfi=[crossfeed=strength=0.35:range=0.5:slope=0.5:level_in=1:level_out=1]";
/// Headphone Studio last-resort fallback: a zero-dependency 2x2 attenuation
/// matrix (-0.7 dB direct, -8.4 dB cross-feed, ~7.7 dB interaural difference).
pub const HEADPHONE_MATRIX_FILTER: &str =
    "lavfi=[pan=stereo|c0=0.92*c0+0.38*c1|c1=0.92*c1+0.38*c0]";

/// 7.1 virtual surround upmix used by [`SpatialAudioMode::SurroundMatrix`].
/// Requires stereo input; the composer downmixes multichannel sources first.
pub const SURROUND_MATRIX_FILTER: &str = "lavfi=[surround=chl_out=7.1:chl_in=stereo]";

/// Explicit SoX-quality WSOLA tempo filter (chromium-port `scaletempo2`).
/// Uses a slightly wider search/window than mpv's 40 ms / 12 ms defaults for
/// cleaner dialogue at non-unity speeds and spans the actor's 0.25x..=4.0x clamp.
pub const SCALETEMPO2_FILTER: &str =
    "scaletempo2=search-interval=50:window-size=20:min-speed=0.25:max-speed=4.0";

/// ITU-R BS.775 reference center/surround coefficient (-3 dB).
#[cfg(test)]
const ITU_DOWNMIX_COEFFICIENT: f64 = 0.707;
/// Center channel downmix gain: standard -3 dB ITU coefficient lifted by +2 dB
/// (= 0.707 * 10^(2/20) = 0.890, i.e. -1.0 dB) so dialogue stays anchored while
/// left/right and surrounds sum safely under the limiter.
#[cfg(test)]
const CINEMA_CENTER_GAIN: f64 = 0.89;
/// LFE downmix gain: -6 dB (0.5) for warm, controlled bass without boom.
#[cfg(test)]
const CINEMA_LFE_GAIN: f64 = 0.5;
/// Side-surround downmix gain: -3 dB (0.707).
#[cfg(test)]
const CINEMA_SURROUND_GAIN: f64 = 0.707;
/// Rear-surround downmix gain in 7.1 fold-down: -6 dB (0.5).
#[cfg(test)]
const CINEMA_BACK_SURROUND_GAIN: f64 = 0.5;

// Channel orders follow mpv/FFmpeg default layouts:
//   5.1: FL FR FC LFE SL SR       (positions c0..c5)
//   7.1: FL FR FC LFE BL BR SL SR (positions c0..c7)
// `pan` addresses input channels by position (`cN`), so each layout gets its
// own expression and unreferenced input channels are dropped.

/// 5.1 -> stereo dialogue-forward cinema downmix (FL FR FC LFE SL SR).
pub const CINEMA_DOWNMIX_51_FILTER: &str =
    "lavfi=[pan=stereo|c0=1*c0+0.89*c2+0.5*c3+0.707*c4|c1=1*c1+0.89*c2+0.5*c3+0.707*c5]";
/// 7.1 -> stereo dialogue-forward cinema downmix (FL FR FC LFE BL BR SL SR).
pub const CINEMA_DOWNMIX_71_FILTER: &str = "lavfi=[pan=stereo|c0=1*c0+0.89*c2+0.5*c3+0.5*c4+0.707*c6|c1=1*c1+0.89*c2+0.5*c3+0.5*c5+0.707*c7]";
/// Quad (4.0: FL FR BL BR) -> stereo downmix.
pub const CINEMA_DOWNMIX_QUAD_FILTER: &str = "lavfi=[pan=stereo|c0=1*c0+0.707*c2|c1=1*c1+0.707*c3]";
/// Mono -> dual-mono stereo upfill for stereo-only headphone stages.
pub const CINEMA_UPFILL_MONO_FILTER: &str = "lavfi=[pan=stereo|c0=1*c0|c1=1*c0]";

/// Converts a decibel gain into a linear amplitude multiplier.
pub fn db_to_linear(decibels: f64) -> f64 {
    10.0_f64.powf(decibels / 20.0)
}

/// Cinema audio profile: tonal / dynamics shaping applied inside libmpv.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum AudioProfile {
    /// Default: bit-transparent float32 path plus the transparent 0.98 safety
    /// limiter (no EQ, no compression, no downmix rewrite).
    #[default]
    StudioReference,
    /// Dialogue-forward cinema clarity: presence EQ, gentle 60 Hz shelf,
    /// soft-knee compressor and a cinema 5.1/7.1 -> 2.0 downmix when stereo.
    CinemaClarity,
    /// Late-night listening: 45 Hz high-pass, warmth/presence EQ, channel-coupled
    /// `dynaudnorm` loudness normalizer, and the safety limiter.
    NightMode,
    /// Zero-file headphone soundstage: Jan Meier `bs2b` crossfeed with
    /// `crossfeed` and attenuation-matrix fallbacks.
    HeadphoneStudio,
}

impl AudioProfile {
    /// Every profile in UI / persistence order.
    pub const ALL: [Self; 4] = [
        Self::StudioReference,
        Self::CinemaClarity,
        Self::NightMode,
        Self::HeadphoneStudio,
    ];

    /// Stable persistence identifier (settings DB / JSON).
    pub const fn id(self) -> &'static str {
        match self {
            Self::StudioReference => "studio-reference",
            Self::CinemaClarity => "cinema-clarity",
            Self::NightMode => "night-mode",
            Self::HeadphoneStudio => "headphone-studio",
        }
    }

    /// Human-readable label for menus and status messages.
    pub const fn label(self) -> &'static str {
        match self {
            Self::StudioReference => "Studio Reference",
            Self::CinemaClarity => "Cinema Clarity",
            Self::NightMode => "Night Mode",
            Self::HeadphoneStudio => "Headphone Studio",
        }
    }

    /// One-line description for tooltips.
    pub const fn description(self) -> &'static str {
        match self {
            Self::StudioReference => {
                "Bit-transparent float32 playback with a transparent 0.98 safety limiter"
            }
            Self::CinemaClarity => {
                "Dialogue-forward EQ, gentle compression and a cinema 5.1/7.1 downmix"
            }
            Self::NightMode => {
                "Balanced late-night loudness with coupled stereo and sub-bass roll-off"
            }
            Self::HeadphoneStudio => {
                "Studio-monitor soundstage on headphones via Jan Meier crossfeed (no SOFA file needed)"
            }
        }
    }

    /// Parses a persisted id, UI label, or short alias (case-insensitive;
    /// spaces and underscores are treated like hyphens).
    pub fn from_id(value: &str) -> Option<Self> {
        let normalized: String = value
            .trim()
            .chars()
            .map(|ch| match ch {
                '_' | ' ' => '-',
                other => other.to_ascii_lowercase(),
            })
            .collect();
        match normalized.as_str() {
            "studio-reference" | "studio" | "reference" => Some(Self::StudioReference),
            "cinema-clarity" | "cinema" | "clarity" => Some(Self::CinemaClarity),
            "night-mode" | "night" => Some(Self::NightMode),
            "headphone-studio" | "headphone" | "headphones" | "crossfeed" => {
                Some(Self::HeadphoneStudio)
            }
            _ => None,
        }
    }
}

/// Host family that selects platform-specific transport options.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AudioHostPlatform {
    Windows,
    /// Linux, macOS and other Unix-like targets.
    Unix,
}

impl AudioHostPlatform {
    /// The platform this binary is compiled for.
    #[cfg(target_os = "windows")]
    pub const fn current() -> Self {
        Self::Windows
    }

    /// The platform this binary is compiled for.
    #[cfg(not(target_os = "windows"))]
    pub const fn current() -> Self {
        Self::Unix
    }
}

/// One libmpv option name / value pair.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AudioOption {
    pub name: &'static str,
    pub value: String,
}

impl AudioOption {
    /// Creates an option entry with any string-like value.
    pub fn new(name: &'static str, value: impl Into<String>) -> Self {
        Self {
            name,
            value: value.into(),
        }
    }
}

/// Opt-in audiophile audio settings persisted by the application.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AudiophileAudioConfig {
    /// Active tonal / dynamics profile.
    pub profile: AudioProfile,
    /// Windows only: request WASAPI exclusive mode (`audio-exclusive=yes`) for
    /// bit-perfect hardware output that bypasses the Windows mixer and APOs.
    pub wasapi_exclusive: bool,
    /// HDMI / S-PDIF compressed passthrough (`audio-spdif=ac3,eac3,dts-hd,truehd`).
    /// While enabled, all DSP stages are bypassed automatically.
    pub bitstream_passthrough: bool,
    /// Keep the transparent 0.98 safety limiter in every profile (default on).
    /// A volume boost above 100 % forces it on regardless of this flag.
    pub true_peak_limiter: bool,
}

impl Default for AudiophileAudioConfig {
    fn default() -> Self {
        Self {
            profile: AudioProfile::StudioReference,
            wasapi_exclusive: false,
            bitstream_passthrough: false,
            true_peak_limiter: true,
        }
    }
}

impl AudiophileAudioConfig {
    /// Defaults (opt-in modes off, limiter on) with the given profile.
    pub fn new(profile: AudioProfile) -> Self {
        Self {
            profile,
            ..Self::default()
        }
    }

    pub fn with_wasapi_exclusive(mut self, enabled: bool) -> Self {
        self.wasapi_exclusive = enabled;
        self
    }

    pub fn with_bitstream_passthrough(mut self, enabled: bool) -> Self {
        self.bitstream_passthrough = enabled;
        self
    }

    pub fn with_true_peak_limiter(mut self, enabled: bool) -> Self {
        self.true_peak_limiter = enabled;
        self
    }
}

/// Returns the ordered libmpv options that establish the audiophile baseline on
/// `platform` for `config`.
///
/// On Windows the output driver is pinned to WASAPI (`ao=wasapi`) with
/// `audio-fallback-to-null=yes` so a machine without an audio endpoint keeps
/// playing video silently instead of failing, and `audio-swresample-o` enables
/// the 28-bit linear-phase SoX resampler bundled in the shipped libmpv. On
/// Unix-like hosts `ao` and `audio-swresample-o` are left to the distro libmpv
/// (many builds lack libsoxr, and failing to set a swresample option aborts
/// audio initialization), while every universal option is still applied.
pub fn baseline_options_for(
    platform: AudioHostPlatform,
    config: &AudiophileAudioConfig,
) -> Vec<AudioOption> {
    let mut options = Vec::with_capacity(16);
    let windows = platform == AudioHostPlatform::Windows;
    if windows {
        options.push(AudioOption::new("ao", WINDOWS_AUDIO_DRIVER));
    }
    options.push(AudioOption::new("audio-fallback-to-null", "yes"));
    options.push(AudioOption::new("audio-stream-silence", "no"));
    options.push(AudioOption::new("audio-wait-open", "0"));
    options.push(AudioOption::new(
        "audio-buffer",
        AUDIO_BUFFER_SECONDS.to_string(),
    ));
    options.push(AudioOption::new("audio-format", "float"));
    options.push(AudioOption::new(
        "volume-max",
        MAX_VOLUME_PERCENT.to_string(),
    ));
    options.push(AudioOption::new("audio-pitch-correction", "yes"));
    options.push(AudioOption::new("audio-normalize-downmix", "yes"));
    options.push(AudioOption::new("ad-lavc-downmix", "no"));
    options.push(AudioOption::new("audio-channels", "auto-safe"));
    options.push(AudioOption::new("gapless-audio", "weak"));
    if windows {
        options.push(AudioOption::new(
            "audio-swresample-o",
            SOXR_RESAMPLE_OPTIONS,
        ));
        if config.wasapi_exclusive {
            options.push(AudioOption::new("audio-exclusive", "yes"));
        }
    }
    if config.bitstream_passthrough {
        // WASAPI automatically switches to exclusive mode for passthrough
        // formats (`af_fmt_is_pcm == false`), so no extra flag is required.
        options.push(AudioOption::new(
            "audio-spdif",
            BITSTREAM_PASSTHROUGH_CODECS,
        ));
    }
    options
}

/// Baseline options for the host platform this binary was compiled for.
pub fn audiophile_baseline_options(config: &AudiophileAudioConfig) -> Vec<AudioOption> {
    baseline_options_for(AudioHostPlatform::current(), config)
}

/// Applies the audiophile baseline through `set_option` before `initialize()`.
///
/// Every option is best-effort: an unsupported option is logged at debug level
/// and skipped so older or minimal libmpv builds keep working unchanged.
/// Returns how many options were accepted.
///
/// ```ignore
/// let applied = audio_engine::apply_baseline_options(&config.audio, |name, value| {
///     client.set_option(name, value)
/// });
/// tracing::debug!(applied = applied, "applied audiophile audio baseline");
/// ```
pub fn apply_baseline_options<E: std::fmt::Display>(
    config: &AudiophileAudioConfig,
    mut set_option: impl FnMut(&str, &str) -> Result<(), E>,
) -> usize {
    let mut applied = 0usize;
    for option in audiophile_baseline_options(config) {
        match set_option(option.name, option.value.as_str()) {
            Ok(()) => applied += 1,
            Err(error) => tracing::debug!(
                option = option.name,
                value = option.value.as_str(),
                %error,
                "skipping unsupported libmpv audio option"
            ),
        }
    }
    applied
}

/// Recommended mpv `audio-channels` value for an applied spatial mode. Mirrors
/// `SpatialAudioRuntime`'s contract so composed chains and channel layouts agree.
pub fn audio_channels_for_spatial_mode(mode: SpatialAudioMode, base_audio_channels: &str) -> &str {
    match mode {
        SpatialAudioMode::BinauralHrtf => "auto",
        SpatialAudioMode::SurroundMatrix => "7.1",
        SpatialAudioMode::Disabled | SpatialAudioMode::OmniphonySpatial => base_audio_channels,
    }
}

/// Coarse source channel layout used to pick a channel-aware downmix stage.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum SourceChannelLayout {
    /// Unknown or unsupported layout (3, 5, 7 or >8 channels): no custom
    /// downmix is emitted and mpv's own `audio-channels` logic handles it.
    #[default]
    Other,
    Mono,
    Stereo,
    /// 4.0 quad: FL FR BL BR.
    Quad,
    /// 5.1: FL FR FC LFE SL SR (or BL BR in the surround positions).
    Surround51,
    /// 7.1: FL FR FC LFE BL BR SL SR.
    Surround71,
}

impl SourceChannelLayout {
    /// Maps the `audio-params/channel-count` value to a layout hint.
    pub const fn from_channel_count(channels: u32) -> Self {
        match channels {
            1 => Self::Mono,
            2 => Self::Stereo,
            4 => Self::Quad,
            6 => Self::Surround51,
            8 => Self::Surround71,
            _ => Self::Other,
        }
    }

    /// Channel count represented by this hint, when exact.
    pub const fn channel_count(self) -> Option<u8> {
        match self {
            Self::Mono => Some(1),
            Self::Stereo => Some(2),
            Self::Quad => Some(4),
            Self::Surround51 => Some(6),
            Self::Surround71 => Some(8),
            Self::Other => None,
        }
    }

    /// Whether this layout benefits from a cinema downmix to stereo.
    pub const fn is_multichannel(self) -> bool {
        matches!(self, Self::Quad | Self::Surround51 | Self::Surround71)
    }
}

/// Crossfeed implementation ladder for [`AudioProfile::HeadphoneStudio`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum CrossfeedEngine {
    /// Preferred: libbs2b Jan Meier circuit (`bs2b=profile=jmeier`). Present in
    /// the bundled Windows libmpv; distro builds on other platforms may omit
    /// libbs2b, which is why those hosts default to [`Self::NativeCrossfeed`].
    Bs2bJanMeier,
    /// FFmpeg's native analog crossfeed model (`crossfeed=...`), compiled into
    /// every standard FFmpeg build with no external dependency. Platform
    /// default on Unix-like hosts.
    NativeCrossfeed,
    /// Last resort: a dependency-free stereo attenuation matrix (`pan=...`).
    PassiveMatrix,
}

impl Default for CrossfeedEngine {
    fn default() -> Self {
        Self::platform_default()
    }
}

impl CrossfeedEngine {
    /// Crossfeed default for the host platform: libbs2b on Windows (verified in
    /// the pinned libmpv, which links libbs2b), FFmpeg's built-in `crossfeed`
    /// elsewhere so a distro libmpv without libbs2b cannot fail filter creation
    /// (libmpv treats an unknown `lavfi` filter as a fatal audio init error).
    #[cfg(target_os = "windows")]
    pub const fn platform_default() -> Self {
        Self::Bs2bJanMeier
    }

    /// Crossfeed default for the host platform (see [`Self::platform_default`]).
    #[cfg(not(target_os = "windows"))]
    pub const fn platform_default() -> Self {
        Self::NativeCrossfeed
    }

    /// The `lavfi=[...]` filter token for this engine.
    pub const fn filter(self) -> &'static str {
        match self {
            Self::Bs2bJanMeier => HEADPHONE_BS2B_FILTER,
            Self::NativeCrossfeed => HEADPHONE_CROSSFEED_FILTER,
            Self::PassiveMatrix => HEADPHONE_MATRIX_FILTER,
        }
    }

    /// Next simpler engine to retry with if this filter is rejected by libmpv.
    pub const fn fallback(self) -> Option<Self> {
        match self {
            Self::Bs2bJanMeier => Some(Self::NativeCrossfeed),
            Self::NativeCrossfeed => Some(Self::PassiveMatrix),
            Self::PassiveMatrix => None,
        }
    }

    /// Full fallback ladder starting with `self`, best quality first.
    pub fn fallback_ladder(self) -> Vec<Self> {
        let mut ladder = vec![self];
        let mut current = self;
        while let Some(next) = current.fallback() {
            ladder.push(next);
            current = next;
        }
        ladder
    }
}

/// Returns the downmix / upfill filter for `layout`, if one is defined.
///
/// `pan` resolves input channels by position (`c0`, `c1`, ...), so the same
/// expression cannot cover 5.1 and 7.1 at once; callers supply the layout hint
/// from mpv's `audio-params/channel-count`. `Stereo` and `Other` return `None`.
pub fn cinema_downmix_filter(layout: SourceChannelLayout) -> Option<&'static str> {
    match layout {
        SourceChannelLayout::Mono => Some(CINEMA_UPFILL_MONO_FILTER),
        SourceChannelLayout::Quad => Some(CINEMA_DOWNMIX_QUAD_FILTER),
        SourceChannelLayout::Surround51 => Some(CINEMA_DOWNMIX_51_FILTER),
        SourceChannelLayout::Surround71 => Some(CINEMA_DOWNMIX_71_FILTER),
        SourceChannelLayout::Stereo | SourceChannelLayout::Other => None,
    }
}

/// Builds the Cinema Clarity soft-knee compressor stage.
///
/// FFmpeg's `acompressor` accepts *linear amplitude* values for `threshold`,
/// `makeup`, and `knee` (not dB strings, and all three options are capped at
/// `1.0`, `64.0`, and `8.0` respectively), so the dB targets are converted
/// here:
///
/// * `threshold` = -18 dB -> `10^(-18/20)` = `0.126`
/// * `makeup` = +2 dB -> `10^(2/20)` = `1.259`
/// * `knee` = 6 dB wide soft knee -> `10^(6/20)` = `1.995`
///   (`lin_knee = threshold / sqrt(knee) .. threshold * sqrt(knee)` spans
///   `20 * log10(knee)` dB around the threshold)
///
/// `ratio=2.2`, `attack=15 ms`, `release=180 ms`, RMS detection and average
/// channel linking keep the stereo image stable.
pub fn dialogue_compressor_filter() -> String {
    let threshold = db_to_linear(-18.0);
    let makeup = db_to_linear(2.0);
    let knee = db_to_linear(6.0);
    format!(
        "lavfi=[acompressor=threshold={threshold:.3}:ratio=2.2:attack=15:release=180:makeup={makeup:.3}:knee={knee:.3}:link=average:detection=rms:mode=downward]"
    )
}

/// Returns the explicit `scaletempo2` filter while playback speed differs from
/// 1.0, or `None` at normal speed (where mpv keeps its built-in speed filter
/// idle and no extra CPU is spent).
pub fn speed_tempo_filter(speed: f64) -> Option<&'static str> {
    ((speed - 1.0).abs() > 1.0e-6).then_some(SCALETEMPO2_FILTER)
}

/// Escapes a value embedded inside an FFmpeg filter graph (same conventions as
/// the playback actor: backslash, colon and single quote are escaped).
pub fn escape_lavfi_value(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace(':', "\\:")
        .replace('\'', "\\'")
}

/// Builds the binaural SOFA HRTF filter (`sofalizer`, frequency domain,
/// normalized impulse responses) for the given `.sofa` file.
pub fn sofa_hrtf_filter(sofa_path: &Path) -> String {
    let path = sofa_path.to_string_lossy();
    format!(
        "lavfi=[sofalizer=sofa='{}':type=freq:normalize=1]",
        escape_lavfi_value(path.as_ref())
    )
}

/// One stage of a composed audio chain, in execution order.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum ChainStage {
    /// Filters already present in the caller's `base_af` (preserved verbatim).
    Base,
    /// Channel-aware cinema downmix / mono upfill (`pan`).
    CinemaDownmix,
    /// Cinema Clarity presence lift (`equalizer`).
    DialoguePresenceEq,
    /// Cinema Clarity 60 Hz low-shelf rumble control.
    CinemaRumbleControl,
    /// Cinema Clarity soft-knee compressor.
    DialogueCompressor,
    /// Night Mode 45 Hz high-pass.
    NightSubBassRolloff,
    /// Night Mode dialogue warmth / presence EQ.
    NightWarmthEq,
    /// Night Mode coupled `dynaudnorm`.
    NightLoudnessNormalizer,
    /// Headphone Studio crossfeed (`bs2b` / `crossfeed` / matrix).
    HeadphoneCrossfeed,
    /// Spatial audio filter (`sofalizer`, `surround`).
    Spatial,
    /// Explicit `scaletempo2` while speed != 1.0.
    TempoPitch,
    /// Final 0.98 lookahead limiter.
    TruePeakLimiter,
}

impl ChainStage {
    /// Short stable name for logs and diagnostics.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Base => "base",
            Self::CinemaDownmix => "cinema-downmix",
            Self::DialoguePresenceEq => "dialogue-presence-eq",
            Self::CinemaRumbleControl => "cinema-rumble-control",
            Self::DialogueCompressor => "dialogue-compressor",
            Self::NightSubBassRolloff => "night-sub-bass-rolloff",
            Self::NightWarmthEq => "night-warmth-eq",
            Self::NightLoudnessNormalizer => "night-loudness-normalizer",
            Self::HeadphoneCrossfeed => "headphone-crossfeed",
            Self::Spatial => "spatial",
            Self::TempoPitch => "tempo-pitch",
            Self::TruePeakLimiter => "true-peak-limiter",
        }
    }
}

/// Why the composer left the audio chain untouched.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum ChainBypass {
    /// `bitstream_passthrough` is enabled: the AVR decodes the compressed stream.
    BitstreamPassthrough,
    /// The Omniphony `orender` decoder owns decoding and spatial rendering.
    OmniphonyDecoder,
}

impl ChainBypass {
    /// Short stable name for logs and diagnostics.
    pub const fn label(self) -> &'static str {
        match self {
            Self::BitstreamPassthrough => "bitstream-passthrough",
            Self::OmniphonyDecoder => "omniphony-decoder",
        }
    }
}

/// Inputs for [`compose_audio_filter_chain`].
#[derive(Clone, Debug)]
pub struct AudioChainRequest<'a> {
    /// User's audiophile audio configuration (profile, passthrough, limiter).
    pub config: &'a AudiophileAudioConfig,
    /// Existing mpv `af` value (captured once at engine start), preserved verbatim.
    pub base_af: &'a str,
    /// Current volume in percent (`100.0` = unity, up to `200.0`).
    pub volume_percent: f64,
    /// Spatial audio mode that will be applied alongside the chain.
    pub spatial_mode: SpatialAudioMode,
    /// Filter token for the spatial mode (for example [`sofa_hrtf_filter`]).
    /// Required for `BinauralHrtf`; optional for `SurroundMatrix` (defaults to
    /// [`SURROUND_MATRIX_FILTER`]).
    pub spatial_filter: Option<&'a str>,
    /// Decoded source channel layout (from `audio-params/channel-count`).
    pub source_layout: SourceChannelLayout,
    /// True when the effective output is stereo (desktop speakers or
    /// headphones). Set to `false` for multichannel speaker / HDMI output.
    pub downmix_to_stereo: bool,
    /// Playback speed; values away from 1.0 splice [`SCALETEMPO2_FILTER`].
    pub speed: f64,
    /// Crossfeed implementation for [`AudioProfile::HeadphoneStudio`]. Defaults
    /// to [`CrossfeedEngine::platform_default`].
    pub crossfeed_engine: CrossfeedEngine,
}

impl<'a> AudioChainRequest<'a> {
    /// Starts from `config` with no base filters, unity volume, normal speed,
    /// disabled spatial processing and stereo-output downmixing enabled.
    pub fn new(config: &'a AudiophileAudioConfig) -> Self {
        Self {
            config,
            base_af: "",
            volume_percent: UNITY_VOLUME_PERCENT,
            spatial_mode: SpatialAudioMode::Disabled,
            spatial_filter: None,
            source_layout: SourceChannelLayout::Other,
            downmix_to_stereo: true,
            speed: 1.0,
            crossfeed_engine: CrossfeedEngine::default(),
        }
    }

    pub fn with_base_af(mut self, base_af: &'a str) -> Self {
        self.base_af = base_af;
        self
    }

    pub fn with_volume_percent(mut self, volume_percent: f64) -> Self {
        self.volume_percent = volume_percent;
        self
    }

    pub fn with_spatial(mut self, mode: SpatialAudioMode, filter: Option<&'a str>) -> Self {
        self.spatial_mode = mode;
        self.spatial_filter = filter;
        self
    }

    pub fn with_source_layout(mut self, layout: SourceChannelLayout) -> Self {
        self.source_layout = layout;
        self
    }

    pub fn with_downmix_to_stereo(mut self, downmix_to_stereo: bool) -> Self {
        self.downmix_to_stereo = downmix_to_stereo;
        self
    }

    pub fn with_speed(mut self, speed: f64) -> Self {
        self.speed = speed;
        self
    }

    pub fn with_crossfeed_engine(mut self, engine: CrossfeedEngine) -> Self {
        self.crossfeed_engine = engine;
        self
    }
}

/// Result of [`compose_audio_filter_chain`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComposedAudioChain {
    /// Complete mpv `af` value (`""` clears the chain).
    pub af: String,
    /// True when DSP was intentionally bypassed (passthrough or Omniphony).
    pub bypassed: bool,
    /// Set together with `bypassed` to explain why.
    pub bypass_reason: Option<ChainBypass>,
    /// Stages contributed to `af`, in execution order.
    pub stages: Vec<ChainStage>,
    /// Profile that produced this chain.
    pub profile: AudioProfile,
    /// Whether the final `af` contains an `alimiter` stage.
    pub has_limiter: bool,
    /// Whether the chain performs its own multichannel -> stereo `pan` downmix.
    pub has_cinema_downmix: bool,
    /// Whether the final `af` contains a pitch / tempo filter.
    pub has_tempo: bool,
}

impl ComposedAudioChain {
    /// True when the composed chain contains no filters at all.
    pub fn is_empty(&self) -> bool {
        self.af.is_empty()
    }
}

/// Deterministically composes the complete mpv `af` chain for `request`.
///
/// Order is always:
/// `[base_af] -> [cinema downmix] -> [profile DSP] -> [spatial] -> [limiter] -> [scaletempo2]`.
///
/// `scaletempo2` is placed after the limiter because libmpv does not support
/// `lavfi` filters downstream of a speed-changing filter; mpv's automatic
/// `userspeed` stage defers to this explicit filter while speed != 1.0.
///
/// * `bitstream_passthrough` and [`SpatialAudioMode::OmniphonySpatial`] bypass
///   every DSP stage and return `base_af` unchanged (`bypassed = true`).
/// * `BinauralHrtf` (`sofalizer`) consumes the native multichannel layout
///   directly, so no cinema downmix is inserted before it and Headphone Studio
///   crossfeed is skipped (the HRTF is already binaural).
/// * `SurroundMatrix` (`surround=chl_in=stereo`) needs stereo input, so
///   multichannel / mono sources are downmixed first; Headphone Studio
///   crossfeed is skipped because the spatializer already owns virtualization.
/// * `HeadphoneStudio` downmixes multichannel sources even when
///   `downmix_to_stereo` is false so `bs2b`/`crossfeed` always receive stereo.
/// * `StudioReference` never rewrites mpv's own downmix for stereo speakers;
///   it only appends the safety limiter.
/// * Any emitted cinema downmix forces the safety limiter so the summed
///   downmix coefficients cannot clip, even if `true_peak_limiter` is off.
/// * Exact duplicate filter tokens already present in `base_af` are skipped, and
///   no second limiter is appended when `base_af` already contains an `alimiter`.
pub fn compose_audio_filter_chain(request: &AudioChainRequest<'_>) -> ComposedAudioChain {
    let mut filters = sanitize_base_filters(request.base_af);
    let mut stages = Vec::new();
    if !filters.is_empty() {
        stages.push(ChainStage::Base);
    }
    let profile = request.config.profile;

    let bypass_reason = if request.config.bitstream_passthrough {
        Some(ChainBypass::BitstreamPassthrough)
    } else if request.spatial_mode == SpatialAudioMode::OmniphonySpatial {
        Some(ChainBypass::OmniphonyDecoder)
    } else {
        None
    };
    if let Some(reason) = bypass_reason {
        return ComposedAudioChain {
            af: filters.join(","),
            bypassed: true,
            bypass_reason: Some(reason),
            stages,
            profile,
            has_limiter: chain_has_limiter(&filters),
            has_cinema_downmix: false,
            has_tempo: chain_has_pitch_filter(&filters),
        };
    }

    let layout = request.source_layout;
    let spatial_filter = resolve_spatial_filter(request);
    let binaural_spatial =
        spatial_filter.is_some() && request.spatial_mode == SpatialAudioMode::BinauralHrtf;
    let surround_spatial =
        spatial_filter.is_some() && request.spatial_mode == SpatialAudioMode::SurroundMatrix;
    let wants_crossfeed =
        profile == AudioProfile::HeadphoneStudio && !binaural_spatial && !surround_spatial;
    let needs_stereo_input = surround_spatial || wants_crossfeed;
    let emit_downmix = !binaural_spatial
        && match layout {
            SourceChannelLayout::Mono => needs_stereo_input,
            SourceChannelLayout::Quad
            | SourceChannelLayout::Surround51
            | SourceChannelLayout::Surround71 => {
                needs_stereo_input
                    || (request.downmix_to_stereo && profile != AudioProfile::StudioReference)
            }
            SourceChannelLayout::Stereo | SourceChannelLayout::Other => false,
        };

    let mut has_cinema_downmix = false;
    if emit_downmix && let Some(downmix) = cinema_downmix_filter(layout) {
        if push_unique_filter(&mut filters, downmix) {
            stages.push(ChainStage::CinemaDownmix);
        }
        has_cinema_downmix = filters.iter().any(|filter| filter == downmix);
    }

    match profile {
        AudioProfile::StudioReference => {}
        AudioProfile::CinemaClarity => {
            if push_unique_filter(&mut filters, DIALOGUE_PRESENCE_EQ_FILTER) {
                stages.push(ChainStage::DialoguePresenceEq);
            }
            if push_unique_filter(&mut filters, CINEMA_RUMBLE_CONTROL_FILTER) {
                stages.push(ChainStage::CinemaRumbleControl);
            }
            let compressor = dialogue_compressor_filter();
            if push_unique_filter(&mut filters, &compressor) {
                stages.push(ChainStage::DialogueCompressor);
            }
        }
        AudioProfile::NightMode => {
            if push_unique_filter(&mut filters, NIGHT_SUBBASS_ROLLOFF_FILTER) {
                stages.push(ChainStage::NightSubBassRolloff);
            }
            if push_unique_filter(&mut filters, NIGHT_WARMTH_EQ_FILTER) {
                stages.push(ChainStage::NightWarmthEq);
            }
            if push_unique_filter(&mut filters, NIGHT_DYNAUDNORM_FILTER) {
                stages.push(ChainStage::NightLoudnessNormalizer);
            }
        }
        AudioProfile::HeadphoneStudio => {
            if wants_crossfeed
                && push_unique_filter(&mut filters, request.crossfeed_engine.filter())
            {
                stages.push(ChainStage::HeadphoneCrossfeed);
            }
        }
    }

    if let Some(spatial) = spatial_filter
        && push_unique_filter(&mut filters, spatial)
    {
        stages.push(ChainStage::Spatial);
    }

    let boosted = request.volume_percent.is_finite()
        && request.volume_percent > UNITY_VOLUME_PERCENT + 1.0e-9;
    let profile_requires_limiter = matches!(
        profile,
        AudioProfile::CinemaClarity | AudioProfile::NightMode
    );
    let emit_limiter = request.config.true_peak_limiter
        || boosted
        || profile_requires_limiter
        || has_cinema_downmix;
    // Never stack a second limiter on top of one that is already in `base_af`.
    if emit_limiter
        && !chain_has_limiter(&filters)
        && push_unique_filter(&mut filters, TRUE_PEAK_LIMITER_FILTER)
    {
        stages.push(ChainStage::TruePeakLimiter);
    }

    // `scaletempo2` must stay after every `lavfi` filter: libmpv logs
    // "speed changing filters before libavfilter are not supported and can
    // cause desyncs" when a speed-changing filter precedes a lavfi stage.
    let mut has_tempo = chain_has_pitch_filter(&filters);
    if speed_tempo_filter(request.speed).is_some() && !has_tempo {
        if push_unique_filter(&mut filters, SCALETEMPO2_FILTER) {
            stages.push(ChainStage::TempoPitch);
        }
        has_tempo = true;
    }

    ComposedAudioChain {
        af: filters.join(","),
        bypassed: false,
        bypass_reason: None,
        stages,
        profile,
        has_limiter: chain_has_limiter(&filters),
        has_cinema_downmix,
        has_tempo,
    }
}

fn resolve_spatial_filter<'a>(request: &AudioChainRequest<'a>) -> Option<&'a str> {
    let supplied = request
        .spatial_filter
        .map(str::trim)
        .filter(|filter| !filter.is_empty());
    match request.spatial_mode {
        SpatialAudioMode::Disabled | SpatialAudioMode::OmniphonySpatial => None,
        SpatialAudioMode::BinauralHrtf => supplied,
        SpatialAudioMode::SurroundMatrix => Some(supplied.unwrap_or(SURROUND_MATRIX_FILTER)),
    }
}

/// Replaces control characters (newlines, NUL, CR) with spaces so a persisted
/// `af` value can never break the option string, then splits it into filters.
fn sanitize_base_filters(base_af: &str) -> Vec<String> {
    let cleaned: String = base_af
        .chars()
        .map(|ch| {
            if ch == '\r' || ch == '\n' || ch == '\0' {
                ' '
            } else {
                ch
            }
        })
        .collect();
    split_filter_list(&cleaned)
        .into_iter()
        .map(str::to_owned)
        .collect()
}

/// Splits an mpv `af` list on top-level commas, ignoring commas inside
/// `[...]` bracket quoting (used by `lavfi=[...]` filter graphs).
fn split_filter_list(af: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (index, ch) in af.char_indices() {
        match ch {
            '[' => depth = depth.saturating_add(1),
            ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                let token = af[start..index].trim();
                if !token.is_empty() {
                    tokens.push(token);
                }
                start = index + ch.len_utf8();
            }
            _ => {}
        }
    }
    let tail = af[start..].trim();
    if !tail.is_empty() {
        tokens.push(tail);
    }
    tokens
}

/// Appends `candidate` unless the exact token is already present.
fn push_unique_filter(filters: &mut Vec<String>, candidate: &str) -> bool {
    let candidate = candidate.trim();
    if candidate.is_empty() || filters.iter().any(|existing| existing == candidate) {
        return false;
    }
    filters.push(candidate.to_owned());
    true
}

fn filter_name(filter: &str) -> &str {
    let mut head = filter.trim();
    if let Some(rest) = head.strip_prefix('@') {
        head = rest.split_once(':').map_or(rest, |(_, name)| name);
    }
    head.split('=').next().unwrap_or(head).trim()
}

fn chain_has_pitch_filter(filters: &[String]) -> bool {
    filters.iter().any(|filter| {
        let name = filter_name(filter);
        matches!(
            name,
            "scaletempo" | "scaletempo2" | "rubberband" | "lavfi-tempo"
        ) || (name == "lavfi"
            && ["atempo", "rubberband", "scaletempo"]
                .iter()
                .any(|pitch| filter.contains(pitch)))
    })
}

fn chain_has_limiter(filters: &[String]) -> bool {
    filters
        .iter()
        .any(|filter| filter_name(filter) == "alimiter" || filter.contains("alimiter="))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn option_value<'a>(options: &'a [AudioOption], name: &str) -> Option<&'a str> {
        options
            .iter()
            .find(|option| option.name == name)
            .map(|option| option.value.as_str())
    }

    fn assert_in_order(haystack: &str, needles: &[&str]) {
        let mut cursor = 0usize;
        for needle in needles {
            let offset = haystack[cursor..].find(needle).unwrap_or_else(|| {
                panic!("missing `{needle}` after byte {cursor} in `{haystack}`")
            });
            cursor += offset + needle.len();
        }
    }

    /// Extracts the value of `key=` inside an FFmpeg filter argument list.
    fn param<'a>(filter: &'a str, key: &str) -> &'a str {
        let needle = format!("{key}=");
        let bytes = filter.as_bytes();
        let mut search_from = 0usize;
        while let Some(offset) = filter[search_from..].find(&needle) {
            let index = search_from + offset;
            let boundary_ok =
                index == 0 || matches!(bytes[index - 1], b'=' | b':' | b'[' | b',' | b'|');
            if boundary_ok {
                let value_start = index + needle.len();
                let value_end = filter[value_start..]
                    .find([':', ']', '|', ','])
                    .map_or(filter.len(), |end| value_start + end);
                return &filter[value_start..value_end];
            }
            search_from = index + needle.len();
        }
        panic!("missing parameter `{key}` in `{filter}`")
    }

    fn param_f64(filter: &str, key: &str) -> f64 {
        param(filter, key)
            .parse::<f64>()
            .unwrap_or_else(|error| panic!("parameter `{key}` is not numeric: {error}"))
    }

    fn assert_filter_well_formed(chain: &ComposedAudioChain) {
        assert!(!chain.af.starts_with(','));
        assert!(!chain.af.ends_with(','));
        assert!(!chain.af.contains(",,"));
        assert!(!chain.af.contains('\n'));
        assert!(!chain.af.contains('\r'));
        let mut depth = 0i32;
        for ch in chain.af.chars() {
            match ch {
                '[' => depth += 1,
                ']' => depth -= 1,
                _ => {}
            }
            assert!(depth >= 0, "unbalanced `]` in {}", chain.af);
        }
        assert_eq!(depth, 0, "unbalanced `[` in {}", chain.af);
    }

    #[test]
    fn default_config_is_transparent_and_opt_in() {
        let config = AudiophileAudioConfig::default();
        assert_eq!(config.profile, AudioProfile::StudioReference);
        assert!(!config.wasapi_exclusive);
        assert!(!config.bitstream_passthrough);
        assert!(config.true_peak_limiter);
    }

    #[test]
    fn profile_ids_and_labels_round_trip() {
        for profile in AudioProfile::ALL {
            assert_eq!(AudioProfile::from_id(profile.id()), Some(profile));
            assert_eq!(AudioProfile::from_id(profile.label()), Some(profile));
            assert!(!profile.description().is_empty());
        }
        assert_eq!(AudioProfile::from_id("night-modelike"), None);
        assert_eq!(
            AudioProfile::from_id(" night_mode "),
            Some(AudioProfile::NightMode)
        );
        assert_eq!(
            AudioProfile::from_id("Cinema Clarity"),
            Some(AudioProfile::CinemaClarity)
        );
        assert_eq!(
            AudioProfile::from_id("HEADPHONES"),
            Some(AudioProfile::HeadphoneStudio)
        );
        assert_eq!(
            AudioProfile::from_id("studio"),
            Some(AudioProfile::StudioReference)
        );
        let ids: Vec<&str> = AudioProfile::ALL
            .iter()
            .map(|profile| profile.id())
            .collect();
        let labels: Vec<&str> = AudioProfile::ALL
            .iter()
            .map(|profile| profile.label())
            .collect();
        assert_eq!(ids.len(), 4);
        assert_eq!(labels.len(), 4);
    }

    #[test]
    fn windows_baseline_options_are_complete() {
        let options = baseline_options_for(
            AudioHostPlatform::Windows,
            &AudiophileAudioConfig::default(),
        );
        assert_eq!(option_value(&options, "ao"), Some("wasapi"));
        assert_eq!(
            option_value(&options, "audio-fallback-to-null"),
            Some("yes")
        );
        assert_eq!(option_value(&options, "audio-stream-silence"), Some("no"));
        assert_eq!(option_value(&options, "audio-wait-open"), Some("0"));
        assert_eq!(option_value(&options, "audio-buffer"), Some("0.1"));
        assert_eq!(option_value(&options, "audio-format"), Some("float"));
        assert_eq!(option_value(&options, "volume-max"), Some("200"));
        assert_eq!(
            option_value(&options, "audio-pitch-correction"),
            Some("yes")
        );
        assert_eq!(
            option_value(&options, "audio-normalize-downmix"),
            Some("yes")
        );
        assert_eq!(option_value(&options, "ad-lavc-downmix"), Some("no"));
        assert_eq!(option_value(&options, "audio-channels"), Some("auto-safe"));
        assert_eq!(option_value(&options, "gapless-audio"), Some("weak"));
        assert_eq!(
            option_value(&options, "audio-swresample-o"),
            Some("resampler=soxr,precision=28,cheby=0")
        );
        assert_eq!(option_value(&options, "audio-exclusive"), None);
        assert_eq!(option_value(&options, "audio-spdif"), None);
        assert_eq!(AudioHostPlatform::current(), current_platform_for_test());
    }

    fn current_platform_for_test() -> AudioHostPlatform {
        #[cfg(target_os = "windows")]
        {
            AudioHostPlatform::Windows
        }
        #[cfg(not(target_os = "windows"))]
        {
            AudioHostPlatform::Unix
        }
    }

    #[test]
    fn unix_baseline_omits_windows_only_transport_options() {
        let config = AudiophileAudioConfig::default().with_wasapi_exclusive(true);
        let options = baseline_options_for(AudioHostPlatform::Unix, &config);
        assert_eq!(option_value(&options, "ao"), None);
        assert_eq!(option_value(&options, "audio-swresample-o"), None);
        assert_eq!(option_value(&options, "audio-exclusive"), None);
        assert_eq!(
            option_value(&options, "audio-fallback-to-null"),
            Some("yes")
        );
        assert_eq!(option_value(&options, "audio-buffer"), Some("0.1"));
        assert_eq!(option_value(&options, "audio-format"), Some("float"));
        assert_eq!(option_value(&options, "ad-lavc-downmix"), Some("no"));
        assert_eq!(
            option_value(&options, "audio-normalize-downmix"),
            Some("yes")
        );
        assert_eq!(
            option_value(&options, "audio-pitch-correction"),
            Some("yes")
        );
        assert_eq!(option_value(&options, "audio-channels"), Some("auto-safe"));
    }

    #[test]
    fn exclusive_and_passthrough_flags_are_opt_in() {
        let exclusive = AudiophileAudioConfig::default().with_wasapi_exclusive(true);
        let windows = baseline_options_for(AudioHostPlatform::Windows, &exclusive);
        assert_eq!(option_value(&windows, "audio-exclusive"), Some("yes"));

        let passthrough = AudiophileAudioConfig::default().with_bitstream_passthrough(true);
        for platform in [AudioHostPlatform::Windows, AudioHostPlatform::Unix] {
            let options = baseline_options_for(platform, &passthrough);
            assert_eq!(
                option_value(&options, "audio-spdif"),
                Some("ac3,eac3,dts-hd,truehd")
            );
        }
    }

    #[test]
    fn baseline_option_names_are_unique_and_well_formed() {
        let config = AudiophileAudioConfig::new(AudioProfile::CinemaClarity)
            .with_wasapi_exclusive(true)
            .with_bitstream_passthrough(true);
        for platform in [AudioHostPlatform::Windows, AudioHostPlatform::Unix] {
            let options = baseline_options_for(platform, &config);
            let mut names = std::collections::BTreeSet::new();
            for option in &options {
                assert!(
                    names.insert(option.name),
                    "duplicate option {}",
                    option.name
                );
                assert!(
                    !option.value.trim().is_empty(),
                    "empty value for {}",
                    option.name
                );
                assert!(!option.name.contains('='));
                assert!(!option.value.contains('\n'));
            }
        }
        let current = audiophile_baseline_options(&config);
        assert_eq!(
            current.len(),
            baseline_options_for(AudioHostPlatform::current(), &config).len()
        );
    }

    #[test]
    fn apply_baseline_options_is_best_effort_and_reports_accepted_count() {
        let config = AudiophileAudioConfig::default();
        let expected = audiophile_baseline_options(&config);
        let mut accepted = Vec::new();
        let mut rejected = Vec::new();
        let applied = apply_baseline_options(&config, |name, value| {
            if name == "audio-buffer" {
                rejected.push(name.to_owned());
                Err("option not found".to_owned())
            } else {
                accepted.push((name.to_owned(), value.to_owned()));
                Ok(())
            }
        });
        assert_eq!(rejected, vec!["audio-buffer".to_owned()]);
        assert_eq!(applied, expected.len() - 1);
        assert_eq!(accepted.len(), expected.len() - 1);
        assert!(accepted.contains(&("audio-format".to_owned(), "float".to_owned())));
        assert!(accepted.iter().all(|(name, _)| name != "audio-buffer"));
    }

    #[test]
    fn studio_reference_is_bit_transparent_plus_safety_limiter() {
        let config = AudiophileAudioConfig::default();
        let chain = compose_audio_filter_chain(&AudioChainRequest::new(&config));
        assert!(!chain.bypassed);
        assert_eq!(chain.bypass_reason, None);
        assert_eq!(chain.af, TRUE_PEAK_LIMITER_FILTER);
        assert_eq!(chain.stages, vec![ChainStage::TruePeakLimiter]);
        assert!(chain.has_limiter);
        assert!(!chain.has_cinema_downmix);
        assert!(!chain.has_tempo);
        assert!(!chain.is_empty());
        assert_filter_well_formed(&chain);
    }

    #[test]
    fn studio_reference_limiter_can_be_disabled_only_below_boost() {
        let config = AudiophileAudioConfig::default().with_true_peak_limiter(false);
        let unity =
            compose_audio_filter_chain(&AudioChainRequest::new(&config).with_volume_percent(100.0));
        assert!(unity.is_empty());
        assert!(!unity.has_limiter);
        assert!(unity.stages.is_empty());

        let lowered =
            compose_audio_filter_chain(&AudioChainRequest::new(&config).with_volume_percent(80.0));
        assert!(lowered.is_empty());

        let boosted =
            compose_audio_filter_chain(&AudioChainRequest::new(&config).with_volume_percent(101.0));
        assert_eq!(boosted.af, TRUE_PEAK_LIMITER_FILTER);
        assert!(boosted.has_limiter);

        let max_boost = compose_audio_filter_chain(
            &AudioChainRequest::new(&config).with_volume_percent(MAX_VOLUME_PERCENT),
        );
        assert!(max_boost.has_limiter);

        let nan = compose_audio_filter_chain(
            &AudioChainRequest::new(&config).with_volume_percent(f64::NAN),
        );
        assert!(nan.is_empty());
    }

    #[test]
    fn studio_reference_never_downmixes_speakers_on_its_own() {
        let config = AudiophileAudioConfig::default();
        for layout in [
            SourceChannelLayout::Mono,
            SourceChannelLayout::Stereo,
            SourceChannelLayout::Quad,
            SourceChannelLayout::Surround51,
            SourceChannelLayout::Surround71,
            SourceChannelLayout::Other,
        ] {
            let chain = compose_audio_filter_chain(
                &AudioChainRequest::new(&config)
                    .with_source_layout(layout)
                    .with_downmix_to_stereo(true),
            );
            assert_eq!(chain.af, TRUE_PEAK_LIMITER_FILTER, "layout {layout:?}");
            assert!(!chain.has_cinema_downmix);
        }
    }

    #[test]
    fn cinema_clarity_stage_order_and_filters() {
        let config = AudiophileAudioConfig::new(AudioProfile::CinemaClarity);
        let chain = compose_audio_filter_chain(
            &AudioChainRequest::new(&config).with_source_layout(SourceChannelLayout::Stereo),
        );
        let compressor = dialogue_compressor_filter();
        assert_eq!(
            chain.af,
            [
                DIALOGUE_PRESENCE_EQ_FILTER,
                CINEMA_RUMBLE_CONTROL_FILTER,
                compressor.as_str(),
                TRUE_PEAK_LIMITER_FILTER,
            ]
            .join(",")
        );
        assert_eq!(
            chain.stages,
            vec![
                ChainStage::DialoguePresenceEq,
                ChainStage::CinemaRumbleControl,
                ChainStage::DialogueCompressor,
                ChainStage::TruePeakLimiter,
            ]
        );
        assert!(chain.has_limiter);
        assert!(!chain.has_cinema_downmix);
        assert_filter_well_formed(&chain);
        assert_in_order(
            &chain.af,
            &[
                "equalizer=f=3000:t=q:w=1.1:g=1.8",
                "lowshelf=f=60:t=q:w=0.7:g=-2",
                "acompressor=",
                "alimiter=limit=0.98",
            ],
        );
    }

    #[test]
    fn dialogue_compressor_uses_linear_amplitudes() {
        let compressor = dialogue_compressor_filter();
        assert!(
            !compressor.contains("dB"),
            "acompressor has no dB unit: {compressor}"
        );
        assert_eq!(param(&compressor, "threshold"), "0.126");
        assert_eq!(param(&compressor, "makeup"), "1.259");
        assert_eq!(param(&compressor, "knee"), "1.995");
        assert_eq!(param(&compressor, "ratio"), "2.2");
        assert_eq!(param(&compressor, "attack"), "15");
        assert_eq!(param(&compressor, "release"), "180");
        assert_eq!(param(&compressor, "link"), "average");
        assert_eq!(param(&compressor, "detection"), "rms");
        assert_eq!(param(&compressor, "mode"), "downward");
    }

    #[test]
    fn cinema_clarity_51_downmix_precedes_profile_dsp() {
        let config = AudiophileAudioConfig::new(AudioProfile::CinemaClarity);
        let chain = compose_audio_filter_chain(
            &AudioChainRequest::new(&config).with_source_layout(SourceChannelLayout::Surround51),
        );
        let compressor = dialogue_compressor_filter();
        assert_eq!(
            chain.stages,
            vec![
                ChainStage::CinemaDownmix,
                ChainStage::DialoguePresenceEq,
                ChainStage::CinemaRumbleControl,
                ChainStage::DialogueCompressor,
                ChainStage::TruePeakLimiter,
            ]
        );
        assert!(chain.has_cinema_downmix);
        let expected = [
            CINEMA_DOWNMIX_51_FILTER,
            DIALOGUE_PRESENCE_EQ_FILTER,
            CINEMA_RUMBLE_CONTROL_FILTER,
            compressor.as_str(),
            TRUE_PEAK_LIMITER_FILTER,
        ]
        .join(",");
        assert_eq!(chain.af, expected);
        assert_filter_well_formed(&chain);

        let speakers = compose_audio_filter_chain(
            &AudioChainRequest::new(&config)
                .with_source_layout(SourceChannelLayout::Surround51)
                .with_downmix_to_stereo(false),
        );
        assert!(!speakers.has_cinema_downmix);
        assert_eq!(
            speakers.stages.first(),
            Some(&ChainStage::DialoguePresenceEq)
        );
    }

    #[test]
    fn cinema_downmix_is_channel_aware_and_layered() {
        assert_eq!(
            cinema_downmix_filter(SourceChannelLayout::Surround51),
            Some(CINEMA_DOWNMIX_51_FILTER)
        );
        assert_eq!(
            cinema_downmix_filter(SourceChannelLayout::Surround71),
            Some(CINEMA_DOWNMIX_71_FILTER)
        );
        assert_eq!(
            cinema_downmix_filter(SourceChannelLayout::Quad),
            Some(CINEMA_DOWNMIX_QUAD_FILTER)
        );
        assert_eq!(
            cinema_downmix_filter(SourceChannelLayout::Mono),
            Some(CINEMA_UPFILL_MONO_FILTER)
        );
        assert_eq!(cinema_downmix_filter(SourceChannelLayout::Stereo), None);
        assert_eq!(cinema_downmix_filter(SourceChannelLayout::Other), None);

        assert_in_order(
            CINEMA_DOWNMIX_51_FILTER,
            &[
                "pan=stereo",
                "c0=1*c0+0.89*c2+0.5*c3+0.707*c4",
                "c1=1*c1+0.89*c2+0.5*c3+0.707*c5",
            ],
        );
        assert!(!CINEMA_DOWNMIX_51_FILTER.contains("*c6"));
        assert_in_order(
            CINEMA_DOWNMIX_71_FILTER,
            &[
                "c0=1*c0+0.89*c2+0.5*c3+0.5*c4+0.707*c6",
                "c1=1*c1+0.89*c2+0.5*c3+0.5*c5+0.707*c7",
            ],
        );
        assert_in_order(
            CINEMA_DOWNMIX_QUAD_FILTER,
            &["c0=1*c0+0.707*c2", "c1=1*c1+0.707*c3"],
        );
        assert_eq!(
            CINEMA_UPFILL_MONO_FILTER,
            "lavfi=[pan=stereo|c0=1*c0|c1=1*c0]"
        );
    }

    #[test]
    fn downmix_center_gain_is_two_db_over_itu_reference() {
        let expected = ITU_DOWNMIX_COEFFICIENT * db_to_linear(2.0);
        assert!((expected - CINEMA_CENTER_GAIN).abs() < 1e-3);
        assert!((CINEMA_CENTER_GAIN - 0.89).abs() < f64::EPSILON);
        assert_eq!(CINEMA_LFE_GAIN.to_bits(), 0.5_f64.to_bits());
        assert_eq!(CINEMA_SURROUND_GAIN.to_bits(), 0.707_f64.to_bits());
        assert_eq!(CINEMA_BACK_SURROUND_GAIN.to_bits(), 0.5_f64.to_bits());
        // +2 dB center lift over the -3 dB ITU coefficient is +2 dB over surrounds.
        let lift_db = 20.0 * (CINEMA_CENTER_GAIN / CINEMA_SURROUND_GAIN).log10();
        assert!(
            (lift_db - 2.007).abs() < 0.02,
            "center lift was {lift_db} dB"
        );
    }

    #[test]
    fn source_layout_maps_channel_counts() {
        assert_eq!(
            SourceChannelLayout::from_channel_count(0),
            SourceChannelLayout::Other
        );
        assert_eq!(
            SourceChannelLayout::from_channel_count(1),
            SourceChannelLayout::Mono
        );
        assert_eq!(
            SourceChannelLayout::from_channel_count(2),
            SourceChannelLayout::Stereo
        );
        assert_eq!(
            SourceChannelLayout::from_channel_count(3),
            SourceChannelLayout::Other
        );
        assert_eq!(
            SourceChannelLayout::from_channel_count(4),
            SourceChannelLayout::Quad
        );
        assert_eq!(
            SourceChannelLayout::from_channel_count(5),
            SourceChannelLayout::Other
        );
        assert_eq!(
            SourceChannelLayout::from_channel_count(6),
            SourceChannelLayout::Surround51
        );
        assert_eq!(
            SourceChannelLayout::from_channel_count(7),
            SourceChannelLayout::Other
        );
        assert_eq!(
            SourceChannelLayout::from_channel_count(8),
            SourceChannelLayout::Surround71
        );
        assert_eq!(
            SourceChannelLayout::from_channel_count(12),
            SourceChannelLayout::Other
        );
        assert_eq!(SourceChannelLayout::Mono.channel_count(), Some(1));
        assert_eq!(SourceChannelLayout::Stereo.channel_count(), Some(2));
        assert_eq!(SourceChannelLayout::Quad.channel_count(), Some(4));
        assert_eq!(SourceChannelLayout::Surround51.channel_count(), Some(6));
        assert_eq!(SourceChannelLayout::Surround71.channel_count(), Some(8));
        assert_eq!(SourceChannelLayout::Other.channel_count(), None);
        assert!(SourceChannelLayout::Quad.is_multichannel());
        assert!(SourceChannelLayout::Surround51.is_multichannel());
        assert!(SourceChannelLayout::Surround71.is_multichannel());
        assert!(!SourceChannelLayout::Mono.is_multichannel());
        assert!(!SourceChannelLayout::Stereo.is_multichannel());
        assert!(!SourceChannelLayout::Other.is_multichannel());
    }

    #[test]
    fn night_mode_stage_order_and_filters() {
        let config = AudiophileAudioConfig::new(AudioProfile::NightMode);
        let chain = compose_audio_filter_chain(
            &AudioChainRequest::new(&config).with_source_layout(SourceChannelLayout::Stereo),
        );
        assert_eq!(
            chain.af,
            [
                NIGHT_SUBBASS_ROLLOFF_FILTER,
                NIGHT_WARMTH_EQ_FILTER,
                NIGHT_DYNAUDNORM_FILTER,
                TRUE_PEAK_LIMITER_FILTER,
            ]
            .join(",")
        );
        assert_eq!(
            chain.stages,
            vec![
                ChainStage::NightSubBassRolloff,
                ChainStage::NightWarmthEq,
                ChainStage::NightLoudnessNormalizer,
                ChainStage::TruePeakLimiter,
            ]
        );
        assert_filter_well_formed(&chain);
        assert_in_order(
            &chain.af,
            &[
                "highpass=f=45",
                "equalizer=f=200:t=q:w=0.8:g=1.2",
                "dynaudnorm=",
                "alimiter=",
            ],
        );
        assert_eq!(param(NIGHT_DYNAUDNORM_FILTER, "f"), "150");
        assert_eq!(param(NIGHT_DYNAUDNORM_FILTER, "g"), "15");
        assert_eq!(param(NIGHT_DYNAUDNORM_FILTER, "p"), "0.90");
        assert_eq!(param(NIGHT_DYNAUDNORM_FILTER, "m"), "6.0");
        assert_eq!(param(NIGHT_DYNAUDNORM_FILTER, "r"), "0.8");
        assert_eq!(param(NIGHT_DYNAUDNORM_FILTER, "n"), "1");
        assert_eq!(param(NIGHT_DYNAUDNORM_FILTER, "c"), "1");
    }

    #[test]
    fn headphone_studio_prefers_bs2b_and_exposes_fallback_ladder() {
        let config = AudiophileAudioConfig::new(AudioProfile::HeadphoneStudio);
        let preferred = compose_audio_filter_chain(
            &AudioChainRequest::new(&config).with_crossfeed_engine(CrossfeedEngine::Bs2bJanMeier),
        );
        assert_eq!(
            preferred.af,
            [HEADPHONE_BS2B_FILTER, TRUE_PEAK_LIMITER_FILTER].join(",")
        );
        assert_eq!(
            preferred.stages,
            vec![ChainStage::HeadphoneCrossfeed, ChainStage::TruePeakLimiter]
        );

        let native = compose_audio_filter_chain(
            &AudioChainRequest::new(&config)
                .with_crossfeed_engine(CrossfeedEngine::NativeCrossfeed),
        );
        assert_eq!(
            native.af,
            [HEADPHONE_CROSSFEED_FILTER, TRUE_PEAK_LIMITER_FILTER].join(",")
        );

        let passive = compose_audio_filter_chain(
            &AudioChainRequest::new(&config).with_crossfeed_engine(CrossfeedEngine::PassiveMatrix),
        );
        assert_eq!(
            passive.af,
            [HEADPHONE_MATRIX_FILTER, TRUE_PEAK_LIMITER_FILTER].join(",")
        );

        assert_eq!(
            CrossfeedEngine::Bs2bJanMeier.fallback_ladder(),
            vec![
                CrossfeedEngine::Bs2bJanMeier,
                CrossfeedEngine::NativeCrossfeed,
                CrossfeedEngine::PassiveMatrix,
            ]
        );
        assert_eq!(
            CrossfeedEngine::NativeCrossfeed.fallback_ladder(),
            vec![
                CrossfeedEngine::NativeCrossfeed,
                CrossfeedEngine::PassiveMatrix
            ]
        );
        assert_eq!(
            CrossfeedEngine::PassiveMatrix.fallback_ladder(),
            vec![CrossfeedEngine::PassiveMatrix]
        );
        assert_eq!(CrossfeedEngine::PassiveMatrix.fallback(), None);
        assert_eq!(
            CrossfeedEngine::Bs2bJanMeier.filter(),
            HEADPHONE_BS2B_FILTER
        );
    }

    #[test]
    fn headphone_studio_downmixes_multichannel_before_crossfeed() {
        let config = AudiophileAudioConfig::new(AudioProfile::HeadphoneStudio);
        for (layout, downmix) in [
            (SourceChannelLayout::Surround51, CINEMA_DOWNMIX_51_FILTER),
            (SourceChannelLayout::Surround71, CINEMA_DOWNMIX_71_FILTER),
            (SourceChannelLayout::Quad, CINEMA_DOWNMIX_QUAD_FILTER),
        ] {
            let chain = compose_audio_filter_chain(
                &AudioChainRequest::new(&config)
                    .with_crossfeed_engine(CrossfeedEngine::Bs2bJanMeier)
                    .with_source_layout(layout)
                    .with_downmix_to_stereo(false),
            );
            assert_eq!(
                chain.af,
                [downmix, HEADPHONE_BS2B_FILTER, TRUE_PEAK_LIMITER_FILTER].join(","),
                "layout {layout:?}"
            );
            assert_eq!(
                chain.stages,
                vec![
                    ChainStage::CinemaDownmix,
                    ChainStage::HeadphoneCrossfeed,
                    ChainStage::TruePeakLimiter,
                ]
            );
            assert!(chain.has_cinema_downmix);
            assert_filter_well_formed(&chain);
        }

        let mono = compose_audio_filter_chain(
            &AudioChainRequest::new(&config)
                .with_crossfeed_engine(CrossfeedEngine::Bs2bJanMeier)
                .with_source_layout(SourceChannelLayout::Mono),
        );
        assert_eq!(
            mono.af,
            [
                CINEMA_UPFILL_MONO_FILTER,
                HEADPHONE_BS2B_FILTER,
                TRUE_PEAK_LIMITER_FILTER,
            ]
            .join(",")
        );
    }

    #[test]
    fn limiter_is_forced_after_cinema_downmix_even_when_disabled() {
        let config =
            AudiophileAudioConfig::new(AudioProfile::HeadphoneStudio).with_true_peak_limiter(false);
        let chain = compose_audio_filter_chain(
            &AudioChainRequest::new(&config)
                .with_crossfeed_engine(CrossfeedEngine::Bs2bJanMeier)
                .with_source_layout(SourceChannelLayout::Surround51),
        );
        assert!(chain.has_limiter);
        assert_eq!(chain.stages.last(), Some(&ChainStage::TruePeakLimiter));
        assert_in_order(
            &chain.af,
            &["pan=stereo", "bs2b=profile=jmeier", "alimiter=limit=0.98"],
        );
    }

    #[test]
    fn headphone_studio_uses_platform_default_crossfeed() {
        let expected = if cfg!(target_os = "windows") {
            CrossfeedEngine::Bs2bJanMeier
        } else {
            CrossfeedEngine::NativeCrossfeed
        };
        assert_eq!(CrossfeedEngine::platform_default(), expected);

        let config = AudiophileAudioConfig::new(AudioProfile::HeadphoneStudio);
        let request = AudioChainRequest::new(&config);
        assert_eq!(request.crossfeed_engine, expected);
        let chain = compose_audio_filter_chain(&request);
        assert_eq!(
            chain.af,
            [expected.filter(), TRUE_PEAK_LIMITER_FILTER].join(",")
        );
    }

    #[test]
    fn binaural_spatial_replaces_headphone_crossfeed_and_keeps_multichannel() {
        let config = AudiophileAudioConfig::new(AudioProfile::HeadphoneStudio);
        let sofa = sofa_hrtf_filter(Path::new(r"C:\Users\viewer\default.sofa"));
        let chain = compose_audio_filter_chain(
            &AudioChainRequest::new(&config)
                .with_spatial(SpatialAudioMode::BinauralHrtf, Some(&sofa))
                .with_source_layout(SourceChannelLayout::Surround51),
        );
        assert_eq!(
            chain.af,
            [sofa.as_str(), TRUE_PEAK_LIMITER_FILTER].join(",")
        );
        assert_eq!(
            chain.stages,
            vec![ChainStage::Spatial, ChainStage::TruePeakLimiter]
        );
        assert!(!chain.has_cinema_downmix);
        assert!(!chain.af.contains("bs2b"));
        assert_filter_well_formed(&chain);

        let clarity = AudiophileAudioConfig::new(AudioProfile::CinemaClarity);
        let chain = compose_audio_filter_chain(
            &AudioChainRequest::new(&clarity)
                .with_spatial(SpatialAudioMode::BinauralHrtf, Some(&sofa))
                .with_source_layout(SourceChannelLayout::Surround51),
        );
        let compressor = dialogue_compressor_filter();
        assert_eq!(
            chain.stages,
            vec![
                ChainStage::DialoguePresenceEq,
                ChainStage::CinemaRumbleControl,
                ChainStage::DialogueCompressor,
                ChainStage::Spatial,
                ChainStage::TruePeakLimiter,
            ]
        );
        assert!(!chain.has_cinema_downmix);
        assert_in_order(
            &chain.af,
            &[
                DIALOGUE_PRESENCE_EQ_FILTER,
                compressor.as_str(),
                sofa.as_str(),
                TRUE_PEAK_LIMITER_FILTER,
            ],
        );
    }

    #[test]
    fn surround_matrix_downmixes_first_and_limiter_stays_last() {
        let config = AudiophileAudioConfig::new(AudioProfile::CinemaClarity);
        let chain = compose_audio_filter_chain(
            &AudioChainRequest::new(&config)
                .with_spatial(SpatialAudioMode::SurroundMatrix, None)
                .with_source_layout(SourceChannelLayout::Surround71)
                .with_downmix_to_stereo(false),
        );
        let compressor = dialogue_compressor_filter();
        assert_eq!(
            chain.stages,
            vec![
                ChainStage::CinemaDownmix,
                ChainStage::DialoguePresenceEq,
                ChainStage::CinemaRumbleControl,
                ChainStage::DialogueCompressor,
                ChainStage::Spatial,
                ChainStage::TruePeakLimiter,
            ]
        );
        let expected = [
            CINEMA_DOWNMIX_71_FILTER,
            DIALOGUE_PRESENCE_EQ_FILTER,
            CINEMA_RUMBLE_CONTROL_FILTER,
            compressor.as_str(),
            SURROUND_MATRIX_FILTER,
            TRUE_PEAK_LIMITER_FILTER,
        ]
        .join(",");
        assert_eq!(chain.af, expected);
        assert!(chain.has_limiter);
        assert_eq!(chain.stages.last(), Some(&ChainStage::TruePeakLimiter));
        assert_filter_well_formed(&chain);

        let studio = AudiophileAudioConfig::default();
        let studio_chain = compose_audio_filter_chain(
            &AudioChainRequest::new(&studio)
                .with_spatial(SpatialAudioMode::SurroundMatrix, None)
                .with_source_layout(SourceChannelLayout::Surround51)
                .with_downmix_to_stereo(false),
        );
        assert_eq!(
            studio_chain.af,
            [
                CINEMA_DOWNMIX_51_FILTER,
                SURROUND_MATRIX_FILTER,
                TRUE_PEAK_LIMITER_FILTER,
            ]
            .join(",")
        );
        assert_eq!(
            studio_chain.stages,
            vec![
                ChainStage::CinemaDownmix,
                ChainStage::Spatial,
                ChainStage::TruePeakLimiter,
            ]
        );
    }

    #[test]
    fn surround_matrix_skips_headphone_crossfeed() {
        let config = AudiophileAudioConfig::new(AudioProfile::HeadphoneStudio);
        let chain = compose_audio_filter_chain(
            &AudioChainRequest::new(&config)
                .with_spatial(SpatialAudioMode::SurroundMatrix, None)
                .with_source_layout(SourceChannelLayout::Stereo),
        );
        assert_eq!(
            chain.af,
            [SURROUND_MATRIX_FILTER, TRUE_PEAK_LIMITER_FILTER].join(",")
        );
        assert!(!chain.af.contains("bs2b"));
        assert_eq!(
            chain.stages,
            vec![ChainStage::Spatial, ChainStage::TruePeakLimiter]
        );
    }

    #[test]
    fn spatial_filter_runs_after_profile_dsp_and_before_limiter() {
        let config = AudiophileAudioConfig::new(AudioProfile::NightMode);
        let sofa = sofa_hrtf_filter(Path::new("/home/viewer/hrtf/default.sofa"));
        let chain = compose_audio_filter_chain(
            &AudioChainRequest::new(&config)
                .with_spatial(SpatialAudioMode::BinauralHrtf, Some(&sofa))
                .with_source_layout(SourceChannelLayout::Stereo),
        );
        assert_eq!(
            chain.stages,
            vec![
                ChainStage::NightSubBassRolloff,
                ChainStage::NightWarmthEq,
                ChainStage::NightLoudnessNormalizer,
                ChainStage::Spatial,
                ChainStage::TruePeakLimiter,
            ]
        );
        assert_in_order(
            &chain.af,
            &[
                NIGHT_SUBBASS_ROLLOFF_FILTER,
                NIGHT_WARMTH_EQ_FILTER,
                NIGHT_DYNAUDNORM_FILTER,
                sofa.as_str(),
                TRUE_PEAK_LIMITER_FILTER,
            ],
        );
    }

    #[test]
    fn bitstream_passthrough_bypasses_every_dsp_stage() {
        for profile in AudioProfile::ALL {
            let config = AudiophileAudioConfig::new(profile)
                .with_bitstream_passthrough(true)
                .with_true_peak_limiter(true);
            let chain = compose_audio_filter_chain(
                &AudioChainRequest::new(&config)
                    .with_base_af("scaletempo2")
                    .with_volume_percent(MAX_VOLUME_PERCENT)
                    .with_source_layout(SourceChannelLayout::Surround71)
                    .with_speed(1.5)
                    .with_spatial(SpatialAudioMode::SurroundMatrix, None),
            );
            assert!(chain.bypassed, "profile {profile:?}");
            assert_eq!(chain.bypass_reason, Some(ChainBypass::BitstreamPassthrough));
            assert_eq!(chain.af, "scaletempo2");
            assert_eq!(chain.stages, vec![ChainStage::Base]);
            assert!(!chain.has_limiter);
            assert!(!chain.has_cinema_downmix);
            assert_eq!(chain.profile, profile);
        }

        let empty = compose_audio_filter_chain(&AudioChainRequest::new(
            &AudiophileAudioConfig::default().with_bitstream_passthrough(true),
        ));
        assert!(empty.bypassed);
        assert_eq!(empty.bypass_reason, Some(ChainBypass::BitstreamPassthrough));
        assert!(empty.is_empty());
        assert!(empty.stages.is_empty());
        assert_eq!(
            ChainBypass::BitstreamPassthrough.label(),
            "bitstream-passthrough"
        );
    }

    #[test]
    fn omniphony_decoder_bypasses_dsp_and_preserves_base_af() {
        let config = AudiophileAudioConfig::new(AudioProfile::CinemaClarity);
        let base = "lavfi=[equalizer=f=100:t=q:w=1:g=1]";
        let chain = compose_audio_filter_chain(
            &AudioChainRequest::new(&config)
                .with_base_af(base)
                .with_spatial(SpatialAudioMode::OmniphonySpatial, None)
                .with_source_layout(SourceChannelLayout::Surround71)
                .with_volume_percent(150.0),
        );
        assert!(chain.bypassed);
        assert_eq!(chain.bypass_reason, Some(ChainBypass::OmniphonyDecoder));
        assert_eq!(chain.af, base);
        assert_eq!(chain.stages, vec![ChainStage::Base]);
        assert!(!chain.has_limiter);
        assert!(!chain.has_cinema_downmix);
        assert_eq!(ChainBypass::OmniphonyDecoder.label(), "omniphony-decoder");
    }

    #[test]
    fn base_af_is_sanitized_and_never_duplicated() {
        let config = AudiophileAudioConfig::new(AudioProfile::CinemaClarity);
        let base = format!(
            " equalizer=f=100:t=q:w=1:g=1 ,\r\n {},  ",
            DIALOGUE_PRESENCE_EQ_FILTER
        );
        let chain =
            compose_audio_filter_chain(&AudioChainRequest::new(&config).with_base_af(&base));
        let compressor = dialogue_compressor_filter();
        assert_filter_well_formed(&chain);
        assert_eq!(
            chain.af.matches("equalizer=f=3000:t=q:w=1.1:g=1.8").count(),
            1
        );
        assert_eq!(chain.af.matches("alimiter").count(), 1);
        assert_eq!(
            chain.af,
            [
                "equalizer=f=100:t=q:w=1:g=1",
                DIALOGUE_PRESENCE_EQ_FILTER,
                CINEMA_RUMBLE_CONTROL_FILTER,
                compressor.as_str(),
                TRUE_PEAK_LIMITER_FILTER,
            ]
            .join(",")
        );
        assert!(chain.has_limiter);
        assert_eq!(chain.stages.first(), Some(&ChainStage::Base));
        assert!(!chain.stages.contains(&ChainStage::DialoguePresenceEq));
        assert_eq!(chain.stages.last(), Some(&ChainStage::TruePeakLimiter));
        assert!(chain.stages.contains(&ChainStage::CinemaRumbleControl));
        assert!(chain.stages.contains(&ChainStage::DialogueCompressor));

        let studio = AudiophileAudioConfig::default();
        let deduped_limiter = compose_audio_filter_chain(
            &AudioChainRequest::new(&studio).with_base_af(TRUE_PEAK_LIMITER_FILTER),
        );
        assert_eq!(deduped_limiter.af, TRUE_PEAK_LIMITER_FILTER);
        assert_eq!(deduped_limiter.af.matches("alimiter").count(), 1);
        assert!(deduped_limiter.has_limiter);
        assert_eq!(deduped_limiter.stages, vec![ChainStage::Base]);

        // A different user-authored limiter in base_af is never stacked with ours.
        let user_limiter = "lavfi=[alimiter=limit=0.95:attack=5:release=50:level=disabled]";
        let preserved =
            compose_audio_filter_chain(&AudioChainRequest::new(&studio).with_base_af(user_limiter));
        assert_eq!(preserved.af, user_limiter);
        assert!(preserved.has_limiter);
        assert_eq!(preserved.stages, vec![ChainStage::Base]);
    }

    #[test]
    fn speed_changes_splice_scaletempo2_only_when_needed() {
        let config = AudiophileAudioConfig::new(AudioProfile::CinemaClarity);
        let compressor = dialogue_compressor_filter();

        let normal = compose_audio_filter_chain(&AudioChainRequest::new(&config).with_speed(1.0));
        assert!(!normal.has_tempo);
        assert!(!normal.af.contains("scaletempo2"));

        let fast = compose_audio_filter_chain(&AudioChainRequest::new(&config).with_speed(1.5));
        assert!(fast.has_tempo);
        // scaletempo2 is last so no lavfi filter runs after the speed changer.
        assert_eq!(
            fast.stages,
            vec![
                ChainStage::DialoguePresenceEq,
                ChainStage::CinemaRumbleControl,
                ChainStage::DialogueCompressor,
                ChainStage::TruePeakLimiter,
                ChainStage::TempoPitch,
            ]
        );
        assert_in_order(
            &fast.af,
            &[
                DIALOGUE_PRESENCE_EQ_FILTER,
                compressor.as_str(),
                TRUE_PEAK_LIMITER_FILTER,
                SCALETEMPO2_FILTER,
            ],
        );
        assert!(fast.af.ends_with(SCALETEMPO2_FILTER));
        assert_filter_well_formed(&fast);

        let slow = compose_audio_filter_chain(&AudioChainRequest::new(&config).with_speed(0.5));
        assert!(slow.has_tempo);
        assert!(slow.af.contains(SCALETEMPO2_FILTER));

        let nan = compose_audio_filter_chain(&AudioChainRequest::new(&config).with_speed(f64::NAN));
        assert!(!nan.has_tempo);
        assert_eq!(speed_tempo_filter(1.0), None);
        assert_eq!(speed_tempo_filter(1.000_000_1), None);
        assert_eq!(speed_tempo_filter(1.000_1), Some(SCALETEMPO2_FILTER));
        assert_eq!(speed_tempo_filter(0.25), Some(SCALETEMPO2_FILTER));
        assert_eq!(speed_tempo_filter(4.0), Some(SCALETEMPO2_FILTER));
        assert_eq!(speed_tempo_filter(f64::NAN), None);
    }

    #[test]
    fn base_tempo_filter_is_not_overridden() {
        let config = AudiophileAudioConfig::new(AudioProfile::HeadphoneStudio);
        for base in [
            "scaletempo",
            "scaletempo2",
            "rubberband",
            "@tempo:scaletempo2=search-interval=30",
            "lavfi-tempo=atempo",
            "lavfi=[atempo=1.2]",
        ] {
            let chain = compose_audio_filter_chain(
                &AudioChainRequest::new(&config)
                    .with_base_af(base)
                    .with_speed(1.5),
            );
            assert!(
                chain.has_tempo,
                "base `{base}` should count as tempo filter"
            );
            assert!(
                !chain.af.contains(SCALETEMPO2_FILTER),
                "base `{base}` must not be overridden: {}",
                chain.af
            );
            assert!(!chain.stages.contains(&ChainStage::TempoPitch));
        }

        let lavfi_without_tempo = compose_audio_filter_chain(
            &AudioChainRequest::new(&config)
                .with_base_af("lavfi=[equalizer=f=100:t=q:w=1:g=1]")
                .with_speed(1.5),
        );
        assert!(lavfi_without_tempo.af.contains(SCALETEMPO2_FILTER));
        assert!(lavfi_without_tempo.stages.contains(&ChainStage::TempoPitch));
    }

    #[test]
    fn lavfi_escaping_matches_actor_conventions() {
        assert_eq!(
            escape_lavfi_value(r"C:\HRTF\default.sofa"),
            r"C\:\\HRTF\\default.sofa"
        );
        assert_eq!(escape_lavfi_value("a:b'c"), r"a\:b\'c");
        let filter = sofa_hrtf_filter(Path::new(r"C:\HRTF\default.sofa"));
        assert_eq!(
            filter,
            r"lavfi=[sofalizer=sofa='C\:\\HRTF\\default.sofa':type=freq:normalize=1]"
        );
        let chain = compose_audio_filter_chain(
            &AudioChainRequest::new(&AudiophileAudioConfig::new(AudioProfile::HeadphoneStudio))
                .with_spatial(SpatialAudioMode::BinauralHrtf, Some(&filter))
                .with_source_layout(SourceChannelLayout::Surround71),
        );
        assert_filter_well_formed(&chain);
    }

    #[test]
    fn filter_list_splitter_respects_lavfi_brackets() {
        assert_eq!(
            split_filter_list(
                "scaletempo, lavfi=[pan=stereo|c0=c0|c1=c0,equalizer=f=1] ,, alimiter"
            ),
            vec![
                "scaletempo",
                "lavfi=[pan=stereo|c0=c0|c1=c0,equalizer=f=1]",
                "alimiter",
            ]
        );
        assert!(split_filter_list("  , , ").is_empty());
        assert_eq!(split_filter_list("").len(), 0);
        assert_eq!(
            sanitize_base_filters("a,\n b\r\n,c"),
            vec!["a".to_owned(), "b".to_owned(), "c".to_owned()]
        );
    }

    #[test]
    fn all_emitted_filter_parameters_are_within_ffmpeg_ranges() {
        // alimiter
        let limit = param_f64(TRUE_PEAK_LIMITER_FILTER, "limit");
        let attack = param_f64(TRUE_PEAK_LIMITER_FILTER, "attack");
        let release = param_f64(TRUE_PEAK_LIMITER_FILTER, "release");
        assert!((0.0625..=1.0).contains(&limit));
        assert!((limit - LIMITER_CEILING).abs() < f64::EPSILON);
        assert!((0.1..=80.0).contains(&attack));
        assert!((1.0..=8000.0).contains(&release));
        assert_eq!(param(TRUE_PEAK_LIMITER_FILTER, "level"), "disabled");

        // acompressor
        let compressor = dialogue_compressor_filter();
        let threshold = param_f64(&compressor, "threshold");
        let ratio = param_f64(&compressor, "ratio");
        let c_attack = param_f64(&compressor, "attack");
        let c_release = param_f64(&compressor, "release");
        let makeup = param_f64(&compressor, "makeup");
        let knee = param_f64(&compressor, "knee");
        assert!((0.000_976_563..=1.0).contains(&threshold));
        assert!((1.0..=20.0).contains(&ratio));
        assert!((0.01..=2000.0).contains(&c_attack));
        assert!((0.01..=9000.0).contains(&c_release));
        assert!((1.0..=64.0).contains(&makeup));
        assert!((1.0..=8.0).contains(&knee));

        // dynaudnorm
        let frame = param_f64(NIGHT_DYNAUDNORM_FILTER, "f");
        let gauss = param_f64(NIGHT_DYNAUDNORM_FILTER, "g");
        let peak = param_f64(NIGHT_DYNAUDNORM_FILTER, "p");
        let maxgain = param_f64(NIGHT_DYNAUDNORM_FILTER, "m");
        let targetrms = param_f64(NIGHT_DYNAUDNORM_FILTER, "r");
        assert!((10.0..=8000.0).contains(&frame));
        assert!((3.0..=301.0).contains(&gauss));
        assert_eq!(gauss % 2.0, 1.0, "dynaudnorm gausssize must be odd");
        assert!((0.0..=1.0).contains(&peak));
        assert!((1.0..=100.0).contains(&maxgain));
        assert!((0.0..=1.0).contains(&targetrms));
        assert_eq!(param(NIGHT_DYNAUDNORM_FILTER, "n"), "1");
        assert_eq!(param(NIGHT_DYNAUDNORM_FILTER, "c"), "1");

        // equalizer / lowshelf / highpass
        let eq_freq = param_f64(DIALOGUE_PRESENCE_EQ_FILTER, "f");
        let eq_gain = param_f64(DIALOGUE_PRESENCE_EQ_FILTER, "g");
        let eq_q = param_f64(DIALOGUE_PRESENCE_EQ_FILTER, "w");
        assert!((0.0..=999_999.0).contains(&eq_freq));
        assert!((-900.0..=900.0).contains(&eq_gain));
        assert!((0.5..=2.0).contains(&eq_q));
        assert_eq!(param(DIALOGUE_PRESENCE_EQ_FILTER, "t"), "q");
        assert!((eq_freq - 3000.0).abs() < f64::EPSILON);

        let shelf_freq = param_f64(CINEMA_RUMBLE_CONTROL_FILTER, "f");
        let shelf_gain = param_f64(CINEMA_RUMBLE_CONTROL_FILTER, "g");
        assert!((0.0..=999_999.0).contains(&shelf_freq));
        assert!((-12.0..=0.0).contains(&shelf_gain));
        assert_eq!(param(CINEMA_RUMBLE_CONTROL_FILTER, "t"), "q");

        let hp_freq = param_f64(NIGHT_SUBBASS_ROLLOFF_FILTER, "f");
        assert!((20.0..=20_000.0).contains(&hp_freq));
        let warmth = NIGHT_WARMTH_EQ_FILTER;
        assert!((0.0..=900.0).contains(&param_f64(warmth, "g")));
        assert!(warmth.contains("equalizer=f=200:t=q:w=0.8:g=1.2"));
        assert!(warmth.contains("equalizer=f=3000:t=q:w=1.1:g=1.0"));

        // crossfeed (range 0..=1 for strength, range, slope, level_in, level_out)
        for key in ["strength", "range", "slope", "level_in", "level_out"] {
            let value = param_f64(HEADPHONE_CROSSFEED_FILTER, key);
            assert!((0.0..=1.0).contains(&value), "crossfeed {key}={value}");
        }
        assert!(HEADPHONE_BS2B_FILTER.contains("profile=jmeier"));
    }

    #[test]
    fn db_to_linear_reference_points() {
        assert!((db_to_linear(0.0) - 1.0).abs() < 1e-12);
        assert!((db_to_linear(6.0) - 1.995_262).abs() < 1e-5);
        assert!((db_to_linear(-6.0) - 0.501_187).abs() < 1e-5);
        assert!((db_to_linear(2.0) - 1.258_925).abs() < 1e-5);
        assert!((db_to_linear(-18.0) - 0.125_892).abs() < 1e-5);
        assert!((db_to_linear(20.0) - 10.0).abs() < 1e-9);
    }

    #[test]
    fn composition_is_deterministic_and_well_formed() {
        let config = AudiophileAudioConfig::new(AudioProfile::NightMode);
        let sofa = sofa_hrtf_filter(Path::new("/opt/hrtf/studio.sofa"));
        let request = AudioChainRequest::new(&config)
            .with_base_af("lavfi=[equalizer=f=80:t=q:w=1:g=1.5],scaletempo2")
            .with_volume_percent(120.0)
            .with_source_layout(SourceChannelLayout::Surround51)
            .with_spatial(SpatialAudioMode::BinauralHrtf, Some(&sofa))
            .with_speed(1.25);
        let first = compose_audio_filter_chain(&request);
        let second = compose_audio_filter_chain(&request);
        assert_eq!(first, second);
        assert_filter_well_formed(&first);
        // `base_af` already carries `scaletempo2`, so no duplicate tempo stage is spliced.
        assert_eq!(
            first.stages,
            vec![
                ChainStage::Base,
                ChainStage::NightSubBassRolloff,
                ChainStage::NightWarmthEq,
                ChainStage::NightLoudnessNormalizer,
                ChainStage::Spatial,
                ChainStage::TruePeakLimiter,
            ]
        );
        assert!(first.has_limiter);
        assert!(first.has_tempo);
        assert_eq!(first.af.matches("scaletempo2").count(), 1);
        // Binaural spatialization consumes the native 5.1 layout directly.
        assert!(!first.has_cinema_downmix);
        assert!(
            first
                .af
                .starts_with("lavfi=[equalizer=f=80:t=q:w=1:g=1.5],scaletempo2,")
        );
        assert!(first.af.ends_with(TRUE_PEAK_LIMITER_FILTER));
        let mut labels = std::collections::BTreeSet::new();
        for stage in [
            ChainStage::Base,
            ChainStage::CinemaDownmix,
            ChainStage::DialoguePresenceEq,
            ChainStage::CinemaRumbleControl,
            ChainStage::DialogueCompressor,
            ChainStage::NightSubBassRolloff,
            ChainStage::NightWarmthEq,
            ChainStage::NightLoudnessNormalizer,
            ChainStage::HeadphoneCrossfeed,
            ChainStage::Spatial,
            ChainStage::TempoPitch,
            ChainStage::TruePeakLimiter,
        ] {
            assert!(
                labels.insert(stage.label()),
                "duplicate label {}",
                stage.label()
            );
            assert!(!stage.label().is_empty());
        }
    }

    #[test]
    fn audio_channels_for_spatial_mode_matches_runtime_contract() {
        assert_eq!(
            audio_channels_for_spatial_mode(SpatialAudioMode::Disabled, "auto-safe"),
            "auto-safe"
        );
        assert_eq!(
            audio_channels_for_spatial_mode(SpatialAudioMode::OmniphonySpatial, "auto-safe"),
            "auto-safe"
        );
        assert_eq!(
            audio_channels_for_spatial_mode(SpatialAudioMode::BinauralHrtf, "auto-safe"),
            "auto"
        );
        assert_eq!(
            audio_channels_for_spatial_mode(SpatialAudioMode::SurroundMatrix, "auto-safe"),
            "7.1"
        );
    }

    #[test]
    fn binaural_without_filter_degrades_to_profile_chain() {
        let config = AudiophileAudioConfig::new(AudioProfile::HeadphoneStudio);
        let chain = compose_audio_filter_chain(
            &AudioChainRequest::new(&config)
                .with_spatial(SpatialAudioMode::BinauralHrtf, None)
                .with_source_layout(SourceChannelLayout::Stereo),
        );
        assert_eq!(
            chain.af,
            [
                CrossfeedEngine::platform_default().filter(),
                TRUE_PEAK_LIMITER_FILTER,
            ]
            .join(",")
        );
        assert!(!chain.stages.contains(&ChainStage::Spatial));

        let surround_defaulted = compose_audio_filter_chain(
            &AudioChainRequest::new(&config)
                .with_spatial(SpatialAudioMode::SurroundMatrix, Some("   ")),
        );
        assert_eq!(
            surround_defaulted.af,
            [SURROUND_MATRIX_FILTER, TRUE_PEAK_LIMITER_FILTER].join(",")
        );
    }

    #[test]
    fn option_helper_builds_options() {
        let option = AudioOption::new("audio-format", "float");
        assert_eq!(option.name, "audio-format");
        assert_eq!(option.value, "float");
        let config = AudiophileAudioConfig::new(AudioProfile::NightMode);
        assert_eq!(config.profile, AudioProfile::NightMode);
        assert!(config.true_peak_limiter);
        assert!(!config.wasapi_exclusive);
        assert!(!config.bitstream_passthrough);
    }
}
