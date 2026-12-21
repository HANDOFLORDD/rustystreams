//! Shared subprocess helpers.
//!
//! RustyStreams is a GUI-subsystem (`windows_subsystem = "windows"`) process.
//! Any console child it launches (ffmpeg, ffprobe, yt-dlp, the crash monitor,
//! an installer, ...) must be created with `CREATE_NO_WINDOW`; otherwise
//! Windows flashes a black console window for every invocation.

/// Windows `CREATE_NO_WINDOW` process creation flag.
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Applies `CREATE_NO_WINDOW` to a standard-library [`std::process::Command`].
#[allow(dead_code)]
pub fn hide_console_window(_command: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        _command.creation_flags(CREATE_NO_WINDOW);
    }
}

/// Applies `CREATE_NO_WINDOW` to a Tokio [`tokio::process::Command`].
#[allow(dead_code)]
pub fn hide_tokio_console_window(_command: &mut tokio::process::Command) {
    #[cfg(windows)]
    {
        _command.creation_flags(CREATE_NO_WINDOW);
    }
}

/// Returns a [`std::process::Command`] that never opens a console window.
#[allow(dead_code)]
pub fn hidden_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    hide_console_window(&mut command);
    command
}
