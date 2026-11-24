//! The named fixtures the report measures, and how to generate each.

use super::content::member_bytes;
use super::damage::{self, seven_z_cases, zip_cases};
use super::hostname;
use super::manifest::Manifest;
use super::names::{self, duplicate_cases, mixed_cases, shift_jis_cases, utf8_cases};
use super::sevenz::{self, Blocks, SolidParams, Tool};
use super::zipfx::{self, ManyParams, SparseParams};
use lt_provider_zip::builder::{MemberSpec, Storage, Zip64, ZipBuilder};
use serde_json::json;
use std::fs::File;
use std::io::{self, BufWriter, Cursor, Write};
use std::path::{Path, PathBuf};

/// How big to make the fixtures: `Full` for measurements, `Tiny` for tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scale {
    /// The sizes the spike's pass criteria name.
    Full,
    /// A few hundred kilobytes each, generated without external tools.
    Tiny,
}

/// Every fixture identifier, in generation order.
pub const IDS: &[&str] = &[
    "zip-10k",
    "zip-1m",
    "zip-4gib-offsets",
    "zip-cd-reordered",
    "names-sjis",
    "names-utf8",
    "names-mixed",
    "names-duplicates",
    "names-7z",
    "duplicates-7z",
    "solid-1g",
    "solid-1g-blocks",
    "solid-1g-highratio",
    "solid-128m-noise",
    "solid-128m-jpeglike",
    "nested",
    "damaged",
];

/// A directory holding generated fixtures and their manifests.
#[derive(Clone, Debug)]
pub struct Store {
    /// The directory.
    pub root: PathBuf,
}

impl Store {
    /// The path of fixture file `file`.
    pub fn path(&self, file: &str) -> PathBuf {
        self.root.join(file)
    }

    /// The path a generator writes `file` to, which must be a valid Windows
    /// name; see [`hostname`].
    ///
    /// # Errors
    ///
    /// An `InvalidInput` error naming the component Windows would refuse.
    pub fn target(&self, file: &str) -> io::Result<PathBuf> {
        hostname::join(&self.root, file)
    }
}

/// The file a fixture id is stored in (a directory for `damaged`).
pub fn file_name(id: &str) -> Option<&'static str> {
    Some(match id {
        "zip-10k" => "zip-10k.zip",
        "zip-1m" => "zip-1m.zip",
        "zip-4gib-offsets" => "zip-4gib-offsets.zip",
        "zip-cd-reordered" => "zip-cd-reordered.zip",
        "names-sjis" => "names-sjis.zip",
        "names-utf8" => "names-utf8.zip",
        "names-mixed" => "names-mixed.zip",
        "names-duplicates" => "names-duplicates.zip",
        "names-7z" => "names-7z.7z",
        "duplicates-7z" => "duplicates-7z.7z",
        "solid-1g" => "solid-1g.7z",
        "solid-1g-blocks" => "solid-1g-blocks.7z",
        "solid-1g-highratio" => "solid-1g-highratio.7z",
        "solid-128m-noise" => "solid-128m-noise.7z",
        "solid-128m-jpeglike" => "solid-128m-jpeglike.7z",
        "nested" => "nested.zip",
        "damaged" => "damaged",
        _ => return None,
    })
}

/// A path in the system temp directory that no other call in this process shares.
///
/// # Errors
///
/// An `InvalidInput` error when `label` makes the name invalid on Windows.
pub fn unique_temp_path(label: &str) -> io::Result<PathBuf> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let unique = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    hostname::join(
        &std::env::temp_dir(),
        &format!("lt-spike-c-{label}-{}-{unique}", std::process::id()),
    )
}

