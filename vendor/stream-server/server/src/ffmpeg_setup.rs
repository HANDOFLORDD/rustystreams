use anyhow::Result;
use std::error::Error;
use std::fmt;
use std::process::Command;
use tracing::info;

#[derive(Debug)]
pub struct MissingFfmpegError {
    details: String,
}

impl MissingFfmpegError {
    fn new(details: impl Into<String>) -> Self {
        Self {
            details: details.into(),
        }
    }

    pub fn details(&self) -> &str {
        &self.details
    }
}

impl fmt::Display for MissingFfmpegError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.details)
    }
}

impl Error for MissingFfmpegError {}

/// Verify that `ffmpeg` and `ffprobe` are available in `PATH`.
///
/// Embedded RustyStreams uses bundled `libmpv-2.dll` and leaves `setup_ffmpeg`
/// disabled (`false`); automatic third-party FFmpeg downloads are disabled.
pub async fn setup_ffmpeg() -> Result<()> {
    if ffmpeg_tools_available() {
        info!("FFmpeg and FFprobe are available in PATH.");
        return Ok(());
    }

    Err(MissingFfmpegError::new(
        "FFmpeg and FFprobe were not found in PATH. Install FFmpeg manually if transcoding is needed.",
    )
    .into())
}

pub fn ffmpeg_tools_available() -> bool {
    command_available("ffmpeg") && command_available("ffprobe")
}

fn command_available(command: &str) -> bool {
    let mut cmd = Command::new(command);
    crate::hide_console_window(&mut cmd);
    cmd.arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}
