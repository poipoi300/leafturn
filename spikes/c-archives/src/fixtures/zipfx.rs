//! ZIP fixtures: many entries, entries beyond 4 GiB, and a ZIP64 end record.

use super::content::member_bytes;
use super::sparse;
use lt_provider_zip::builder::{MemberSpec, Storage, Zip64, ZipBuilder, crc32_of_zeros};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;

/// Parameters of [`write_many`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManyParams {
    /// Entries to write.
    pub entries: u32,
    /// Bytes per member; zero writes empty members.
    pub member_len: usize,
    /// Seed of the content streams.
    pub seed: u64,
    /// Deflate the odd-numbered members and store the even ones.
    pub mix_methods: bool,
}

/// The path of page `n`: 100 pages per chapter, 100 chapters per volume.
pub fn page_name(n: u32) -> String {
    format!(
        "vol_{:04}/ch_{:03}/page_{:05}.jpg",
        n / 10_000,
        n / 100 % 100,
        n % 100
    )
}

/// Writes `entries` pages named by [`page_name`], in ascending order.
///
/// Even ordinals are stored incompressible noise, as a JPEG would be; odd
/// ordinals are deflated repetitive content, as a PNG might be.
///
/// # Errors
///
/// Any IO error from writing the file.
pub fn write_many(path: &Path, params: &ManyParams) -> io::Result<()> {
    let mut zip = ZipBuilder::new(BufWriter::with_capacity(1 << 20, File::create(path)?));
    for n in 0..params.entries {
        let name = page_name(n);
        let deflate = params.mix_methods && n % 2 == 1;
        let freshness = if deflate { 24 } else { 256 };
        let data = member_bytes(params.seed, u64::from(n), params.member_len, freshness);
        let spec = MemberSpec {
            storage: if deflate {
                Storage::Deflated
            } else {
                Storage::Stored
            },
            ..MemberSpec::stored(name.as_bytes())
        };
        zip.add(spec, &data)?;
    }
    zip.finish(b"", Zip64::Auto)?.flush()
}

/// Parameters of [`write_sparse_zip64`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SparseParams {
    /// Bytes of each zero-filled hole member.
    pub hole_len: u64,
    /// How many hole members precede the real ones.
    pub holes: u32,
}

/// Writes a ZIP whose first members are stored holes of zeros (sparse on disk),
/// followed by three small real members at offsets beyond 4 GiB.
///
/// Marks the file sparse on Windows (`FSCTL_SET_SPARSE`) before seeking, and
/// refuses with [`io::ErrorKind::Unsupported`] when the target volume cannot
/// keep holes sparse instead of materialising gigabytes of zeros.
///
/// # Errors
///
/// [`io::ErrorKind::Unsupported`] when the target volume does not keep holes
/// sparse, or any IO error from creating or writing the file.
pub fn write_sparse_zip64(path: &Path, params: &SparseParams) -> io::Result<()> {
    let dir = sparse::parent_dir(path);
    write_sparse_zip64_checked(path, params, || sparse::supports_sparse_files(dir))
}