/// Parameters of the solid fixtures at `scale`.
pub fn solid_params(id: &str, scale: Scale) -> Option<SolidParams> {
    let (members, member_len) = match (id, scale) {
        ("solid-128m-noise" | "solid-128m-jpeglike", Scale::Full) => (52, 2_621_440),
        (_, Scale::Full) => (410, 2_621_440),
        (_, Scale::Tiny) => (12, 100_000),
    };
    // Freshness 96 keeps the 1 GiB fixtures near 0.45 GiB on disk; the noise
    // fixture is the incompressible case, as a JPEG-filled archive would be.
    let (freshness, blocks) = match id {
        "solid-1g" => (96, Blocks::Whole),
        "solid-1g-blocks" => (96, Blocks::Limit(64)),
        "solid-1g-highratio" => (0, Blocks::Whole),
        "solid-128m-noise" | "solid-128m-jpeglike" => (256, Blocks::Whole),
        _ => return None,
    };
    let blocks = match (scale, blocks) {
        (Scale::Tiny, Blocks::Limit(_)) => Blocks::Limit(1),
        (_, blocks) => blocks,
    };
    Some(SolidParams {
        members,
        member_len,
        seed: 0x5eed_c0de,
        freshness,
        skewed: id == "solid-128m-jpeglike",
        blocks,
    })
}

/// Parameters of the `zip-4gib-offsets` fixture at `scale`.
pub fn sparse_params(scale: Scale) -> SparseParams {
    match scale {
        Scale::Full => SparseParams {
            hole_len: 5 << 29,
            holes: 2,
        },
        Scale::Tiny => SparseParams {
            hole_len: (4 << 30) + 1,
            holes: 1,
        },
    }
}

/// The inner archives of the nested fixture: `(members, member_len)`.
fn nested_shape(scale: Scale) -> (u32, usize) {
    match scale {
        Scale::Full => (100, 262_144),
        Scale::Tiny => (8, 40_000),
    }
}

/// Generates fixture `id` into `store` and returns its manifests.
///
/// `tool` is required for the solid fixtures at [`Scale::Full`].
///
/// # Errors
///
/// An IO error, an unknown id, or a missing 7-Zip for a full-scale solid fixture.
pub fn generate(
    id: &str,
    store: &Store,
    scale: Scale,
    tool: Option<&Tool>,
) -> io::Result<Vec<Manifest>> {
    std::fs::create_dir_all(&store.root)?;
    let dir = store.root.as_path();
    let Some(file) = file_name(id) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unknown fixture {id}"),
        ));
    };
    let path = store.target(file)?;
    let manifest = |entries: Option<u64>, params: serde_json::Value, tool: Option<String>| {
        Manifest::describe(id, dir, file, entries, params, tool)
    };
    let manifests = match id {
        "zip-10k" => {
            let params = match scale {
                Scale::Full => ManyParams {
                    entries: 10_000,
                    member_len: 16 * 1024,
                    seed: 1,
                    mix_methods: true,
                },
                Scale::Tiny => ManyParams {
                    entries: 200,
                    member_len: 2_000,
                    seed: 1,
                    mix_methods: true,
                },
            };
            zipfx::write_many(&path, &params)?;
            vec![manifest(
                Some(u64::from(params.entries)),
                json!(params),
                None,
            )?]
        }
        "zip-1m" => {
            let params = match scale {
                Scale::Full => ManyParams {
                    entries: 1_000_000,
                    member_len: 0,
                    seed: 2,
                    mix_methods: false,
                },
                Scale::Tiny => ManyParams {
                    entries: 5_000,
                    member_len: 0,
                    seed: 2,
                    mix_methods: false,
                },
            };
            zipfx::write_many(&path, &params)?;
            vec![manifest(
                Some(u64::from(params.entries)),
                json!(params),
                None,
            )?]
        }
        "zip-4gib-offsets" => {
            let params = sparse_params(scale);
            zipfx::write_sparse_zip64(&path, &params)?;
            vec![manifest(
                Some(u64::from(params.holes) + 3),
                json!(params),
                None,
            )?]
        }
        "zip-cd-reordered" => {
            write_cd_reordered(&path)?;
            vec![manifest(
                Some(40),
                json!({"entries": 40, "directory": "reversed"}),
                None,
            )?]
        }
        "names-sjis" | "names-utf8" | "names-mixed" | "names-duplicates" => {
            let cases = match id {
                "names-sjis" => shift_jis_cases(),
                "names-utf8" => utf8_cases(),
                "names-mixed" => mixed_cases(),
                _ => duplicate_cases(),
            };
            names::write_cases(&path, &cases)?;
            vec![manifest(
                Some(cases.len() as u64),
                json!({"cases": cases.len()}),
                None,
            )?]
        }
        "names-7z" => {
            let list: Vec<&str> = names::JAPANESE.iter().map(|(name, _)| *name).collect();
            names::write_7z_names(&path, &list)?;
            vec![manifest(
                Some(list.len() as u64),
                json!({"names": "japanese"}),
                None,
            )?]
        }
        "duplicates-7z" => {
            let list: Vec<&str> = duplicate_cases()
                .iter()
                .map(|_| ())
                .zip(DUPLICATE_7Z)
                .map(|(_, n)| *n)
                .collect();
            names::write_7z_names(&path, &list)?;
            vec![manifest(
                Some(list.len() as u64),
                json!({"names": "duplicates"}),
                None,
            )?]
        }
        "solid-1g"
        | "solid-1g-blocks"
        | "solid-1g-highratio"
        | "solid-128m-noise"
        | "solid-128m-jpeglike" => {
            let params = solid_params(id, scale).expect("solid ids have parameters");
            let banner = match (scale, tool) {
                (Scale::Full, Some(tool)) => {
                    let work = unique_temp_path("solid")?;
                    std::fs::create_dir_all(&work)?;
                    let built = sevenz::build_with_tool(tool, &path, &work, &params);
                    let _ = std::fs::remove_dir_all(&work);
                    built?;
                    Some(tool.banner.clone())
                }
                (Scale::Full, None) => {
                    return Err(io::Error::other(
                        "the full-scale solid fixtures need a 7-Zip command line",
                    ));
                }
                (Scale::Tiny, _) => {
                    sevenz::build_in_process(&path, &params)?;
                    Some("sevenz-rust2 (in process)".to_owned())
                }
            };
            vec![manifest(
                Some(u64::from(params.members)),
                json!(params),
                banner,
            )?]
        }
        "nested" => {
            write_nested(&path, scale)?;
            vec![manifest(
                Some(4),
                json!({"inner": nested_shape(scale)}),
                None,
            )?]
        }
        "damaged" => {
            let damaged = store.target("damaged")?;
            std::fs::create_dir_all(&damaged)?;
            write_damaged(&damaged)?;
            Vec::new()
        }
        _ => unreachable!("file_name accepted the id"),
    };
    for manifest in &manifests {
        manifest.write(dir)?;
    }
    Ok(manifests)
}

