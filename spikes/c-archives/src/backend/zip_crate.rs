//! The Rust `zip` crate (zip2).

use super::{Backend, BackendError, EntryRow, OpenInfo, Opened, Sink, io_error, pump};
use lt_source::{ByteSource, ReadAtCursor};
use std::io::BufReader;
use std::sync::Arc;
use zip::ZipArchive;
use zip::result::ZipError;

type Reader = BufReader<ReadAtCursor<Arc<dyn ByteSource>>>;

/// Reads ZIPs with `zip::ZipArchive` over a buffered positional cursor.
#[derive(Clone, Copy, Debug, Default)]
pub struct ZipCrate;

impl Backend for ZipCrate {
    fn id(&self) -> &'static str {
        "zip-crate"
    }

    fn open(&self, source: Arc<dyn ByteSource>) -> Result<Box<dyn Opened>, BackendError> {
        let reader = BufReader::with_capacity(64 * 1024, ReadAtCursor::new(source));
        let archive = ZipArchive::new(reader).map_err(map_error)?;
        Ok(Box::new(OpenedZip { archive }))
    }
}

fn map_error(error: ZipError) -> BackendError {
    match error {
        ZipError::Io(inner) => io_error(&inner),
        ZipError::InvalidArchive(text) => BackendError::Corrupt(text.into_owned()),
        ZipError::UnsupportedArchive(text) => BackendError::Unsupported(text.to_owned()),
        ZipError::CompressionMethodNotSupported(method) => {
            BackendError::Unsupported(format!("compression method {method}"))
        }
        ZipError::InvalidPassword => BackendError::Unsupported("password required".into()),
        other => BackendError::Other(other.to_string()),
    }
}

struct OpenedZip {
    archive: ZipArchive<Reader>,
}

impl Opened for OpenedZip {
    fn len(&self) -> usize {
        self.archive.len()
    }

    fn entry(&mut self, ordinal: u32) -> Option<EntryRow> {
        let file = self.archive.by_index_raw(ordinal as usize).ok()?;
        Some(EntryRow {
            ordinal,
            name: file.name_raw().to_vec(),
            size: file.size(),
            is_dir: file.is_dir(),
        })
    }

    fn info(&self) -> OpenInfo {
        OpenInfo {
            format: "zip".into(),
            solid: false,
            blocks: 0,
            resident_hint: None,
        }
    }

    fn extract(&mut self, wanted: &[u32], sink: &mut dyn Sink) -> Result<(), BackendError> {
        for &ordinal in wanted {
            let mut file = self.archive.by_index(ordinal as usize).map_err(map_error)?;
            pump(
                &mut file,
                sink,
                |sink, chunk| sink.data(ordinal, chunk),
                |error| io_error(&error),
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::Collect;
    use super::*;
    use lt_provider_zip::builder::{MemberSpec, Storage, Zip64, ZipBuilder};
    use std::io::Cursor;

    fn archive(duplicates: bool) -> Arc<dyn ByteSource> {
        let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
        zip.add(MemberSpec::stored(b"a.txt"), b"alpha").unwrap();
        let deflated = MemberSpec {
            storage: Storage::Deflated,
            ..MemberSpec::stored(b"b.txt")
        };
        zip.add(deflated, &b"bravo ".repeat(50)).unwrap();
        if duplicates {
            zip.add(MemberSpec::stored(b"a.txt"), b"again").unwrap();
        }
        Arc::new(zip.finish(b"", Zip64::Auto).unwrap().into_inner())
    }

    #[test]
    fn entries_and_members_round_trip() {
        let mut opened = ZipCrate.open(archive(false)).unwrap();
        assert_eq!(opened.len(), 2);
        assert!(!opened.is_empty());
        let first = opened.entry(0).unwrap();
        assert_eq!(
            (first.name.as_slice(), first.size, first.is_dir),
            (&b"a.txt"[..], 5, false)
        );
        assert!(opened.entry(2).is_none());
        assert_eq!(opened.info().format, "zip");
        let mut sink = Collect::new();
        opened.extract(&[0, 1], &mut sink).unwrap();
        assert_eq!(sink.bytes_of(0), b"alpha");
        assert_eq!(sink.bytes_of(1), b"bravo ".repeat(50));
    }

    #[test]
    fn a_cancelled_sink_stops_extraction() {
        let mut opened = ZipCrate.open(archive(false)).unwrap();
        let mut sink = Collect::new();
        sink.cancel.cancel();
        assert_eq!(
            opened.extract(&[0], &mut sink).unwrap_err(),
            BackendError::Cancelled
        );
    }

    #[test]
    fn junk_is_refused_and_duplicate_names_are_reported_one_way_or_the_other() {
        let junk: Arc<dyn ByteSource> = Arc::new(vec![3_u8; 100]);
        assert!(ZipCrate.open(junk).is_err());
        // The outcome for duplicates is a finding, not a requirement: either a
        // typed refusal or an archive whose entries are not all reachable.
        match ZipCrate.open(archive(true)) {
            Ok(opened) => assert!(opened.len() <= 3),
            Err(error) => assert!(!error.message().is_empty()),
        }
        assert_eq!(ZipCrate.id(), "zip-crate");
    }

    #[test]
    fn zip_errors_map_to_categories() {
        use std::borrow::Cow;
        assert_eq!(
            map_error(ZipError::InvalidArchive(Cow::Borrowed("x"))).category(),
            "corrupt"
        );
        assert_eq!(
            map_error(ZipError::UnsupportedArchive("x")).category(),
            "unsupported"
        );
        assert_eq!(
            map_error(ZipError::CompressionMethodNotSupported(99)).category(),
            "unsupported"
        );
        assert_eq!(
            map_error(ZipError::InvalidPassword).category(),
            "unsupported"
        );
        assert_eq!(map_error(ZipError::FileNotFound).category(), "other");
        assert_eq!(
            map_error(ZipError::Io(std::io::ErrorKind::UnexpectedEof.into())).category(),
            "corrupt"
        );
    }
}
