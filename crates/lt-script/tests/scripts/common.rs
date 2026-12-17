//! A recording coordinator and the reading state the script tests share.

use std::collections::BTreeSet;
use std::sync::Arc;

use lt_command::{CommandId, ScriptEvent};
use lt_script::{
    Batch, Book, Call, CancelToken, Config, Coordinator, Grant, Limits, Operation, Outcome, Page,
    Scalar, Script, ScriptHost, Setting, Snapshot, Trigger, ViewPage,
};

pub const BACKGROUND_TYPES: &[&str] = &["Black", "White", "Auto", "Check", "CheckDark", "Custom"];
pub const PAGE_END_ACTIONS: &[&str] = &["None", "NextBook", "Loop", "SeamlessLoop", "Dialog"];
pub const CUSTOM_SIZE_ASPECT_RATIOS: &[&str] = &[
    "None",
    "Origin",
    "Ratio_1_1",
    "Ratio_2_3",
    "Ratio_4_3",
    "Ratio_8_9",
    "Ratio_16_9",
    "HalfView",
    "View",
];

/// Settings with their NeeView 46.3 types and defaults, as the settings
/// schema describes them, with `changes` applied. Every change names one
/// of these settings, so a misspelled path cannot leave the default in place.
pub fn config_with(changes: &[(&str, Setting)]) -> Config {
    let defaults = [
        ("Archive.Media.Volume", Setting::Number(0.5)),
        (
            "Background.BackgroundType",
            Setting::Enum {
                value: "Black",
                members: BACKGROUND_TYPES,
            },
        ),
        (
            "Book.PageEndAction",
            Setting::Enum {
                value: "None",
                members: PAGE_END_ACTIONS,
            },
        ),
        ("BookSetting.BaseScale", Setting::Number(1.0)),
        (
            "ImageCustomSize.AspectRatio",
            Setting::Enum {
                value: "None",
                members: CUSTOM_SIZE_ASPECT_RATIOS,
            },
        ),
        ("ImageCustomSize.IsEnabled", Setting::Bool(false)),
        ("ImageCustomSize.Size", Setting::Text("256,256".to_owned())),
        ("ImageResizeFilter.IsEnabled", Setting::Bool(false)),
        (
            "ImageResizeFilter.IsUnsharpMaskEnabled",
            Setting::Bool(false),
        ),
        ("SlideShow.SlideShowInterval", Setting::Number(5.0)),
        ("System.SearchHistorySize", Setting::Integer(8)),
        ("View.IsBaseScaleEnabled", Setting::Bool(true)),
    ];
    for (position, (path, _)) in changes.iter().enumerate() {
        assert!(
            defaults.iter().any(|(known, _)| known == path),
            "`{path}` is not a test setting"
        );
        assert!(
            changes[..position]
                .iter()
                .all(|(earlier, _)| earlier != path),
            "`{path}` is changed twice"
        );
    }
    defaults
        .into_iter()
        .map(|(path, default)| {
            let setting = changes
                .iter()
                .find(|(changed, _)| *changed == path)
                .map_or(default, |(_, setting)| setting.clone());
            (path.to_owned(), setting)
        })
        .collect()
}

pub fn config() -> Config {
    config_with(&[])
}

/// [`snapshot`] with some settings changed.
pub fn snapshot_with(changes: &[(&str, Setting)]) -> Snapshot {
    Snapshot {
        config: Arc::new(config_with(changes)),
        ..snapshot()
    }
}

/// A ten-page archive with pages three and four on screen, the first of
/// them landscape.
pub fn snapshot() -> Snapshot {
    let pages: Vec<Page> = (0..10)
        .map(|index| {
            let extension = if index % 2 == 0 { "png" } else { "jpg" };
            let name = format!("{index:03}.{extension}");
            Page {
                index,
                path: format!("/books/Volume 1.cbz/{name}"),
                raw_path: name,
                size: 1000 + index as u64,
                is_book: false,
            }
        })
        .collect();
    let view_pages = vec![
        ViewPage {
            page: pages[2].clone(),
            width: 1600.0,
            height: 1200.0,
        },
        ViewPage {
            page: pages[3].clone(),
            width: 1200.0,
            height: 1600.0,
        },
    ];
    Snapshot {
        book: Some(Book {
            path: "/books/Volume 1.cbz".to_owned(),
            is_media: false,
            is_new: true,
            is_bookmarked: false,
            pages: Arc::from(pages),
            view_pages,
        }),
        config: Arc::new(config()),
    }
}

/// The single coordinator in miniature: it hands out one snapshot and
/// records every batch. Running a command that moves or relays the pages
/// on screen raises `OnPageChanged`, as the reader would.
pub struct Reader {
    pub snapshot: Snapshot,
    pub batches: Vec<Batch>,
}

impl Reader {
    pub fn new(snapshot: Snapshot) -> Self {
        Self {
            snapshot,
            batches: Vec::new(),
        }
    }
}

impl Coordinator for Reader {
    fn snapshot(&self) -> Snapshot {
        self.snapshot.clone()
    }

    fn commit(&mut self, batch: Batch) -> Vec<Call> {
        let raised = batch
            .operations
            .iter()
            .filter(|operation| {
                matches!(operation, Operation::Execute(invocation)
                    if matches!(invocation.id(), CommandId::NextPage | CommandId::SetSinglePage))
            })
            .map(|_| page_changed())
            .collect();
        self.batches.push(batch);
        raised
    }
}

pub fn page_changed() -> Call {
    Call::new(Trigger::Event(ScriptEvent::PageChanged))
}

/// Runs `source` once as the approved command script `Probe`, with every
/// grant it declares. Returns the outcome and the operations committed.
pub fn probe(source: &str, args: Vec<Scalar>, limits: Limits) -> (Outcome, Vec<Operation>) {
    probe_in(snapshot(), source, args, limits)
}

pub fn probe_in(
    snapshot: Snapshot,
    source: &str,
    args: Vec<Scalar>,
    limits: Limits,
) -> (Outcome, Vec<Operation>) {
    let grants = Script::new("Probe", source)
        .unwrap()
        .header()
        .grants
        .clone();
    probe_approved(snapshot, source, args, limits, grants)
}

/// [`probe_in`] with a review that allows only `grants`.
pub fn probe_approved(
    snapshot: Snapshot,
    source: &str,
    args: Vec<Scalar>,
    limits: Limits,
    grants: BTreeSet<Grant>,
) -> (Outcome, Vec<Operation>) {
    let script = Script::new("Probe", source).unwrap();
    let mut host = ScriptHost::new(limits);
    host.insert(script);
    host.approve("Probe", grants).unwrap();
    let mut reader = Reader::new(snapshot);
    let call = Call {
        trigger: Trigger::Command("Probe".to_owned()),
        args,
    };
    let mut runs = host.dispatch(call, &mut reader, &CancelToken::new());
    assert_eq!(runs.len(), 1, "{runs:?}");
    let operations = reader
        .batches
        .pop()
        .map(|batch| batch.operations)
        .unwrap_or_default();
    (runs.remove(0).outcome, operations)
}
