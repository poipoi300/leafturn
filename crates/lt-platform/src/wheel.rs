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

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SPI_GETWHEELSCROLLLINES, SystemParametersInfoW,
    };

    pub(super) fn wheel_scroll_lines() -> Option<u32> {
        let mut lines: u32 = 0;
        // SAFETY: SPI_GETWHEELSCROLLLINES writes one `UINT` through the
        // pointer, which refers to a live local of that type.
        let read = unsafe {
            SystemParametersInfoW(
                SPI_GETWHEELSCROLLLINES,
                0,
                std::ptr::from_mut(&mut lines).cast(),
                0,
            )
        };
        (read != 0).then_some(lines)
    }
}

#[cfg(not(windows))]
mod imp {
    pub(super) fn wheel_scroll_lines() -> Option<u32> {
        None
    }
}

#[cfg(test)]
mod tests {
    #[cfg(not(windows))]
    #[test]
    fn other_platforms_report_notches_themselves() {
        assert_eq!(super::wheel_scroll_lines(), None);
    }

    #[cfg(windows)]
    #[test]
    fn windows_reports_a_setting() {
        assert!(super::wheel_scroll_lines().is_some());
    }
}
