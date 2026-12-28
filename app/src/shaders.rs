use std::path::Path;

use anyhow::{Context, Result};
use playback_mpv::VideoShaderUnsupportedReason;
use tracing::{info, warn};

pub const SHADER_PRESET_COUNT: usize = 10;

const MODE_A_PATHS: &[&str] = &[
    "~~/shaders/Anime4K_Clamp_Highlights.glsl",
    "~~/shaders/Anime4K_Restore_CNN_VL.glsl",
    "~~/shaders/Anime4K_Upscale_CNN_x2_VL.glsl",
    "~~/shaders/Anime4K_AutoDownscalePre_x2.glsl",
    "~~/shaders/Anime4K_AutoDownscalePre_x4.glsl",
    "~~/shaders/Anime4K_Upscale_CNN_x2_M.glsl",
];
const MODE_B_PATHS: &[&str] = &[
    "~~/shaders/Anime4K_Clamp_Highlights.glsl",
    "~~/shaders/Anime4K_Restore_CNN_Soft_VL.glsl",
    "~~/shaders/Anime4K_Upscale_CNN_x2_VL.glsl",
    "~~/shaders/Anime4K_AutoDownscalePre_x2.glsl",
    "~~/shaders/Anime4K_AutoDownscalePre_x4.glsl",
    "~~/shaders/Anime4K_Upscale_CNN_x2_M.glsl",
];
const MODE_C_PATHS: &[&str] = &[
    "~~/shaders/Anime4K_Clamp_Highlights.glsl",
    "~~/shaders/Anime4K_Upscale_Denoise_CNN_x2_VL.glsl",
    "~~/shaders/Anime4K_AutoDownscalePre_x2.glsl",
    "~~/shaders/Anime4K_AutoDownscalePre_x4.glsl",
    "~~/shaders/Anime4K_Upscale_CNN_x2_M.glsl",
];
const MODE_AA_PATHS: &[&str] = &[
    "~~/shaders/Anime4K_Clamp_Highlights.glsl",
    "~~/shaders/Anime4K_Restore_CNN_VL.glsl",
    "~~/shaders/Anime4K_Upscale_CNN_x2_VL.glsl",
    "~~/shaders/Anime4K_Restore_CNN_M.glsl",
    "~~/shaders/Anime4K_AutoDownscalePre_x2.glsl",
    "~~/shaders/Anime4K_AutoDownscalePre_x4.glsl",
    "~~/shaders/Anime4K_Upscale_CNN_x2_M.glsl",
];
const MODE_BB_PATHS: &[&str] = &[
    "~~/shaders/Anime4K_Clamp_Highlights.glsl",
    "~~/shaders/Anime4K_Restore_CNN_Soft_VL.glsl",
    "~~/shaders/Anime4K_Upscale_CNN_x2_VL.glsl",
    "~~/shaders/Anime4K_AutoDownscalePre_x2.glsl",
    "~~/shaders/Anime4K_AutoDownscalePre_x4.glsl",
    "~~/shaders/Anime4K_Restore_CNN_Soft_M.glsl",
    "~~/shaders/Anime4K_Upscale_CNN_x2_M.glsl",
];
const MODE_CA_PATHS: &[&str] = &[
    "~~/shaders/Anime4K_Clamp_Highlights.glsl",
    "~~/shaders/Anime4K_Upscale_Denoise_CNN_x2_VL.glsl",
    "~~/shaders/Anime4K_AutoDownscalePre_x2.glsl",
    "~~/shaders/Anime4K_AutoDownscalePre_x4.glsl",
    "~~/shaders/Anime4K_Restore_CNN_M.glsl",
    "~~/shaders/Anime4K_Upscale_CNN_x2_M.glsl",
];
const FSR_PATHS: &[&str] = &["~~/shaders/FSR.glsl"];

const MODE_A_FILES: &[&str] = &[
    "Anime4K_Clamp_Highlights.glsl",
    "Anime4K_Restore_CNN_VL.glsl",
    "Anime4K_Upscale_CNN_x2_VL.glsl",
    "Anime4K_AutoDownscalePre_x2.glsl",
    "Anime4K_AutoDownscalePre_x4.glsl",
    "Anime4K_Upscale_CNN_x2_M.glsl",
];
const MODE_B_FILES: &[&str] = &[
    "Anime4K_Clamp_Highlights.glsl",
    "Anime4K_Restore_CNN_Soft_VL.glsl",
    "Anime4K_Upscale_CNN_x2_VL.glsl",
    "Anime4K_AutoDownscalePre_x2.glsl",
    "Anime4K_AutoDownscalePre_x4.glsl",
    "Anime4K_Upscale_CNN_x2_M.glsl",
];
const MODE_C_FILES: &[&str] = &[
    "Anime4K_Clamp_Highlights.glsl",
    "Anime4K_Upscale_Denoise_CNN_x2_VL.glsl",
    "Anime4K_AutoDownscalePre_x2.glsl",
    "Anime4K_AutoDownscalePre_x4.glsl",
    "Anime4K_Upscale_CNN_x2_M.glsl",
];
const MODE_AA_FILES: &[&str] = &[
    "Anime4K_Clamp_Highlights.glsl",
    "Anime4K_Restore_CNN_VL.glsl",
    "Anime4K_Upscale_CNN_x2_VL.glsl",
    "Anime4K_Restore_CNN_M.glsl",
    "Anime4K_AutoDownscalePre_x2.glsl",
    "Anime4K_AutoDownscalePre_x4.glsl",
    "Anime4K_Upscale_CNN_x2_M.glsl",
];
const MODE_BB_FILES: &[&str] = &[
    "Anime4K_Clamp_Highlights.glsl",
    "Anime4K_Restore_CNN_Soft_VL.glsl",
    "Anime4K_Upscale_CNN_x2_VL.glsl",
    "Anime4K_AutoDownscalePre_x2.glsl",
    "Anime4K_AutoDownscalePre_x4.glsl",
    "Anime4K_Restore_CNN_Soft_M.glsl",
    "Anime4K_Upscale_CNN_x2_M.glsl",
];
const MODE_CA_FILES: &[&str] = &[
    "Anime4K_Clamp_Highlights.glsl",
    "Anime4K_Upscale_Denoise_CNN_x2_VL.glsl",
    "Anime4K_AutoDownscalePre_x2.glsl",
    "Anime4K_AutoDownscalePre_x4.glsl",
    "Anime4K_Restore_CNN_M.glsl",
    "Anime4K_Upscale_CNN_x2_M.glsl",
];
const FSR_FILES: &[&str] = &["FSR.glsl"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum ShaderPreset {
    #[default]
    Off = 0,
    ModeA = 1,
    ModeB = 2,
    ModeC = 3,
    ModeAA = 4,
    ModeBB = 5,
    ModeCA = 6,
    Fsr = 7,
    CinemaClarity = 8,
    CinemaSharpChroma = 9,
}

impl ShaderPreset {
    pub const ALL: [Self; SHADER_PRESET_COUNT] = [
        Self::Off,
        Self::ModeA,
        Self::ModeB,
        Self::ModeC,
        Self::ModeAA,
        Self::ModeBB,
        Self::ModeCA,
        Self::Fsr,
        Self::CinemaClarity,
        Self::CinemaSharpChroma,
    ];

    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::ModeA => "Anime4K Mode A",
            Self::ModeB => "Anime4K Mode B",
            Self::ModeC => "Anime4K Mode C",
            Self::ModeAA => "Anime4K Mode A+A",
            Self::ModeBB => "Anime4K Mode B+B",
            Self::ModeCA => "Anime4K Mode C+A",
            Self::Fsr => "AMD FSR 1.0",
            Self::CinemaClarity => "Cinema Clarity (CAS)",
            Self::CinemaSharpChroma => "Cinema Sharp Chroma",
        }
    }

    /// MPV shader paths using `~~/`, which resolves relative to `config-dir`.
    pub const fn paths(self) -> &'static [&'static str] {
        match self {
            Self::Off => &[],
            Self::ModeA => MODE_A_PATHS,
            Self::ModeB => MODE_B_PATHS,
            Self::ModeC => MODE_C_PATHS,
            Self::ModeAA => MODE_AA_PATHS,
            Self::ModeBB => MODE_BB_PATHS,
            Self::ModeCA => MODE_CA_PATHS,
            Self::Fsr => FSR_PATHS,
            Self::CinemaClarity => CINEMA_CLARITY_PATHS,
            Self::CinemaSharpChroma => CINEMA_SHARP_CHROMA_PATHS,
        }
    }

    /// Files that must all exist before this preset can be selected.
    pub const fn required_files(self) -> &'static [&'static str] {
        match self {
            Self::Off => &[],
            Self::ModeA => MODE_A_FILES,
            Self::ModeB => MODE_B_FILES,
            Self::ModeC => MODE_C_FILES,
            Self::ModeAA => MODE_AA_FILES,
            Self::ModeBB => MODE_BB_FILES,
            Self::ModeCA => MODE_CA_FILES,
            Self::Fsr => FSR_FILES,
            Self::CinemaClarity => CINEMA_CLARITY_FILES,
            Self::CinemaSharpChroma => CINEMA_SHARP_CHROMA_FILES,
        }
    }

    pub fn is_ready(self, shaders_dir: &Path) -> bool {
        self.required_files()
            .iter()
            .all(|file| shaders_dir.join(file).is_file())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidShaderPreset(pub i32);

impl TryFrom<u8> for ShaderPreset {
    type Error = InvalidShaderPreset;

    fn try_from(value: u8) -> std::result::Result<Self, Self::Error> {
        Self::try_from(i32::from(value))
    }
}

impl TryFrom<i32> for ShaderPreset {
    type Error = InvalidShaderPreset;

    fn try_from(value: i32) -> std::result::Result<Self, Self::Error> {
        Self::ALL
            .get(value as usize)
            .copied()
            .ok_or(InvalidShaderPreset(value))
    }
}

pub fn preset_from_config(value: u8) -> ShaderPreset {
    ShaderPreset::try_from(value).unwrap_or_else(|InvalidShaderPreset(value)| {
        warn!(value, "invalid stored shader preset; falling back to Off");
        ShaderPreset::Off
    })
}

pub fn preset_from_ui(value: i32) -> ShaderPreset {
    ShaderPreset::try_from(value).unwrap_or_else(|InvalidShaderPreset(value)| {
        warn!(
            value,
            "invalid shader preset selected by UI; falling back to Off"
        );
        ShaderPreset::Off
    })
}

pub fn preset_readiness(shaders_dir: &Path) -> [bool; SHADER_PRESET_COUNT] {
    std::array::from_fn(|index| ShaderPreset::ALL[index].is_ready(shaders_dir))
}

pub fn all_anime4k_presets_ready(shaders_dir: &Path) -> bool {
    anime4k_presets_ready(&preset_readiness(shaders_dir))
}

pub fn anime4k_presets_ready(readiness: &[bool; SHADER_PRESET_COUNT]) -> bool {
    readiness[ShaderPreset::ModeA.index()..ShaderPreset::Fsr.index()]
        .iter()
        .all(|ready| *ready)
}

// ---------------------------------------------------------------------------
// Bundled cinema shaders (FSR 1.0 / CAS 1.2 / ChromaSharpen)
// ---------------------------------------------------------------------------

/// File name of the bundled AMD FidelityFX Super Resolution shader.
pub const FSR_SHADER_FILE: &str = "FSR.glsl";
/// File name of the bundled AMD FidelityFX Contrast Adaptive Sharpening shader.
pub const CAS_SHADER_FILE: &str = "CAS.glsl";
/// File name of the bundled luma-guided chroma refinement shader.
pub const CHROMA_SHARPEN_SHADER_FILE: &str = "ChromaSharpen.glsl";

/// Prefix of the version marker line embedded in every RustyStreams-managed
/// shader. Files carrying an older marker are upgraded automatically.
pub const RUSTYSTREAMS_SHADER_MARKER_PREFIX: &str = "// RUSTYSTREAMS_SHADER_VERSION:";

/// Version marker of the current bundled `FSR.glsl` (real AMD FSR 1.0 EASU + RCAS).
pub const FSR_SHADER_VERSION_MARKER: &str = "// RUSTYSTREAMS_SHADER_VERSION: fsr1-easu-rcas-v2";
/// Version marker of the current bundled `CAS.glsl` (AMD CAS 1.2).
pub const CAS_SHADER_VERSION_MARKER: &str = "// RUSTYSTREAMS_SHADER_VERSION: cas12-rgb-v3";
/// Version marker of the current bundled `ChromaSharpen.glsl`.
pub const CHROMA_SHARPEN_SHADER_VERSION_MARKER: &str =
    "// RUSTYSTREAMS_SHADER_VERSION: chroma-edge-v1";

const CINEMA_CLARITY_PATHS: &[&str] = &["~~/shaders/CAS.glsl"];
const CINEMA_CLARITY_FILES: &[&str] = &["CAS.glsl"];
const CINEMA_SHARP_CHROMA_PATHS: &[&str] =
    &["~~/shaders/ChromaSharpen.glsl", "~~/shaders/CAS.glsl"];
const CINEMA_SHARP_CHROMA_FILES: &[&str] = &["ChromaSharpen.glsl", "CAS.glsl"];

/// Number of built-in cinema shader presets.
///
/// Kept separate from [`SHADER_PRESET_COUNT`] (still 8) so persisted
/// `active_shader_preset` indices 0..=7 and the existing Slint UI bindings stay
/// backwards compatible.
#[allow(dead_code)]
pub const CINEMA_SHADER_PRESET_COUNT: usize = 3;

/// Built-in cinema GLSL presets that require no download.
///
/// [`ShaderPreset`] indices stay untouched for backwards compatibility; wire
/// these presets into the UI / mpv_integration with
/// [`CinemaShaderPreset::paths`] (see `worker3_video_report.md`).
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum CinemaShaderPreset {
    #[default]
    Off = 0,
    /// Real AMD FidelityFX Contrast Adaptive Sharpening 1.2 on the final
    /// OUTPUT stage (`CAS.glsl`).
    CinemaClarity = 1,
    /// Luma-guided edge-aware chroma refinement (`ChromaSharpen.glsl`) plus
    /// CAS 1.2 (`CAS.glsl`).
    CinemaSharpChroma = 2,
}

#[allow(dead_code)]
impl CinemaShaderPreset {
    pub const ALL: [Self; CINEMA_SHADER_PRESET_COUNT] =
        [Self::Off, Self::CinemaClarity, Self::CinemaSharpChroma];

    pub const fn index(self) -> usize {
        self as usize
    }

    /// Canonical configuration token.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::CinemaClarity => "cinema-clarity",
            Self::CinemaSharpChroma => "cinema-sharp-chroma",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::CinemaClarity => "Cinema Clarity (CAS)",
            Self::CinemaSharpChroma => "Cinema Clarity + Sharp Chroma",
        }
    }

    /// MPV shader paths using `~~/`, resolved relative to `config-dir`.
    pub const fn paths(self) -> &'static [&'static str] {
        match self {
            Self::Off => &[],
            Self::CinemaClarity => CINEMA_CLARITY_PATHS,
            Self::CinemaSharpChroma => CINEMA_SHARP_CHROMA_PATHS,
        }
    }

    /// Files that must all exist before this preset can be selected.
    pub const fn required_files(self) -> &'static [&'static str] {
        match self {
            Self::Off => &[],
            Self::CinemaClarity => CINEMA_CLARITY_FILES,
            Self::CinemaSharpChroma => CINEMA_SHARP_CHROMA_FILES,
        }
    }

    pub fn is_ready(self, shaders_dir: &Path) -> bool {
        self.required_files()
            .iter()
            .all(|file| shaders_dir.join(file).is_file())
    }
}

