//! What a reader window's user waits for after an input, counted only for the
//! frame that input put on screen.
//!
//! Every navigation input starts a generation. The reader tags each page it
//! attaches with the generation its frame answers, so a paint says which
//! frame it drew. A generation is sampled when every page of its frame has
//! been drawn twice over: once readable (from at least the preview's
//! [`READABLE_EDGE`] long edge, or all the pixels the page has) and once at
//! viewport resolution with every visible tile at its level. A generation a
//! later input replaces, or that is still waiting when sampling ends, after
//! every page was readable but before every page was at viewport resolution
//! is a sample with no full time. Paints of an older generation, such as the
//! pages a page move carries out, are never samples, and a frame the reader
//! attached for an input it had already replaced is counted as a stale
//! attachment.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::page::FrameReport;

/// The long edge of the decode service's preview. A page drawn from this
/// many pixels, or from all it has, is readable.
pub const READABLE_EDGE: u32 = 1024;

/// How far below one source pixel per device pixel still counts as viewport
/// resolution, for rounding in the camera.
const RESOLUTION_SLACK: f64 = 1e-3;

/// A page was ready when its first paint came within this long of the input
/// and it reached viewport resolution within this long of that paint: one
/// 60 Hz refresh, with slack, each. A page whose pixels were already decoded
/// waits only for its frame to attach and the next frame's atlas uploads;
/// one that was not waits for a decode first.
pub const READY_WITHIN: Duration = Duration::from_millis(20);

/// What started a generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputKind {
    /// The book opening: the reader's first frame.
    Open,
    /// A page turn.
    Turn,
    /// A jump to a page.
    Jump,
    /// A change of page mode, order or sort.
    Other,
}

impl InputKind {
    /// The name the probe writes.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Turn => "turn",
            Self::Jump => "jump",
            Self::Other => "other",
        }
    }
}

/// A navigation input the reader queued.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Input {
    /// The intent it was queued under, which its frame answers.
    pub generation: u64,
    /// When it was queued.
    pub at: Instant,
    /// What it asked for.
    pub kind: InputKind,
}

/// A frame the reader attached to its window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attachment {
    /// When it was attached.
    pub at: Instant,
    /// The intent the frame answers.
    pub generation: u64,
    /// The reader's newest intent when it attached the frame.
    pub current: u64,
    /// Pages of the frame that have pixels.
    pub pages: usize,
    /// Whether the frame refines one already attached for the same intent.
    pub refinement: bool,
}

impl Attachment {
    /// Whether a later input had already replaced the frame.
    #[must_use]
    pub const fn stale(&self) -> bool {
        self.generation != self.current
    }
}

/// What a reader recorded about its inputs and frames since it was drained.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FrameLog {
    /// Inputs queued, in order.
    pub inputs: Vec<Input>,
    /// Frames attached, in order.
    pub attached: Vec<Attachment>,
    /// Frames the loader delivered for an input a later one replaced, which
    /// the reader dropped.
    pub superseded: u64,
}

/// One generation that became readable, and the full viewport if it got there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    /// The input's generation.
    pub generation: u64,
    /// What the input asked for.
    pub kind: InputKind,
    /// When the input was queued, or the reader created for the open.
    pub input: Instant,
    /// Pages of the frame.
    pub pages: usize,
    /// Input to the paint by which every page was readable.
    pub readable: Duration,
    /// Input to the paint by which every page was at viewport resolution;
    /// `None` if a later input or the end of sampling came first.
    pub full: Option<Duration>,
    /// Whether every page was first painted within [`READY_WITHIN`] of the
    /// input and reached viewport resolution within [`READY_WITHIN`] of that
    /// paint: the frame was decoded before the input.
    pub ready: bool,
}

/// The newest generation, until it is sampled or replaced.
struct Pending {
    input: Input,
    /// Pages of the attached frame; unknown until one is attached.
    pages: Option<usize>,
    readable: HashMap<usize, Instant>,
    full: HashMap<usize, Instant>,
    /// Each page's first paint.
    first: HashMap<usize, Instant>,
    sampled: bool,
}

