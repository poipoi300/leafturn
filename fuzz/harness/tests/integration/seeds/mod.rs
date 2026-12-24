//! The hand-made seeds of the fuzz corpus, rebuilt in memory and run through
//! their harnesses, each with the verdict it was made to get.
//!
//! The seeds are the hostile inputs the corpus starts from: decompression
//! bombs, sizes at `u32::MAX`, truncated and lying headers, oversized wire
//! frames, path traversal, deep nesting, invalid UTF-8. Building them here
//! records how each one is made; checking its verdict proves the surface
//! refuses (or accepts) it for the reason the seed is named after, not by
//! accident. The corpus must hold each seed as built here;
//! `LT_FUZZ_BLESS=1 cargo test -p lt-fuzz --test integration -- seeds::` rewrites them in
//! `fuzz/corpus/<target>/<name>`. Seeds made with outside tools (HEIF from
//! `heif-enc`, progressive JPEG from `cjpeg`) are checked in as files; see
//! `docs/fuzzing.md`.

mod archives;
mod media;
mod protocol;
mod text;
mod vector;

use std::io::Cursor;
use std::path::Path;

use lt_fuzz::{TARGETS, Verdict};
use lt_provider_zip::builder::{MemberSpec, Storage, Zip64, ZipBuilder};

/// One seed and the verdict its harness must reach, when that is fixed.
pub(crate) struct Seed {
    pub(crate) target: &'static str,
    pub(crate) name: &'static str,
    pub(crate) bytes: Vec<u8>,
    pub(crate) expect: Option<Verdict>,
}

/// Collects seeds for one target.
pub(crate) struct Seeds<'a> {
    target: &'static str,
    out: &'a mut Vec<Seed>,
}

impl Seeds<'_> {
    pub(crate) fn accepted(&mut self, name: &'static str, bytes: Vec<u8>) {
        self.push(name, bytes, Some(Verdict::Accepted));
    }

    pub(crate) fn rejected(&mut self, name: &'static str, bytes: Vec<u8>) {
        self.push(name, bytes, Some(Verdict::Rejected));
    }

    /// A seed whose interest is the path it takes, not where it ends.
    pub(crate) fn either(&mut self, name: &'static str, bytes: Vec<u8>) {
        self.push(name, bytes, None);
    }

    fn push(&mut self, name: &'static str, bytes: Vec<u8>, expect: Option<Verdict>) {
        self.out.push(Seed {
            target: self.target,
            name,
            bytes,
            expect,
        });
    }
}

fn seeds() -> Vec<Seed> {
    let mut out = Vec::new();
    let mut add = |target, build: fn(&mut Seeds<'_>)| {
        build(&mut Seeds {
            target,
            out: &mut out,
        })
    };
    add("probe_image", media::images);
    add("probe_png", media::pngs);
    add("probe_heif", media::heifs);
    add("probe_svg", vector::svgs);
    add("probe_animated", media::animations);
    add("raster_thumbnail", media::thumbnails);
    add("zip_archive", archives::zips);
    add("neeview_backup", archives::backups);
    add("wire_format", protocol::format);
    add("wire_stream", protocol::stream);
    add("frame_sink", protocol::sink);
    add("pcm_ring", protocol::pcm);
    add("tile_math", protocol::tiles);
    add("settings_toml", text::settings);
    add("keymap_toml", text::keymap);
    add("theme_json5", text::theme);
    add("neeview_profile", text::profile);
    out
}

/// Seeds made with outside tools and checked in as files, with the verdicts
/// their harnesses must reach. `docs/fuzzing.md` records how each was made.
/// AVIF decodes only where libheif has an AV1 decoder plugin, which the CI
/// lanes do not install.
const CHECKED_IN: [(&str, &str, Option<Verdict>); 8] = [
    ("probe_heif", "heic-16x12", Some(Verdict::Accepted)),
    ("probe_heif", "heic-16x12-alpha", Some(Verdict::Accepted)),
    ("probe_heif", "avif-16x12", None),
    // Its canvas is too large for a full decode and its regions decode it
    // whole, past the workspace.
    (
        "probe_heif",
        "heic-grid-32768-square",
        Some(Verdict::Rejected),
    ),
    (
        "probe_image",
        "jpeg-progressive-16x12",
        Some(Verdict::Accepted),
    ),
    (
        "probe_image",
        "jpeg-arithmetic-16x12",
        Some(Verdict::Rejected),
    ),
    ("probe_image", "jpeg-cmyk-16x12", Some(Verdict::Accepted)),
    (
        "raster_thumbnail",
        "jpeg-progressive-16x12",
        Some(Verdict::Accepted),
    ),
];

/// Whether the harness for `target` does its work on this build.
fn runs_here(target: &str) -> bool {
    match target {
        "pcm_ring" => cfg!(target_os = "linux"),
        "probe_heif" => cfg!(all(target_os = "linux", feature = "heif")),
        _ => true,
    }
}

fn run(target: &str, bytes: &[u8]) -> Verdict {
    let target = TARGETS
        .iter()
        .find(|known| known.name == target)
        .expect("every seed names a target");
    (target.run)(bytes)
}