/// Error returned when an integer does not map to a [`CinemaShaderPreset`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InvalidCinemaShaderPreset(pub i32);

#[allow(dead_code)]
impl TryFrom<u8> for CinemaShaderPreset {
    type Error = InvalidCinemaShaderPreset;

    fn try_from(value: u8) -> std::result::Result<Self, Self::Error> {
        Self::try_from(i32::from(value))
    }
}

#[allow(dead_code)]
impl TryFrom<i32> for CinemaShaderPreset {
    type Error = InvalidCinemaShaderPreset;

    fn try_from(value: i32) -> std::result::Result<Self, Self::Error> {
        Self::ALL
            .get(value as usize)
            .copied()
            .ok_or(InvalidCinemaShaderPreset(value))
    }
}

#[allow(dead_code)]
pub fn cinema_preset_from_config(value: u8) -> CinemaShaderPreset {
    CinemaShaderPreset::try_from(value).unwrap_or_else(|InvalidCinemaShaderPreset(value)| {
        warn!(
            value,
            "invalid stored cinema shader preset; falling back to Off"
        );
        CinemaShaderPreset::Off
    })
}

#[allow(dead_code)]
pub fn cinema_preset_from_ui(value: i32) -> CinemaShaderPreset {
    CinemaShaderPreset::try_from(value).unwrap_or_else(|InvalidCinemaShaderPreset(value)| {
        warn!(
            value,
            "invalid cinema shader preset selected by UI; falling back to Off"
        );
        CinemaShaderPreset::Off
    })
}

