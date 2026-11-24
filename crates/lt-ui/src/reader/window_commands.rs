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

use gpui_kit::{Context, WeakFocusHandle, Window};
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
    /// a maximized one back to normal.
    fn toggle_maximized(&mut self, window: &mut Window) {
        if window.is_fullscreen() {
            window.toggle_fullscreen();
            if !self.chrome.maximized(window) {
                self.chrome.toggle_maximized(window);
            }
        } else {
            self.chrome.toggle_maximized(window);
        }
    }

    /// NeeView's `FocusMainView`: with `toggle`, the key sends the keyboard
    /// back to where it was when the page already has it, and otherwise the
    /// page takes it and remembers where it came from. With `close_panels`
    /// the side panel closes first. The page and its position never change.
    fn focus_reader(
        &mut self,
        close_panels: bool,
        toggle: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if toggle && self.focus.is_focused(window) {
            if let Some(handle) = self.focus_return.take().and_then(|weak| weak.upgrade()) {
                handle.focus(window, cx);
            }
            return;
        }
        if close_panels {
            self.page_list.open = false;
        }
        self.focus_return = toggle
            .then(|| window.focused(cx))
            .flatten()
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

    /// Whether every page command the reader was given has been answered, so
    /// the page on screen is the one reported as read.
    #[must_use]
    pub fn settled(&self) -> bool {
        self.completed_intent >= self.intent
    }
}

/// The focus the page took the keyboard from, for `FocusMainView` to give
/// back.
pub(super) type FocusReturn = Option<WeakFocusHandle>;

#[cfg(test)]
mod tests;
