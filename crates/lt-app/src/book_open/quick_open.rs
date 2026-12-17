//! The live reader's quick-open sources and book preparation.

use std::path::PathBuf;

use gpui_kit::{AnyWindowHandle, App, Task};
use lt_catalog::{
    playlist::loose_file_name,
    store::{
        BookId, BookResolution, BookmarkNodeId, BookmarkNodeKind, Catalog, EntryId, LocationState,
        PlaylistEntry, StoreError,
    },
};
use lt_command::CommandId;
use lt_core::locator::PageLocator;
use lt_ui::reader::{
    Collection, QuickOpenCommit, QuickOpenHost, QuickOpenItem, QuickOpenLibrary,
    QuickOpenSelection, ReaderView, Unavailable, Unreachable,
};

use super::{Opening, ReaderLaunch, flow, history};
use crate::{adjacent::ActiveBooks, reader_window::ReaderWindow};

pub(super) struct LibraryItems(pub ReaderLaunch);

impl QuickOpenHost for LibraryItems {
    fn snapshot(&self, cx: &App) -> Task<QuickOpenLibrary> {
        let library = self.0.library.clone().expect("the host has a library");
        cx.background_executor().spawn(async move {
            let flushed = library.handle().flush().map_err(|error| error.to_string());
            let catalog = match library.read_only() {
                Ok(catalog) => catalog,
                Err(error) => {
                    let error = error.to_string();
                    return QuickOpenLibrary {
                        recent: Err(error.clone()),
                        items: Err(error),
                    };
                }
            };
            QuickOpenLibrary {
                recent: flushed
                    .and_then(|()| catalog.recent_books().map_err(|error| error.to_string()))
                    .map(|books| books.into_iter().map(history::row).collect()),
                items: rows(&catalog)
                    .map(|rows| rows.into_iter().map(Row::into_item).collect())
                    .map_err(|error| error.to_string()),
            }
        })
    }

    fn prepare(
        &self,
        selection: QuickOpenSelection,
        window: AnyWindowHandle,
        cx: &mut App,
    ) -> Task<Result<QuickOpenCommit, String>> {
        let Some(window) = ReaderWindow::from_window(window, cx) else {
            return Task::ready(Err("This window is not a reader".into()));
        };
        let status = ActiveBooks::status(window.window_id(), cx);
        if let Err(reason) = flow::gate(CommandId::OpenBook, status.as_ref(), false) {
            return Task::ready(Err(Unavailable::Disabled(reason).text().to_lowercase()));
        }
        let mut launch = self.0.clone().edited(cx);
        let Ok(current) = window.update(cx, |reader, window, cx| {
            if let Some(scale) = reader.commit_active_drag(window, cx) {
                ActiveBooks::set_base_scale(window.window_handle().window_id(), scale, cx);
            }
            reader.book_setting().clone()
        }) else {
            return Task::ready(Err("The reader window has closed".into()));
        };
        launch.settings.current_book = current;

        let on_worker = launch.clone();
        let prepared = cx.background_executor().spawn(async move {
            let target = on_worker.quick_open_target(selection)?;
            let path = target.path.map_err(|why| why.reason().to_owned())?;
            let book = on_worker.prepare_book(&path, None, None, target.page.as_ref())?;
            Ok::<_, String>((Opening::book(path), book))
        });
        cx.spawn(async move |cx| {
            let (opening, mut book) = prepared.await?;
            let initial = book.reader.initial.clone();
            let checked = cx.update(|cx| {
                ReaderView::check_opening_preview(
                    book.count,
                    launch.options(),
                    book.reader,
                    launch.book.decode,
                    cx,
                )
            });
            let (mut reader, preview) = checked.await?;
            reader.initial = initial;
            if let Some(start) = reader.start.as_mut() {
                start.index = preview.index();
            }
            book.reader = reader;
            book.preview = Some(preview);
            let commit: QuickOpenCommit = Box::new(move |cx| {
                launch
                    .replace_prepared(opening, Some(book), window, cx)
                    .map_err(|error| error.to_string())
            });
            Ok(commit)
        })
    }
}

struct Target {
    path: Result<PathBuf, Unreachable>,
    page: Option<PageLocator>,
}

