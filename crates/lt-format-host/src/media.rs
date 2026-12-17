//! Media from where pages live: stream sources for a member of a ZIP book
//! and for any `lt-source` source.
//!
//! A media worker reads one descriptor and a byte range. A stored member is a
//! span of the archive file, so the worker reads it in place and nothing is
//! copied. A deflated member, or a source with no file behind it, has no
//! byte range: it is copied once into a sealed anonymous file, up to a cap
//! the caller sets, which the worker then reads like any other. The seals
//! keep the copy from changing under the worker.

use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::FileExt;
use std::path::Path;

use lt_provider_zip::{DEFAULT_INDEX_BUDGET, Method, ZipError, ZipIndex};
use rustix::fs::{MemfdFlags, SealFlags};

use crate::stream::StreamSource;

/// Bytes copied per read while spooling.
const CHUNK: usize = 1 << 20;

fn invalid(error: ZipError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}

/// The final component of a member name, which tells the worker the format.
fn hint(name: &str) -> Option<String> {
    Some(name.rsplit(['/', '\\']).next().unwrap_or(name).to_owned())
}

/// The member of the ZIP at `zip` whose stored name is `name`, as a stream
/// source. A deflated member is spooled, refusing more than `limit` bytes.
///
/// # Errors
///
/// `NotFound` for a missing member, `InvalidData` for an archive or member
/// the reader rejects, `FileTooLarge` past `limit`, and IO failures.
pub fn zip_member(zip: &Path, name: &str, limit: u64) -> io::Result<StreamSource> {
    let source = lt_source::FileSource::open(zip)?;
    let index = ZipIndex::open(&source, DEFAULT_INDEX_BUDGET).map_err(invalid)?;
    let ordinal = index
        .iter()
        .find(|view| view.entry.name == name.as_bytes())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, name.to_owned()))?
        .ordinal;
    member_at(zip, &source, &index, ordinal, hint(name), limit)
}

/// The member at `ordinal` of `index`, the index of the ZIP at `zip` read
/// through `source`.
///
/// # Errors
///
/// As [`zip_member`].
pub fn member_at(
    zip: &Path,
    source: &lt_source::FileSource,
    index: &ZipIndex,
    ordinal: usize,
    name_hint: Option<String>,
    limit: u64,
) -> io::Result<StreamSource> {
    if index.get(ordinal).is_none() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("member {ordinal}"),
        ));
    }
    let location = index.locate_member(source, ordinal).map_err(invalid)?;
    match location.method {
        Method::Stored => StreamSource::from_span(
            File::open(zip)?,
            location.data_offset,
            location.uncompressed_size,
            name_hint,
        ),
        Method::Deflate => {
            if location.uncompressed_size > limit {
                return Err(too_large(limit));
            }
            let reader = index.open_member(source, ordinal).map_err(invalid)?;
            spool_reader(reader, name_hint, limit)
        }
    }
}

/// `source` as a stream source: its bytes copied into a sealed anonymous
/// file, refusing more than `limit`.
///
/// # Errors
///
/// `FileTooLarge` past `limit`, and read or IO failures.
pub fn spool(
    source: &dyn lt_source::ByteSource,
    name_hint: Option<String>,
    limit: u64,
) -> io::Result<StreamSource> {
    if source.len().is_some_and(|len| len > limit) {
        return Err(too_large(limit));
    }
    let mut offset = 0;
    spool_with(name_hint, limit, |buf| {
        let read = source.read_at(offset, buf)?;
        offset += read as u64;
        Ok(read)
    })
}

pub(crate) fn spool_reader(
    mut reader: impl Read,
    name_hint: Option<String>,
    limit: u64,
) -> io::Result<StreamSource> {
    spool_with(name_hint, limit, |buf| reader.read(buf))
}

fn too_large(limit: u64) -> io::Error {
    io::Error::new(
        io::ErrorKind::FileTooLarge,
        format!("media larger than the {limit}-byte spool"),
    )
}

/// Fills a sealed anonymous file from `read`, which returns 0 at the end.
fn spool_with(
    name_hint: Option<String>,
    limit: u64,
    mut read: impl FnMut(&mut [u8]) -> io::Result<usize>,
) -> io::Result<StreamSource> {
    let fd = rustix::fs::memfd_create(
        "lt-media-spool",
        MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
    )?;
    let file = File::from(fd);
    let mut buf = vec![0; CHUNK];
    let mut len = 0;
    loop {
        let count = match read(&mut buf) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if len + count as u64 > limit {
            return Err(too_large(limit));
        }
        file.write_all_at(&buf[..count], len)?;
        len += count as u64;
    }
    rustix::fs::fcntl_add_seals(
        &file,
        SealFlags::WRITE | SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL,
    )?;
    StreamSource::from_span(file, 0, len, name_hint)
}

#[cfg(test)]
mod tests {
    use lt_provider_zip::builder::{MemberSpec, Storage, Zip64, ZipBuilder};

    use super::*;