#[test]
fn seeds_get_the_verdict_they_were_made_for() {
    let seeds = seeds();
    let mut wrong = Vec::new();
    for seed in &seeds {
        let verdict = run(seed.target, &seed.bytes);
        if let Some(expect) = seed.expect
            && runs_here(seed.target)
            && verdict != expect
        {
            wrong.push(format!(
                "{}/{}: {verdict:?}, made for {expect:?}",
                seed.target, seed.name
            ));
        }
    }
    for (target, name, expect) in CHECKED_IN {
        let verdict = run(target, &media::checked_in(target, name));
        if let Some(expect) = expect
            && runs_here(target)
            && verdict != expect
        {
            wrong.push(format!(
                "{target}/{name}: {verdict:?}, checked in for {expect:?}"
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "seeds missed their verdicts:\n{}",
        wrong.join("\n")
    );
}

#[test]
fn the_corpus_holds_every_seed_as_built() {
    let seeds = seeds();
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../corpus");
    let path = |seed: &Seed| corpus.join(seed.target).join(seed.name);
    if std::env::var_os("LT_FUZZ_BLESS").is_some() {
        for seed in &seeds {
            let file = path(seed);
            std::fs::create_dir_all(file.parent().expect("a target directory")).expect("writable");
            std::fs::write(file, &seed.bytes).expect("writable");
        }
    }
    let stale: Vec<String> = seeds
        .iter()
        .filter(|seed| std::fs::read(path(seed)).ok().as_ref() != Some(&seed.bytes))
        .map(|seed| format!("{}/{}", seed.target, seed.name))
        .collect();
    assert!(
        stale.is_empty(),
        "the corpus differs from the generator; rerun with LT_FUZZ_BLESS=1:\n{}",
        stale.join("\n")
    );
}

#[test]
fn seed_names_are_unique_portable_and_free_of_extensions_the_hooks_parse() {
    let seeds = seeds();
    let mut names: Vec<_> = seeds
        .iter()
        .map(|seed| format!("{}/{}", seed.target, seed.name.to_lowercase()))
        .collect();
    names.extend(
        CHECKED_IN
            .iter()
            .map(|(target, name, _)| format!("{target}/{name}")),
    );
    names.sort();
    let count = names.len();
    names.dedup();
    assert_eq!(names.len(), count, "two seeds share a name up to case");
    for seed in &seeds {
        assert!(
            seed.name
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'),
            "{} is not lower-case kebab",
            seed.name
        );
        assert!(seed.bytes.len() <= 64 << 10, "{} is over 64 KiB", seed.name);
    }
    for name in names.iter().filter_map(|path| path.split('/').nth(1)) {
        let reserved = ["con", "prn", "aux", "nul"].contains(&name)
            || (name.len() == 4
                && (name.starts_with("com") || name.starts_with("lpt"))
                && name.as_bytes()[3].is_ascii_digit());
        assert!(!reserved, "{name} is a reserved file name on Windows");
        assert!(
            !["todo", "todos", "fixme"].contains(&name),
            "the no-todo hook refuses a file named {name}"
        );
    }
}

/// Little-endian bytes in the order a harness reads them.
#[derive(Default)]
pub(crate) struct Bytes(Vec<u8>);

impl Bytes {
    pub(crate) fn u8(mut self, value: u8) -> Self {
        self.0.push(value);
        self
    }

    pub(crate) fn u16(mut self, value: u16) -> Self {
        self.0.extend(value.to_le_bytes());
        self
    }

    pub(crate) fn u32(mut self, value: u32) -> Self {
        self.0.extend(value.to_le_bytes());
        self
    }

    pub(crate) fn u64(mut self, value: u64) -> Self {
        self.0.extend(value.to_le_bytes());
        self
    }

    pub(crate) fn raw(mut self, bytes: &[u8]) -> Self {
        self.0.extend_from_slice(bytes);
        self
    }

    pub(crate) fn done(self) -> Vec<u8> {
        self.0
    }
}

/// An archive of `members` with a central directory listing them in
/// `order` (repeats allowed), written by the fixture builder.
pub(crate) fn zip_with(
    members: &[(&[u8], Storage, &[u8])],
    order: &[usize],
    zip64: Zip64,
) -> Vec<u8> {
    let mut builder = ZipBuilder::new(Cursor::new(Vec::new()));
    for &(name, storage, data) in members {
        let spec = MemberSpec {
            storage,
            zip64,
            ..MemberSpec::stored(name)
        };
        builder.add(spec, data).expect("an in-memory archive");
    }
    builder
        .finish_ordered(b"", zip64, order)
        .expect("an in-memory archive")
        .into_inner()
}

/// An archive listing each member once, in order.
pub(crate) fn zip(members: &[(&[u8], Storage, &[u8])]) -> Vec<u8> {
    let order: Vec<usize> = (0..members.len()).collect();
    zip_with(members, &order, Zip64::Auto)
}

/// The offset of the `nth` occurrence of `needle`.
pub(crate) fn find(haystack: &[u8], needle: &[u8], nth: usize) -> usize {
    haystack
        .windows(needle.len())
        .enumerate()
        .filter(|(_, window)| *window == needle)
        .nth(nth)
        .map(|(at, _)| at)
        .expect("the needle is there")
}

/// Overwrites `bytes` at `at`.
pub(crate) fn patch(target: &mut [u8], at: usize, bytes: &[u8]) {
    target[at..at + bytes.len()].copy_from_slice(bytes);
}