/// Names for the 7z duplicate fixture.
const DUPLICATE_7Z: &[&str] = &[
    "page.png",
    "page.png",
    "dir/page.png",
    "Page.PNG",
    "page.png",
    "dir/page.png",
];

/// Forty members whose central directory lists them in reverse order of their data.
fn write_cd_reordered(path: &Path) -> io::Result<()> {
    let mut zip = ZipBuilder::new(BufWriter::new(File::create(path)?));
    for n in 0..40_u32 {
        let name = zipfx::page_name(n);
        zip.add(
            MemberSpec::stored(name.as_bytes()),
            &member_bytes(3, u64::from(n), 1_000, 256),
        )?;
    }
    let order: Vec<usize> = (0..40).rev().collect();
    zip.finish_ordered(b"", Zip64::Auto, &order)?.flush()
}

/// An outer ZIP holding a cover, a stored 7z, a stored ZIP and a deflated 7z.
fn write_nested(path: &Path, scale: Scale) -> io::Result<()> {
    let (members, member_len) = nested_shape(scale);
    let scratch = unique_temp_path("nested")?;
    std::fs::create_dir_all(&scratch)?;
    let seven = hostname::join(&scratch, "inner.7z")?;
    let params = SolidParams {
        members,
        member_len,
        seed: 77,
        freshness: 160,
        skewed: false,
        blocks: Blocks::Whole,
    };
    let built = sevenz::build_in_process(&seven, &params);
    let inner_seven = built.and_then(|()| std::fs::read(&seven));
    let _ = std::fs::remove_dir_all(&scratch);
    let inner_seven = inner_seven?;

    let mut inner_zip = ZipBuilder::new(Cursor::new(Vec::new()));
    for n in 0..members {
        let name = zipfx::page_name(n);
        inner_zip.add(
            MemberSpec::stored(name.as_bytes()),
            &member_bytes(78, u64::from(n), member_len, 160),
        )?;
    }
    let inner_zip = inner_zip.finish(b"", Zip64::Auto)?.into_inner();

    let mut outer = ZipBuilder::new(BufWriter::new(File::create(path)?));
    outer.add(
        MemberSpec::stored(b"cover.jpg"),
        &member_bytes(79, 0, 20_000, 256),
    )?;
    outer.add(MemberSpec::stored(b"volumes/vol1.7z"), &inner_seven)?;
    outer.add(MemberSpec::stored(b"volumes/vol2.zip"), &inner_zip)?;
    let deflated = MemberSpec {
        storage: Storage::Deflated,
        ..MemberSpec::stored(b"volumes/vol3.7z")
    };
    outer.add(deflated, &inner_seven)?;
    outer.finish(b"", Zip64::Auto)?.flush()
}