impl Pending {
    fn new(input: Input) -> Self {
        Self {
            input,
            pages: None,
            readable: HashMap::new(),
            full: HashMap::new(),
            first: HashMap::new(),
            sampled: false,
        }
    }

    /// The sample, once every page is readable and at viewport resolution,
    /// or, when the generation `ends`, once every page is readable.
    fn sample(&self, ends: bool) -> Option<Sample> {
        let pages = self.pages.filter(|pages| *pages > 0)?;
        let full = self.full.len() >= pages;
        if self.sampled || self.readable.len() < pages || !(full || ends) {
            return None;
        }
        let latest = |times: &HashMap<usize, Instant>| {
            times.values().max().copied().map(|at| at - self.input.at)
        };
        Some(Sample {
            generation: self.input.generation,
            kind: self.input.kind,
            input: self.input.at,
            pages,
            readable: latest(&self.readable)?,
            full: full.then(|| latest(&self.full)).flatten(),
            ready: full
                && self.full.iter().all(|(slot, at)| {
                    self.first.get(slot).is_some_and(|first| {
                        first.saturating_duration_since(self.input.at) <= READY_WITHIN
                            && at.saturating_duration_since(*first) <= READY_WITHIN
                    })
                }),
        })
    }
}

/// Whether a paint drew its page from enough pixels to read.
fn readable(frame: &FrameReport, native_edge: u32) -> bool {
    frame.uncovered_detail == 0 && frame.source_edge >= native_edge.min(READABLE_EDGE)
}

/// Whether a paint drew every visible tile of its page at viewport
/// resolution: from native pixels, or from a preview that is not magnified.
fn full(frame: &FrameReport, native_edge: u32) -> bool {
    frame.uncovered_detail == 0
        && frame.missing_detail == 0
        && (frame.source_edge >= native_edge || frame.source_per_device >= 1.0 - RESOLUTION_SLACK)
}

enum Event<'a> {
    Input(Input),
    Attach(Attachment),
    Paint(&'a FrameReport),
}

impl Event<'_> {
    const fn at(&self) -> Instant {
        match self {
            Self::Input(input) => input.at,
            Self::Attach(attachment) => attachment.at,
            Self::Paint(frame) => frame.at,
        }
    }
}

/// Samples one reader window's generations.
#[derive(Default)]
pub struct Sampler {
    pending: Option<Pending>,
    /// Generations that became readable, in order.
    pub samples: Vec<Sample>,
    /// Frames attached.
    pub attachments: u64,
    /// Frames attached for an input a later one had replaced. Never a sample.
    pub stale_attached: u64,
    /// Frames the reader dropped because a later input replaced them.
    pub superseded: u64,
    /// Generations a later input replaced before they reached the full
    /// viewport.
    pub abandoned: u64,
    /// Paints of a generation older than the newest, such as the pages a
    /// page move carries out.
    pub stale_paints: u64,
    /// Turn inputs, sampled or not: a turn that never became readable has
    /// no sample but still counts against the gate.
    pub turns: u64,
}

impl Sampler {
    /// Starts sampling with `input` as the newest generation, such as the
    /// open of a reader that has not drawn yet.
    #[must_use]
    pub fn starting(input: Input) -> Self {
        Self {
            pending: Some(Pending::new(input)),
            ..Self::default()
        }
    }

    /// Folds in what a reader recorded and what its pages painted since the
    /// last call, and returns the samples completed by them.
    pub fn feed(&mut self, log: &FrameLog, frames: &[FrameReport]) -> Vec<Sample> {
        self.superseded += log.superseded;
        let mut events: Vec<Event> = log
            .inputs
            .iter()
            .copied()
            .map(Event::Input)
            .chain(log.attached.iter().copied().map(Event::Attach))
            .chain(frames.iter().map(Event::Paint))
            .collect();
        // Stable: an input precedes what answers it at the same instant.
        events.sort_by_key(Event::at);
        let before = self.samples.len();
        for event in events {
            match event {
                Event::Input(input) => self.input(input),
                Event::Attach(attachment) => self.attach(attachment),
                Event::Paint(frame) => self.paint(frame),
            }
        }
        self.samples[before..].to_vec()
    }

