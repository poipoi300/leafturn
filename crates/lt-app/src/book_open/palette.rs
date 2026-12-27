//! The book commands the reader hands to the application, from its keymap
//! and its command palette alike: opening, reloading and closing the
//! window's book, moving to a neighbouring book, its bookmark and its
//! pages in the current playlist, and closing the application.

use std::sync::Arc;

use gpui_kit::{AnyWindowHandle, App, WindowId};
use lt_command::{Argument, CommandId, Invocation, ReaderState};
use lt_core::slider::Direction;
use lt_ui::reader::{CommandHost, PlaylistMarks};

use super::ReaderLaunch;
use crate::adjacent::{ActiveBooks, Status};

/// The launch, as the reader's host for book commands.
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
                | CommandId::PlaylistPageToggle
                | CommandId::PreviousPlaylistMark
                | CommandId::NextPlaylistMark
                | CommandId::CloseApplication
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
            book.can_playlist = self.0.library.is_some();
            book.bookmarked = match (&self.0.library, &status) {
                (Some(library), Some(Status::Open(root))) => library.is_bookmarked(root),
                _ => false,
            };
        }
    }

    /// Each command acts on the reader window that ran it, even when another
    /// window has become active since.
    fn run(&self, invocation: Invocation, window: AnyWindowHandle, cx: &mut App) {
        let Some(window) = super::ReaderWindow::from_window(window, cx) else {
            return;
        };
        let launch = &self.0;
        match invocation.id() {
            CommandId::OpenBook => launch.prompt_for(false, window, cx),
            CommandId::ReloadBook => launch.reload(window, cx),
            CommandId::CloseBook => launch.close(window, cx),
            id @ (CommandId::PreviousBook | CommandId::NextBook | CommandId::ParentBook) => {
                launch.open_adjacent(id, window, cx);
            }
            CommandId::CloseApplication => launch.close_application(cx),
            CommandId::BookmarkToggle => {
                // The registry gives the command its toggle by default.
                if let Some(Argument::Toggle(mode)) = invocation.argument() {
                    launch.bookmark_book(mode, window, cx);
                }
            }
            CommandId::PlaylistPageToggle => {
                if let Some(Argument::Toggle(mode)) = invocation.argument() {
                    launch.toggle_playlist_page(mode, window, cx);
                }
            }
            id @ (CommandId::PreviousPlaylistMark | CommandId::NextPlaylistMark) => {
                let direction = if id == CommandId::NextPlaylistMark {
                    Direction::Forward
                } else {
                    Direction::Backward
                };
                let _ = window.update(cx, |reader, window, cx| {
                    reader.move_to_playlist_mark(direction, window, cx);
                });
            }
            _ => {}
        }
    }

    fn playlist_marks(&self, window: WindowId, cx: &App) -> Option<Arc<PlaylistMarks>> {
        ActiveBooks::playlist(window, cx)?.marks()
    }
}
