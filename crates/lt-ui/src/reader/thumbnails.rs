//! Page thumbnails for the filmstrip and the page slider's preview.
//!
//! A window keeps one store, keyed by occurrence: a [`PageHandle`] names one
//! occurrence of a listing generation, so two pages with the same file name
//! stay apart and a sort keeps every thumbnail already made. Both controls
//! read the same entry, so they show the same pixels and ask the scheduler
//! once. The store asks only for what the controls draw this frame and drops
//! the rest: a request for a cell scrolled out of view is withdrawn, and a
//! reply for a request the store no longer holds is discarded.

use std::{collections::HashMap, sync::Arc};

use gpui_kit::{
    Context, Div, Hsla, ParentElement as _, RenderImage, Styled as _, Task, Window, div, img, px,
};
use lt_core::page_order::PageHandle;
use lt_raster::thumbnail::ThumbnailPolicy;

use super::{
    ReaderView,
    decode::{
        DecodeCredit, DecodeFailure, DecodeService, ThumbnailClient, ThumbnailJob, ThumbnailKey,
        ThumbnailPixels, ThumbnailReply,
    },
    theme::alpha,
};

/// Thumbnail jobs for the occurrences of one listing generation.
///
/// A book hands the reader a source with each listing it publishes. Building
/// a job does no IO: the job's work reads and decodes off the foreground
/// thread.
pub trait ThumbnailSource: Send + Sync {
    /// Prepares the thumbnail of `page` under `policy`. `credit` is what an
    /// earlier attempt reported it needs, which the job reserves instead of
    /// its first estimate.
    ///
    /// # Errors
    ///
    /// The message to label the cell with when the page cannot be read.
    fn job(
        &self,
        page: PageHandle,
        policy: ThumbnailPolicy,
        credit: Option<DecodeCredit>,
    ) -> Result<ThumbnailJob, String>;
}

/// What a window knows of one occurrence's thumbnail.
pub(super) enum Thumbnail {
    /// Asked for. Dropping the task discards a reply that comes later.
    Pending {
        key: ThumbnailKey,
        retried: bool,
        _reply: Task<()>,
    },
    Ready {
        key: ThumbnailKey,
        pixels: ThumbnailPixels,
    },
    /// The page could not be read or thumbnailed.
    Failed { key: Option<ThumbnailKey> },
}

impl Thumbnail {
    pub(super) fn key(&self) -> Option<&ThumbnailKey> {
        match self {
            Self::Pending { key, .. } | Self::Ready { key, .. } => Some(key),
            Self::Failed { key } => key.as_ref(),
        }
    }

    /// The image, once it has arrived.
    pub fn image(&self) -> Option<&Arc<RenderImage>> {
        match self {
            Self::Ready { pixels, .. } => Some(pixels.image()),
            _ => None,
        }
    }
}

/// A thumbnail fitted into a square of `side`, centred, as the filmstrip
/// and the slider's preview draw it. Until it arrives, or when it cannot, the
/// square frames the page number, with a cross for a page that failed.
pub(super) fn picture(entry: Option<&Thumbnail>, side: f32, number: usize, ink: Hsla) -> Div {
    let square = div()
        .flex_shrink_0()
        .size(px(side))
        .flex()
        .items_center()
        .justify_center();
    if let Some(image) = entry.and_then(Thumbnail::image) {
        let size = image.size(0);
        let (width, height) = fit(size.width.0, size.height.0, side);
        return square.child(img(Arc::clone(image)).w(px(width)).h(px(height)));
    }
    let failed = matches!(entry, Some(Thumbnail::Failed { .. }));
    square
        .rounded_sm()
        .border_1()
        .border_color(ink.opacity(alpha::RULE))
        .text_color(ink.opacity(alpha::MUTED_TEXT))
        .child(if failed {
            format!("{number} ✕")
        } else {
            number.to_string()
        })
}

/// The size of a `width` by `height` image scaled to fit a square of `side`
/// with its aspect kept.
pub(super) fn fit(width: i32, height: i32, side: f32) -> (f32, f32) {
    // Thumbnail sides are at most `MAX_LONG_EDGE`, exact in f32.
    #[allow(clippy::cast_precision_loss)]
    let (width, height) = (width.max(1) as f32, height.max(1) as f32);
    let scale = side / width.max(height);
    (width * scale, height * scale)
}

/// One wanted thumbnail: the occurrence and how far it is from the cells on
/// screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Want {
    pub page: PageHandle,
    pub distance: u8,
}

