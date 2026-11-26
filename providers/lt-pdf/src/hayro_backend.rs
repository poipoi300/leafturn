//! The pure-Rust backend: `hayro` parses and rasterises, so the provider
//! works where no PDFium is installed and on every platform.
//!
//! hayro holds the whole file in memory, so a document is bounded by
//! [`PdfConfig::max_input_bytes`]. It runs no script and fetches nothing: it
//! has no JavaScript engine and no network code, and it never follows an
//! outline action other than a `GoTo` inside the same file.

use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_syntax::object::{Array, Dict, MaybeRef, Name, Object, ObjectIdentifier};
use hayro::hayro_syntax::{LoadPdfError, Pdf};
use hayro::kurbo::Affine;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::{Pixmap, RasterizerSettings, RenderContext, Resources, TargetInit};
use hayro::{RenderCache, RenderSettings};
use lt_format_api::{ByteSource, Limit, MAX_READ_BYTES, ProviderError};

use crate::backend::{Backend, BackendDocument, Outline, OutlineItem, RenderJob};
use crate::config::PdfConfig;
use crate::text::text_string;

/// Named destinations read from one document.
const MAX_NAMED_DESTINATIONS: usize = 50_000;

/// The pure-Rust rasteriser.
#[derive(Clone, Copy, Debug, Default)]
pub struct HayroBackend;

impl Backend for HayroBackend {
    fn name(&self) -> &'static str {
        "hayro"
    }

    fn streams(&self) -> bool {
        false
    }

    /// hayro sizes its render window in `u16`.
    fn max_edge(&self) -> u32 {
        u32::from(u16::MAX)
    }

    fn open(
        &self,
        source: Box<dyn ByteSource>,
        config: &PdfConfig,
    ) -> Result<Box<dyn BackendDocument>, ProviderError> {
        let data = read_all(&*source, config.max_input_bytes)?;
        let pdf = guarded(|| Pdf::new(data))?.map_err(|error| match error {
            LoadPdfError::Decryption(_) => ProviderError::PasswordRequired,
            LoadPdfError::Invalid => ProviderError::Corrupt("not a readable PDF".into()),
        })?;
        let pages = u32::try_from(pdf.pages().len())
            .map_err(|_| ProviderError::LimitExceeded(Limit::Entries))?;
        Ok(Box::new(HayroDocument { pdf, pages }))
    }
}

/// Runs `work`, turning a panic in the renderer into a typed failure.
fn guarded<T>(work: impl FnOnce() -> T) -> Result<T, ProviderError> {
    catch_unwind(AssertUnwindSafe(work))
        .map_err(|_| ProviderError::Corrupt("the PDF renderer failed on this document".into()))
}

/// Reads the whole source in bounded calls, failing instead of aborting when
/// the allocation cannot be had.
fn read_all(source: &dyn ByteSource, limit: u64) -> Result<Vec<u8>, ProviderError> {
    let length = source.len();
    if length.is_some_and(|length| length > limit) {
        return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
    }
    let mut data = Vec::new();
    if let Some(length) = length {
        data.try_reserve_exact(
            usize::try_from(length).map_err(|_| ProviderError::LimitExceeded(Limit::Memory))?,
        )
        .map_err(|_| ProviderError::LimitExceeded(Limit::Memory))?;
    }
    let mut chunk = vec![0; MAX_READ_BYTES as usize];
    loop {
        let read = source.read_at(data.len() as u64, &mut chunk)?;
        if read == 0 {
            break;
        }
        if (data.len() + read) as u64 > limit {
            return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
        }
        data.try_reserve(read)
            .map_err(|_| ProviderError::LimitExceeded(Limit::Memory))?;
        data.extend_from_slice(&chunk[..read]);
    }
    if data.is_empty() {
        return Err(ProviderError::Truncated);
    }
    Ok(data)
}

struct HayroDocument {
    pdf: Pdf,
    pages: u32,
}

impl BackendDocument for HayroDocument {
    fn page_count(&self) -> u32 {
        self.pages
    }

    fn page_points(&mut self, index: u32) -> Result<(f32, f32), ProviderError> {
        let pdf = &self.pdf;
        guarded(|| {
            pdf.pages()
                .get(index as usize)
                .map(hayro::hayro_syntax::page::Page::render_dimensions)
        })?
        .ok_or_else(|| ProviderError::Corrupt(format!("page {index} is missing")))
    }

