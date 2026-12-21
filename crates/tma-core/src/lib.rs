//! Shared, platform-free building blocks for TMA Cloud. Nothing here touches
//! the network, the file system or a clock beyond `jiff::Timestamp::now`, so the
//! same code runs in the server, the desktop app and the browser build.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg_attr(test, expect(clippy::unwrap_used, reason = "tests fail loudly on purpose"))]

pub mod api;
pub mod format;
pub mod kind;
pub mod names;
pub mod permissions;
pub mod time;

pub use kind::{FileKind, file_kind};
pub use permissions::Permission;

/// Header every desktop build sends, so an instance can be limited to the app.
pub const DESKTOP_HEADER_NAME: &str = "X-TMA-Desktop-Client";
/// Value of [`DESKTOP_HEADER_NAME`] that desktop-only mode lets through.
pub const DESKTOP_HEADER_VALUE: &str = "tma-desktop";
/// Header carrying a desktop install's id, so one person's computers are told apart.
pub const DEVICE_HEADER_NAME: &str = "X-TMA-Device";

/// Whether `latest` is a newer dotted version than `current` (a leading `v` is ignored).
pub fn is_newer_version(latest: &str, current: &str) -> bool {
    let parse =
        |v: &str| v.trim_start_matches('v').split('.').map(|p| p.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    parse(latest) > parse(current)
}

#[cfg(test)]
mod tests {
    #[test]
    fn versions() {
        assert!(super::is_newer_version("4.1.0", "4.0.9"));
        assert!(!super::is_newer_version("4.0.0", "4.0.0"));
        assert!(super::is_newer_version("v4.0.10", "4.0.9"));
    }
}
