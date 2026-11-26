//! How fast each kind of window may draw while it is not the active window.
//!
//! GPUI 0.3.12 caps a window that is neither active nor receiving sustained
//! high-rate input at `WindowOptions::inactive_frame_interval`, about 30 fps
//! by default (`gpui-pre` `platform.rs` and `window.rs`). The cap only delays
//! frames a window asks for: a still reader draws on demand and asks for none
//! at rest. Atlas upload credit is earned by time, not per frame, so a capped
//! window uploads as many bytes per second, in paints 33 ms apart.
//! The policy and its evidence are in `docs/atlas-budget/README.md` (#156).

use std::time::Duration;

/// What a window is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowRole {
    /// A reader window, the first or a detached one. Whichever has focus
    /// draws at the display rate; the others are behind the user's work.
    Reader,
    /// The settings window: static controls. `SettingsWindow::open` keeps
    /// `WindowOptions::default()`, whose `inactive_frame_interval` is GPUI's
    /// 33.333 ms cap, this role's interval; the test below pins the two equal.
    Settings,
    /// A window that follows another window's input, such as a loupe or a
    /// floating panel. It is never the active one while it is in use.
    Companion,
    /// A slideshow, which may run on a second display while another
    /// application has focus.
    Slideshow,
    /// A measurement window: a headless compositor never focuses it.
    Probe,
}

/// GPUI's default cap on an inactive window, which Leafturn keeps where it
/// keeps one.
pub const INACTIVE_FRAME_INTERVAL: Duration = Duration::from_micros(33_333);

/// The least time between two frames of an inactive window of `role`, or
/// `None` for the display rate.
#[must_use]
pub const fn inactive_frame_interval(role: WindowRole) -> Option<Duration> {
    match role {
        WindowRole::Reader | WindowRole::Settings => Some(INACTIVE_FRAME_INTERVAL),
        WindowRole::Companion | WindowRole::Slideshow | WindowRole::Probe => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readers_and_settings_keep_gpuis_cap_and_followers_draw_at_the_display_rate() {
        assert_eq!(
            gpui_kit::WindowOptions::default().inactive_frame_interval,
            Some(INACTIVE_FRAME_INTERVAL),
            "the settings window keeps GPUI's default; a Kit upgrade that moves it must revisit this"
        );
        assert_eq!(
            inactive_frame_interval(WindowRole::Reader),
            Some(INACTIVE_FRAME_INTERVAL)
        );
        assert_eq!(
            inactive_frame_interval(WindowRole::Settings),
            Some(INACTIVE_FRAME_INTERVAL)
        );
        for role in [
            WindowRole::Companion,
            WindowRole::Slideshow,
            WindowRole::Probe,
        ] {
            assert_eq!(inactive_frame_interval(role), None, "{role:?}");
        }
    }
}