    fn outline(&mut self, config: &PdfConfig) -> Result<Outline, ProviderError> {
        let pdf = &self.pdf;
        guarded(|| read_outline(pdf, config))
    }

    fn render(
        &mut self,
        job: &RenderJob,
        emit: &mut dyn FnMut(&[u8]) -> Result<(), ProviderError>,
    ) -> Result<(), ProviderError> {
        let too_big = || ProviderError::LimitExceeded(Limit::OutputBytes);
        let width = u16::try_from(job.window.width).map_err(|_| too_big())?;
        let height = u16::try_from(job.window.height).map_err(|_| too_big())?;
        let pdf = &self.pdf;
        let pixmap = guarded(|| {
            let pages = pdf.pages();
            let page = pages.get(job.index as usize)?;
            let (points_wide, points_high) = page.render_dimensions();
            let scale_x = f64::from(job.page.0) / f64::from(points_wide).max(f64::MIN_POSITIVE);
            let scale_y = f64::from(job.page.1) / f64::from(points_high).max(f64::MIN_POSITIVE);
            let transform = Affine::translate((-f64::from(job.window.x), -f64::from(job.window.y)))
                * Affine::scale_non_uniform(scale_x, scale_y)
                * page.initial_transform(true).to_kurbo();
            let mut context = RenderContext::new(width, height);
            let cache = RenderCache::new();
            hayro::render_into(
                page,
                &cache,
                &InterpreterSettings::default(),
                &RenderSettings::default(),
                &mut context,
                transform,
            );
            context.flush();
            let mut pixmap = Pixmap::new(width, height);
            context.render_with(
                &mut pixmap,
                &mut Resources::default(),
                RasterizerSettings {
                    target_init: TargetInit::Clear(WHITE),
                    ..RasterizerSettings::default()
                },
            );
            Some(pixmap)
        })?
        .ok_or_else(|| ProviderError::Corrupt(format!("page {} is missing", job.index)))?;
        emit(pixmap.data_as_u8_slice())
    }
}

/// One level of the outline walk: the next bookmark to visit at this depth.
struct Level<'a> {
    next: Option<Dict<'a>>,
    depth: u8,
}

fn read_outline(pdf: &Pdf, config: &PdfConfig) -> Outline {
    let xref = pdf.xref();
    let Some(catalog) = xref.get::<Dict<'_>>(xref.root_id()) else {
        return Vec::new();
    };
    let Some(root) = catalog.get::<Dict<'_>>(b"Outlines") else {
        return Vec::new();
    };
    let pages: HashMap<ObjectIdentifier, u32> = pdf
        .pages()
        .iter()
        .enumerate()
        .filter_map(|(index, page)| Some((page.raw().obj_id()?, u32::try_from(index).ok()?)))
        .collect();
    let mut destinations = Destinations::new(&catalog, &pages);
    let limit = config.max_outline_entries as usize;
    let depth_limit = config.outline_depth();
    // A damaged file may chain bookmarks without end through direct objects,
    // which have no identity to remember, so visits are bounded too.
    let mut visits = limit.saturating_mul(4).saturating_add(64);
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    let mut stack = vec![Level {
        next: root.get::<Dict<'_>>(b"First"),
        depth: 0,
    }];
    while let Some(level) = stack.last_mut() {
        let Some(item) = level.next.take() else {
            stack.pop();
            continue;
        };
        let depth = level.depth;
        visits -= 1;
        if found.len() >= limit || visits == 0 {
            break;
        }
        if item.obj_id().is_some_and(|id| !seen.insert(id)) {
            // A bookmark reached twice means a loop; end this chain.
            continue;
        }
        let title = item
            .get::<hayro::hayro_syntax::object::String<'_>>(b"Title")
            .map(|title| text_string(title.as_bytes()))
            .unwrap_or_default();
        found.push(OutlineItem {
            depth,
            title,
            page: destinations.of_bookmark(&item),
        });
        level.next = item.get::<Dict<'_>>(b"Next");
        if depth < depth_limit
            && let Some(child) = item.get::<Dict<'_>>(b"First")
        {
            stack.push(Level {
                next: Some(child),
                depth: depth + 1,
            });
        }
    }
    found
}

