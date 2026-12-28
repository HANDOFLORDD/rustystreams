//! Native MPV playback and render integration primitives.
//!
//! On Windows the runtime (`libmpv-2.dll` beside the executable) is loaded
//! dynamically only when a player, render context or thumbnail/preview worker
//! actually starts, so idle processes never map or import libmpv. Other
//! desktop platforms resolve dynamic libmpv through the system toolchain. It
//! validates the client API, serializes player commands on one actor thread,
//! and exposes a render context for the GUI.

#![deny(unsafe_op_in_unsafe_fn)]

mod actor;
pub mod audio_engine;
#[cfg(all(test, target_os = "windows"))]
mod composition;
mod ffi;
mod preview;
mod render;
mod spatial_audio;
mod thumbnail;
pub mod video_quality;

pub use actor::{
    AudioTrack, Chapter, EndReason, HdrMode, OmniphonyAudioSettings, PlaybackCommand,
    PlaybackController, PlaybackEvent, PlaybackRuntime, PlaybackState, PlayerConfig,
    SpatialAudioMode, SubtitleTrack, VideoOutputMode,
};
pub use audio_engine::{
    AudioChainRequest, AudioHostPlatform, AudioOption, AudioProfile, AudiophileAudioConfig,
    ChainBypass, ChainStage, ComposedAudioChain, CrossfeedEngine, SourceChannelLayout,
};
pub use ffi::{ApiVersion, HEADER_CLIENT_API_VERSION, MpvError};
pub use preview::{
    PreviewConfig, PreviewController, PreviewEvent, PreviewFrame, PreviewRuntime, PreviewSource,
    PreviewUnavailableReason,
};
pub use render::{
    OpenGlContextProfile, OpenGlDiagnostics, OpenGlProcAddress, OpenGlProfile, RenderContext,
    RenderOutcome, RenderSource, VideoShaderSupport, VideoShaderUnsupportedReason, VideoTexture,
};
pub use thumbnail::{
    ThumbnailConfig, ThumbnailController, ThumbnailEvent, ThumbnailFrame, ThumbnailQuality,
    ThumbnailRequest, ThumbnailRuntime, ThumbnailSource, ThumbnailUnavailableReason,
};
pub use video_quality::{
    DebandController, HdrComputePeak, HdrPipelineMode, HdrTuning, VideoApplyReport,
    VideoQualityConfig, VideoQualityPreset,
};
