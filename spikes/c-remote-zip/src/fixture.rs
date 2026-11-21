//! Generated archives: a long directory of one-pixel pages with a few full-size pages at chosen ordinals.

use lt_provider_zip::{
    DirectoryLocation,
    builder::{MemberSpec, Zip64, ZipBuilder},
    locate_directory,
};
use std::{
    fs::File,
    io::{self, BufWriter},
    path::{Path, PathBuf},
};

/// What to generate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveSpec {
    /// Entries in the directory. Every entry is a PNG page.
    pub entries: usize,
    /// Ordinals that hold a full-size page instead of a one-pixel filler.
    pub targets: Vec<usize>,
    /// Edge in pixels of the square noise image a target holds. Noise does
    /// not compress, so the stored page is close to `edge * edge` bytes.
    pub edge: u32,
}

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
}

fn name(ordinal: usize) -> String {
    format!("page-{ordinal:07}.png")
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
    let filler = png(1, 1, &[0]);
    let mut zip = ZipBuilder::new(BufWriter::new(File::create(path)?));
    let mut spans = Vec::new();
    let mut next = targets.iter().copied().peekable();
    for ordinal in 0..spec.entries {
        let name = name(ordinal);
        let mut member = MemberSpec::stored(name.as_bytes());
        member.utf8_flag = true;
        if next.next_if_eq(&ordinal).is_some() {
            let page = noise_png(spec.edge, ordinal as u64 + 1);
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
    let directory = locate_directory(&lt_source::FileSource::open(path)?)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    Ok(Archive {
        path: path.to_owned(),
        len,
        directory,
        targets: spans,
    })
}

/// `count` distinct ordinals in the back three quarters of an archive of
/// `entries`, ordered by a seeded generator. They are distant from the first
/// screen, which is what a seek jumps away from.
#[must_use]
pub fn distant_ordinals(entries: usize, count: usize, seed: u64) -> Vec<usize> {
    let floor = entries / 4;
    let room = entries - floor;
    let mut state = seed | 1;
    let mut chosen = Vec::new();
    while chosen.len() < count.min(room) {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let ordinal = floor + usize::try_from(state % room as u64).expect("fits usize");
        if !chosen.contains(&ordinal) {
            chosen.push(ordinal);
        }
    }
    chosen.sort_unstable();
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_built_archive_reports_its_directory_and_target_spans() {
        let dir = tempfile::tempdir().unwrap();
        let spec = ArchiveSpec {
            entries: 40,
            targets: vec![30, 12, 12],
            edge: 32,
        };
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
        let spec = ArchiveSpec {
            entries: 3,
            targets: vec![3],
            edge: 8,
        };
        let error = build(&dir.path().join("a.zip"), &spec).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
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
