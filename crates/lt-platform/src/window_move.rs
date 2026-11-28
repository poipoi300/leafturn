//! Starting the window system's own move of a window from a mouse drag.
//!
//! GPUI hands a Wayland, X11 or macOS window to the compositor with
//! `start_window_move`. Its Windows backend leaves that call empty, so the
//! reader asks Windows itself. A window is moved there by sending it the
//! `WM_SYSCOMMAND` a click on the title bar would, `SC_MOVE | HTCAPTION`,
//! which `DefWindowProc` answers with its own move loop that follows the
//! mouse until the button comes up.
//!
//! That loop must not start from inside the message that is handling the
//! press: it dispatches messages of its own, and GPUI's window procedure is
//! still holding its state then. So the command is posted, not sent, and runs
//! once that procedure has returned. The window's capture is let go first,
//! since GPUI captures the mouse on a press and the move loop takes it.

/// `WM_SYSCOMMAND`: a command of the window's system menu.
pub const WM_SYSCOMMAND: u32 = 0x0112;
/// `SC_MOVE`: the system menu's Move.
pub const SC_MOVE: u32 = 0xF010;
/// `HTCAPTION`: a hit on the title bar, which makes the move follow the mouse
/// instead of the keyboard.
pub const HTCAPTION: u32 = 2;

/// A window message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Message {
    /// The message number.
    pub id: u32,
    /// Its `WPARAM`.
    pub wparam: usize,
    /// Its `LPARAM`.
    pub lparam: isize,
}

/// The message that moves a window with the mouse, as a drag of its title
/// bar does.
#[must_use]
pub const fn drag_message() -> Message {
    Message {
        id: WM_SYSCOMMAND,
        wparam: (SC_MOVE | HTCAPTION) as usize,
        lparam: 0,
    }
}

/// The two Windows calls a move needs, so the order they are made in can be
/// tested where Windows is not.
pub trait Calls {
    /// Lets go of the mouse capture the window holds.
    fn release_capture(&mut self);

    /// Queues `message` for the window `hwnd` and returns whether it was.
    fn post(&mut self, hwnd: isize, message: Message) -> bool;
}

/// Starts moving the window `hwnd` with `calls`, which is queued rather than
/// run. Returns whether it was. A null handle is no window.
pub fn start_with(calls: &mut impl Calls, hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    calls.release_capture();
    calls.post(hwnd, drag_message())
}

/// Starts moving the window `hwnd`, a Win32 `HWND`, with the mouse.
#[cfg(windows)]
pub fn start(hwnd: isize) -> bool {
    start_with(&mut Native, hwnd)
}

#[cfg(windows)]
struct Native;

#[cfg(windows)]
impl Calls for Native {
    fn release_capture(&mut self) {
        // SAFETY: no pointers; it releases the calling thread's capture, if
        // it has one. Failing leaves the window as it was.
        unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture() };
    }

    fn post(&mut self, hwnd: isize, message: Message) -> bool {
        // SAFETY: no pointers; the system checks the handle, and a message to
        // a window that is gone is refused with an error.
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                hwnd as windows_sys::Win32::Foundation::HWND,
                message.id,
                message.wparam,
                message.lparam,
            ) != 0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Recorder {
        calls: Vec<String>,
        accept: bool,
    }

    impl Calls for Recorder {
        fn release_capture(&mut self) {
            self.calls.push("release".into());
        }

        fn post(&mut self, hwnd: isize, message: Message) -> bool {
            self.calls.push(format!("post {hwnd} {message:?}"));
            self.accept
        }
    }

    #[test]
    fn the_message_is_the_title_bar_drag_of_the_system_menu() {
        let message = drag_message();
        assert_eq!(message.id, 0x0112);
        assert_eq!(message.wparam, 0xF012);
        assert_eq!(message.lparam, 0);
    }

    #[test]
    fn the_capture_is_let_go_before_the_move_is_posted() {
        let mut calls = Recorder {
            accept: true,
            ..Recorder::default()
        };
        assert!(start_with(&mut calls, 0x1234));
        assert_eq!(
            calls.calls,
            [
                "release".to_owned(),
                format!("post 4660 {:?}", drag_message())
            ]
        );
    }

    #[test]
    fn a_refused_post_is_reported_and_a_null_window_is_left_alone() {
        let mut calls = Recorder::default();
        assert!(!start_with(&mut calls, 7));
        assert_eq!(calls.calls.len(), 2);
        let mut calls = Recorder {
            accept: true,
            ..Recorder::default()
        };
        assert!(!start_with(&mut calls, 0));
        assert!(calls.calls.is_empty(), "nothing is asked of Windows");
    }

    #[cfg(windows)]
    #[test]
    fn the_constants_are_windows_own() {
        use windows_sys::Win32::UI::WindowsAndMessaging as w;
        assert_eq!(WM_SYSCOMMAND, w::WM_SYSCOMMAND);
        assert_eq!(SC_MOVE, w::SC_MOVE);
        assert_eq!(HTCAPTION, w::HTCAPTION);
    }

    #[cfg(windows)]
    #[test]
    fn a_window_that_is_not_there_is_refused() {
        // 0xDEAD is no window of this process.
        assert!(!start(0xDEAD));
    }
}
