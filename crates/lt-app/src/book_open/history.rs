//! The library behind each reader's recent-books panel: what it lists, and
//! reopening a book as every other book opens, at its remembered page.

use std::path::Path;

use gpui_kit::{AnyWindowHandle, App};
use lt_catalog::store::{BookResolution, RecentBook as Remembered};
use lt_command::CommandId;
use lt_platform::OpenError;
use lt_ui::reader::{HistoryHost, ReaderView, RecentBook, Unavailable, Unreachable};

use super::{ReaderLaunch, flow};
use crate::adjacent::ActiveBooks;

/// The launch, as the history panel's library.
pub(super) struct RecentBooks(pub ReaderLaunch);

impl HistoryHost for RecentBooks {
    fn recent(&self, _: &App) -> Result<Vec<RecentBook>, String> {
        let library = self.0.library.as_ref().ok_or("No library is open")?;
        Ok(library.recent()?.into_iter().map(row).collect())
    }

    /// Replaces the window's book as moving to a neighbouring book does, so
    /// the book's memory decides where it opens and the book it leaves is
    /// saved. The registry decides from how opening the window's book has
    /// gone, and a book that has gone since it was listed is refused.
    fn reopen(
        &self,
        book: &RecentBook,
        window: AnyWindowHandle,
        cx: &mut App,
    ) -> Result<(), String> {
        let window = window
            .downcast::<ReaderView>()
            .ok_or("This window is not a reader")?;
        let path = book
            .path
            .clone()
            .ok_or_else(|| Unreachable::Unresolved.reason().to_owned())?;
        let status = ActiveBooks::status(window.window_id(), cx);
        flow::gate(CommandId::OpenBook, status.as_ref(), false)
            .map_err(|reason| Unavailable::Disabled(reason).text().to_lowercase())?;
        std::fs::metadata(&path).map_err(|error| OpenError::from_io(&path, &error).to_string())?;
        self.0
            .clone()
            .replace(path, window, cx)
            .map_err(|error| error.to_string())
    }
}

/// How the panel shows a book the library remembers. A book with a
/// confirmed path is missing when nothing is there now.
pub(super) fn row(remembered: Remembered) -> RecentBook {
    let Remembered {
        entry,
        book,
        origin,
    } = remembered;
    let (path, unreachable) = match book.resolution {
        BookResolution::Mapped {
            path,
            confirmed: true,
        } => {
            // Any other failure is the reopen's to report, with its reason.
            let missing = std::fs::metadata(&path)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
            (Some(path), missing.then_some(Unreachable::Missing))
        }
        // A hint may still name a place inside an archive. Only a resolver
        // confirms it, so the book cannot be opened from it.
        BookResolution::Mapped { .. } | BookResolution::Unresolved => {
            (None, Some(Unreachable::Unresolved))
        }
        BookResolution::Virtual => (None, Some(Unreachable::Virtual)),
    };
    let name = match (&path, &origin) {
        (Some(path), _) => file_name(path),
        (None, Some(origin)) => legacy_name(&origin.spelling),
        (None, None) => format!("Book {}", entry.book.get()),
    };
    RecentBook {
        key: entry.book.get(),
        name,
        path,
        page: book
            .memory
            .map(|memory| memory.setting.page)
            .filter(|page| !page.is_empty()),
        unreachable,
    }
}

pub(super) fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// The last component of a NeeView location, which may use either
/// separator and end in one, or the whole spelling when it has none.
pub(super) fn legacy_name(spelling: &str) -> String {
    spelling
        .trim_end_matches(['\\', '/'])
        .rsplit(['\\', '/'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(spelling)
        .to_owned()
}

#[cfg(test)]
mod tests;
