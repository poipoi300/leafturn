//! Startup messages the user must act on, shown where they can be read.
//!
//! A launch always writes these messages to standard error. When nothing
//! carries standard error to a person, it also shows them in an alert. On
//! Windows that is a launch from Explorer, the Start menu, an association or
//! a drag onto the program: each gets a console of its own that closes with
//! the launch.
//!
//! [`alert`] blocks until the user dismisses it. Show one before the event
//! loop runs or after it has returned, and with nothing held that a second
//! launch waits on, such as the instance server.

use std::io::{self, Write};

/// What a message means for the launch that shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Urgency {
    /// The launch ends without opening a window.
    Failure,
    /// The launch goes on without something the user can restore.
    Recovery,
}

/// Where the launch's standard error goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StandardError {
    /// There is no standard error, as in a program built for the Windows
    /// GUI subsystem.
    Missing,
    /// A console only this launch uses, which closes when the launch ends.
    OwnConsole,
    /// A console another program, such as a shell, also uses.
    SharedConsole,
    /// A file, a pipe or a device that whatever started the launch chose.
    Redirected,
}

impl StandardError {
    /// Reads what Windows says about the standard error handle: whether
    /// there is a usable `handle`, whether it is a `console`, and how many
    /// `processes` use that console. A failed count reads as 0, as the
    /// call returns it, and is taken as a console of the launch's own.
    #[must_use]
    pub fn classify(handle: bool, console: bool, processes: u32) -> Self {
        match (handle, console) {
            (false, _) => Self::Missing,
            (true, false) => Self::Redirected,
            (true, true) if processes > 1 => Self::SharedConsole,
            (true, true) => Self::OwnConsole,
        }
    }

    /// This process's standard error. Off Windows a person or a log reads
    /// it, so it counts as redirected.
    #[must_use]
    pub fn of_process() -> Self {
        imp::standard_error()
    }

    /// Whether a person or a program reads what is written there.
    #[must_use]
    pub fn is_read(self) -> bool {
        matches!(self, Self::SharedConsole | Self::Redirected)
    }
}

/// Writes `text` to standard error, then shows it in an alert if nobody
/// reads standard error.
pub fn show(urgency: Urgency, text: &str) {
    show_to(
        urgency,
        text,
        StandardError::of_process(),
        &mut io::stderr(),
        &mut imp::alert,
    );
}

/// Shows `text` in an alert if nobody reads standard error, for a message
/// already written there.
pub fn alert(urgency: Urgency, text: &str) {
    alert_to(urgency, text, StandardError::of_process(), &mut imp::alert);
}

/// [`show`] with `stream` as standard error, written through `stderr`, and
/// `present` as the alert.
pub fn show_to(
    urgency: Urgency,
    text: &str,
    stream: StandardError,
    stderr: &mut dyn Write,
    present: &mut dyn FnMut(Urgency, &str),
) {
    // Nothing better can be done with a failed write: the alert, if any,
    // still shows the message.
    let _ = writeln!(stderr, "{text}");
    alert_to(urgency, text, stream, present);
}

/// [`alert`] with `stream` as standard error and `present` as the alert.
pub fn alert_to(
    urgency: Urgency,
    text: &str,
    stream: StandardError,
    present: &mut dyn FnMut(Urgency, &str),
) {
    if !stream.is_read() {
        present(urgency, &alert_text(text));
    }
}

/// The most lines an alert shows. A drop of many files that cannot open
/// gives one line each; standard error keeps them all.
const ALERT_LINES: usize = 12;

/// `text` cut to [`ALERT_LINES`] lines, with a count of those left out.
fn alert_text(text: &str) -> String {
    let total = text.lines().count();
    if total <= ALERT_LINES {
        return text.to_owned();
    }
    let mut shown: Vec<&str> = text.lines().take(ALERT_LINES - 1).collect();
    let more = format!("…and {} more", total - shown.len());
    shown.push(&more);
    shown.join("\n")
}

/// `text` as a NUL-terminated wide string, with any NUL inside it, which
/// would end the string early, replaced.
#[cfg_attr(not(windows), allow(dead_code))]
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16()
        .map(|unit| if unit == 0 { 0xFFFD } else { unit })
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
mod imp {
    use super::{StandardError, Urgency, wide};
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{
        CONSOLE_MODE, GetConsoleMode, GetConsoleProcessList, GetStdHandle, STD_ERROR_HANDLE,
    };
    use windows_sys::Win32::System::StationsAndDesktops::{
        GetProcessWindowStation, GetUserObjectInformationW, UOI_FLAGS, USEROBJECTFLAGS,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MB_ICONERROR, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MessageBoxW, WSF_VISIBLE,
    };

    pub(super) fn standard_error() -> StandardError {
        // SAFETY: no pointers; it returns the process's handle, or null or
        // `INVALID_HANDLE_VALUE` when there is none.
        let handle = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
        let usable = !handle.is_null() && handle != INVALID_HANDLE_VALUE;
        let mut mode: CONSOLE_MODE = 0;
        // SAFETY: `mode` is a live local the call writes one value to. It
        // fails on a handle that is not a console.
        let console = usable && unsafe { GetConsoleMode(handle, &raw mut mode) } != 0;
        let mut processes = [0u32; 1];
        // SAFETY: the call writes at most one id into the one-element
        // buffer, and returns the full count, or 0 on failure.
        let count = if console {
            unsafe { GetConsoleProcessList(processes.as_mut_ptr(), 1) }
        } else {
            0
        };
        StandardError::classify(usable, console, count)
    }