/// Resolves bookmark destinations to page indices, reading the document's
/// named destinations once and only when a bookmark uses one.
struct Destinations<'a, 'p> {
    catalog: &'p Dict<'a>,
    pages: &'p HashMap<ObjectIdentifier, u32>,
    named: Option<HashMap<Vec<u8>, Option<u32>>>,
}

impl<'a, 'p> Destinations<'a, 'p> {
    fn new(catalog: &'p Dict<'a>, pages: &'p HashMap<ObjectIdentifier, u32>) -> Self {
        Self {
            catalog,
            pages,
            named: None,
        }
    }

    /// The page a bookmark opens: its `/Dest`, or the `/D` of a `GoTo`
    /// action. Any other action (a launch, a URI, a remote `GoToR`) has no
    /// page here, and is not followed.
    fn of_bookmark(&mut self, item: &Dict<'a>) -> Option<u32> {
        if let Some(destination) = item.get::<Object<'a>>(b"Dest") {
            return self.resolve(destination, true);
        }
        let action = item.get::<Dict<'a>>(b"A")?;
        let kind = action.get::<Name<'a>>(b"S")?;
        if &*kind == b"GoTo" {
            self.resolve(action.get::<Object<'a>>(b"D")?, true)
        } else {
            None
        }
    }

    fn resolve(&mut self, destination: Object<'a>, may_name: bool) -> Option<u32> {
        match destination {
            Object::Array(array) => self.explicit(&array),
            Object::Dict(dict) => self.resolve(dict.get::<Object<'a>>(b"D")?, false),
            Object::Name(name) if may_name => self.named(&name),
            Object::String(string) if may_name => self.named(string.as_bytes()),
            _ => None,
        }
    }

    /// `[page /Fit ...]`: the first element is the page object.
    fn explicit(&self, array: &Array<'a>) -> Option<u32> {
        match array.raw_iter().next()? {
            MaybeRef::Ref(reference) => self.pages.get(&reference.into()).copied(),
            MaybeRef::NotRef(_) => None,
        }
    }

    fn named(&mut self, name: &[u8]) -> Option<u32> {
        if self.named.is_none() {
            let table = self.read_named();
            self.named = Some(table);
        }
        self.named.as_ref()?.get(name).copied().flatten()
    }

    fn read_named(&self) -> HashMap<Vec<u8>, Option<u32>> {
        let mut table = HashMap::new();
        // The PDF 1.1 form: a dictionary of names.
        if let Some(dests) = self.catalog.get::<Dict<'a>>(b"Dests") {
            for (name, value) in dests.entries().take(MAX_NAMED_DESTINATIONS) {
                if let MaybeRef::NotRef(value) = value {
                    table.insert(name.to_vec(), self.value_page(value));
                } else if let Some(value) = dests.get::<Object<'a>>(&*name) {
                    table.insert(name.to_vec(), self.value_page(value));
                }
            }
        }
        // The name tree under `/Names /Dests`, read breadth-first and bounded.
        let tree = self
            .catalog
            .get::<Dict<'a>>(b"Names")
            .and_then(|names| names.get::<Dict<'a>>(b"Dests"));
        let mut pending: Vec<Dict<'a>> = tree.into_iter().collect();
        let mut nodes = 0_usize;
        while let Some(node) = pending.pop() {
            nodes += 1;
            if nodes > 4096 || table.len() >= MAX_NAMED_DESTINATIONS {
                break;
            }
            if let Some(pairs) = node.get::<Array<'a>>(b"Names") {
                let mut items = pairs.iter::<Object<'a>>();
                while let (Some(Object::String(key)), Some(value)) = (items.next(), items.next()) {
                    table.insert(key.as_bytes().to_vec(), self.value_page(value));
                }
            }
            if let Some(kids) = node.get::<Array<'a>>(b"Kids") {
                pending.extend(kids.iter::<Dict<'a>>());
            }
        }
        table
    }

    fn value_page(&self, value: Object<'a>) -> Option<u32> {
        match value {
            Object::Array(array) => self.explicit(&array),
            Object::Dict(dict) => match dict.get::<Object<'a>>(b"D")? {
                Object::Array(array) => self.explicit(&array),
                _ => None,
            },
            _ => None,
        }
    }
}