fn write_sparse_zip64_checked(
    path: &Path,
    params: &SparseParams,
    probe: impl FnOnce() -> io::Result<bool>,
) -> io::Result<()> {
    let has_hole = params.holes > 0 && params.hole_len > 0;
    if has_hole && !probe()? {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!(
                "cannot write sparse fixture {}: volume does not keep holes sparse",
                path.display()
            ),
        ));
    }
    let mut file = File::create(path)?;
    if has_hole {
        sparse::mark_sparse(&file)?;
    }
    let crc = crc32_of_zeros(params.hole_len);
    let mut zip = ZipBuilder::new(&mut file);
    for n in 0..params.holes {
        let name = format!("hole_{n}.bin");
        zip.add_hole(MemberSpec::stored(name.as_bytes()), params.hole_len, crc)?;
    }
    for n in 0..3_u64 {
        let name = format!("after/page_{n}.jpg");
        let data = member_bytes(0x5eed, n, 20_000, 256);
        zip.add(MemberSpec::stored(name.as_bytes()), &data)?;
    }
    zip.finish(b"", Zip64::Auto)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::super::manifest::testing::ScratchDir;
    use super::*;
    use lt_provider_zip::{DEFAULT_INDEX_BUDGET, ZipIndex};
    use lt_source::FileSource;
    use std::io::Read;

    #[test]
    fn page_names_climb_through_chapters_and_volumes() {
        assert_eq!(page_name(0), "vol_0000/ch_000/page_00000.jpg");
        assert_eq!(page_name(99), "vol_0000/ch_000/page_00099.jpg");
        assert_eq!(page_name(100), "vol_0000/ch_001/page_00000.jpg");
        assert_eq!(page_name(10_000), "vol_0001/ch_000/page_00000.jpg");
    }

    #[test]
    fn write_many_produces_the_requested_entries_in_order_with_mixed_methods() {
        let dir = ScratchDir::new("many");
        let path = dir.path().join("many.zip");
        let params = ManyParams {
            entries: 40,
            member_len: 9000,
            seed: 11,
            mix_methods: true,
        };
        write_many(&path, &params).unwrap();
        let source = FileSource::open(&path).unwrap();
        let index = ZipIndex::open(&source, DEFAULT_INDEX_BUDGET).unwrap();
        assert_eq!(index.len(), 40);
        for (ordinal, view) in index.iter().enumerate() {
            assert_eq!(
                view.entry.name,
                page_name(crate::ordinal(ordinal)).as_bytes()
            );
            assert_eq!(view.entry.method, if ordinal % 2 == 1 { 8 } else { 0 });
            let mut bytes = Vec::new();
            index
                .open_member(&source, ordinal)
                .unwrap()
                .read_to_end(&mut bytes)
                .unwrap();
            let freshness = if ordinal % 2 == 1 { 24 } else { 256 };
            assert_eq!(bytes, member_bytes(11, ordinal as u64, 9000, freshness));
        }
    }

    #[test]
    fn write_many_without_method_mixing_stores_everything_and_allows_empty_members() {
        let dir = ScratchDir::new("empty");
        let path = dir.path().join("empty.zip");
        let params = ManyParams {
            entries: 5,
            member_len: 0,
            seed: 1,
            mix_methods: false,
        };
        write_many(&path, &params).unwrap();
        let source = FileSource::open(&path).unwrap();
        let index = ZipIndex::open(&source, DEFAULT_INDEX_BUDGET).unwrap();
        assert!(
            index
                .iter()
                .all(|view| view.entry.method == 0 && view.entry.uncompressed_size == 0)
        );
    }

    #[test]
    fn sparse_zip64_places_real_members_beyond_the_32_bit_range() {
        let dir = ScratchDir::new("sparse");
        let path = dir.path().join("sparse.zip");
        let params = SparseParams {
            hole_len: 3 << 30,
            holes: 2,
        };
        if !sparse::supports_sparse_files(dir.path()).unwrap() {
            return;
        }
        write_sparse_zip64(&path, &params).unwrap();
        let on_disk = std::fs::metadata(&path).unwrap().len();
        assert!(on_disk > 6 << 30);
        let allocated = sparse::allocated_bytes(&path).unwrap();
        assert!(
            allocated <= sparse::MAX_SPARSE_ALLOCATED_BYTES,
            "sparse.zip allocated {allocated} bytes"
        );
        let source = FileSource::open(&path).unwrap();
        let index = ZipIndex::open(&source, DEFAULT_INDEX_BUDGET).unwrap();
        assert_eq!(index.len(), 5);
        let last = index.get(4).unwrap();
        assert!(last.entry.header_offset > u64::from(u32::MAX));
        let mut bytes = Vec::new();
        index
            .open_member(&source, 4)
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        assert_eq!(bytes, member_bytes(0x5eed, 2, 20_000, 256));
    }

    #[test]
    fn tiny_scale_zip_4gib_offsets_allocates_bounded_bytes_on_sparse_volumes() {
        let dir = ScratchDir::new("sparse-tiny");
        if !sparse::supports_sparse_files(dir.path()).unwrap() {
            return;
        }
        let path = dir.path().join("zip-4gib-offsets.zip");
        let params = crate::fixtures::catalog::sparse_params(crate::fixtures::catalog::Scale::Tiny);
        write_sparse_zip64(&path, &params).unwrap();
        assert!(std::fs::metadata(&path).unwrap().len() > 4 << 30);
        let allocated = sparse::allocated_bytes(&path).unwrap();
        assert!(
            allocated <= sparse::MAX_SPARSE_ALLOCATED_BYTES,
            "zip-4gib-offsets allocated {allocated} bytes (limit {})",
            sparse::MAX_SPARSE_ALLOCATED_BYTES
        );
        let source = FileSource::open(&path).unwrap();
        let index = ZipIndex::open(&source, DEFAULT_INDEX_BUDGET).unwrap();
        assert_eq!(index.len(), 4);
        assert!(index.get(1).unwrap().entry.header_offset > u64::from(u32::MAX));
    }

    #[test]
    fn write_sparse_zip64_refuses_to_materialise_when_volume_is_not_sparse() {
        let dir = ScratchDir::new("sparse-refuse");
        let path = dir.path().join("zip-4gib-offsets.zip");
        let params = crate::fixtures::catalog::sparse_params(crate::fixtures::catalog::Scale::Tiny);
        let error = write_sparse_zip64_checked(&path, &params, || Ok(false)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        assert!(!path.exists());

        // Zero-hole archives do not depend on sparse support.
        let no_hole = dir.path().join("no-hole.zip");
        write_sparse_zip64_checked(
            &no_hole,
            &SparseParams {
                hole_len: 0,
                holes: 0,
            },
            || Ok(false),
        )
        .unwrap();
        assert!(no_hole.exists());
    }
}