    fn input(&mut self, input: Input) {
        self.turns += u64::from(input.kind == InputKind::Turn);
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| !pending.sampled)
        {
            self.abandoned += 1;
            self.flush();
        }
        self.pending = Some(Pending::new(input));
    }

    /// Ends the newest generation's wait: if every page became readable but
    /// not every page reached viewport resolution, that is its sample.
    pub fn flush(&mut self) -> Option<Sample> {
        let pending = self.pending.as_mut()?;
        let sample = pending.sample(true)?;
        pending.sampled = true;
        self.samples.push(sample);
        Some(sample)
    }

    fn attach(&mut self, attachment: Attachment) {
        self.attachments += 1;
        if attachment.stale() {
            self.stale_attached += 1;
            return;
        }
        if let Some(pending) = &mut self.pending
            && pending.input.generation == attachment.generation
        {
            pending.pages = Some(attachment.pages);
        }
    }

    fn paint(&mut self, frame: &FrameReport) {
        let Some(tag) = frame.tag else { return };
        let Some(pending) = &mut self.pending else {
            return;
        };
        if tag.generation != pending.input.generation {
            self.stale_paints += u64::from(tag.generation < pending.input.generation);
            return;
        }
        let full = full(frame, tag.native_edge);
        pending.first.entry(tag.slot).or_insert(frame.at);
        if full || readable(frame, tag.native_edge) {
            pending.readable.entry(tag.slot).or_insert(frame.at);
        }
        if full {
            pending.full.entry(tag.slot).or_insert(frame.at);
        }
        if let Some(sample) = pending.sample(false) {
            pending.sampled = true;
            self.samples.push(sample);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page::PageTag;

    const fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// A paint of `slot` for `generation` from a page with a 3000 px native
    /// edge, drawn from `edge` pixels with `missing` tiles not at level.
    fn paint(at: Instant, generation: u64, slot: usize, edge: u32, missing: usize) -> FrameReport {
        FrameReport {
            at,
            paint: ms(1),
            level: 0,
            draws: 1,
            uploads: 0,
            upload_bytes: 0,
            deferred: 0,
            allowance: 0,
            evicted: 0,
            missing_detail: missing,
            uncovered_detail: 0,
            atlas_bytes: 0,
            raster_pixels: 0,
            tag: Some(PageTag {
                generation,
                slot,
                native_edge: 3000,
            }),
            source_edge: edge,
            source_per_device: f64::from(edge) / 1440.0,
        }
    }

    fn attach(at: Instant, generation: u64, current: u64, pages: usize) -> Attachment {
        Attachment {
            at,
            generation,
            current,
            pages,
            refinement: false,
        }
    }

    #[test]
    fn a_spread_is_sampled_once_both_pages_are_readable_and_then_full() {
        let start = Instant::now();
        let mut sampler = Sampler::default();
        let log = FrameLog {
            inputs: vec![Input {
                generation: 1,
                at: start,
                kind: InputKind::Turn,
            }],
            attached: vec![attach(start + ms(10), 1, 1, 2)],
            superseded: 0,
        };
        // Both previews at 20 ms, the first page's detail at 30 ms and the
        // second's at 45 ms.
        let frames = [
            paint(start + ms(20), 1, 0, 1024, 0),
            paint(start + ms(20), 1, 1, 1024, 0),
            paint(start + ms(30), 1, 0, 3000, 0),
        ];
        assert!(
            sampler.feed(&log, &frames).is_empty(),
            "one page is not full"
        );
        let done = sampler.feed(
            &FrameLog::default(),
            &[paint(start + ms(45), 1, 1, 3000, 0)],
        );
        assert_eq!(done.len(), 1);
        let sample = done[0];
        assert_eq!((sample.pages, sample.kind), (2, InputKind::Turn));
        assert_eq!((sample.readable, sample.full), (ms(20), Some(ms(45))));
        assert!(!sample.ready, "the previews were shown first");
        // A later paint of the same frame adds nothing.
        assert!(
            sampler
                .feed(
                    &FrameLog::default(),
                    &[paint(start + ms(60), 1, 0, 3000, 0)]
                )
                .is_empty()
        );
    }

    #[test]
    fn a_frame_shown_at_full_resolution_from_its_first_paint_was_ready() {
        let start = Instant::now();
        let mut sampler = Sampler::starting(Input {
            generation: 0,
            at: start,
            kind: InputKind::Open,
        });
        let log = FrameLog {
            attached: vec![attach(start + ms(5), 0, 0, 2)],
            ..FrameLog::default()
        };
        let frames = [
            paint(start + ms(16), 0, 0, 3000, 0),
            paint(start + ms(16), 0, 1, 3000, 0),
        ];
        let done = sampler.feed(&log, &frames);
        assert_eq!(done.len(), 1);
        assert!(done[0].ready);
        assert_eq!(Some(done[0].readable), done[0].full);
    }

    #[test]
    fn a_spread_at_full_resolution_one_refresh_after_its_previews_was_ready() {
        let start = Instant::now();
        let mut sampler = Sampler::starting(Input {
            generation: 0,
            at: start,
            kind: InputKind::Open,
        });
        let log = FrameLog {
            attached: vec![attach(start, 0, 0, 2)],
            ..FrameLog::default()
        };
        // Detail attached before the first paint, its tiles uploaded the
        // next frame: no decode in between.
        let frames = [
            paint(start + ms(2), 0, 0, 3000, 6),
            paint(start + ms(2), 0, 1, 3000, 6),
            paint(start + ms(18), 0, 0, 3000, 0),
            paint(start + ms(18), 0, 1, 3000, 0),
        ];
        let done = sampler.feed(&log, &frames);
        assert!(done[0].ready, "{done:?}");
        // A page that waited longer than a refresh for its detail was not.
        let mut sampler = Sampler::starting(Input {
            generation: 0,
            at: start,
            kind: InputKind::Open,
        });
        let late = [
            paint(start + ms(2), 0, 0, 3000, 6),
            paint(start + ms(2), 0, 1, 3000, 0),
            paint(start + ms(2) + READY_WITHIN + ms(1), 0, 0, 3000, 0),
        ];
        assert!(!sampler.feed(&log, &late)[0].ready);
    }

    #[test]
    fn a_frame_that_arrives_late_at_full_resolution_was_not_ready() {
        let start = Instant::now();
        let mut sampler = Sampler::starting(Input {
            generation: 0,
            at: start,
            kind: InputKind::Open,
        });
        // Decoded on demand: the first paint is already full, but 100 ms in.
        let log = FrameLog {
            attached: vec![attach(start + ms(95), 0, 0, 2)],
            ..FrameLog::default()
        };
        let frames = [
            paint(start + ms(100), 0, 0, 3000, 0),
            paint(start + ms(100), 0, 1, 3000, 0),
        ];
        let done = sampler.feed(&log, &frames);
        assert_eq!(done[0].full, Some(ms(100)));
        assert!(!done[0].ready, "{done:?}");
    }

    #[test]
    fn a_small_preview_is_neither_readable_nor_full_and_missing_tiles_are_not_full() {
        let start = Instant::now();
        let mut sampler = Sampler::starting(Input {
            generation: 0,
            at: start,
            kind: InputKind::Open,
        });
        let log = FrameLog {
            attached: vec![attach(start, 0, 0, 1)],
            ..FrameLog::default()
        };
        let frames = [
            paint(start + ms(10), 0, 0, 512, 0),
            paint(start + ms(20), 0, 0, 3000, 4),
        ];
        assert!(sampler.feed(&log, &frames).is_empty());
        let done = sampler.feed(
            &FrameLog::default(),
            &[paint(start + ms(30), 0, 0, 3000, 0)],
        );
        // Readable only from the detail paint at 20 ms: the 512 px stand-in
        // was below the preview edge.
        assert_eq!((done[0].readable, done[0].full), (ms(20), Some(ms(30))));
    }

    #[test]
    fn a_preview_that_is_not_magnified_is_already_at_viewport_resolution() {
        let start = Instant::now();
        let mut sampler = Sampler::starting(Input {
            generation: 0,
            at: start,
            kind: InputKind::Open,
        });
        let mut preview = paint(start + ms(10), 0, 0, 1024, 0);
        preview.source_per_device = 1.25;
        let log = FrameLog {
            attached: vec![attach(start, 0, 0, 1)],
            ..FrameLog::default()
        };
        let done = sampler.feed(&log, &[preview]);
        assert_eq!(done[0].full, Some(ms(10)));
    }

    #[test]
    fn stale_generations_and_superseded_frames_are_never_samples() {
        let start = Instant::now();
        let mut sampler = Sampler::default();
        let input = |generation, at| Input {
            generation,
            at,
            kind: InputKind::Turn,
        };
        let log = FrameLog {
            inputs: vec![input(1, start), input(2, start + ms(30))],
            // Generation 1 attaches before the second input and is replaced
            // before its detail; a refinement of 1 arriving after it would
            // be a stale attachment.
            attached: vec![
                attach(start + ms(10), 1, 1, 2),
                attach(start + ms(40), 1, 2, 2),
                attach(start + ms(50), 2, 2, 2),
            ],
            superseded: 3,
        };
        let frames = [
            paint(start + ms(20), 1, 0, 1024, 0),
            paint(start + ms(20), 1, 1, 1024, 0),
            // Generation 1's pages leaving in a page move, then full.
            paint(start + ms(55), 1, 0, 3000, 0),
            paint(start + ms(55), 1, 1, 3000, 0),
            paint(start + ms(60), 2, 0, 3000, 0),
            paint(start + ms(60), 2, 1, 3000, 0),
        ];
        let done = sampler.feed(&log, &frames);
        // Generation 1 was readable, never full: replaced, it is not ready.
        assert_eq!(done.len(), 2, "{done:?}");
        assert_eq!(
            (done[0].generation, done[0].full, done[0].ready),
            (1, None, false)
        );
        assert_eq!((done[1].generation, done[1].full), (2, Some(ms(30))));
        assert_eq!(sampler.stale_attached, 1);
        assert_eq!(sampler.superseded, 3);
        assert_eq!(sampler.abandoned, 1);
        assert_eq!(sampler.stale_paints, 2);
        assert_eq!(sampler.attachments, 3);
        assert_eq!(sampler.turns, 2);
    }

    #[test]
    fn a_frame_never_at_full_resolution_is_readable_when_sampling_ends() {
        let start = Instant::now();
        let mut sampler = Sampler::starting(Input {
            generation: 0,
            at: start,
            kind: InputKind::Open,
        });
        let log = FrameLog {
            attached: vec![attach(start, 0, 0, 1)],
            ..FrameLog::default()
        };
        assert!(
            sampler
                .feed(&log, &[paint(start + ms(40), 0, 0, 1024, 0)])
                .is_empty()
        );
        let sample = sampler.flush().unwrap();
        assert_eq!(
            (sample.readable, sample.full, sample.ready),
            (ms(40), None, false)
        );
        assert!(sampler.flush().is_none(), "sampled once");
        assert_eq!(sampler.samples.len(), 1);
    }

    #[test]
    fn untagged_paints_and_paints_before_any_input_are_ignored() {
        let start = Instant::now();
        let mut sampler = Sampler::default();
        let mut untagged = paint(start, 0, 0, 3000, 0);
        untagged.tag = None;
        let frames = [untagged, paint(start, 0, 0, 3000, 0)];
        assert!(sampler.feed(&FrameLog::default(), &frames).is_empty());
        assert_eq!(sampler.stale_paints, 0);
        // A frame without pages never completes.
        let mut sampler = Sampler::starting(Input {
            generation: 0,
            at: start,
            kind: InputKind::Open,
        });
        let log = FrameLog {
            attached: vec![attach(start, 0, 0, 0)],
            ..FrameLog::default()
        };
        assert!(sampler.feed(&log, &frames).is_empty());
    }

    #[test]
    fn input_kinds_have_names_and_attachments_say_when_they_are_stale() {
        let names: Vec<_> = [
            InputKind::Open,
            InputKind::Turn,
            InputKind::Jump,
            InputKind::Other,
        ]
        .map(InputKind::name)
        .into();
        assert_eq!(names, ["open", "turn", "jump", "other"]);
        let now = Instant::now();
        assert!(attach(now, 1, 2, 1).stale());
        assert!(!attach(now, 2, 2, 1).stale());
    }
}
