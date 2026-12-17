//! Generated archives: a long directory of filler pages with a few full-size pages at chosen ordinals.

use lt_provider_zip::{
    DirectoryLocation,
    builder::{MemberSpec, Storage, Zip64, ZipBuilder},
    locate_directory,
};
use std::{
    collections::BTreeSet,
    fs::File,
    io::{self, BufWriter},
    path::{Path, PathBuf},
};

/// The encoding of the pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// PNG pages, which the stored size follows from the pixel count.
    Png,
    /// JPEG pages at quality 90, as in PLAN §12's gate fixture.
    Jpeg,
}

impl Format {
    fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
        }
    }
}

/// What to generate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveSpec {
    /// Entries in the directory. Every entry is named as a page.
    pub entries: usize,
    /// Ordinals that hold a full-size page instead of a filler.
    pub targets: Vec<usize>,
    /// Edge in pixels of the square noise image a target holds. Noise does
    /// not compress, so a PNG is close to `edge * edge` bytes.
    pub edge: u32,
    /// How the pages are encoded.
    pub format: Format,
    /// Bytes of each filler page. Zero makes the filler a one-pixel PNG,
    /// which keeps a million-entry archive small; a megabyte makes an
    /// archive as large as the pages it stands for. Fillers are never decoded.
    pub filler: usize,
    /// Deflate the members instead of storing them.
    pub deflate: bool,
}

impl ArchiveSpec {
    /// PNG pages with one-pixel fillers, stored.
    #[must_use]
    pub const fn png(entries: usize, targets: Vec<usize>, edge: u32) -> Self {
        Self {
            entries,
            targets,
            edge,
            format: Format::Png,
            filler: 0,
            deflate: false,
        }
    }

    /// PLAN §12's fixture: stored 1 MiB JPEG pages in a multi-GiB archive
    /// whose directory stays under 256 KiB.
    #[must_use]
    pub const fn gate(entries: usize, targets: Vec<usize>) -> Self {
        Self {
            entries,
            targets,
            edge: GATE_JPEG_EDGE,
            format: Format::Jpeg,
            filler: 1 << 20,
            deflate: false,
        }
    }
}

/// The edge of a noise JPEG at quality 90 that comes out close to 1 MiB.
pub const GATE_JPEG_EDGE: u32 = 1155;

/// One full-size page in a generated archive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    /// Position in archive order, which is also page order.
    pub ordinal: usize,
    /// Bytes a reader must fetch for the member: local header, name and data.
    pub member_span: u64,
}

/// A generated archive on disk.
#[derive(Clone, Debug)]
pub struct Archive {
    /// Where the file is.
    pub path: PathBuf,
    /// File size in bytes.
    pub len: u64,
    /// Where the central directory lies.
    pub directory: DirectoryLocation,
    /// The full-size pages, in ordinal order.
    pub targets: Vec<Target>,
    /// How the pages are encoded, which their names carry.
    pub format: Format,
}

impl Archive {
    /// The raw name of `target`'s member, as a remembered page names it.
    #[must_use]
    pub fn member_name(&self, target: Target) -> String {
        name(target.ordinal, self.format)
    }
}

fn name(ordinal: usize, format: Format) -> String {
    format!("page-{ordinal:07}.{}", format.extension())
}

fn png(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Grayscale);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().expect("PNG header");
    writer.write_image_data(pixels).expect("PNG data");
    writer.finish().expect("PNG end");
    out
}

/// A square image of deterministic noise: the seed and edge fix every byte.
#[must_use]
pub fn noise_png(edge: u32, seed: u64) -> Vec<u8> {
    let mut state = seed | 1;
    let pixels: Vec<u8> = (0..u64::from(edge) * u64::from(edge))
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[0]
        })
        .collect();
    png(edge, edge, &pixels)
}

/// A square image of deterministic noise as a JPEG at quality 90.
///
/// # Panics
///
/// If the encoder fails, which it does not for a well-formed buffer.
#[must_use]
pub fn noise_jpeg(edge: u32, seed: u64) -> Vec<u8> {
    let mut state = seed | 1;
    let pixels: Vec<u8> = (0..u64::from(edge) * u64::from(edge))
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[0]
        })
        .collect();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90)
        .encode(&pixels, edge, edge, image::ExtendedColorType::L8)
        .expect("JPEG encodes");
    out
}

