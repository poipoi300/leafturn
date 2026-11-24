//! The book commands a reader's command palette offers, run as their
//! shortcuts run them: opening, reloading and closing the window's book,
//! moving to a neighbouring book, and its bookmark.

use gpui_kit::{AnyWindowHandle, App, WindowId};
use lt_command::{Argument, CommandId, Invocation, ReaderState, ToggleMode};
use lt_ui::reader::CommandHost;

use super::ReaderLaunch;
use crate::adjacent::{ActiveBooks, Status};

/// The launch, as the palette's host for book commands.
pub(super) struct PaletteCommands(pub ReaderLaunch);

impl CommandHost for PaletteCommands {
    fn runs(&self, id: CommandId) -> bool {
        matches!(
            id,
            CommandId::OpenBook
                | CommandId::ReloadBook
                | CommandId::CloseBook
                | CommandId::PreviousBook
                | CommandId::NextBook
                | CommandId::ParentBook
                | CommandId::BookmarkToggle
        )
    }

    /// How opening the window's book went decides what can run. A move
    /// lists the folder around the book only when it runs, so until then
    /// each one is offered, and the move says why if it finds nothing.
    fn describe(&self, window: WindowId, state: &mut ReaderState, cx: &App) {
        let status = ActiveBooks::status(window, cx);
        state.loading |= status == Some(Status::Loading);
        state.retryable =
            status == Some(Status::Failed) && ActiveBooks::address(window, cx).is_some();
        if let Some(book) = state.book.as_mut() {
            book.has_previous_book = true;
            book.has_next_book = true;
            book.has_parent = true;
            book.can_bookmark = self.0.library.is_some();
            book.bookmarked = match (&self.0.library, &status) {
                (Some(library), Some(Status::Open(root))) => library.is_bookmarked(root),
                _ => false,
            };
        }
    }

    /// The palette runs in the window it opened in, which is the active one,
    /// as it is for the shortcuts.
    fn run(&self, invocation: Invocation, _: AnyWindowHandle, cx: &mut App) {
        let launch = &self.0;
        match invocation.id() {
            CommandId::OpenBook => launch.prompt(false, cx),
            CommandId::ReloadBook => launch.reload_active(cx),
            CommandId::CloseBook => launch.close_active(cx),
            id @ (CommandId::PreviousBook | CommandId::NextBook | CommandId::ParentBook) => {
                launch.move_book(id, cx);
            }
            CommandId::BookmarkToggle => {
                let mode = match invocation.argument() {
                    Some(Argument::Toggle(mode)) => mode,
                    _ => ToggleMode::Toggle,
                };
                launch.bookmark_active(mode, cx);
            }
            _ => {}
        }
    }
}
