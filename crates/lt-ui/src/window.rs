//! The one way Leafturn opens a window.
//!
//! The desktop and its taskbar match a window to Leafturn's `.desktop` file,
//! the Flatpak's included, by its Wayland `app_id` or X11 `WM_CLASS`. GPUI
//! takes that id only from `WindowOptions::app_id`, with no application-wide
//! default, and a window opened without it shows as an unknown application
//! (#376). These openers set it on every window; the workspace `clippy.toml`
//! refuses GPUI's own openers anywhere else, so a new window cannot leave it
//! out.

use gpui_kit::{AnyWindowHandle, App, Entity, Render, Result, Window, WindowHandle, WindowOptions};

/// `options` with the application id every Leafturn window carries,
/// `lt_platform::APP_ID`, in place of any other.
#[must_use]
fn identified(options: WindowOptions) -> WindowOptions {
    WindowOptions {
        app_id: Some(lt_platform::APP_ID.to_owned()),
        ..options
    }
}

/// Opens a window whose root view `build` makes, as `App::open_window` does,
/// with `options`' app id replaced by `lt_platform::APP_ID`.
///
/// # Errors
///
/// Returns the platform error if the window cannot be opened.
#[expect(
    clippy::disallowed_methods,
    reason = "the opener that gives every window Leafturn's app id (#376)"
)]
pub fn open<V: Render + 'static>(
    options: WindowOptions,
    cx: &mut App,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<V>,
) -> Result<WindowHandle<V>> {
    cx.open_window(identified(options), build)
}

/// Opens a window whose content `build` makes inside a Kit root, as
/// `gpui_kit::open_window` does, with `options`' app id replaced by
/// `lt_platform::APP_ID`.
///
/// # Errors
///
/// Returns the platform error if the window cannot be opened.
#[expect(
    clippy::disallowed_methods,
    reason = "the opener that gives every window Leafturn's app id (#376)"
)]
pub fn open_in_root<V: Render>(
    options: WindowOptions,
    cx: &mut App,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<V>,
) -> Result<(AnyWindowHandle, Entity<V>)> {
    gpui_kit::open_window(identified(options), cx, build)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identified_options_carry_the_app_id_whatever_the_caller_set() {
        for app_id in [None, Some("leafturn".to_owned())] {
            let options = identified(WindowOptions {
                app_id,
                is_resizable: false,
                ..WindowOptions::default()
            });
            assert_eq!(options.app_id.as_deref(), Some(lt_platform::APP_ID));
            assert!(!options.is_resizable, "the other options are kept");
        }
    }

    #[test]
    fn both_openers_hand_the_platform_leafturns_app_id() {
        use gpui_kit::{AppContext as _, Empty};

        let mut app = crate::reader::AccessKitApp::new();
        let asked = || WindowOptions {
            app_id: Some("leafturn".to_owned()),
            ..WindowOptions::default()
        };
        let (plain, rooted) = app.update(|cx| {
            gpui_kit::init(cx);
            let plain = open(asked(), cx, |_, cx| cx.new(|_| Empty)).unwrap();
            let (rooted, _) = open_in_root(asked(), cx, |_, cx| cx.new(|_| Empty)).unwrap();
            (plain.into(), rooted)
        });
        for window in [plain, rooted] {
            assert_eq!(app.app_id(window).as_deref(), Some(lt_platform::APP_ID));
        }
    }
}