/// Healthy small archives, then their damaged variants, in `dir`.
fn write_damaged(dir: &Path) -> io::Result<()> {
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    for n in 0..6_u32 {
        let name = zipfx::page_name(n);
        let storage = if n % 2 == 1 {
            Storage::Deflated
        } else {
            Storage::Stored
        };
        let spec = MemberSpec {
            storage,
            ..MemberSpec::stored(name.as_bytes())
        };
        zip.add(spec, &member_bytes(9, u64::from(n), 3_000, 128))?;
    }
    let healthy = zip.finish(b"", Zip64::Auto)?.into_inner();
    std::fs::write(hostname::join(dir, "healthy.zip")?, &healthy)?;
    let eocd = healthy.len() - 22;
    let directory = usize::try_from(u32::from_le_bytes([
        healthy[eocd + 16],
        healthy[eocd + 17],
        healthy[eocd + 18],
        healthy[eocd + 19],
    ]))
    .map_err(io::Error::other)?;
    let first_data = 30 + zipfx::page_name(0).len();
    damage::write_cases(dir, "zip", &zip_cases(&healthy, directory, first_data))?;

    let seven = hostname::join(dir, "healthy.7z")?;
    let params = SolidParams {
        members: 6,
        member_len: 20_000,
        seed: 9,
        freshness: 128,
        skewed: false,
        blocks: Blocks::Whole,
    };
    sevenz::build_in_process(&seven, &params)?;
    let healthy = std::fs::read(&seven)?;
    let header_at = 32
        + usize::try_from(u64::from_le_bytes(
            healthy[12..20].try_into().map_err(io::Error::other)?,
        ))
        .map_err(io::Error::other)?;
    damage::write_cases(dir, "7z", &seven_z_cases(&healthy, header_at))
}

#[cfg(test)]
mod tests {
    use super::super::manifest::testing::ScratchDir;
    use super::*;
    use lt_provider_zip::{DEFAULT_INDEX_BUDGET, ZipIndex};
    use lt_source::FileSource;
    use std::collections::BTreeSet;