    /// Whether this process's window station is the one on the screen. A
    /// service's or a scheduled task's is not, and an alert there would
    /// wait forever for a click nobody can give.
    fn visible_station() -> bool {
        // SAFETY: no pointers; null when the call fails.
        let station = unsafe { GetProcessWindowStation() };
        if station.is_null() {
            return false;
        }
        let mut flags = USEROBJECTFLAGS {
            fInherit: 0,
            fReserved: 0,
            dwFlags: 0,
        };
        let mut needed = 0u32;
        // SAFETY: `flags` is a live local of the size passed, which the call
        // fills, and `needed` a live local it writes one value to.
        let read = unsafe {
            GetUserObjectInformationW(
                station,
                UOI_FLAGS,
                (&raw mut flags).cast(),
                u32::try_from(size_of::<USEROBJECTFLAGS>()).expect("a small struct"),
                &raw mut needed,
            )
        };
        read != 0 && flags.dwFlags & WSF_VISIBLE.cast_unsigned() != 0
    }

    pub(super) fn alert(urgency: Urgency, text: &str) {
        if !visible_station() {
            return;
        }
        let icon = match urgency {
            Urgency::Failure => MB_ICONERROR,
            Urgency::Recovery => MB_ICONWARNING,
        };
        let (text, title) = (wide(text), wide("Leafturn"));
        // SAFETY: both strings are NUL-terminated and outlive the call. A
        // null owner shows the alert on its own.
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                title.as_ptr(),
                MB_OK | icon | MB_SETFOREGROUND,
            );
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{StandardError, Urgency};

    pub(super) fn standard_error() -> StandardError {
        StandardError::Redirected
    }

    pub(super) fn alert(_: Urgency, _: &str) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_error_is_read_only_through_a_shared_console_or_a_redirect() {
        let cases = [
            ((false, false, 0), StandardError::Missing, false),
            ((false, true, 3), StandardError::Missing, false),
            ((true, false, 0), StandardError::Redirected, true),
            ((true, false, 2), StandardError::Redirected, true),
            // An Explorer launch: the console is the launch's alone.
            ((true, true, 1), StandardError::OwnConsole, false),
            // The count failed.
            ((true, true, 0), StandardError::OwnConsole, false),
            // A launch from a shell, which shares its console.
            ((true, true, 2), StandardError::SharedConsole, true),
        ];
        for ((handle, console, processes), stream, read) in cases {
            let classified = StandardError::classify(handle, console, processes);
            assert_eq!(classified, stream, "{handle} {console} {processes}");
            assert_eq!(classified.is_read(), read, "{stream:?}");
        }
    }

    #[test]
    fn a_message_goes_to_standard_error_and_to_an_alert_only_when_unread() {
        for (stream, alerted) in [
            (StandardError::Missing, true),
            (StandardError::OwnConsole, true),
            (StandardError::SharedConsole, false),
            (StandardError::Redirected, false),
        ] {
            for urgency in [Urgency::Failure, Urgency::Recovery] {
                let mut written = Vec::new();
                let mut shown = Vec::new();
                show_to(
                    urgency,
                    "Remove the link and retry",
                    stream,
                    &mut written,
                    &mut |urgency, text| shown.push((urgency, text.to_owned())),
                );
                assert_eq!(written, b"Remove the link and retry\n");
                let expected = alerted
                    .then(|| (urgency, "Remove the link and retry".to_owned()))
                    .into_iter()
                    .collect::<Vec<_>>();
                assert_eq!(shown, expected, "{stream:?}");
            }
        }
    }

    #[test]
    fn an_alert_for_a_message_already_written_writes_nothing_more() {
        let mut shown = Vec::new();
        alert_to(
            Urgency::Failure,
            "held",
            StandardError::OwnConsole,
            &mut |_, text| shown.push(text.to_owned()),
        );
        alert_to(
            Urgency::Failure,
            "held",
            StandardError::SharedConsole,
            &mut |_, text| shown.push(text.to_owned()),
        );
        assert_eq!(shown, ["held"]);
    }

    #[test]
    fn a_long_message_is_cut_in_the_alert_and_kept_on_standard_error() {
        let text = (1..=20)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut written = Vec::new();
        let mut shown = String::new();
        show_to(
            Urgency::Failure,
            &text,
            StandardError::Missing,
            &mut written,
            &mut |_, alert| shown = alert.to_owned(),
        );
        assert_eq!(written, format!("{text}\n").into_bytes());
        let lines: Vec<&str> = shown.lines().collect();
        assert_eq!(lines.len(), ALERT_LINES);
        assert_eq!(lines[0], "line 1");
        assert_eq!(lines[ALERT_LINES - 2], "line 11");
        assert_eq!(lines[ALERT_LINES - 1], "…and 9 more");
        let exact = text
            .lines()
            .take(ALERT_LINES)
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(alert_text(&exact), exact);
    }

    #[test]
    fn a_wide_string_ends_once_whatever_the_text_holds() {
        assert_eq!(wide("a\0b"), [u16::from(b'a'), 0xFFFD, u16::from(b'b'), 0]);
        assert_eq!(wide(""), [0]);
        assert_eq!(wide("é"), [0xE9, 0]);
    }

    #[cfg(not(windows))]
    #[test]
    fn off_windows_this_process_writes_where_it_is_read() {
        assert_eq!(StandardError::of_process(), StandardError::Redirected);
        // Neither call shows an alert; both return immediately.
        show(Urgency::Failure, "nothing to show");
        alert(Urgency::Failure, "nothing to show");
    }
}
