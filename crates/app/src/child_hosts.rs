//! The hidden helper processes `arke.exe` also runs as: the menu, video thumbnail and
//! video player hosts. The menu and thumbnail hosts keep shell extensions and decoders out of
//! Arke on Windows; other systems have neither host.

#[cfg(windows)]
use std::time::Duration;

use crate::video_host;
#[cfg(windows)]
use crate::{phone_host, platform, shell_host, thumb_host};

/// `arke.exe --thumb-host`: the video thumbnail process (see `thumb_host.rs`). No window, no
/// residency or settings.
#[cfg(windows)]
pub(crate) fn run_thumb_host() -> bool {
    if std::env::args_os()
        .nth(1)
        .is_none_or(|a| a != thumb_host::HOST_ARG)
    {
        return false;
    }
    thumb_host::run();
    true
}

/// `arke.exe --video-host`: plays Quick Look's videos (see `video_host.rs`). No window, no
/// residency or settings.
pub(crate) fn run_video_host() -> bool {
    if std::env::args_os()
        .nth(1)
        .is_none_or(|a| a != video_host::HOST_ARG)
    {
        return false;
    }
    video_host::run();
    true
}

/// `arke.exe --phone-host`: reaches phones and other portable devices (see `phone_host.rs`). No
/// window, no residency or settings.
#[cfg(windows)]
pub(crate) fn run_phone_host() -> bool {
    if std::env::args_os()
        .nth(1)
        .is_none_or(|a| a != phone_host::HOST_ARG)
    {
        return false;
    }
    phone_host::run();
    true
}

/// `arke.exe --shell-host`: the menu process. No window, no residency or settings; only serves menu
/// requests from Arke.
#[cfg(windows)]
pub(crate) fn run_shell_host() -> bool {
    if std::env::args_os()
        .nth(1)
        .is_none_or(|a| a != shell_host::HOST_ARG)
    {
        return false;
    }
    rust_i18n::set_locale(&platform::sys::ui_locale());
    shell_host::run();
    true
}

/// Start the "More options" menu process early (it reads the menu once) so the first right-click
/// doesn't wait.
#[cfg(windows)]
pub(crate) fn prewarm_shell_host() {
    let _ = std::thread::Builder::new()
        .name("shell-host-prewarm".into())
        .spawn(|| {
            std::thread::sleep(Duration::from_secs(1));
            shell_host::prewarm();
        });
}

/// Whether the kinds of items right-clicked last may be kept for the next start, when the menu
/// process warms up with them.
#[cfg(windows)]
pub(crate) fn keep_menu_kinds(keep: bool) {
    shell_host::keep_kinds(keep);
}

/// There is no thumbnail host here: never this process's job.
#[cfg(not(windows))]
pub(crate) fn run_thumb_host() -> bool {
    false
}

/// There is no menu host here: never this process's job.
#[cfg(not(windows))]
pub(crate) fn run_shell_host() -> bool {
    false
}

/// There is no phone host here: never this process's job.
#[cfg(not(windows))]
pub(crate) fn run_phone_host() -> bool {
    false
}

/// There is no menu host here to start early.
#[cfg(not(windows))]
pub(crate) fn prewarm_shell_host() {}

/// There is no menu host here to warm up.
#[cfg(not(windows))]
pub(crate) const fn keep_menu_kinds(_: bool) {}