pub(super) struct Thumbnails {
    source: Option<Arc<dyn ThumbnailSource>>,
    policy: ThumbnailPolicy,
    client: Option<ThumbnailClient>,
    pub(super) entries: HashMap<PageHandle, Thumbnail>,
}

impl Thumbnails {
    pub fn new() -> Self {
        Self {
            source: None,
            policy: ThumbnailPolicy::default(),
            client: None,
            entries: HashMap::new(),
        }
    }

    /// The thumbnail of `page`, if it was asked for.
    pub fn get(&self, page: PageHandle) -> Option<&Thumbnail> {
        self.entries.get(&page)
    }

    /// Takes the source a new listing came with. An entry stays only when the
    /// new source names the same thumbnail for its occurrence: a sort keeps
    /// them all, another book or listing generation drops them.
    pub fn follow(&mut self, source: Option<Arc<dyn ThumbnailSource>>, window: &mut Window) {
        let same = match (&self.source, &source) {
            (Some(old), Some(new)) => Arc::ptr_eq(old, new),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        let policy = self.policy;
        let entries = std::mem::take(&mut self.entries);
        for (page, entry) in entries {
            let kept = source.as_ref().is_some_and(|source| {
                source
                    .job(page, policy, None)
                    .is_ok_and(|job| Some(&job.key) == entry.key())
            });
            if kept {
                self.entries.insert(page, entry);
            } else {
                self.release(entry, window);
            }
        }
        self.source = source;
    }

    /// Asks for every wanted thumbnail not yet asked for, and withdraws or
    /// releases every other.
    pub fn sync(&mut self, wanted: &[Want], window: &mut Window, cx: &mut Context<ReaderView>) {
        let stale: Vec<_> = self
            .entries
            .keys()
            .filter(|page| !wanted.iter().any(|want| want.page == **page))
            .copied()
            .collect();
        for page in stale {
            let entry = self.entries.remove(&page).expect("listed above");
            self.release(entry, window);
        }
        for want in wanted {
            if !self.entries.contains_key(&want.page) {
                self.ask(*want, None, cx);
            }
        }
    }

    fn ask(&mut self, want: Want, credit: Option<DecodeCredit>, cx: &mut Context<ReaderView>) {
        let Some(source) = &self.source else {
            return;
        };
        let job = match source.job(want.page, self.policy, credit) {
            Ok(job) => job,
            Err(_) => {
                self.entries
                    .insert(want.page, Thumbnail::Failed { key: None });
                return;
            }
        };
        let key = job.key.clone();
        let client = self
            .client
            .get_or_insert_with(|| DecodeService::shared(cx, Default::default()).thumbnails());
        let reply = client.request(job, want.distance);
        let asked = key.clone();
        let task = cx.spawn(async move |view, cx| {
            let reply = reply.recv().await;
            let _ = view.update(cx, |view, cx| {
                view.thumbnails.arrive(want, &asked, reply.ok(), cx);
            });
        });
        self.entries.insert(
            want.page,
            Thumbnail::Pending {
                key,
                retried: credit.is_some(),
                _reply: task,
            },
        );
    }

    /// Stores a reply, unless the request it answers was withdrawn since. A
    /// page that asked for more credit is asked for once more with it.
    pub(super) fn arrive(
        &mut self,
        want: Want,
        asked: &ThumbnailKey,
        reply: Option<ThumbnailReply>,
        cx: &mut Context<ReaderView>,
    ) {
        let Some(Thumbnail::Pending { key, retried, .. }) = self.entries.get(&want.page) else {
            return;
        };
        if key != asked {
            return;
        }
        let (key, retried) = (key.clone(), *retried);
        let entry = match reply {
            Some(Ok(pixels)) => Thumbnail::Ready { key, pixels },
            Some(Err(DecodeFailure::Credit { bytes, .. })) if !retried => {
                self.entries.remove(&want.page);
                self.ask(want, Some(bytes), cx);
                return;
            }
            // A dropped request ends as a failure too, so it is not left
            // waiting for a reply that cannot come.
            Some(Err(_)) | None => Thumbnail::Failed { key: Some(key) },
        };
        self.entries.insert(want.page, entry);
        cx.notify();
    }

    fn release(&self, entry: Thumbnail, window: &mut Window) {
        match entry {
            Thumbnail::Pending { key, .. } => {
                if let Some(client) = &self.client {
                    client.cancel(&key);
                }
            }
            Thumbnail::Ready { pixels, .. } => {
                // The pixels stay resident for other windows; this window's
                // atlas copy goes.
                let _ = window.drop_image(Arc::clone(pixels.image()));
            }
            Thumbnail::Failed { .. } => {}
        }
    }
}