    fn zip(dir: &Path, members: &[(&str, &[u8], Storage)]) -> std::path::PathBuf {
        let path = dir.join("book.zip");
        let mut builder = ZipBuilder::new(File::create(&path).unwrap());
        for (name, bytes, storage) in members {
            let spec = MemberSpec {
                storage: *storage,
                ..MemberSpec::stored(name.as_bytes())
            };
            builder.add(spec, bytes).unwrap();
        }
        builder
            .finish(b"", Zip64::Auto)
            .unwrap()
            .sync_all()
            .unwrap();
        path
    }

    fn bytes_of(source: &StreamSource) -> Vec<u8> {
        let mut out = vec![0; usize::try_from(source.len).unwrap()];
        source.file.read_exact_at(&mut out, source.offset).unwrap();
        out
    }

    fn payload(len: u32) -> Vec<u8> {
        (0..len).map(|n| u8::try_from(n % 251).unwrap()).collect()
    }

    #[test]
    fn a_stored_member_is_read_in_place_and_a_deflated_one_is_spooled_and_sealed() {
        let dir = tempfile::tempdir().unwrap();
        let (stored, deflated) = (payload(5000), payload(3 << 20));
        let path = zip(
            dir.path(),
            &[
                ("pre.txt", b"hello", Storage::Stored),
                ("dir/clip.mp4", &stored, Storage::Stored),
                ("dir\\other.mkv", &deflated, Storage::Deflated),
            ],
        );
        let span = zip_member(&path, "dir/clip.mp4", 0).unwrap();
        assert!(span.offset > 0, "the span starts inside the archive");
        assert_eq!(span.name_hint.as_deref(), Some("clip.mp4"));
        assert_eq!(bytes_of(&span), stored);
        let spooled = zip_member(&path, "dir\\other.mkv", 4 << 20).unwrap();
        assert_eq!(
            (spooled.offset, spooled.name_hint.as_deref()),
            (0, Some("other.mkv"))
        );
        assert_eq!(bytes_of(&spooled), deflated);
        assert!(
            spooled.file.write_at(b"x", 0).is_err(),
            "the spool is sealed against writes"
        );
        let refused = zip_member(&path, "dir\\other.mkv", 1 << 20).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::FileTooLarge);
    }

    #[test]
    fn missing_members_and_foreign_files_are_typed_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = zip(dir.path(), &[("a", b"x", Storage::Stored)]);
        assert_eq!(
            zip_member(&path, "nope", 0).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        let source = lt_source::FileSource::open(&path).unwrap();
        let index = ZipIndex::open(&source, DEFAULT_INDEX_BUDGET).unwrap();
        assert_eq!(
            member_at(&path, &source, &index, 9, None, 0)
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        let text = dir.path().join("not.zip");
        std::fs::write(&text, b"not a zip at all").unwrap();
        assert_eq!(
            zip_member(&text, "a", 0).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    /// Bytes in memory that fail once, then read in small pieces.
    struct Flaky {
        bytes: Vec<u8>,
        interrupted: std::sync::atomic::AtomicBool,
        broken: bool,
    }

    impl lt_source::ByteSource for Flaky {
        fn len(&self) -> Option<u64> {
            Some(self.bytes.len() as u64)
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
            if self.broken {
                return Err(io::Error::other("unplugged"));
            }
            if !self
                .interrupted
                .swap(true, std::sync::atomic::Ordering::Relaxed)
            {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let start = usize::try_from(offset).unwrap().min(self.bytes.len());
            let count = buf.len().min(self.bytes.len() - start).min(1000);
            buf[..count].copy_from_slice(&self.bytes[start..start + count]);
            Ok(count)
        }
    }

    #[test]
    fn any_source_spools_within_its_cap() {
        let bytes = payload(4321);
        let flaky = |broken| Flaky {
            bytes: bytes.clone(),
            interrupted: std::sync::atomic::AtomicBool::new(false),
            broken,
        };
        let spooled = spool(&flaky(false), Some("a.webm".into()), 5000).unwrap();
        assert_eq!(bytes_of(&spooled), bytes);
        assert_eq!(
            spool(&flaky(false), None, 4000).unwrap_err().kind(),
            io::ErrorKind::FileTooLarge
        );
        assert_eq!(
            spool(&flaky(true), None, 5000).unwrap_err().to_string(),
            "unplugged"
        );
        // A source that grows past what it announced is cut off at the cap.
        struct Liar(Vec<u8>);
        impl lt_source::ByteSource for Liar {
            fn len(&self) -> Option<u64> {
                Some(1)
            }
            fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
                let start = usize::try_from(offset).unwrap().min(self.0.len());
                let count = buf.len().min(self.0.len() - start);
                buf[..count].copy_from_slice(&self.0[start..start + count]);
                Ok(count)
            }
        }
        assert_eq!(
            spool(&Liar(bytes), None, 100).unwrap_err().kind(),
            io::ErrorKind::FileTooLarge
        );
    }
}
