//! Copies reader state into snapshots and validates batches before applying them.

use std::sync::{Arc, Weak};

use gpui_kit::{Context, Window};
use lt_command::Invocation;
use lt_core::{
    geom::Rect,
    page_order::PageListing,
    pan_zoom::ZOOM_LIMITS,
    reading::PageEndAction,
    slideshow::{MAX_INTERVAL_SECS, MIN_INTERVAL_SECS},
};
use lt_script::{
    Book, NumberRule, Operation, Page, Scalar, ScriptError, Setting, Snapshot, ViewPage,
};
use lt_theme::BackgroundMode;

use super::ReaderView;

const BASE_SCALE: &str = "BookSetting.BaseScale";
const BASE_SCALE_ENABLED: &str = "View.IsBaseScaleEnabled";
const PAGE_END_ACTION: &str = "Book.PageEndAction";
const BACKGROUND: &str = "Background.BackgroundType";
const SLIDESHOW_INTERVAL: &str = "SlideShow.SlideShowInterval";
const INTERVAL_RULE: NumberRule =
    match NumberRule::NEEVIEW_ROUND.with_bounds(MIN_INTERVAL_SECS, MAX_INTERVAL_SECS) {
        Ok(rule) => rule,
        Err(_) => panic!("valid reader slideshow interval bounds"),
    };
const PAGE_END_ACTIONS: [&str; 5] = ["None", "NextBook", "Loop", "SeamlessLoop", "Dialog"];
const BACKGROUNDS: [&str; 6] = ["Black", "White", "Auto", "Check", "CheckDark", "Custom"];

#[derive(Default)]
pub(super) struct Pages {
    listing: Option<ListedPages>,
}

struct ListedPages {
    source: Weak<dyn PageListing>,
    pages: Arc<[Page]>,
}

impl Pages {
    fn listed(&mut self, listing: &Arc<dyn PageListing>) -> Arc<[Page]> {
        let key = Arc::downgrade(listing);
        if let Some(cached) = &self.listing
            && cached.source.ptr_eq(&key)
        {
            return cached.pages.clone();
        }
        let order = listing.order();
        let pages: Arc<[Page]> = (0..order.len())
            .map(|index| {
                let label = order
                    .request(index)
                    .and_then(|request| listing.label(request.handle()))
                    .map(std::borrow::Cow::into_owned);
                page(index, label)
            })
            .collect();
        self.listing = Some(ListedPages {
            source: key,
            pages: pages.clone(),
        });
        pages
    }
}

/// The reader listing owns labels and order. It does not expose decoded
/// sizes in bytes, archive metadata, or a physical path for each occurrence.
fn page(index: usize, label: Option<String>) -> Page {
    let raw_path = label.unwrap_or_else(|| (index + 1).to_string());
    Page {
        index,
        path: raw_path.clone(),
        raw_path,
        size: 0,
        is_book: false,
    }
}

pub(super) struct ScriptPage {
    index: usize,
    name: String,
    size: (u32, u32),
}

impl ReaderView {
    pub(super) fn script_view_pages(&self, viewport: Rect, cx: &Context<Self>) -> Vec<ScriptPage> {
        if self.strip.enabled {
            return self
                .strip
                .script_pages(
                    viewport,
                    self.transforms.book.read_order,
                    self.transforms.now(),
                )
                .map(|(index, name, size)| ScriptPage {
                    index,
                    name: name.to_owned(),
                    size,
                })
                .collect();
        }
        // If a queued turn fails, the viewport can retain the ZIP preview
        // after the listing completes. Its ordinal never belonged to that listing.
        if !self.frame_drawable
            && self
                .fallback
                .as_ref()
                .is_some_and(|frame| frame.provisional)
        {
            return Vec::new();
        }
        self.visible
            .iter()
            .flatten()
            .map(|visible| {
                let top = visible.model.read(cx).source().pyramid().level(0);
                ScriptPage {
                    index: visible.placement.index,
                    name: visible.name.clone(),
                    size: visible.detail_size.unwrap_or((top.width, top.height)),
                }
            })
            .collect()
    }

    pub(super) fn script_snapshot(&mut self, displayed: Vec<ScriptPage>) -> Snapshot {
        let book = self.frame.map(|(_, count)| {
            let pages = self.page_list.listing.as_ref().map_or_else(
                || {
                    (0..count.get())
                        .map(|index| {
                            let label = displayed
                                .iter()
                                .find(|item| item.index == index)
                                .map(|item| item.name.clone());
                            page(index, label)
                        })
                        .collect()
                },
                |listing| self.scripts.pages.listed(listing),
            );
            let view_pages = displayed
                .into_iter()
                .map(
                    |ScriptPage {
                         index,
                         name,
                         size: (width, height),
                     }| {
                        let page = pages
                            .get(index)
                            .cloned()
                            .unwrap_or_else(|| page(index, Some(name)));
                        ViewPage {
                            page,
                            width: f64::from(width),
                            height: f64::from(height),
                        }
                    },
                )
                .collect();
            Book {
                path: self.title.clone(),
                is_media: false,
                is_new: false,
                is_bookmarked: false,
                pages,
                view_pages,
            }
        });
        let page_end = match self.page_end_action {
            PageEndAction::None => PAGE_END_ACTIONS[0],
            PageEndAction::NextBook => PAGE_END_ACTIONS[1],
            PageEndAction::Loop => PAGE_END_ACTIONS[2],
            PageEndAction::SeamlessLoop => PAGE_END_ACTIONS[3],
            PageEndAction::Dialog => PAGE_END_ACTIONS[4],
        };
        let background = match self.appearance.background {
            BackgroundMode::Black => BACKGROUNDS[0],
            BackgroundMode::White => BACKGROUNDS[1],
            // Both use the viewer colour when there is no sampled page colour.
            BackgroundMode::Themed | BackgroundMode::Auto => BACKGROUNDS[2],
            BackgroundMode::Check => BACKGROUNDS[3],
            BackgroundMode::CheckDark => BACKGROUNDS[4],
            BackgroundMode::Custom => BACKGROUNDS[5],
        };
        let config = [
            (
                BASE_SCALE,
                Setting::number_with(self.transforms.book.base_scale, NumberRule::NEEVIEW_ROUND),
            ),
            (
                BASE_SCALE_ENABLED,
                Setting::Bool(self.sizing.preferences.base_scale_enabled),
            ),
            (
                PAGE_END_ACTION,
                Setting::Enum {
                    value: page_end,
                    members: &PAGE_END_ACTIONS,
                },
            ),
            (
                BACKGROUND,
                Setting::Enum {
                    value: background,
                    members: &BACKGROUNDS,
                },
            ),
            (
                SLIDESHOW_INTERVAL,
                Setting::number_with(self.slideshow_config().interval_secs, INTERVAL_RULE),
            ),
        ]
        .into_iter()
        .map(|(path, setting)| (path.to_owned(), setting))
        .collect();
        Snapshot {
            book,
            config: Arc::new(config),
        }
    }

