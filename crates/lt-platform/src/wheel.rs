//! The user's pointer-wheel scroll setting.

/// The number of lines one wheel notch scrolls under the user's setting, or
/// `None` on platforms whose events already count notches themselves.
///
/// Windows scales a notch by this setting before it reaches GPUI, which is
/// the only place it can be undone. A page-at-a-time setting reports
/// `u32::MAX`.
#[must_use]
pub fn wheel_scroll_lines() -> Option<u32> {
    imp::wheel_scroll_lines()
}

/// The number of characters one tilt of the horizontal wheel scrolls under the
/// user's setting, or `None` where events already count notches themselves.
///
/// Windows scales a tilt by this setting, apart from the vertical one, before
/// it reaches GPUI.
#[must_use]
pub fn wheel_scroll_chars() -> Option<u32> {
    imp::wheel_scroll_chars()
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SPI_GETWHEELSCROLLCHARS, SPI_GETWHEELSCROLLLINES, SYSTEM_PARAMETERS_INFO_ACTION,
        SystemParametersInfoW,
    };

    fn setting(action: SYSTEM_PARAMETERS_INFO_ACTION) -> Option<u32> {
        let mut value: u32 = 0;
        // SAFETY: the wheel actions write one `UINT` through the pointer,
        // which refers to a live local of that type.
        let read =
            unsafe { SystemParametersInfoW(action, 0, std::ptr::from_mut(&mut value).cast(), 0) };
        (read != 0).then_some(value)
    }

    pub(super) fn wheel_scroll_lines() -> Option<u32> {
        setting(SPI_GETWHEELSCROLLLINES)
    }

    pub(super) fn wheel_scroll_chars() -> Option<u32> {
        setting(SPI_GETWHEELSCROLLCHARS)
    }
}

#[cfg(not(windows))]
mod imp {
    pub(super) fn wheel_scroll_lines() -> Option<u32> {
        None
    }

    pub(super) fn wheel_scroll_chars() -> Option<u32> {
        None
    }
}

#[cfg(test)]
mod tests {
    #[cfg(not(windows))]
    #[test]
    fn other_platforms_report_notches_themselves() {
        assert_eq!(super::wheel_scroll_lines(), None);
        assert_eq!(super::wheel_scroll_chars(), None);
    }

    #[cfg(windows)]
    #[test]
    fn windows_reports_a_setting() {
        assert!(super::wheel_scroll_lines().is_some());
        assert!(super::wheel_scroll_chars().is_some());
    }
}