    #[test]
    fn every_id_has_a_file_and_unknown_ids_are_refused() {
        for id in IDS {
            assert!(file_name(id).is_some(), "{id}");
        }
        assert!(file_name("nope").is_none());
        let dir = ScratchDir::new("cat-unknown");
        let store = Store {
            root: dir.path().to_path_buf(),
        };
        let error = generate("nope", &store, Scale::Tiny, None).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn solid_parameters_scale_and_name_their_block_structure() {
        let full = solid_params("solid-1g", Scale::Full).unwrap();
        assert!(full.members as usize * full.member_len >= 1 << 30);
        let noise = solid_params("solid-128m-noise", Scale::Full).unwrap();
        assert_eq!(
            (
                noise.freshness,
                noise.members as usize * noise.member_len >= 100 << 20
            ),
            (256, true)
        );
        assert_eq!(full.blocks, Blocks::Whole);
        assert_eq!(
            solid_params("solid-1g-blocks", Scale::Full).unwrap().blocks,
            Blocks::Limit(64)
        );
        assert_eq!(
            solid_params("solid-1g-blocks", Scale::Tiny).unwrap().blocks,
            Blocks::Limit(1)
        );
        assert_eq!(
            solid_params("solid-1g-highratio", Scale::Tiny)
                .unwrap()
                .freshness,
            0
        );
        assert!(solid_params("zip-10k", Scale::Full).is_none());
    }

    #[test]
    fn every_tiny_fixture_generates_with_a_manifest_that_matches_its_file() {
        let dir = ScratchDir::new("cat-all");
        let store = Store {
            root: dir.path().to_path_buf(),
        };
        let sparse_ok = super::super::sparse::supports_sparse_files(&store.root).unwrap();
        let active: Vec<&str> = IDS
            .iter()
            .copied()
            .filter(|&id| sparse_ok || id != "zip-4gib-offsets")
            .collect();
        for &id in &active {
            let manifests = generate(id, &store, Scale::Tiny, None).unwrap();
            for manifest in &manifests {
                let path = store.path(&manifest.file);
                assert_eq!(
                    manifest.bytes,
                    std::fs::metadata(&path).unwrap().len(),
                    "{id}"
                );
                assert_eq!(manifest.sha256.len(), 64, "{id}");
                assert!(store.path(&format!("{id}.manifest.json")).exists(), "{id}");
            }
        }
        if sparse_ok {
            let allocated =
                super::super::sparse::allocated_bytes(&store.path("zip-4gib-offsets.zip")).unwrap();
            assert!(
                allocated <= super::super::sparse::MAX_SPARSE_ALLOCATED_BYTES,
                "zip-4gib-offsets allocated {allocated} bytes"
            );
        } else {
            let error = generate("zip-4gib-offsets", &store, Scale::Tiny, None).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        }
        let damaged = std::fs::read_dir(store.path("damaged")).unwrap().count();
        assert!(damaged >= 18, "{damaged}");
        only_catalogue_files_with_windows_valid_names(&store, &active);
    }

    /// Everything the generator leaves on disk, as `/`-separated paths.
    fn files_under(root: &Path) -> BTreeSet<String> {
        fn walk(dir: &Path, prefix: &str, out: &mut BTreeSet<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let name = entry.file_name().into_string().unwrap();
                let relative = if prefix.is_empty() {
                    name
                } else {
                    format!("{prefix}/{name}")
                };
                if entry.file_type().unwrap().is_dir() {
                    walk(&entry.path(), &relative, out);
                } else {
                    out.insert(relative);
                }
            }
        }
        let mut out = BTreeSet::new();
        walk(root, "", &mut out);
        out
    }

    /// The Windows-name regression check for the generator (issue #76), run on
    /// a store that has just had the active tiny catalogue generated into it:
    /// each path component left on disk obeys the rules a Windows volume, or
    /// ntfs3 with `windows_names`, enforces. Transient scratch paths are built
    /// with `hostname::join`, so the same rules ran on them while the generator
    /// worked. `zip-4gib-offsets` is only generated when the volume keeps holes
    /// sparse (issue #113), and its host names are still checked here.
    fn only_catalogue_files_with_windows_valid_names(store: &Store, active: &[&str]) {
        assert_eq!(
            hostname::invalid_paths_under(&store.root).unwrap(),
            Vec::<String>::new()
        );
        hostname::check_relative(file_name("zip-4gib-offsets").unwrap()).unwrap();
        hostname::check_relative("zip-4gib-offsets.manifest.json").unwrap();
        // Names inside archives (`dir\page.png`, `./page.png`, `dir//page.png`,
        // CP932 bytes) stay inside them: the only files are the catalogue's own.
        let mut expected: BTreeSet<String> = BTreeSet::new();
        for id in active.iter().filter(|id| **id != "damaged") {
            expected.insert(file_name(id).unwrap().to_owned());
            expected.insert(format!("{id}.manifest.json"));
        }
        let files = files_under(&store.root);
        let (damaged, top): (BTreeSet<_>, BTreeSet<_>) = files
            .into_iter()
            .partition(|file| file.starts_with("damaged/"));
        assert_eq!(top, expected);
        assert!(
            damaged
                .iter()
                .all(|file| file.ends_with(".zip") || file.ends_with(".7z")),
            "{damaged:?}"
        );
    }