    pub(super) fn apply_script_operation(
        &mut self,
        operation: ReaderOperation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match operation {
            ReaderOperation::BaseScale(value) => {
                self.transforms.book.base_scale = value;
                self.rebase_script_scale();
                self.record_base_scale(cx);
                cx.notify();
            }
            ReaderOperation::BaseScaleEnabled(value) => {
                self.sizing.preferences.base_scale_enabled = value;
                self.rebase_script_scale();
                cx.notify();
            }
            ReaderOperation::PageEndAction(value) => self.page_end_action = value,
            ReaderOperation::Background(value) => {
                self.appearance.background = value;
                self.follow_canvas_page(cx);
                super::super::settings::remember(
                    BACKGROUND,
                    |settings| settings.background = value,
                    cx,
                );
                cx.notify();
            }
            ReaderOperation::SlideshowInterval(value) => {
                let mut config = self.slideshow_config();
                config.interval_secs = value;
                self.apply_slideshow_config(config, window, cx);
                super::super::settings::remember(
                    SLIDESHOW_INTERVAL,
                    |settings| settings.slide_show.interval_secs = value,
                    cx,
                );
            }
            ReaderOperation::Command(command) => {
                if self.script_command_available(command, window, cx) {
                    self.dispatch_registered(command, window, cx);
                }
            }
            ReaderOperation::Notice(text) => self.post_notice(text, cx),
        }
    }

    fn rebase_script_scale(&mut self) {
        let base = self.sizing.base_scale(&self.transforms.book);
        self.transforms.rebase(base);
    }
}

pub(super) enum ReaderOperation {
    BaseScale(f64),
    BaseScaleEnabled(bool),
    PageEndAction(PageEndAction),
    Background(BackgroundMode),
    SlideshowInterval(f64),
    Command(Invocation),
    Notice(String),
}

pub(super) fn operations(operations: Vec<Operation>) -> Result<Vec<ReaderOperation>, ScriptError> {
    operations
        .into_iter()
        .map(|operation| {
            let operation = match operation {
                Operation::SetConfig { path, value } => setting(&path, value)?,
                Operation::Execute(command) => ReaderOperation::Command(command),
                Operation::Message(text) | Operation::Toast(text) => ReaderOperation::Notice(
                    text.chars()
                        .filter(|ch| !ch.is_control())
                        .take(256)
                        .collect(),
                ),
            };
            Ok(operation)
        })
        .collect()
}

fn setting(path: &str, value: Scalar) -> Result<ReaderOperation, ScriptError> {
    let invalid = || ScriptError::Runtime(format!("invalid reader setting: {path}"));
    Ok(match (path, value) {
        (BASE_SCALE, Scalar::Number(value)) if (ZOOM_LIMITS.0..=ZOOM_LIMITS.1).contains(&value) => {
            ReaderOperation::BaseScale(value)
        }
        (BASE_SCALE_ENABLED, Scalar::Bool(value)) => ReaderOperation::BaseScaleEnabled(value),
        (PAGE_END_ACTION, Scalar::Text(value)) => {
            ReaderOperation::PageEndAction(match value.as_str() {
                "None" => PageEndAction::None,
                "NextBook" => PageEndAction::NextBook,
                "Loop" => PageEndAction::Loop,
                "SeamlessLoop" => PageEndAction::SeamlessLoop,
                "Dialog" => PageEndAction::Dialog,
                _ => return Err(invalid()),
            })
        }
        (BACKGROUND, Scalar::Text(value)) => ReaderOperation::Background(match value.as_str() {
            "Black" => BackgroundMode::Black,
            "White" => BackgroundMode::White,
            "Auto" => BackgroundMode::Auto,
            "Check" => BackgroundMode::Check,
            "CheckDark" => BackgroundMode::CheckDark,
            "Custom" => BackgroundMode::Custom,
            _ => return Err(invalid()),
        }),
        (SLIDESHOW_INTERVAL, Scalar::Number(value))
            if (MIN_INTERVAL_SECS..=MAX_INTERVAL_SECS).contains(&value) =>
        {
            ReaderOperation::SlideshowInterval(value)
        }
        _ => return Err(invalid()),
    })
}
