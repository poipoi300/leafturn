//! The current playlist's marks in the reader: the ticks on the page slider
//! (`Slider.IsVisiblePlaylistMark`) and NeeView's `PrevPlaylistItemInBook`
//! and `NextPlaylistItemInBook`.
//!
//! The application owns the playlist and says, through its
//! [`CommandHost`](super::CommandHost), which occurrences of the open book its
//! entries name. An occurrence is a [`PageHandle`], which keeps naming the
//! same page when the book is sorted again, so the reader maps the marks to
//! the ordinals of the order it shows each time that order changes. The
//! application runs the commands and asks the reader to move.

use std::sync::{Arc, Mutex};

use gpui_kit::{App, Context, Window};
use lt_command::{Argument, CommandId, ReaderState};
use lt_core::{
    page_order::{PageHandle, PageOrder, PageRequest},
    slider::{Direction, SliderMarks},
};

use super::{ReaderView, palette::Host};

/// The pages of the open book that entries of the current playlist name:
/// one handle per entry, so a page named twice appears twice and counts
/// twice toward NeeView's limit on drawn marks.
#[derive(Debug, Default)]
pub struct PlaylistMarks {
    handles: Vec<PageHandle>,
    /// The ordinals of the last order the marks were mapped to, under the
    /// first request of that order, which differs for every order.
    mapped: Mutex<Option<Mapped>>,
}

/// An order's first request and the ordinals of the marks in that order.
type Mapped = (Option<PageRequest>, Arc<[usize]>);

impl PlaylistMarks {
    /// The marks of entries that name `handles`, one per entry.
    #[must_use]
    pub fn new(handles: impl IntoIterator<Item = PageHandle>) -> Self {
        Self {
            handles: handles.into_iter().collect(),
            mapped: Mutex::default(),
        }
    }

    /// The handles, one per entry.
    #[must_use]
    pub fn handles(&self) -> &[PageHandle] {
        &self.handles
    }

    /// The ordinal in `order` of every entry whose page is in it, in one
    /// pass over the order. Mapped once per order.
    fn ordinals(&self, order: &PageOrder) -> Arc<[usize]> {
        let key = order.request(0);
        let mut mapped = self
            .mapped
            .lock()
            .expect("the mark cache is never held across a panic");
        if let Some((cached, ordinals)) = mapped.as_ref()
            && *cached == key
        {
            return Arc::clone(ordinals);
        }
        let mut wanted = std::collections::HashMap::<PageHandle, usize>::new();
        for &handle in &self.handles {
            *wanted.entry(handle).or_default() += 1;
        }
        let mut ordinals = Vec::with_capacity(self.handles.len());
        for index in 0..order.len() {
            if wanted.is_empty() {
                break;
            }
            let Some(request) = order.request(index) else {
                break;
            };
            if let Some(times) = wanted.remove(&request.handle()) {
                ordinals.extend(std::iter::repeat_n(index, times));
            }
        }
        let ordinals: Arc<[usize]> = ordinals.into();
        *mapped = Some((key, Arc::clone(&ordinals)));
        ordinals
    }

    /// The marks along an order of the book.
    #[must_use]
    pub fn slider_marks(&self, order: &PageOrder) -> SliderMarks {
        SliderMarks::new(order.len(), self.ordinals(order).iter().copied())
    }
}

impl ReaderView {
    /// The marks the application gives this window, along the order the
    /// reader shows. `None` without marks, a listing or a host.
    fn playlist_marks(&self, window: &Window, cx: &App) -> Option<SliderMarks> {
        let Host(host) = cx.try_global::<Host>()?;
        let marks = host.playlist_marks(window.window_handle().window_id(), cx)?;
        let listing = self.page_list.listing.as_ref()?;
        Some(marks.slider_marks(listing.order()))
    }

    /// The page the playlist commands act on: the first page of the frame
    /// on screen, or the active page of a strip.
    fn playlist_page_index(&self) -> Option<usize> {
        if self.provisional {
            return None;
        }
        let (frame, _) = self.frame?;
        Some(if self.strip.enabled {
            self.strip_active_page()
        } else {
            frame.first()
        })
    }

    /// The occurrence the playlist commands act on, for the application to
    /// check against the page its book last reported.
    #[must_use]
    pub fn playlist_page(&self) -> Option<PageHandle> {
        let index = self.playlist_page_index()?;
        let listing = self.page_list.listing.as_ref()?;
        listing.order().request(index).map(PageRequest::handle)
    }

    /// Where the page slider draws the marks, from 0 at its left end to 1
    /// at its right.
    pub(super) fn playlist_ticks(&self, window: &Window, cx: &App) -> Vec<f32> {
        self.playlist_marks(window, cx)
            .map(|marks| marks.track_positions(self.slider_reversed()))
            .unwrap_or_default()
    }

    /// Adds the marks' facts to the registry's state: how many pages are
    /// marked and whether the current page is.
    pub(super) fn describe_playlist(&self, state: &mut ReaderState, window: &Window, cx: &App) {
        let (Some(book), Some(marks)) = (state.book.as_mut(), self.playlist_marks(window, cx))
        else {
            return;
        };
        book.has_playlist_marks = !marks.pages().is_empty();
        book.playlist_page = self
            .playlist_page_index()
            .is_some_and(|index| marks.is_marked(index));
    }

    /// `playlist.mark.previous` or `playlist.mark.next`: jumps to the
    /// nearest marked page in `direction` from the page on screen, with
    /// NeeView's default parameter, which neither wraps nor counts the first
    /// and last pages. Returns whether the reader moves.
    pub fn move_to_playlist_mark(
        &mut self,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (Some(marks), Some(current)) =
            (self.playlist_marks(window, cx), self.playlist_page_index())
        else {
            return false;
        };
        let Some(target) = marks.near(current, direction, false, false) else {
            return false;
        };
        let occurrence = self
            .page_list
            .listing
            .as_ref()
            .and_then(|listing| listing.order().request(target));
        let jump = CommandId::JumpPage
            .spec()
            .invocation(Some(Argument::PageNumber(target + 1)))
            .expect("page.jump takes a page number");
        self.queue_jump(jump, occurrence, window, cx)
    }
}

#[cfg(test)]
mod tests;
