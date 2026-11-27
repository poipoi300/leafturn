//! The reader's window commands: fullscreen, maximize and returning the
//! keyboard to the page (`window.fullscreen`, `window.maximize` and
//! `window.focus.reader`), which NeeView 46.3 names `ToggleFullScreen`,
//! `SetFullScreen`, `CancelFullScreen`, `ToggleWindowMaximize` and
//! `FocusMainView`.
//!
//! None of them touches the reading cursor. A fullscreen change resizes the
//! window and the reader fits the page it already shows to the new viewport,
//! as it does for any resize; the keyboard stays where it was. The commands
//! change the platform window and read their state back from it, so what the
//! registry reports as checked is what the window is doing.

use gpui_kit::{Context, FocusHandle, WeakFocusHandle, Window};
use lt_command::{Argument, CommandId, Invocation, ToggleMode};

use super::ReaderView;

/// What the platform window offers for maximizing. GPUI's own test window
/// cannot maximize, so the reader reaches the real call through this seam.
pub(super) trait Chrome {
    /// Whether the window is maximized.
    fn maximized(&self, window: &Window) -> bool;

    /// Maximizes the window, or restores it when it is maximized.
    fn toggle_maximized(&mut self, window: &mut Window);
}

/// The platform's maximize.
pub(super) struct NativeChrome;

impl Chrome for NativeChrome {
    fn maximized(&self, window: &Window) -> bool {
        window.is_maximized()
    }

    fn toggle_maximized(&mut self, window: &mut Window) {
        window.zoom_window();
    }
}

impl ReaderView {
    /// Runs `window.fullscreen`, `window.maximize` or `window.focus.reader`.
    pub(super) fn dispatch_window(
        &mut self,
        command: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match (command.id(), command.argument()) {
            (CommandId::Fullscreen, Some(Argument::Toggle(mode))) => {
                // The window's last word about fullscreen is this one.
                self.maximize_after_fullscreen = false;
                let target = match mode {
                    ToggleMode::Toggle => !window.is_fullscreen(),
                    ToggleMode::On => true,
                    ToggleMode::Off => false,
                };
                if target != window.is_fullscreen() {
                    window.toggle_fullscreen();
                    cx.notify();
                }
                true
            }
            (CommandId::MaximizeWindow, _) => {
                self.toggle_maximized(window);
                cx.notify();
                true
            }
            (
                CommandId::FocusReader,
                Some(Argument::Focus {
                    close_panels,
                    toggle,
                }),
            ) => {
                self.focus_reader(close_panels, toggle, window, cx);
                true
            }
            _ => false,
        }
    }

    /// Whether the window is maximized. Fullscreen is a state of its own, as
    /// in NeeView, so a fullscreen window is not maximized.
    pub(super) fn maximized(&self, window: &Window) -> bool {
        !window.is_fullscreen() && self.chrome.maximized(window)
    }

    /// NeeView's `ToggleMaximize` takes a fullscreen window to maximized, and
    /// a maximized one back to normal. Leaving fullscreen is the platform's
    /// to finish, so the maximize waits for the window to be out of it.
    fn toggle_maximized(&mut self, window: &mut Window) {
        if window.is_fullscreen() {
            window.toggle_fullscreen();
            self.maximize_after_fullscreen = true;
        } else {
            self.maximize_after_fullscreen = false;
            self.chrome.toggle_maximized(window);
        }
    }

    /// Maximizes a window that has left fullscreen for `ToggleWindowMaximize`.
    pub(super) fn finish_maximize(&mut self, window: &mut Window) {
        if self.maximize_after_fullscreen && !window.is_fullscreen() {
            self.maximize_after_fullscreen = false;
            if !self.chrome.maximized(window) {
                self.chrome.toggle_maximized(window);
            }
        }
    }

    /// Whether `handle` is a panel that is on screen, or not a panel at all.
    /// One of the Effects panel's controls counts when the panel draws it.
    pub(super) fn on_screen(&self, handle: &FocusHandle) -> bool {
        if *handle == self.page_list.focus {
            self.page_list.open
        } else if *handle == self.history.focus {
            self.history.open
        } else if *handle == self.file_info.focus {
            self.file_info.open
        } else if self.effects.owns(handle) {
            self.effects.active_controls().contains(handle)
        } else if *handle == self.page_slider.focus {
            self.page_slider.visible
        } else if *handle == self.filmstrip.focus {
            self.filmstrip.visible
        } else {
            true
        }
    }

    /// NeeView's `FocusMainView`: with `toggle`, the key sends the keyboard
    /// back to where it was when the page already has it, and otherwise the
    /// page takes it and remembers where it came from. With `close_panels`
    /// the side panels close first. The page and its position never change.
    fn focus_reader(
        &mut self,
        close_panels: bool,
        toggle: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if toggle && self.focus.is_focused(window) {
            let handle = self.focus_return.take().and_then(|weak| weak.upgrade());
            if let Some(handle) = handle.filter(|handle| self.on_screen(handle)) {
                handle.focus(window, cx);
            }
            return;
        }
        let from = toggle.then(|| window.focused(cx)).flatten();
        if close_panels {
            self.page_list.open = false;
            self.history.open = false;
            self.file_info.open = false;
            self.effects.open = false;
        }
        self.focus_return = from
            .filter(|handle| self.on_screen(handle))
            .map(|handle| handle.downgrade());
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// Escape leaves fullscreen when nothing else has taken it: the keymap,
    /// a panel with the keyboard and the palette decide first. Returns
    /// whether the key was used up.
    pub(super) fn escape_fullscreen(
        &mut self,
        held: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !window.is_fullscreen() {
            return false;
        }
        if !held {
            let leave = CommandId::Fullscreen
                .spec()
                .invocation(Some(Argument::Toggle(ToggleMode::Off)))
                .expect("fullscreen takes a toggle");
            self.dispatch_window(leave, window, cx);
        }
        true
    }

    /// Whether the loader has answered the reader's page commands and holds
    /// no unacknowledged strip position.
    #[must_use]
    pub fn settled(&self) -> bool {
        self.completed_intent >= self.intent && self.pending_strip_position.is_none()
    }
}

/// The focus the page took the keyboard from, for `FocusMainView` to give
/// back.
pub(super) type FocusReturn = Option<WeakFocusHandle>;

#[cfg(test)]
mod tests;