#[allow(dead_code)]
pub fn cinema_preset_readiness(shaders_dir: &Path) -> [bool; CINEMA_SHADER_PRESET_COUNT] {
    std::array::from_fn(|index| CinemaShaderPreset::ALL[index].is_ready(shaders_dir))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShaderContextCapability {
    Pending,
    Supported,
    Unsupported(VideoShaderUnsupportedReason),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShaderConfigurationCommand {
    pub request_id: u64,
    pub paths: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShaderUiProjection {
    pub active_preset: ShaderPreset,
    pub availability: [bool; SHADER_PRESET_COUNT],
    pub status: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShaderUpdate {
    pub command: Option<ShaderConfigurationCommand>,
    pub projection: ShaderUiProjection,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct InFlightRequest {
    id: u64,
    preset: ShaderPreset,
}

#[derive(Debug)]
pub struct ShaderCoordinator {
    desired: ShaderPreset,
    actual: Option<ShaderPreset>,
    capability: ShaderContextCapability,
    readiness: [bool; SHADER_PRESET_COUNT],
    rejected: [bool; SHADER_PRESET_COUNT],
    in_flight: Option<InFlightRequest>,
    next_request_id: u64,
    downloading: bool,
    download_error: Option<String>,
    rejection_message: Option<String>,
}

impl ShaderCoordinator {
    pub(crate) fn with_readiness(
        desired: ShaderPreset,
        readiness: [bool; SHADER_PRESET_COUNT],
    ) -> Self {
        Self {
            desired,
            actual: None,
            capability: ShaderContextCapability::Pending,
            readiness,
            rejected: [false; SHADER_PRESET_COUNT],
            in_flight: None,
            next_request_id: 1,
            downloading: false,
            download_error: None,
            rejection_message: None,
        }
    }

    pub fn desired_preset(&self) -> ShaderPreset {
        self.desired
    }

    pub fn initial_update(&mut self) -> ShaderUpdate {
        self.reconcile()
    }

    pub fn set_context_capability(&mut self, capability: ShaderContextCapability) -> ShaderUpdate {
        self.capability = capability;
        self.actual = None;
        self.in_flight = None;
        self.rejected.fill(false);
        self.rejection_message = None;
        self.reconcile()
    }

    pub fn context_torn_down(&mut self) -> ShaderUpdate {
        self.set_context_capability(ShaderContextCapability::Pending)
    }

    pub fn set_download_state(&mut self, downloading: bool, error: Option<String>) -> ShaderUpdate {
        self.downloading = downloading;
        self.download_error = error;
        self.reconcile()
    }

    pub fn complete_download(&mut self, shaders_dir: &Path, error: Option<String>) -> ShaderUpdate {
        let readiness = preset_readiness(shaders_dir);
        if self.readiness != readiness {
            self.readiness = readiness;
            self.rejected.fill(false);
            self.rejection_message = None;
        }
        self.downloading = false;
        self.download_error = error;
        self.reconcile()
    }

    pub fn select(&mut self, preset: ShaderPreset) -> Option<ShaderUpdate> {
        if preset != ShaderPreset::Off && !self.projection().availability[preset.index()] {
            warn!(preset = ?preset, "ignored unavailable shader preset selection");
            return None;
        }
        self.desired = preset;
        self.rejection_message = None;
        Some(self.reconcile())
    }

    pub fn configured(&mut self, request_id: u64) -> Option<ShaderUpdate> {
        let request = self.in_flight.filter(|request| request.id == request_id)?;
        self.in_flight = None;
        self.actual = Some(request.preset);
        Some(self.reconcile())
    }

    pub fn rejected(&mut self, request_id: u64, message: String) -> Option<ShaderUpdate> {
        let request = self.in_flight.filter(|request| request.id == request_id)?;
        self.in_flight = None;
        self.actual = Some(ShaderPreset::Off);
        if request.preset != ShaderPreset::Off {
            self.rejected[request.preset.index()] = true;
        }
        self.rejection_message = Some(format!(
            "Could not enable {}: {message}. Playing without upscaling.",
            request.preset.display_name()
        ));
        Some(self.reconcile())
    }

    fn target_preset(&self) -> ShaderPreset {
        match self.capability {
            ShaderContextCapability::Supported
                if self.readiness[self.desired.index()] && !self.rejected[self.desired.index()] =>
            {
                self.desired
            }
            ShaderContextCapability::Pending
            | ShaderContextCapability::Supported
            | ShaderContextCapability::Unsupported(_) => ShaderPreset::Off,
        }
    }

    fn reconcile(&mut self) -> ShaderUpdate {
        let target = self.target_preset();
        let already_pending = self
            .in_flight
            .is_some_and(|request| request.preset == target);
        let command =
            if already_pending || (self.in_flight.is_none() && self.actual == Some(target)) {
                None
            } else {
                let request_id = self.next_request_id;
                self.next_request_id = self.next_request_id.wrapping_add(1).max(1);
                self.in_flight = Some(InFlightRequest {
                    id: request_id,
                    preset: target,
                });
                Some(ShaderConfigurationCommand {
                    request_id,
                    paths: target
                        .paths()
                        .iter()
                        .map(|path| (*path).to_owned())
                        .collect(),
                })
            };
        ShaderUpdate {
            command,
            projection: self.projection(),
        }
    }

    fn projection(&self) -> ShaderUiProjection {
        let mut availability = [false; SHADER_PRESET_COUNT];
        availability[ShaderPreset::Off.index()] = true;
        if self.capability == ShaderContextCapability::Supported {
            for preset in ShaderPreset::ALL.into_iter().skip(1) {
                let is_builtin = matches!(
                    preset,
                    ShaderPreset::Fsr
                        | ShaderPreset::CinemaClarity
                        | ShaderPreset::CinemaSharpChroma
                );
                let download_allows_preset = !self.downloading || is_builtin;
                availability[preset.index()] = download_allows_preset
                    && self.readiness[preset.index()]
                    && !self.rejected[preset.index()];
            }
        }

        let status = match self.capability {
            ShaderContextCapability::Pending => "Checking GPU support…".to_owned(),
            ShaderContextCapability::Unsupported(reason) => reason.to_string(),
            ShaderContextCapability::Supported => self.supported_status(),
        };
        ShaderUiProjection {
            active_preset: self.actual.unwrap_or(ShaderPreset::Off),
            availability,
            status,
        }
    }

    fn supported_status(&self) -> String {
        if let Some(message) = &self.rejection_message {
            return message.clone();
        }
        if self.downloading {
            return "Downloading Anime4K shaders… FSR remains available.".to_owned();
        }
        if let Some(error) = &self.download_error {
            return format!("Anime4K download failed: {error}. FSR remains available.");
        }
        if self.desired != ShaderPreset::Off && !self.readiness[self.desired.index()] {
            return format!(
                "{} files are not ready. Playing without upscaling.",
                self.desired.display_name()
            );
        }
        if self.in_flight.is_some() {
            return format!("Applying {}…", self.target_preset().display_name());
        }
        match self.actual.unwrap_or(ShaderPreset::Off) {
            ShaderPreset::Off => "Upscaling is off.".to_owned(),
            preset => format!("Active: {}", preset.display_name()),
        }
    }
}

pub const DEFAULT_MPV_CONF: &str = r#"# Offsets Text from the top
osd-margin-y=50
"#;

pub const DEFAULT_INPUT_CONF: &str = r#"# Optimized shaders for higher-end GPU
CTRL+1 no-osd change-list glsl-shaders clr ""; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_Clamp_Highlights.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_Restore_CNN_VL.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_Upscale_CNN_x2_VL.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_AutoDownscalePre_x2.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_AutoDownscalePre_x4.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_Upscale_CNN_x2_M.glsl"; show-text "Anime4K: Mode A (HQ)"
CTRL+2 no-osd change-list glsl-shaders clr ""; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_Clamp_Highlights.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_Restore_CNN_Soft_VL.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_Upscale_CNN_x2_VL.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_AutoDownscalePre_x2.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_AutoDownscalePre_x4.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_Upscale_CNN_x2_M.glsl"; show-text "Anime4K: Mode B (HQ)"
CTRL+3 no-osd change-list glsl-shaders clr ""; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_Clamp_Highlights.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_Upscale_Denoise_CNN_x2_VL.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_AutoDownscalePre_x2.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_AutoDownscalePre_x4.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_Upscale_CNN_x2_M.glsl"; show-text "Anime4K: Mode C (HQ)"
CTRL+4 no-osd change-list glsl-shaders clr ""; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_Clamp_Highlights.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_Restore_CNN_VL.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_Upscale_CNN_x2_VL.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_Restore_CNN_M.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_AutoDownscalePre_x2.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_AutoDownscalePre_x4.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_Upscale_CNN_x2_M.glsl"; show-text "Anime4K: Mode A+A (HQ)"
CTRL+5 no-osd change-list glsl-shaders clr ""; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_Clamp_Highlights.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_Restore_CNN_Soft_VL.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_Upscale_CNN_x2_VL.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_AutoDownscalePre_x2.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_AutoDownscalePre_x4.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_Restore_CNN_Soft_M.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_Upscale_CNN_x2_M.glsl"; show-text "Anime4K: Mode B+B (HQ)"
CTRL+6 no-osd change-list glsl-shaders clr ""; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_Clamp_Highlights.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_Upscale_Denoise_CNN_x2_VL.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_AutoDownscalePre_x2.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_AutoDownscalePre_x4.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_Restore_CNN_M.glsl"; no-osd change-list glsl-shaders append "~~/shaders/Anime4K_Upscale_CNN_x2_M.glsl"; show-text "Anime4K: Mode C+A (HQ)"
CTRL+7 no-osd change-list glsl-shaders clr ""; no-osd change-list glsl-shaders append "~~/shaders/FSR.glsl"; show-text "FSR"

CTRL+0 no-osd change-list glsl-shaders clr ""; show-text "GLSL shaders cleared"
"#;

/// Returns `true` if the directory contains at least one `.glsl` shader file.
pub fn has_glsl_files(shaders_dir: &Path) -> bool {
    std::fs::read_dir(shaders_dir).is_ok_and(|entries| {
        entries
            .filter_map(|e| e.ok())
            .any(|entry| entry.path().extension().is_some_and(|ext| ext == "glsl"))
    })
}

/// Returns `true` if the directory contains Anime4K `.glsl` shader files
/// (as opposed to only containing `FSR.glsl` or other non-Anime4K shaders).
pub fn has_anime4k_shaders(shaders_dir: &Path) -> bool {
    std::fs::read_dir(shaders_dir).is_ok_and(|entries| {
        entries.filter_map(|e| e.ok()).any(|entry| {
            entry
                .path()
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name.starts_with("Anime4K_") && name.ends_with(".glsl"))
        })
    })
}

/// Ensures Anime4K GLSL shaders and default mpv configuration exist in the config directory.
pub fn ensure_anime4k_shaders(config_dir: &Path) -> Result<()> {
    std::fs::create_dir_all(config_dir)?;

    let mpv_conf = config_dir.join("mpv.conf");
    if !mpv_conf.exists()
        && let Err(err) = std::fs::write(&mpv_conf, DEFAULT_MPV_CONF)
    {
        warn!(error = %err, "Failed to write default mpv.conf");
    }

    let input_conf = config_dir.join("input.conf");
    let needs_input_conf_update = match std::fs::read_to_string(&input_conf) {
        Ok(content) => content.contains("change-list glsl-shaders set"),
        Err(_) => true,
    };
    if needs_input_conf_update && let Err(err) = std::fs::write(&input_conf, DEFAULT_INPUT_CONF) {
        warn!(error = %err, "Failed to write default input.conf");
    }

    let shaders_dir = config_dir.join("shaders");
    if !shaders_dir.exists() {
        std::fs::create_dir_all(&shaders_dir)?;
    }

    // Fix previously broken extraction: if .glsl files are nested inside
    // shaders/shaders/ (from the zip archive structure), flatten them up.
    flatten_nested_shaders(&shaders_dir);

    // Write or upgrade the bundled cinema shaders (real FSR 1.0, CAS 1.2,
    // ChromaSharpen) so built-in presets never depend on stale stubs.
    if let Err(err) = ensure_cinema_shaders(&shaders_dir) {
        warn!(error = %err, "Failed to prepare bundled cinema shaders");
    }

    Ok(())
}

/// If the zip archive extracted a nested `shaders/` subdirectory (containing the
/// actual `.glsl` files), move them up one level and clean up junk entries.
fn flatten_nested_shaders(shaders_dir: &Path) {
    let nested = shaders_dir.join("shaders");
    if nested.is_dir() && has_glsl_files(&nested) && !has_anime4k_shaders(shaders_dir) {
        info!("Flattening nested shaders directory");
        if let Ok(entries) = std::fs::read_dir(&nested) {
            for entry in entries.filter_map(|e| e.ok()) {
                let src = entry.path();
                if src.is_file()
                    && let Some(name) = src.file_name()
                {
                    let dest = shaders_dir.join(name);
                    if let Err(err) = std::fs::rename(&src, &dest) {
                        warn!(error = %err, src = %src.display(), "Failed to move shader file");
                    }
                }
            }
        }
        let _ = std::fs::remove_dir_all(&nested);
    }

    // Clean up junk files left by the zip archive inside the shaders directory
    for junk in &["input.conf", "mpv.conf", "__MACOSX"] {
        let path = shaders_dir.join(junk);
        if path.is_file() {
            let _ = std::fs::remove_file(&path);
        } else if path.is_dir() {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

/// Bundled AMD FidelityFX Super Resolution 1.0 shader (EASU + RCAS, pure GLSL 330).
pub const FSR_SHADER_SOURCE: &str = r##"// RUSTYSTREAMS_SHADER_VERSION: fsr1-easu-rcas-v2
// ============================================================================
// AMD FidelityFX Super Resolution 1.0 (FSR 1.0) - bundled RustyStreams shader
//
//   Pass 1 - EASU (Edge-Adaptive Spatial Upsampling): 12-tap directional
//            Lanczos-like reconstruction on RGB, hooked on MAIN.
//   Pass 2 - RCAS (Robust Contrast Adaptive Sharpening): 5-tap adaptive
//            sharpener with automatic noise/film-grain protection.
//
// Algorithm (c) 2021 Advanced Micro Devices, Inc. (MIT license). Portions
// adapted from AMD's FidelityFX-FSR reference (ffx_fsr1.h EASU + RCAS).
//
// Pure GLSL 330 fragment shader: no compute shaders, no textureGather, no
// extensions. Works on desktop OpenGL 3.3+ with vo=libmpv on both the
// gpu-next (libplacebo) and classic gpu renderers.
//
// Behaviour:
//   - Runs only when upscaling: OUTPUT area > MAIN area and neither axis
//     shrinks. At native resolution or when downscaling (4K -> 1440p) the
//     shader is skipped so mpv's dscale/cscale do the work.
//   - EASU is capped at 2x per axis (4x area, AMD's recommended limit).
//     Any remaining scale-up (e.g. 720p -> 4K) is finished by mpv's own
//     `scale` kernel (spline36 / ewa_lanczossharp).
//   - RCAS is locked to EASU: it binds the FSR_EASU texture from pass 1 and
//     is skipped automatically whenever pass 1 did not run.
//   - Alpha is passed through untouched.
//
// Tunables (compile-time constants):
//   FSR_SHARPNESS    : 0.2 = AMD default, 0.0 = sharpest, 2.0 = softest.
//   FSR_RCAS_DENOISE : 1 = ease off sharpening in noisy/grainy regions.
// ============================================================================

//!HOOK MAIN
//!BIND HOOKED
//!SAVE FSR_EASU
//!DESC AMD FSR 1.0 - EASU (RGB edge-adaptive upscaling)
//!WHEN OUTPUT.w OUTPUT.h * MAIN.w MAIN.h * > OUTPUT.w MAIN.w < ! * OUTPUT.h MAIN.h < ! *
//!WIDTH OUTPUT.w OUTPUT.w MAIN.w 2 * < * MAIN.w 2 * OUTPUT.w MAIN.w 2 * > * + OUTPUT.w OUTPUT.w MAIN.w 2 * = * +
//!HEIGHT OUTPUT.h OUTPUT.h MAIN.h 2 * < * MAIN.h 2 * OUTPUT.h MAIN.h 2 * > * + OUTPUT.h OUTPUT.h MAIN.h 2 * = * +

float fsr_rcp_lo(float a) {
    return uintBitsToFloat(uint(0x7ef07ebb) - floatBitsToUint(a));
}

float fsr_rsq_lo(float a) {
    return uintBitsToFloat(uint(0x5f347d74) - (floatBitsToUint(a) >> uint(1)));
}

float fsr_luma(vec3 c) {
    // Luma times 2; only relative channel weights matter for edge analysis.
    return c.b * 0.5 + (c.r * 0.5 + c.g);
}

void fsr_easu_tap(
    inout vec3 aC,
    inout float aW,
    vec2 off,
    vec2 dir,
    vec2 len,
    float lob,
    float clp,
    vec3 c
) {
    // Rotate the tap offset into the gradient frame, then apply anisotropy.
    vec2 v = vec2(off.x * dir.x + off.y * dir.y, off.x * (-dir.y) + off.y * dir.x);
    v *= len;
    // Squared distance, limited to the adjustable window.
    float d2 = min(v.x * v.x + v.y * v.y, clp);
    // Lanczos-2-like window with a variable negative lobe.
    float wB = (2.0 / 5.0) * d2 - 1.0;
    float wA = lob * d2 - 1.0;
    wB *= wB;
    wA *= wA;
    wB = (25.0 / 16.0) * wB - (25.0 / 16.0 - 1.0);
    float w = wB * wA;
    aC += c * w;
    aW += w;
}

void fsr_easu_set(
    inout vec2 dir,
    inout float len,
    float w,
    float lA,
    float lB,
    float lC,
    float lD,
    float lE
) {
    // Direction is the '+' difference; length comes from the gradient
    // reversal ratio of both axes, shaped and weighted bilinearly.
    float dc = lD - lC;
    float cb = lC - lB;
    float lenX = fsr_rcp_lo(max(abs(dc), abs(cb)));
    float dirX = lD - lB;
    dir.x += dirX * w;
    lenX = clamp(abs(dirX) * lenX, 0.0, 1.0);
    lenX *= lenX;
    len += lenX * w;

    float ec = lE - lC;
    float ca = lC - lA;
    float lenY = fsr_rcp_lo(max(abs(ec), abs(ca)));
    float dirY = lE - lA;
    dir.y += dirY * w;
    lenY = clamp(abs(dirY) * lenY, 0.0, 1.0);
    lenY *= lenY;
    len += lenY * w;
}

vec4 hook() {
    // Position of the resolved sample mapped into source texel space.
    vec2 pp = HOOKED_pos * HOOKED_size - vec2(0.5);
    vec2 fp = floor(pp);
    pp -= fp;

    // 12-tap kernel:
    //    b c
    //  e f g h
    //  i j k l
    //    n o
    vec2 t = fp * HOOKED_pt;
    vec3 b = HOOKED_tex(t + HOOKED_pt * vec2( 0.5, -0.5)).rgb;
    vec3 c = HOOKED_tex(t + HOOKED_pt * vec2( 1.5, -0.5)).rgb;
    vec3 e = HOOKED_tex(t + HOOKED_pt * vec2(-0.5,  0.5)).rgb;
    vec3 f = HOOKED_tex(t + HOOKED_pt * vec2( 0.5,  0.5)).rgb;
    vec3 g = HOOKED_tex(t + HOOKED_pt * vec2( 1.5,  0.5)).rgb;
    vec3 h = HOOKED_tex(t + HOOKED_pt * vec2( 2.5,  0.5)).rgb;
    vec3 i = HOOKED_tex(t + HOOKED_pt * vec2(-0.5,  1.5)).rgb;
    vec3 j = HOOKED_tex(t + HOOKED_pt * vec2( 0.5,  1.5)).rgb;
    vec3 k = HOOKED_tex(t + HOOKED_pt * vec2( 1.5,  1.5)).rgb;
    vec3 l = HOOKED_tex(t + HOOKED_pt * vec2( 2.5,  1.5)).rgb;
    vec3 n = HOOKED_tex(t + HOOKED_pt * vec2( 0.5,  2.5)).rgb;
    vec3 o = HOOKED_tex(t + HOOKED_pt * vec2( 1.5,  2.5)).rgb;

    float bL = fsr_luma(b);
    float cL = fsr_luma(c);
    float eL = fsr_luma(e);
    float fL = fsr_luma(f);
    float gL = fsr_luma(g);
    float hL = fsr_luma(h);
    float iL = fsr_luma(i);
    float jL = fsr_luma(j);
    float kL = fsr_luma(k);
    float lL = fsr_luma(l);
    float nL = fsr_luma(n);
    float oL = fsr_luma(o);

    // Accumulate gradient direction and length with bilinear weights.
    vec2 dir = vec2(0.0);
    float len = 0.0;
    float wS = (1.0 - pp.x) * (1.0 - pp.y);
    float wT =        pp.x  * (1.0 - pp.y);
    float wU = (1.0 - pp.x) *        pp.y;
    float wV =        pp.x  *        pp.y;
    fsr_easu_set(dir, len, wS, bL, eL, fL, gL, jL);
    fsr_easu_set(dir, len, wT, cL, fL, gL, hL, kL);
    fsr_easu_set(dir, len, wU, fL, iL, jL, kL, nL);
    fsr_easu_set(dir, len, wV, gL, jL, kL, lL, oL);

    // Normalize the direction, cleaning up flat (near-zero) gradients.
    vec2 dir2 = dir * dir;
    float dirR = dir2.x + dir2.y;
    bool zro = dirR < (1.0 / 32768.0);
    dirR = fsr_rsq_lo(dirR);
    dirR = zro ? 1.0 : dirR;
    dir.x = zro ? 1.0 : dir.x;
    dir *= vec2(dirR);

    // Transform length from [0, 2] to [0, 1] and shape it with a square.
    len = len * 0.5;
    len *= len;

    // Stretch kernel from 1.0 along axes to sqrt(2.0) on diagonals.
    float stretch = (dir.x * dir.x + dir.y * dir.y) * fsr_rcp_lo(max(abs(dir.x), abs(dir.y)));
    vec2 len2 = vec2(1.0 + (stretch - 1.0) * len, 1.0 - 0.5 * len);
    // Shift the window from +/-sqrt(2) to slightly beyond 2.0 on edges.
    float lob = 0.5 + ((1.0 / 4.0 - 0.04) - 0.5) * len;
    float clp = fsr_rcp_lo(lob);

    // Bounds of the 4 nearest taps for de-ringing.
    vec3 min4 = min(min(f, g), min(j, k));
    vec3 max4 = max(max(f, g), max(j, k));

    vec3 aC = vec3(0.0);
    float aW = 0.0;
    fsr_easu_tap(aC, aW, vec2( 0.0, -1.0) - pp, dir, len2, lob, clp, b);
    fsr_easu_tap(aC, aW, vec2( 1.0, -1.0) - pp, dir, len2, lob, clp, c);
    fsr_easu_tap(aC, aW, vec2(-1.0,  1.0) - pp, dir, len2, lob, clp, i);
    fsr_easu_tap(aC, aW, vec2( 0.0,  1.0) - pp, dir, len2, lob, clp, j);
    fsr_easu_tap(aC, aW, vec2( 0.0,  0.0) - pp, dir, len2, lob, clp, f);
    fsr_easu_tap(aC, aW, vec2(-1.0,  0.0) - pp, dir, len2, lob, clp, e);
    fsr_easu_tap(aC, aW, vec2( 1.0,  1.0) - pp, dir, len2, lob, clp, k);
    fsr_easu_tap(aC, aW, vec2( 2.0,  1.0) - pp, dir, len2, lob, clp, l);
    fsr_easu_tap(aC, aW, vec2( 2.0,  0.0) - pp, dir, len2, lob, clp, h);
    fsr_easu_tap(aC, aW, vec2( 1.0,  0.0) - pp, dir, len2, lob, clp, g);
    fsr_easu_tap(aC, aW, vec2( 1.0,  2.0) - pp, dir, len2, lob, clp, o);
    fsr_easu_tap(aC, aW, vec2( 0.0,  2.0) - pp, dir, len2, lob, clp, n);

    // Normalize, dering against the nearest 4 taps, and clamp.
    float wsum = aW >= 0.0 ? max(aW, 1.0e-6) : min(aW, -1.0e-6);
    vec3 pix = clamp(aC / wsum, min4, max4);
    pix = clamp(pix, 0.0, 1.0);
    return vec4(pix, HOOKED_tex(HOOKED_pos).a);
}

//!HOOK MAIN
//!BIND FSR_EASU
//!DESC AMD FSR 1.0 - RCAS (robust contrast adaptive sharpening)
//!WIDTH FSR_EASU.w
//!HEIGHT FSR_EASU.h

#define FSR_SHARPNESS 0.2
#define FSR_RCAS_DENOISE 1
#define FSR_RCAS_LIMIT (0.25 - (1.0 / 16.0))

float fsr_rcp_med(float a) {
    float b = uintBitsToFloat(uint(0x7ef19fff) - floatBitsToUint(a));
    return b * (-b * a + 2.0);
}

float fsr_max5(float a, float b, float c, float d, float e) {
    return max(max(max(a, b), max(c, d)), e);
}

float fsr_min5(float a, float b, float c, float d, float e) {
    return min(min(min(a, b), min(c, d)), e);
}

vec4 hook() {
    // Minimal 3x3 neighborhood around the center tap:
    //    b
    //  d e f
    //    h
    vec4 center = FSR_EASU_tex(FSR_EASU_pos);
    vec3 b = FSR_EASU_texOff(vec2( 0.0, -1.0)).rgb;
    vec3 d = FSR_EASU_texOff(vec2(-1.0,  0.0)).rgb;
    vec3 e = center.rgb;
    vec3 f = FSR_EASU_texOff(vec2( 1.0,  0.0)).rgb;
    vec3 h = FSR_EASU_texOff(vec2( 0.0,  1.0)).rgb;

    // Luma times 2 for noise detection.
    float bL = b.b * 0.5 + (b.r * 0.5 + b.g);
    float dL = d.b * 0.5 + (d.r * 0.5 + d.g);
    float eL = e.b * 0.5 + (e.r * 0.5 + e.g);
    float fL = f.b * 0.5 + (f.r * 0.5 + f.g);
    float hL = h.b * 0.5 + (h.r * 0.5 + h.g);

    // Noise detection: local contrast of the ring around the center pixel.
    float nz = 0.25 * bL + 0.25 * dL + 0.25 * fL + 0.25 * hL - eL;
    float nz_range = fsr_max5(bL, dL, eL, fL, hL) - fsr_min5(bL, dL, eL, fL, hL);
    nz = clamp(abs(nz) * fsr_rcp_med(max(nz_range, 1.0e-6)), 0.0, 1.0);
    nz = -0.5 * nz + 1.0;

    // Ring bounds per channel.
    vec3 mn4 = min(min(min(b, d), f), h);
    vec3 mx4 = max(max(max(b, d), f), h);

    // Limiters; denominators are guarded so pure black/white texels stay NaN-free.
    vec3 hit_min = min(mn4, e) / max(4.0 * mx4, vec3(1.0e-6));
    vec3 hit_max = (vec3(1.0) - max(mx4, e)) / min(4.0 * mn4 - 4.0, vec3(-1.0e-6));
    vec3 lobe_v = max(-hit_min, hit_max);
    float lobe = max(-FSR_RCAS_LIMIT, min(max(lobe_v.r, max(lobe_v.g, lobe_v.b)), 0.0));
    lobe *= exp2(-clamp(FSR_SHARPNESS, 0.0, 2.0));
#if FSR_RCAS_DENOISE
    lobe *= nz;
#endif

    // Resolve: the medium-precision reciprocal keeps tonality smooth.
    float rcp_l = 1.0 / (4.0 * lobe + 1.0);
    vec3 rgb = (lobe * (b + d + f + h) + e) * rcp_l;
    rgb = clamp(rgb, 0.0, 1.0);
    return vec4(rgb, center.a);
}
"##;

/// Bundled AMD FidelityFX Contrast Adaptive Sharpening 1.2 shader (pure GLSL 330).
pub const CAS_SHADER_SOURCE: &str = r##"// RUSTYSTREAMS_SHADER_VERSION: cas12-rgb-v3
// ============================================================================
// AMD FidelityFX Contrast Adaptive Sharpening 1.2 (CAS) - bundled shader
//
// Contrast-adaptive 3x3 sharpener running on the final OUTPUT stage (after
// tone mapping / color management, before mpv's blue-noise dithering).
// Low-contrast pixels receive almost no sharpening, high-contrast edges get
// crisp adaptive sharpening, so film grain and skin tones stay natural.
//
// Algorithm (c) 2017-2019 Advanced Micro Devices, Inc. (MIT license).
// Portions adapted from AMD's FidelityFX-CAS reference (ffx_cas.h).
//
// Pure GLSL 330 fragment shader: no compute shaders, no textureGather, no
// extensions. Works on vo=libmpv desktop OpenGL 3.3+ (gpu-next and gpu).
// OUTPUT is a fixed-size stage, so no WIDTH/HEIGHT resampling is requested.
//
// Tunable:
//   CAS_SHARPNESS : 0.0 = mildest .. 0.45 = cinema clarity .. 1.0 = strongest.
// ============================================================================

//!HOOK OUTPUT
//!BIND HOOKED
//!DESC AMD CAS 1.2 (contrast adaptive sharpening)

#define CAS_SHARPNESS 0.45

vec4 hook() {
    vec4 center = HOOKED_tex(HOOKED_pos);
    vec3 e = center.rgb;
    // 3x3 neighborhood:
    //  a b c
    //  d e f
    //  g h i
    vec3 a = HOOKED_texOff(vec2(-1.0, -1.0)).rgb;
    vec3 b = HOOKED_texOff(vec2( 0.0, -1.0)).rgb;
    vec3 c = HOOKED_texOff(vec2( 1.0, -1.0)).rgb;
    vec3 d = HOOKED_texOff(vec2(-1.0,  0.0)).rgb;
    vec3 f = HOOKED_texOff(vec2( 1.0,  0.0)).rgb;
    vec3 g = HOOKED_texOff(vec2(-1.0,  1.0)).rgb;
    vec3 h = HOOKED_texOff(vec2( 0.0,  1.0)).rgb;
    vec3 i = HOOKED_texOff(vec2( 1.0,  1.0)).rgb;

    // Soft min/max over the 5-tap cross plus the 4 diagonals ("better
    // diagonals" weighting: cross * 0.5 + full 3x3 * 0.5, scaled by 2).
    vec3 cross_min = min(min(min(d, e), min(f, b)), h);
    vec3 cross_max = max(max(max(d, e), max(f, b)), h);
    vec3 mn = cross_min + min(cross_min, min(min(a, c), min(g, i)));
    vec3 mx = cross_max + max(cross_max, max(max(a, c), max(g, i)));

    // Smooth minimum distance to the signal limit divided by smooth max.
    vec3 amp = clamp(min(mn, vec3(2.0) - mx) / max(mx, vec3(1.0e-6)), 0.0, 1.0);
    // Shaping amount of sharpening.
    amp = sqrt(amp);

    // Peak filter shape: -1 / lerp(8.0, 5.0, sharpness), referenced to green
    // (CAS default: one shared weight for RGB avoids chroma fringing).
    float peak = -1.0 / mix(8.0, 5.0, clamp(CAS_SHARPNESS, 0.0, 1.0));
    float w = amp.g * peak;

    // 5-tap plus-shaped filter:  0 w 0 / w 1 w / 0 w 0
    float rcp_weight = 1.0 / (1.0 + 4.0 * w);
    vec3 sharpened = clamp(((b + d + f + h) * w + e) * rcp_weight, 0.0, 1.0);
    return vec4(sharpened, center.a);
}
"##;

/// Bundled luma-guided edge-aware chroma refinement shader (pure GLSL 330).
pub const CHROMA_SHARPEN_SHADER_SOURCE: &str = r##"// RUSTYSTREAMS_SHADER_VERSION: chroma-edge-v1
// ============================================================================
// Cinema Chroma - edge-aware, luma-guided chroma refinement for 4:2:0 video
//
// Runs on CHROMA_SCALED (after mpv's cscale=mitchell has reconstructed full
// resolution chroma from the half-resolution 4:2:0 planes) and binds LUMA to
// locate real edges. Chroma detail is enhanced only where luma shows an edge,
// so flat areas keep clean, noise-free color while colored edges regain
// crispness (great for red neon, subtitles, sports graphics and animation).
//
// Pure GLSL 330 fragment shader: no compute shaders, no textureGather, no
// extensions. CHROMA_SCALED and LUMA are fixed-size stages, so the hook never
// resizes the image and skips itself on RGB / 4:4:4 sources automatically.
//
// Tunables:
//   CHROMA_SHARPEN_STRENGTH : unsharp gain applied to chroma detail (0..1).
//   CHROMA_LUMA_GAIN        : how quickly luma edges enable sharpening.
// ============================================================================

//!HOOK CHROMA_SCALED
//!BIND HOOKED
//!BIND LUMA
//!DESC Cinema Chroma (luma-guided edge-aware chroma sharpen)

#define CHROMA_SHARPEN_STRENGTH 0.35
#define CHROMA_LUMA_GAIN 4.0

vec4 hook() {
    // Scaled chroma (Cb, Cr) and its 4-neighborhood.
    vec2 e = HOOKED_tex(HOOKED_pos).rg;
    vec2 l = HOOKED_texOff(vec2(-1.0,  0.0)).rg;
    vec2 r = HOOKED_texOff(vec2( 1.0,  0.0)).rg;
    vec2 u = HOOKED_texOff(vec2( 0.0, -1.0)).rg;
    vec2 d = HOOKED_texOff(vec2( 0.0,  1.0)).rg;

    // Co-located luma and its 4-neighborhood define the edge mask.
    float lc = LUMA_tex(LUMA_pos).x;
    float ll = LUMA_texOff(vec2(-1.0,  0.0)).x;
    float lr = LUMA_texOff(vec2( 1.0,  0.0)).x;
    float lu = LUMA_texOff(vec2( 0.0, -1.0)).x;
    float ld = LUMA_texOff(vec2( 0.0,  1.0)).x;
    float lmin = min(lc, min(min(ll, lr), min(lu, ld)));
    float lmax = max(lc, max(max(ll, lr), max(lu, ld)));
    float edge = clamp((lmax - lmin) * CHROMA_LUMA_GAIN, 0.0, 1.0);

    // Unsharp detail of chroma, gated by luma edges and clamped to the
    // local chroma range to forbid ringing / color fringing.
    vec2 avg = 0.25 * (l + r + u + d);
    vec2 sharpened = e + (e - avg) * (CHROMA_SHARPEN_STRENGTH * edge);
    vec2 lo = min(e, min(min(l, r), min(u, d)));
    vec2 hi = max(e, max(max(l, r), max(u, d)));
    return vec4(clamp(sharpened, lo, hi), 0.0, 1.0);
}
"##;

/// Returns `true` if a shader file carries the exact expected version marker line.
fn contains_version_marker(contents: &str, version_marker: &str) -> bool {
    contents.lines().any(|line| line.trim() == version_marker)
}

/// Detects the old RustyStreams placeholder `FSR.glsl` (a 5-line bilinear stub
/// that hooked the non-existent `MAINPRESIZED` stage and therefore never ran).
/// Arbitrary user shaders return `false` and are preserved.
fn is_legacy_fsr_stub(contents: &str) -> bool {
    contents.contains("MAINPRESIZED") && contents.contains("FSR_RCAS_PASSTHROUGH_ALPHA")
}

/// Writes or upgrades a RustyStreams-managed shader file.
///
/// * missing / empty -> written from the embedded source
/// * current marker -> untouched
/// * legacy RustyStreams stub (only `FSR.glsl`) -> upgraded in place
/// * older RustyStreams version (marker prefix present) -> upgraded
/// * custom file without the RustyStreams marker -> kept untouched
fn ensure_shader_file(
    shaders_dir: &Path,
    file_name: &str,
    version_marker: &str,
    source: &str,
    is_legacy_stub: fn(&str) -> bool,
) {
    let path = shaders_dir.join(file_name);
    let existing = match std::fs::read_to_string(&path) {
        Ok(contents) => Some(contents),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => {
            warn!(
                error = %err,
                path = %path.display(),
                "Failed to read existing GLSL shader; leaving it untouched"
            );
            return;
        }
    };
    let write_reason = match existing.as_deref() {
        None => Some("missing"),
        Some(contents) if contents.trim().is_empty() => Some("empty file"),
        Some(contents) if contains_version_marker(contents, version_marker) => None,
        Some(contents) if is_legacy_stub(contents) => Some("legacy stub"),
        Some(contents) if contents.contains(RUSTYSTREAMS_SHADER_MARKER_PREFIX) => {
            Some("outdated RustyStreams version")
        }
        Some(_) => None,
    };
    let Some(reason) = write_reason else {
        return;
    };
    if let Err(err) = std::fs::write(&path, source) {
        warn!(error = %err, path = %path.display(), "Failed to write GLSL shader");
    } else {
        info!(path = %path.display(), shader = file_name, reason, "Bundled GLSL shader ready");
    }
}

/// Writes or upgrades the real AMD FSR 1.0 (EASU + RCAS) `FSR.glsl`.
fn ensure_fsr_shader(shaders_dir: &Path) {
    ensure_shader_file(
        shaders_dir,
        FSR_SHADER_FILE,
        FSR_SHADER_VERSION_MARKER,
        FSR_SHADER_SOURCE,
        is_legacy_fsr_stub,
    );
}

/// Writes or upgrades the AMD CAS 1.2 `CAS.glsl`.
fn ensure_cas_shader(shaders_dir: &Path) {
    ensure_shader_file(
        shaders_dir,
        CAS_SHADER_FILE,
        CAS_SHADER_VERSION_MARKER,
        CAS_SHADER_SOURCE,
        |_| false,
    );
}

/// Writes or upgrades the `ChromaSharpen.glsl` chroma refinement shader.
fn ensure_chroma_sharpen_shader(shaders_dir: &Path) {
    ensure_shader_file(
        shaders_dir,
        CHROMA_SHARPEN_SHADER_FILE,
        CHROMA_SHARPEN_SHADER_VERSION_MARKER,
        CHROMA_SHARPEN_SHADER_SOURCE,
        |_| false,
    );
}

/// Ensures all bundled non-Anime4K cinema shaders (`FSR.glsl`, `CAS.glsl`,
/// `ChromaSharpen.glsl`) exist in `shaders_dir` and are up to date.
///
/// Existing users who still have the old 5-line `FSR.glsl` stub on disk are
/// upgraded automatically (detected via the legacy `MAINPRESIZED` header), and
/// files written by older RustyStreams versions are refreshed via the
/// `RUSTYSTREAMS_SHADER_VERSION:` marker. Custom user shaders are preserved.
pub fn ensure_cinema_shaders(shaders_dir: &Path) -> Result<()> {
    std::fs::create_dir_all(shaders_dir).with_context(|| {
        format!(
            "Failed to create shaders directory: {}",
            shaders_dir.display()
        )
    })?;
    ensure_fsr_shader(shaders_dir);
    ensure_cas_shader(shaders_dir);
    ensure_chroma_sharpen_shader(shaders_dir);
    Ok(())
}

/// Asynchronously downloads Anime4K GLSL release zip if missing shaders.
pub async fn download_shaders_if_needed(config_dir: &Path) -> Result<()> {
    let shaders_dir = config_dir.join("shaders");
    // Every preset has a distinct multipass file set. A partial Anime4K
    // installation must not make unavailable presets look ready.
    if all_anime4k_presets_ready(&shaders_dir) {
        return Ok(());
    }

    info!("Anime4K shaders missing. Downloading GLSL High-end package...");
    let url =
        "https://github.com/Tama47/Anime4K/releases/download/v4.0.1/GLSL_Windows_High-end.zip";
    let client = reqwest::Client::new();
    let response = client
        .get(url)
        .header(
            "User-Agent",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36",
        )
        .header(
            "Accept",
            "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8",
        )
        .header("Accept-Language", "en-US,en;q=0.9")
        .send()
        .await
        .context("Failed to send request for Anime4K shaders")?;

    if !response.status().is_success() {
        anyhow::bail!(
            "Anime4K shader download returned HTTP {}",
            response.status()
        );
    }

    let bytes = response
        .bytes()
        .await
        .context("Failed to read shader download body")?;

    tokio::task::spawn_blocking(move || -> Result<()> {
        std::fs::create_dir_all(&shaders_dir)
            .with_context(|| format!("Failed to create directory: {}", shaders_dir.display()))?;

        let cursor = std::io::Cursor::new(&bytes[..]);
        let mut archive = zip::ZipArchive::new(cursor)
            .context("Failed to parse downloaded shader zip archive")?;

        let mut extracted_count = 0;
        for i in 0..archive.len() {
            let mut file = match archive.by_index(i) {
                Ok(f) => f,
                Err(_) => continue,
            };

            let Ok(name) = file.name() else {
                continue;
            };
            let name = name.into_owned();
            if name.contains("__MACOSX") {
                continue;
            }

            let path = std::path::Path::new(&name);
            if let Some(ext) = path.extension()
                && ext == "glsl"
                    && let Some(file_name) = path.file_name() {
                        let dest_path = shaders_dir.join(file_name);
                        let mut out_file = match std::fs::File::create(&dest_path) {
                            Ok(f) => f,
                            Err(err) => {
                                warn!(error = %err, path = %dest_path.display(), "Failed to create shader file");
                                continue;
                            }
                        };
                        if let Err(err) = std::io::copy(&mut file, &mut out_file) {
                            warn!(error = %err, path = %dest_path.display(), "Failed to write shader file");
                        } else {
                            extracted_count += 1;
                        }
                    }
        }

        if let Err(err) = ensure_cinema_shaders(&shaders_dir) {
            warn!(error = %err, "Failed to prepare bundled cinema shaders");
        }

        if extracted_count == 0 {
            anyhow::bail!("Shader extraction completed but 0 Anime4K shader files were written");
        }

        info!(count = extracted_count, "Anime4K shaders successfully extracted to {}", shaders_dir.display());
        Ok(())
    })
    .await
    .context("Shader extraction task panicked")?
}

#[cfg(test)]
mod tests {
    use super::{
        CAS_SHADER_SOURCE, CAS_SHADER_VERSION_MARKER, CHROMA_SHARPEN_SHADER_SOURCE,
        CHROMA_SHARPEN_SHADER_VERSION_MARKER, CINEMA_SHADER_PRESET_COUNT, CinemaShaderPreset,
        FSR_SHADER_FILE, FSR_SHADER_SOURCE, FSR_SHADER_VERSION_MARKER,
        RUSTYSTREAMS_SHADER_MARKER_PREFIX, SHADER_PRESET_COUNT, ShaderContextCapability,
        ShaderCoordinator, ShaderPreset, VideoShaderUnsupportedReason, cinema_preset_from_config,
        cinema_preset_from_ui, cinema_preset_readiness, ensure_cinema_shaders, ensure_fsr_shader,
    };

    fn readiness(presets: &[ShaderPreset]) -> [bool; SHADER_PRESET_COUNT] {
        let mut readiness = [false; SHADER_PRESET_COUNT];
        readiness[ShaderPreset::Off.index()] = true;
        for preset in presets {
            readiness[preset.index()] = true;
        }
        readiness
    }

    #[test]
    fn files_before_context_apply_the_persisted_preset_after_validation() {
        let mut coordinator = ShaderCoordinator::with_readiness(
            ShaderPreset::ModeA,
            readiness(&[ShaderPreset::ModeA]),
        );
        let clear = coordinator.initial_update().command.expect("initial clear");
        assert!(clear.paths.is_empty());

        let configure = coordinator
            .set_context_capability(ShaderContextCapability::Supported)
            .command
            .expect("persisted preset configuration");
        assert_eq!(configure.paths.len(), ShaderPreset::ModeA.paths().len());
    }

    #[test]
    fn context_before_files_keeps_video_plain_until_files_arrive() {
        let mut coordinator =
            ShaderCoordinator::with_readiness(ShaderPreset::ModeA, readiness(&[]));
        let clear = coordinator
            .set_context_capability(ShaderContextCapability::Supported)
            .command
            .expect("clear while files are absent");
        assert!(clear.paths.is_empty());
        coordinator.configured(clear.request_id);

        coordinator.readiness = readiness(&[ShaderPreset::ModeA]);
        let configure = coordinator
            .reconcile()
            .command
            .expect("configure after files arrive");
        assert_eq!(configure.paths, ShaderPreset::ModeA.paths());
    }

    #[test]
    fn unsupported_context_clears_without_changing_the_preference() {
        let mut coordinator =
            ShaderCoordinator::with_readiness(ShaderPreset::Fsr, readiness(&[ShaderPreset::Fsr]));
        let configure = coordinator
            .set_context_capability(ShaderContextCapability::Supported)
            .command
            .expect("configure FSR");
        coordinator.configured(configure.request_id);

        let update = coordinator.set_context_capability(ShaderContextCapability::Unsupported(
            VideoShaderUnsupportedReason::EmbeddedProfile,
        ));
        assert!(update.command.expect("fallback clear").paths.is_empty());
        assert_eq!(coordinator.desired_preset(), ShaderPreset::Fsr);
        assert_eq!(update.projection.active_preset, ShaderPreset::Off);
    }

    #[test]
    fn context_recreation_restores_a_valid_preference() {
        let mut coordinator =
            ShaderCoordinator::with_readiness(ShaderPreset::Fsr, readiness(&[ShaderPreset::Fsr]));
        let configure = coordinator
            .set_context_capability(ShaderContextCapability::Supported)
            .command
            .expect("first configuration");
        coordinator.configured(configure.request_id);

        let teardown = coordinator.context_torn_down();
        assert!(teardown.command.expect("teardown clear").paths.is_empty());
        let recreated = coordinator
            .set_context_capability(ShaderContextCapability::Supported)
            .command
            .expect("restored configuration");
        assert_eq!(recreated.paths, ShaderPreset::Fsr.paths());
    }

    #[test]
    fn download_failure_leaves_off_and_ready_fsr_available() {
        let mut coordinator =
            ShaderCoordinator::with_readiness(ShaderPreset::ModeA, readiness(&[ShaderPreset::Fsr]));
        coordinator.set_context_capability(ShaderContextCapability::Supported);
        let update = coordinator.set_download_state(false, Some("network unavailable".to_owned()));

        assert!(update.projection.availability[ShaderPreset::Off.index()]);
        assert!(update.projection.availability[ShaderPreset::Fsr.index()]);
        assert!(!update.projection.availability[ShaderPreset::ModeA.index()]);
        assert!(update.projection.status.contains("network unavailable"));
    }

    #[test]
    fn stale_acknowledgements_are_ignored() {
        let mut coordinator =
            ShaderCoordinator::with_readiness(ShaderPreset::Fsr, readiness(&[ShaderPreset::Fsr]));
        let stale = coordinator.initial_update().command.expect("initial clear");
        let current = coordinator
            .set_context_capability(ShaderContextCapability::Supported)
            .command
            .expect("current configuration");

        assert!(coordinator.configured(stale.request_id).is_none());
        assert!(coordinator.configured(current.request_id).is_some());
    }

    #[test]
    fn rejected_presets_do_not_retry_until_state_changes() {
        let mut coordinator = ShaderCoordinator::with_readiness(
            ShaderPreset::ModeA,
            readiness(&[ShaderPreset::ModeA]),
        );
        let request = coordinator
            .set_context_capability(ShaderContextCapability::Supported)
            .command
            .expect("configuration request");
        let rejected = coordinator
            .rejected(request.request_id, "shader compilation failed".to_owned())
            .expect("matching rejection");

        assert!(rejected.command.is_none());
        assert!(!rejected.projection.availability[ShaderPreset::ModeA.index()]);
        assert!(
            coordinator
                .set_download_state(false, None)
                .command
                .is_none()
        );
    }

    #[test]
    fn invalid_indices_are_rejected_and_map_to_off_at_boundaries() {
        assert!(ShaderPreset::try_from(-1).is_err());
        assert!(ShaderPreset::try_from(SHADER_PRESET_COUNT as i32).is_err());
        assert_eq!(super::preset_from_config(255), ShaderPreset::Off);
        assert_eq!(super::preset_from_ui(99), ShaderPreset::Off);
    }

    #[test]
    fn every_preset_path_has_a_matching_required_file() {
        for preset in ShaderPreset::ALL {
            assert_eq!(preset.paths().len(), preset.required_files().len());
            for (path, file) in preset.paths().iter().zip(preset.required_files()) {
                assert_eq!(path.strip_prefix("~~/shaders/"), Some(*file));
            }
        }
        assert_eq!(ShaderPreset::Fsr.index(), 7);
        assert_eq!(ShaderPreset::Fsr.required_files(), ["FSR.glsl"]);
    }

    fn unique_temp_shaders_dir(label: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "rustystreams-shaders-{label}-{}-{}-{nanos}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).expect("create temp shaders dir");
        dir
    }

    /// Verbatim copy of the old 5-line-style bilinear stub that earlier
    /// RustyStreams builds wrote to `FSR.glsl`.
    const LEGACY_FSR_STUB: &str = r##"//!HOOK MAINPRESIZED
//!BIND HOOKED
//!DESC AMD FidelityFX Super Resolution (FSR) - EASU
//!WHEN OUTPUT.w OUTPUT.h * MAINPRESIZED.w MAINPRESIZED.h * >

// Attempt to use the GPU's native min3/max3 if available, otherwise define them.
#ifndef FSR_RCAS_PASSTHROUGH_ALPHA
#define FSR_RCAS_PASSTHROUGH_ALPHA 0
#endif

vec4 hook() {
    vec2 pp = HOOKED_pos * HOOKED_size - 0.5;
    vec2 fp = floor(pp);
    pp -= fp;

    vec2 t = fp * HOOKED_pt + HOOKED_pt * 0.5;

    vec4 a = HOOKED_tex(t + HOOKED_pt * vec2(-1, -1));
    vec4 b = HOOKED_tex(t + HOOKED_pt * vec2( 0, -1));
    vec4 c = HOOKED_tex(t + HOOKED_pt * vec2( 1, -1));
    vec4 d = HOOKED_tex(t + HOOKED_pt * vec2(-1,  0));
    vec4 e = HOOKED_tex(t + HOOKED_pt * vec2( 0,  0));
    vec4 f = HOOKED_tex(t + HOOKED_pt * vec2( 1,  0));
    vec4 g = HOOKED_tex(t + HOOKED_pt * vec2(-1,  1));
    vec4 h = HOOKED_tex(t + HOOKED_pt * vec2( 0,  1));
    vec4 i = HOOKED_tex(t + HOOKED_pt * vec2( 1,  1));

    vec4 mn = min(min(min(d, e), min(f, b)), h);
    vec4 mx = max(max(max(d, e), max(f, b)), h);

    vec2 w = 1.0 - pp;
    vec4 r = mix(mix(e, f, pp.x), mix(h, i, pp.x), pp.y);
    r = clamp(r, mn, mx);
    return r;
}
"##;

    #[test]
    fn bundled_shader_sources_are_pure_fragment_mpv_hooks() {
        let sources: [(&str, &str, &str); 3] = [
            ("FSR.glsl", FSR_SHADER_SOURCE, FSR_SHADER_VERSION_MARKER),
            ("CAS.glsl", CAS_SHADER_SOURCE, CAS_SHADER_VERSION_MARKER),
            (
                "ChromaSharpen.glsl",
                CHROMA_SHARPEN_SHADER_SOURCE,
                CHROMA_SHARPEN_SHADER_VERSION_MARKER,
            ),
        ];
        const ALLOWED_DIRECTIVES: &[&str] = &[
            "HOOK",
            "BIND",
            "SAVE",
            "DESC",
            "WIDTH",
            "HEIGHT",
            "WHEN",
            "COMPONENTS",
            "OFFSET",
        ];
        for (file_name, source, marker) in sources {
            assert_eq!(
                source.lines().next(),
                Some(marker),
                "{file_name} must start with its version marker line"
            );
            assert!(
                source.starts_with(RUSTYSTREAMS_SHADER_MARKER_PREFIX),
                "{file_name} must carry the RustyStreams marker prefix"
            );
            assert!(source.is_ascii(), "{file_name} must stay pure ASCII");
            for line in source.lines() {
                if let Some(rest) = line.trim_start().strip_prefix("//!") {
                    let keyword = rest.split_whitespace().next().unwrap_or_default();
                    assert!(
                        ALLOWED_DIRECTIVES.contains(&keyword),
                        "{file_name}: unexpected mpv directive: {line}"
                    );
                } else {
                    // mpv splits passes on every `//!` occurrence, even mid-line.
                    assert!(
                        !line.contains("//!"),
                        "{file_name}: stray //! marker in shader body: {line}"
                    );
                }
            }
            // Pure GLSL 330 fragment shaders: no compute, gather or extensions.
            // Scan code only (strip `//` comments so documentation can name
            // the constructs the shader deliberately avoids).
            let code = source
                .lines()
                .map(|line| line.split("//").next().unwrap_or_default())
                .collect::<Vec<_>>()
                .join("\n");
            for forbidden in [
                "//!COMPUTE",
                "textureGather",
                "_gather",
                "#extension",
                "gl_GlobalInvocationID",
                "imageStore",
            ] {
                assert!(
                    !code.contains(forbidden),
                    "{file_name} must not use {forbidden}"
                );
            }
        }

        // FSR: real EASU saved to FSR_EASU, RCAS locked to it, capped and upscale-only.
        assert!(FSR_SHADER_SOURCE.contains("//!HOOK MAIN"));
        assert!(FSR_SHADER_SOURCE.contains("//!BIND HOOKED"));
        assert!(FSR_SHADER_SOURCE.contains("//!SAVE FSR_EASU"));
        assert!(FSR_SHADER_SOURCE.contains("//!BIND FSR_EASU"));
        assert!(FSR_SHADER_SOURCE.contains("//!WIDTH FSR_EASU.w"));
        assert!(FSR_SHADER_SOURCE.contains("//!HEIGHT FSR_EASU.h"));
        assert!(FSR_SHADER_SOURCE.contains("EASU"));
        assert!(FSR_SHADER_SOURCE.contains("RCAS"));
        assert!(FSR_SHADER_SOURCE.contains("fsr_easu_tap"));
        assert!(FSR_SHADER_SOURCE.contains("FSR_RCAS_LIMIT"));
        assert!(!FSR_SHADER_SOURCE.contains("MAINPRESIZED"));

        // CAS runs on the fixed OUTPUT stage after color management.
        assert!(CAS_SHADER_SOURCE.contains("//!HOOK OUTPUT"));
        assert!(CAS_SHADER_SOURCE.contains("//!BIND HOOKED"));
        assert!(!CAS_SHADER_SOURCE.contains("//!WIDTH"));
        assert!(!CAS_SHADER_SOURCE.contains("//!HEIGHT"));
        assert!(CAS_SHADER_SOURCE.contains("CAS_SHARPNESS"));

        // ChromaSharpen runs on CHROMA_SCALED and is guided by LUMA.
        assert!(CHROMA_SHARPEN_SHADER_SOURCE.contains("//!HOOK CHROMA_SCALED"));
        assert!(CHROMA_SHARPEN_SHADER_SOURCE.contains("//!BIND LUMA"));
        assert!(!CHROMA_SHARPEN_SHADER_SOURCE.contains("//!WIDTH"));
        assert!(!CHROMA_SHARPEN_SHADER_SOURCE.contains("//!HEIGHT"));
    }

    fn eval_rpn(expression: &str, output_w: f32, output_h: f32, main_w: f32, main_h: f32) -> f32 {
        let mut stack: Vec<f32> = Vec::new();
        for token in expression.split_whitespace() {
            match token {
                "+" | "-" | "*" | "/" | "%" | ">" | "<" | "=" => {
                    let rhs = stack.pop().expect("rpn rhs");
                    let lhs = stack.pop().expect("rpn lhs");
                    let value = match token {
                        "+" => lhs + rhs,
                        "-" => lhs - rhs,
                        "*" => lhs * rhs,
                        "/" => lhs / rhs,
                        "%" => lhs % rhs,
                        ">" => {
                            if lhs > rhs {
                                1.0
                            } else {
                                0.0
                            }
                        }
                        "<" => {
                            if lhs < rhs {
                                1.0
                            } else {
                                0.0
                            }
                        }
                        _ => {
                            if (lhs - rhs).abs() <= 1e-6 * lhs.abs().max(rhs.abs()) {
                                1.0
                            } else {
                                0.0
                            }
                        }
                    };
                    stack.push(value);
                }
                "!" => {
                    let value = stack.pop().expect("rpn operand");
                    stack.push(if value == 0.0 { 1.0 } else { 0.0 });
                }
                _ if token.ends_with(".w") || token.ends_with(".h") => {
                    let (name, component) = token.split_once('.').expect("component suffix");
                    let value = match (name, component) {
                        ("OUTPUT", "w") => output_w,
                        ("OUTPUT", "h") => output_h,
                        ("MAIN", "w") => main_w,
                        ("MAIN", "h") => main_h,
                        _ => panic!("unexpected RPN variable {token}"),
                    };
                    stack.push(value);
                }
                _ => stack.push(
                    token
                        .parse::<f32>()
                        .unwrap_or_else(|_| panic!("bad RPN token {token}")),
                ),
            }
        }
        assert_eq!(stack.len(), 1, "malformed RPN expression: {expression}");
        stack[0]
    }

    fn fsr_easu_directive(keyword: &str) -> &'static str {
        FSR_SHADER_SOURCE
            .lines()
            .filter_map(|line| line.trim_start().strip_prefix("//!"))
            .find_map(|directive| directive.strip_prefix(keyword).map(str::trim))
            .unwrap_or_else(|| panic!("missing FSR directive {keyword}"))
    }

    #[test]
    fn fsr_easu_rpn_switches_only_on_upscaling_and_caps_at_2x() {
        let when = fsr_easu_directive("WHEN");
        let width = fsr_easu_directive("WIDTH");
        let height = fsr_easu_directive("HEIGHT");
        // (main_w, main_h, output_w, output_h, active, expected_w, expected_h)
        let cases: &[(f32, f32, f32, f32, bool, f32, f32)] = &[
            (1920.0, 1080.0, 2560.0, 1440.0, true, 2560.0, 1440.0), // 1080p -> 1440p
            (1280.0, 720.0, 2560.0, 1440.0, true, 2560.0, 1440.0),  // 720p -> 1440p (2x)
            (1920.0, 1080.0, 3840.0, 2160.0, true, 3840.0, 2160.0), // 1080p -> 4K (2x)
            (1280.0, 720.0, 3840.0, 2160.0, true, 2560.0, 1440.0),  // 720p -> 4K (capped 2x)
            (1280.0, 720.0, 7680.0, 4320.0, true, 2560.0, 1440.0),  // 720p -> 8K (capped 2x)
            (1440.0, 1080.0, 1920.0, 1440.0, true, 1920.0, 1440.0), // 4:3 -> 16:9 window
            (1920.0, 1080.0, 3440.0, 1440.0, true, 3440.0, 1440.0), // 21:9 ultrawide
            (3840.0, 2160.0, 2560.0, 1440.0, false, 2560.0, 1440.0), // 4K -> 1440p downscale
            (1920.0, 1080.0, 1920.0, 1080.0, false, 1920.0, 1080.0), // native 1080p
            (3840.0, 2160.0, 3840.0, 2160.0, false, 3840.0, 2160.0), // native 4K
        ];
        for &(main_w, main_h, output_w, output_h, active, expected_w, expected_h) in cases {
            let when_value = eval_rpn(when, output_w, output_h, main_w, main_h);
            assert_eq!(
                when_value != 0.0,
                active,
                "WHEN {main_w}x{main_h} -> {output_w}x{output_h}"
            );
            assert_eq!(
                eval_rpn(width, output_w, output_h, main_w, main_h),
                expected_w,
                "WIDTH {main_w}x{main_h} -> {output_w}x{output_h}"
            );
            assert_eq!(
                eval_rpn(height, output_w, output_h, main_w, main_h),
                expected_h,
                "HEIGHT {main_w}x{main_h} -> {output_w}x{output_h}"
            );
        }
    }

    #[test]
    fn cinema_presets_convert_cleanly_without_changing_legacy_indices() {
        assert_eq!(SHADER_PRESET_COUNT, 10);
        assert_eq!(ShaderPreset::Fsr.index(), 7);
        assert_eq!(ShaderPreset::CinemaClarity.index(), 8);
        assert_eq!(ShaderPreset::CinemaSharpChroma.index(), 9);
        assert_eq!(ShaderPreset::Fsr.required_files(), [FSR_SHADER_FILE]);
        assert_eq!(CinemaShaderPreset::default(), CinemaShaderPreset::Off);
        assert_eq!(CinemaShaderPreset::ALL.len(), CINEMA_SHADER_PRESET_COUNT);
        for (index, preset) in CinemaShaderPreset::ALL.into_iter().enumerate() {
            assert_eq!(preset.index(), index);
            assert_eq!(CinemaShaderPreset::try_from(index as i32), Ok(preset));
            assert_eq!(CinemaShaderPreset::try_from(index as u8), Ok(preset));
            assert!(!preset.as_str().is_empty());
            assert!(!preset.display_name().is_empty());
            assert_eq!(preset.paths().len(), preset.required_files().len());
            for (path, file) in preset.paths().iter().zip(preset.required_files()) {
                assert_eq!(path.strip_prefix("~~/shaders/"), Some(*file));
            }
        }
        assert!(CinemaShaderPreset::try_from(-1).is_err());
        assert!(CinemaShaderPreset::try_from(CINEMA_SHADER_PRESET_COUNT as i32).is_err());
        assert_eq!(cinema_preset_from_config(255), CinemaShaderPreset::Off);
        assert_eq!(cinema_preset_from_ui(99), CinemaShaderPreset::Off);
        assert_eq!(
            cinema_preset_from_config(CinemaShaderPreset::CinemaClarity.index() as u8),
            CinemaShaderPreset::CinemaClarity
        );
        assert_eq!(
            cinema_preset_from_ui(CinemaShaderPreset::CinemaSharpChroma.index() as i32),
            CinemaShaderPreset::CinemaSharpChroma
        );
        assert_eq!(
            CinemaShaderPreset::CinemaClarity.paths(),
            ["~~/shaders/CAS.glsl"]
        );
        assert_eq!(
            CinemaShaderPreset::CinemaSharpChroma.paths(),
            ["~~/shaders/ChromaSharpen.glsl", "~~/shaders/CAS.glsl"]
        );
        assert!(CinemaShaderPreset::Off.paths().is_empty());
    }

    #[test]
    fn ensure_cinema_shaders_writes_all_bundled_shaders() {
        let dir = unique_temp_shaders_dir("write");
        ensure_cinema_shaders(&dir).expect("write bundled shaders");

        assert_eq!(
            std::fs::read_to_string(dir.join("FSR.glsl")).expect("FSR.glsl written"),
            FSR_SHADER_SOURCE
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("CAS.glsl")).expect("CAS.glsl written"),
            CAS_SHADER_SOURCE
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("ChromaSharpen.glsl"))
                .expect("ChromaSharpen.glsl written"),
            CHROMA_SHARPEN_SHADER_SOURCE
        );

        let readiness = cinema_preset_readiness(&dir);
        assert!(readiness[CinemaShaderPreset::Off.index()]);
        assert!(readiness[CinemaShaderPreset::CinemaClarity.index()]);
        assert!(readiness[CinemaShaderPreset::CinemaSharpChroma.index()]);
        for preset in CinemaShaderPreset::ALL {
            assert!(preset.is_ready(&dir), "{preset:?} should be ready");
        }

        // Missing directory: only Off is ready.
        let missing = cinema_preset_readiness(&dir.join("missing"));
        assert!(missing[CinemaShaderPreset::Off.index()]);
        assert!(!missing[CinemaShaderPreset::CinemaClarity.index()]);
        assert!(!missing[CinemaShaderPreset::CinemaSharpChroma.index()]);

        // Re-running is idempotent and keeps the files byte-identical.
        ensure_cinema_shaders(&dir).expect("second ensure");
        assert_eq!(
            std::fs::read_to_string(dir.join("FSR.glsl")).unwrap(),
            FSR_SHADER_SOURCE
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("CAS.glsl")).unwrap(),
            CAS_SHADER_SOURCE
        );
        std::fs::remove_dir_all(&dir).expect("cleanup temp shaders dir");
    }

    #[test]
    fn legacy_five_line_fsr_stub_is_upgraded_in_place() {
        let dir = unique_temp_shaders_dir("legacy-fsr");
        std::fs::write(dir.join("FSR.glsl"), LEGACY_FSR_STUB).expect("write legacy stub");
        assert!(!LEGACY_FSR_STUB.contains(RUSTYSTREAMS_SHADER_MARKER_PREFIX));
        assert!(super::is_legacy_fsr_stub(LEGACY_FSR_STUB));

        ensure_fsr_shader(&dir);
        let upgraded =
            std::fs::read_to_string(dir.join("FSR.glsl")).expect("read upgraded FSR.glsl");
        assert_eq!(upgraded, FSR_SHADER_SOURCE);
        assert!(upgraded.contains(FSR_SHADER_VERSION_MARKER));
        assert!(!upgraded.contains("MAINPRESIZED"));
        assert!(upgraded.contains("//!SAVE FSR_EASU"));
        assert!(upgraded.contains("//!BIND FSR_EASU"));
        assert!(super::contains_version_marker(
            &upgraded,
            FSR_SHADER_VERSION_MARKER
        ));

        // Re-running ensure leaves the current file untouched.
        ensure_fsr_shader(&dir);
        assert_eq!(
            std::fs::read_to_string(dir.join("FSR.glsl")).unwrap(),
            FSR_SHADER_SOURCE
        );
        std::fs::remove_dir_all(&dir).expect("cleanup temp shaders dir");
    }

    #[test]
    fn custom_user_shader_is_preserved_and_outdated_rustystreams_shader_is_upgraded() {
        let dir = unique_temp_shaders_dir("custom-fsr");
        let custom = "// user customized FSR shader\n//!HOOK MAIN\n//!BIND HOOKED\n//!DESC custom\nvec4 hook() { return HOOKED_tex(HOOKED_pos); }\n";
        std::fs::write(dir.join("FSR.glsl"), custom).expect("write custom shader");
        ensure_fsr_shader(&dir);
        assert_eq!(
            std::fs::read_to_string(dir.join("FSR.glsl")).unwrap(),
            custom,
            "custom user shaders without the RustyStreams marker must be preserved"
        );

        let outdated = "// RUSTYSTREAMS_SHADER_VERSION: fsr1-easu-rcas-v1\n//!HOOK MAIN\n//!BIND HOOKED\nvec4 hook() { return vec4(0.0); }\n";
        std::fs::write(dir.join("FSR.glsl"), outdated).expect("write outdated shader");
        ensure_fsr_shader(&dir);
        assert_eq!(
            std::fs::read_to_string(dir.join("FSR.glsl")).unwrap(),
            FSR_SHADER_SOURCE,
            "older RustyStreams shader versions must be upgraded"
        );

        // Empty placeholder files are replaced as well.
        std::fs::write(dir.join("CAS.glsl"), "   \n").expect("write empty CAS placeholder");
        ensure_cinema_shaders(&dir).expect("ensure cinema shaders");
        assert_eq!(
            std::fs::read_to_string(dir.join("CAS.glsl")).unwrap(),
            CAS_SHADER_SOURCE
        );
        std::fs::remove_dir_all(&dir).expect("cleanup temp shaders dir");
    }
}