    /// The tiny generation test cannot reach the names only the full-scale
    /// 7-Zip command-line path writes: its loose scratch members.
    #[test]
    fn the_full_scale_scratch_member_names_are_windows_valid() {
        let params = solid_params("solid-1g", Scale::Full).unwrap();
        for n in 0..params.members {
            hostname::check_relative(&sevenz::member_name(n)).unwrap();
        }
    }

    #[test]
    fn archive_only_names_would_be_refused_if_the_generator_tried_to_write_them() {
        // The fixtures that carry hostile names do so inside the archive: these
        // are legal there and illegal on a Windows volume.
        let carried: Vec<String> = duplicate_cases()
            .into_iter()
            .map(|case| case.label)
            .collect();
        for name in ["dir\\page.png", "./page.png", "dir//page.png"] {
            assert!(carried.iter().any(|label| label == name), "{name}");
            assert!(hostname::check_relative(name).is_err(), "{name}");
        }
    }

    #[test]
    fn a_store_refuses_to_target_a_name_windows_would_reject() {
        let dir = ScratchDir::new("cat-target");
        let store = Store {
            root: dir.path().to_path_buf(),
        };
        assert_eq!(
            store.target("zip-10k.zip").unwrap(),
            dir.path().join("zip-10k.zip")
        );
        for bad in ["nul.zip", "CON", "a?.zip", "dots.", "damaged/aux.7z"] {
            let error = store.target(bad).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{bad}");
        }
        assert!(unique_temp_path("aux:").is_err());
        assert!(
            unique_temp_path("bad ").is_ok(),
            "an interior label space is fine"
        );
    }

    #[test]
    fn generation_is_reproducible_byte_for_byte() {
        let first = ScratchDir::new("cat-repro-a");
        let second = ScratchDir::new("cat-repro-b");
        for dir in [&first, &second] {
            let store = Store {
                root: dir.path().to_path_buf(),
            };
            for id in ["zip-10k", "names-mixed", "solid-1g", "nested"] {
                generate(id, &store, Scale::Tiny, None).unwrap();
            }
        }
        for file in [
            "zip-10k.zip",
            "names-mixed.zip",
            "solid-1g.7z",
            "nested.zip",
        ] {
            assert_eq!(
                std::fs::read(first.path().join(file)).unwrap(),
                std::fs::read(second.path().join(file)).unwrap(),
                "{file}"
            );
        }
    }

    #[test]
    fn the_reordered_directory_lists_members_against_their_data_order() {
        let dir = ScratchDir::new("cat-reorder");
        let store = Store {
            root: dir.path().to_path_buf(),
        };
        generate("zip-cd-reordered", &store, Scale::Tiny, None).unwrap();
        let source = FileSource::open(store.path("zip-cd-reordered.zip")).unwrap();
        let index = ZipIndex::open(&source, DEFAULT_INDEX_BUDGET).unwrap();
        let offsets: Vec<u64> = index.iter().map(|v| v.entry.header_offset).collect();
        assert!(offsets.windows(2).all(|pair| pair[0] > pair[1]));
        assert_eq!(
            index.get(0).unwrap().entry.name,
            zipfx::page_name(39).as_bytes()
        );
    }

    #[test]
    fn the_nested_archive_holds_a_stored_and_a_deflated_inner_archive() {
        let dir = ScratchDir::new("cat-nested");
        let store = Store {
            root: dir.path().to_path_buf(),
        };
        generate("nested", &store, Scale::Tiny, None).unwrap();
        let source = FileSource::open(store.path("nested.zip")).unwrap();
        let index = ZipIndex::open(&source, DEFAULT_INDEX_BUDGET).unwrap();
        let methods: Vec<u16> = index.iter().map(|v| v.entry.method).collect();
        assert_eq!(methods, [0, 0, 0, 8]);
        assert_eq!(index.get(1).unwrap().entry.name, b"volumes/vol1.7z");
    }

    #[test]
    fn a_full_scale_solid_fixture_without_a_tool_is_an_error() {
        let dir = ScratchDir::new("cat-notool");
        let store = Store {
            root: dir.path().to_path_buf(),
        };
        assert!(generate("solid-1g", &store, Scale::Full, None).is_err());
    }
}