/// Writes the archive `spec` describes to `path`.
///
/// # Errors
///
/// The write failure, or `InvalidInput` for a target past the last entry.
pub fn build(path: &Path, spec: &ArchiveSpec) -> io::Result<Archive> {
    let mut targets = spec.targets.clone();
    targets.sort_unstable();
    targets.dedup();
    if targets.last().is_some_and(|&last| last >= spec.entries) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a target lies past the last entry",
        ));
    }
    let filler = if spec.filler == 0 {
        png(1, 1, &[0])
    } else {
        vec![0xA5; spec.filler]
    };
    let mut zip = ZipBuilder::new(BufWriter::new(File::create(path)?));
    let mut spans = Vec::new();
    let mut next = targets.iter().copied().peekable();
    for ordinal in 0..spec.entries {
        let name = name(ordinal, spec.format);
        let mut member = MemberSpec::stored(name.as_bytes());
        member.utf8_flag = true;
        if spec.deflate {
            member.storage = Storage::Deflated;
        }
        if next.next_if_eq(&ordinal).is_some() {
            let seed = ordinal as u64 + 1;
            let page = match spec.format {
                Format::Png => noise_png(spec.edge, seed),
                Format::Jpeg => noise_jpeg(spec.edge, seed),
            };
            spans.push(Target {
                ordinal,
                member_span: 30 + name.len() as u64 + page.len() as u64,
            });
            zip.add(member, &page)?;
        } else {
            zip.add(member, &filler)?;
        }
    }
    let file = zip
        .finish(b"", Zip64::Auto)?
        .into_inner()
        .map_err(io::IntoInnerError::into_error)?;
    let len = file.metadata()?.len();
    drop(file);
    let directory = locate_directory(&lt_source::FileSource::open(path)?)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    // What a reader must fetch is what is stored, which a deflated member
    // makes different from the page's size: read it from the directory.
    if spec.deflate {
        let source = lt_source::FileSource::open(path)?;
        let index = lt_provider_zip::ZipIndex::open(&source, lt_provider_zip::DEFAULT_INDEX_BUDGET)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        for target in &mut spans {
            let entry = index
                .get(target.ordinal)
                .expect("a target is an entry")
                .entry;
            target.member_span = 30 + entry.name.len() as u64 + entry.compressed_size;
        }
    }
    Ok(Archive {
        path: path.to_owned(),
        len,
        directory,
        targets: spans,
        format: spec.format,
    })
}

/// `count` distinct ordinals in the back three quarters of an archive of
/// `entries`, ordered by a seeded generator. They are distant from the first
/// screen, which is what a seek jumps away from.
#[must_use]
pub fn distant_ordinals(entries: usize, count: usize, seed: u64) -> Vec<usize> {
    let range = distant_range(entries);
    let room = range.len();
    let mut state = seed | 1;
    let mut chosen = BTreeSet::new();
    while chosen.len() < count.min(room) {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let ordinal = range.start + usize::try_from(state % room as u64).expect("fits usize");
        chosen.insert(ordinal);
    }
    chosen.into_iter().collect()
}

pub(crate) fn distant_range(entries: usize) -> std::ops::Range<usize> {
    (entries / 4).max(1).min(entries)..entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_built_archive_reports_its_directory_and_target_spans() {
        let dir = tempfile::tempdir().unwrap();
        let spec = ArchiveSpec::png(40, vec![30, 12, 12], 32);
        let archive = build(&dir.path().join("a.zip"), &spec).unwrap();
        assert_eq!(archive.directory.entry_count, 40);
        assert_eq!(archive.len, std::fs::metadata(&archive.path).unwrap().len());
        assert_eq!(
            archive
                .targets
                .iter()
                .map(|t| t.ordinal)
                .collect::<Vec<_>>(),
            [12, 30]
        );
        // A 32x32 noise page is a bit over 1 KiB plus its header.
        assert!(archive.targets.iter().all(|t| t.member_span > 1024));
        assert!(archive.directory.offset + archive.directory.size <= archive.len);
    }

    #[test]
    fn a_target_past_the_end_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let spec = ArchiveSpec::png(3, vec![3], 8);
        let error = build(&dir.path().join("a.zip"), &spec).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn the_gate_fixture_has_megabyte_jpeg_pages_and_a_small_directory() {
        let dir = tempfile::tempdir().unwrap();
        let spec = ArchiveSpec {
            filler: 4096,
            ..ArchiveSpec::gate(300, vec![200])
        };
        let archive = build(&dir.path().join("g.zip"), &spec).unwrap();
        let page = archive.targets[0].member_span;
        assert!(
            (900 << 10..1200 << 10).contains(&page),
            "a page is about 1 MiB: {page}"
        );
        assert!(archive.directory.size < 62 * 300 + 1000);
        assert_eq!(noise_jpeg(32, 3), noise_jpeg(32, 3));
        assert_eq!(&noise_jpeg(32, 3)[..2], b"\xFF\xD8");
    }

    #[test]
    fn deflated_archives_are_built_with_method_eight() {
        let dir = tempfile::tempdir().unwrap();
        let spec = ArchiveSpec {
            deflate: true,
            ..ArchiveSpec::png(20, vec![10], 32)
        };
        let archive = build(&dir.path().join("d.zip"), &spec).unwrap();
        let bytes = std::fs::read(&archive.path).unwrap();
        assert_eq!(
            u16::from_le_bytes([bytes[8], bytes[9]]),
            8,
            "first local header's method"
        );
    }

    #[test]
    fn noise_is_deterministic_and_distant_ordinals_stay_in_the_back() {
        assert_eq!(noise_png(16, 3), noise_png(16, 3));
        assert_ne!(noise_png(16, 3), noise_png(16, 4));
        let ordinals = distant_ordinals(1000, 20, 7);
        assert_eq!(ordinals.len(), 20);
        assert!(ordinals.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(
            ordinals
                .iter()
                .all(|&ordinal| (250..1000).contains(&ordinal))
        );
        assert_eq!(distant_ordinals(8, 100, 1).len(), 6);
    }
}
