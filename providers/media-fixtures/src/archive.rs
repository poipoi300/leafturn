//! Media inside an archive: ZIP books for tests, and their members as the
//! sources a media worker reads, through the host's own
//! [`lt_format_host::media`].
//!
//! A stored member is a span of the archive file, so a worker reads it in
//! place and nothing is copied. A deflated member has no byte range: it is
//! decompressed once into a sealed anonymous file, which the worker then
//! reads like any other.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use lt_format_host::stream::StreamSource;
use lt_provider_zip::builder::{MemberSpec, Storage, ZipBuilder};

/// Writes a ZIP holding `members` as `(name, bytes, storage)` into `dir`.
///
/// # Errors
///
/// Any IO failure.
pub fn write_zip(
    dir: &Path,
    file_name: &str,
    members: &[(&str, &[u8], Storage)],
) -> io::Result<PathBuf> {
    let path = dir.join(file_name);
    let mut builder = ZipBuilder::new(File::create(&path)?);
    for (name, bytes, storage) in members {
        let spec = MemberSpec {
            storage: *storage,
            ..MemberSpec::stored(name.as_bytes())
        };
        builder.add(spec, bytes)?;
    }
    builder
        .finish(b"", lt_provider_zip::builder::Zip64::Auto)?
        .sync_all()?;
    Ok(path)
}

/// The member named `name` of the ZIP at `zip`, as a source a worker reads:
/// the host's own [`lt_format_host::media::zip_member`], without a cap.
///
/// # Errors
///
/// `NotFound` for a missing member, `InvalidData` for an archive the reader
/// rejects, and IO failures.
pub fn member_source(zip: &Path, name: &str) -> io::Result<StreamSource> {
    lt_format_host::media::zip_member(zip, name, u64::MAX)
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    fn bytes_of(mut source: StreamSource) -> Vec<u8> {
        use std::os::unix::fs::FileExt;
        let mut out = vec![0; usize::try_from(source.len).unwrap()];
        source.file.read_exact_at(&mut out, source.offset).unwrap();
        let _ = source.file.read(&mut []);
        out
    }

    #[test]
    fn a_stored_member_is_a_span_of_the_archive_file() {
        let dir = tempfile::tempdir().unwrap();
        let payload = vec![7_u8; 5000];
        let zip = write_zip(
            dir.path(),
            "a.zip",
            &[
                ("pre.txt", b"hello", Storage::Stored),
                ("dir/clip.mp4", &payload, Storage::Stored),
            ],
        )
        .unwrap();
        let source = member_source(&zip, "dir/clip.mp4").unwrap();
        assert_eq!(source.len, 5000);
        assert!(source.offset > 0, "the span starts inside the archive");
        assert_eq!(source.name_hint.as_deref(), Some("clip.mp4"));
        assert_eq!(bytes_of(source), payload);
    }

    #[test]
    fn a_deflated_member_is_spooled_whole() {
        let dir = tempfile::tempdir().unwrap();
        let payload: Vec<u8> = (0..20_000_u32)
            .map(|n| u8::try_from(n % 13).unwrap())
            .collect();
        let zip = write_zip(
            dir.path(),
            "b.zip",
            &[("m.mkv", &payload, Storage::Deflated)],
        )
        .unwrap();
        let source = member_source(&zip, "m.mkv").unwrap();
        assert_eq!((source.offset, source.len), (0, 20_000));
        assert_eq!(bytes_of(source), payload);
    }

    #[test]
    fn missing_members_and_foreign_files_are_typed_errors() {
        let dir = tempfile::tempdir().unwrap();
        let zip = write_zip(dir.path(), "c.zip", &[("a", b"x", Storage::Stored)]).unwrap();
        assert_eq!(
            member_source(&zip, "nope").unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        let text = dir.path().join("not.zip");
        std::fs::write(&text, b"not a zip at all").unwrap();
        assert_eq!(
            member_source(&text, "a").unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
