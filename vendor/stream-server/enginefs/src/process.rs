//! Shared subprocess helpers.
//!
//! The stream server runs embedded inside a GUI process (`windows_subsystem =
//! "windows"`). Every console child process it starts (ffmpeg, ffprobe, curl,
//! yt-dlp, ...) must carry `CREATE_NO_WINDOW`, otherwise Windows briefly opens
//! a black console window for each invocation.

/// Windows `CREATE_NO_WINDOW` process creation flag.
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Applies `CREATE_NO_WINDOW` to a standard-library [`std::process::Command`].
pub fn hide_console_window(_command: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        _command.creation_flags(CREATE_NO_WINDOW);
    }
}

/// Applies `CREATE_NO_WINDOW` to a Tokio [`tokio::process::Command`].
pub fn hide_tokio_console_window(_command: &mut tokio::process::Command) {
    #[cfg(windows)]
    {
        _command.creation_flags(CREATE_NO_WINDOW);
    }
}