impl ReaderLaunch {
    fn quick_open_target(&self, selection: QuickOpenSelection) -> Result<Target, String> {
        match selection {
            QuickOpenSelection::Recent(book) => Ok(Target {
                path: book.path.ok_or(Unreachable::Unresolved),
                page: None,
            }),
            QuickOpenSelection::Item(item) => {
                let catalog = self
                    .library
                    .as_ref()
                    .expect("the host has a library")
                    .read_only()
                    .map_err(|error| error.to_string())?;
                lookup(&catalog, item.collection, item.key)
                    .map_err(|error| error.to_string())?
                    .ok_or_else(|| "This library item was removed".into())
            }
        }
    }
}

fn lookup(
    catalog: &Catalog,
    collection: Collection,
    key: i64,
) -> Result<Option<Target>, StoreError> {
    match collection {
        Collection::Bookmark => catalog
            .bookmarked_book(BookmarkNodeId::new(key))?
            .map(|id| {
                Ok(Target {
                    path: book_path(catalog, id)?,
                    page: None,
                })
            })
            .transpose(),
        Collection::Playlist => catalog
            .playlist_entry(EntryId::new(key))?
            .map(|entry| playlist_target(catalog, entry))
            .transpose(),
    }
}

struct Row {
    collection: Collection,
    key: i64,
    name: String,
    detail: String,
    path: Result<PathBuf, Unreachable>,
}

impl Row {
    fn into_item(self) -> QuickOpenItem {
        let unreachable = match self.path {
            Ok(path) => std::fs::metadata(path)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
                .then_some(Unreachable::Missing),
            Err(why) => Some(why),
        };
        QuickOpenItem {
            collection: self.collection,
            key: self.key,
            name: self.name,
            detail: self.detail,
            unreachable,
        }
    }
}

fn rows(catalog: &Catalog) -> Result<Vec<Row>, StoreError> {
    let mut result = Vec::new();
    let mut pending = catalog.bookmark_children(None)?;
    pending.reverse();
    while let Some(node) = pending.pop() {
        match node.kind {
            BookmarkNodeKind::Folder { .. } => {
                pending.extend(catalog.bookmark_children(Some(node.id))?.into_iter().rev());
            }
            BookmarkNodeKind::Book { book, name, .. } => {
                let path = book_path(catalog, book)?;
                let detail = match &path {
                    Ok(path) => path.to_string_lossy().into_owned(),
                    Err(_) => catalog
                        .origins(book)?
                        .into_iter()
                        .next()
                        .map_or_else(String::new, |origin| origin.spelling),
                };
                let name = name.unwrap_or_else(|| {
                    if let Ok(path) = &path {
                        history::file_name(path)
                    } else if detail.is_empty() {
                        format!("Book {}", book.get())
                    } else {
                        history::legacy_name(&detail)
                    }
                });
                result.push(Row {
                    collection: Collection::Bookmark,
                    key: node.id.get(),
                    name,
                    detail,
                    path,
                });
            }
        }
    }

    for playlist in catalog.playlists()? {
        for entry in catalog.playlist_entries(playlist.id)? {
            let key = entry.id.get();
            let place = entry.place.text();
            let name = entry
                .name
                .clone()
                .unwrap_or_else(|| loose_file_name(&place).to_owned());
            let detail = format!("{} · {place}", playlist.file_name);
            result.push(Row {
                collection: Collection::Playlist,
                key,
                name,
                detail,
                path: playlist_target(catalog, entry)?.path,
            });
        }
    }
    Ok(result)
}

fn book_path(catalog: &Catalog, id: BookId) -> Result<Result<PathBuf, Unreachable>, StoreError> {
    let book = catalog.book(id)?.ok_or(StoreError::UnknownBook(id))?;
    Ok(match book.resolution {
        BookResolution::Mapped {
            path,
            confirmed: true,
        } => Ok(path),
        BookResolution::Mapped { .. } | BookResolution::Unresolved => Err(Unreachable::Unresolved),
        BookResolution::Virtual => Err(Unreachable::Virtual),
    })
}

fn playlist_target(catalog: &Catalog, entry: PlaylistEntry) -> Result<Target, StoreError> {
    if let Some(mark) = entry.mark {
        return Ok(Target {
            path: book_path(catalog, mark.book)?,
            page: Some(mark.locator),
        });
    }
    let path = match entry.place.state {
        LocationState::Native { path, .. } => Ok(path),
        LocationState::MappedHint(_) | LocationState::Unresolved => Err(Unreachable::Unresolved),
        LocationState::Virtual => Err(Unreachable::Virtual),
    };
    Ok(Target { path, page: None })
}

#[cfg(test)]
mod tests;
