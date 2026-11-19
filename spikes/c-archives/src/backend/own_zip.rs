//! `lt-provider-zip`: the in-house central-directory index.

use super::{Backend, BackendError, EntryRow, OpenInfo, Opened, Sink, io_error, pump};
use lt_provider_zip::{NameEncoding, NamePolicy, ZipError, ZipIndex};
use lt_source::ByteSource;
use std::sync::Arc;

/// Reads ZIPs with the production provider.
#[derive(Clone, Copy, Debug)]
pub struct OwnZip {
    /// Resident bytes the index may use.
    pub budget: usize,
    /// How unflagged names are decoded when deciding which entries are directories.
    pub names: NamePolicy,
}

impl Backend for OwnZip {
    fn id(&self) -> &'static str {
        "own-zip"
    }

    fn open(&self, source: Arc<dyn ByteSource>) -> Result<Box<dyn Opened>, BackendError> {
        let index = ZipIndex::open(&source, self.budget).map_err(map_error)?;
        let encoding = self.names.resolve_index(&index);
        Ok(Box::new(OpenedZip {
            source,
            index,
            encoding,
        }))
    }
}

fn map_error(error: ZipError) -> BackendError {
    match error {
        ZipError::Cancelled => BackendError::Cancelled,
        ZipError::NotZip | ZipError::Unsupported(_) | ZipError::PasswordRequired => {
            BackendError::Unsupported(error.to_string())
        }
        ZipError::Truncated(_) | ZipError::Corrupt(_) => BackendError::Corrupt(error.to_string()),
        ZipError::LimitExceeded(_) => BackendError::Limit(error.to_string()),
        ZipError::Io(inner) => io_error(&inner),
    }
}

struct OpenedZip {
    source: Arc<dyn ByteSource>,
    index: ZipIndex,
    encoding: NameEncoding,
}

impl Opened for OpenedZip {
    fn len(&self) -> usize {
        self.index.len()
    }

    fn entry(&mut self, ordinal: u32) -> Option<EntryRow> {
        let view = self.index.get(ordinal as usize)?;
        Some(EntryRow {
            ordinal,
            name: view.entry.name.to_vec(),
            size: view.entry.uncompressed_size,
            is_dir: view.is_directory(self.encoding),
        })
    }

    fn info(&self) -> OpenInfo {
        OpenInfo {
            format: "zip".into(),
            solid: false,
            blocks: 0,
            resident_hint: Some(self.index.resident_bytes()),
        }
    }

    fn extract(&mut self, wanted: &[u32], sink: &mut dyn Sink) -> Result<(), BackendError> {
        for &ordinal in wanted {
            let mut reader = self
                .index
                .open_member(&self.source, ordinal as usize)
                .map_err(map_error)?;
            pump(
                &mut reader,
                sink,
                |sink, chunk| sink.data(ordinal, chunk),
                |error| map_error(ZipError::from_member_io(error)),
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::Collect;
    use super::*;
    use lt_provider_zip::DEFAULT_INDEX_BUDGET;
    use lt_provider_zip::builder::{MemberSpec, Storage, Zip64, ZipBuilder};
    use std::io::Cursor;

    fn archive() -> Arc<dyn ByteSource> {
        let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
        zip.add(MemberSpec::stored(b"a.txt"), b"alpha").unwrap();
        let deflated = MemberSpec {
            storage: Storage::Deflated,
            ..MemberSpec::stored(b"d/")
        };
        zip.add(deflated, b"").unwrap();
        zip.add(MemberSpec::stored(b"b.txt"), b"bravo").unwrap();
        Arc::new(zip.finish(b"", Zip64::Auto).unwrap().into_inner())
    }

    fn backend() -> OwnZip {
        OwnZip {
            budget: DEFAULT_INDEX_BUDGET,
            names: NamePolicy::Utf8,
        }
    }

    #[test]
    fn rows_come_in_archive_order_with_directories_flagged() {
        let mut opened = backend().open(archive()).unwrap();
        assert_eq!(opened.len(), 3);
        assert!(!opened.is_empty());
        let rows: Vec<_> = (0..3).map(|n| opened.entry(n).unwrap()).collect();
        assert_eq!(rows[0].name, b"a.txt");
        assert_eq!(rows[0].size, 5);
        assert!(rows[1].is_dir);
        assert!(opened.entry(3).is_none());
        let info = opened.info();
        assert_eq!(info.format, "zip");
        assert!(!info.solid);
        assert!(info.resident_hint.unwrap() > 0);
    }

    #[test]
    fn extraction_delivers_requested_members_only() {
        let mut opened = backend().open(archive()).unwrap();
        let mut sink = Collect::new();
        opened.extract(&[2, 0], &mut sink).unwrap();
        assert_eq!(sink.bytes_of(0), b"alpha");
        assert_eq!(sink.bytes_of(2), b"bravo");
        assert!(sink.discarded.is_empty());
    }

    #[test]
    fn a_cancelled_sink_stops_extraction() {
        let mut opened = backend().open(archive()).unwrap();
        let mut sink = Collect::new();
        sink.cancel.cancel();
        let error = opened.extract(&[0], &mut sink).unwrap_err();
        assert_eq!(error, BackendError::Cancelled);
    }

    #[test]
    fn non_zip_bytes_are_unsupported_and_a_small_budget_is_a_limit() {
        let junk: Arc<dyn ByteSource> = Arc::new(vec![9_u8; 64]);
        assert!(matches!(
            backend().open(junk),
            Err(BackendError::Unsupported(_))
        ));
        let tight = OwnZip {
            budget: 8,
            names: NamePolicy::Utf8,
        };
        assert!(matches!(tight.open(archive()), Err(BackendError::Limit(_))));
        assert_eq!(backend().id(), "own-zip");
    }

    #[test]
    fn every_zip_error_maps_to_a_category() {
        use std::io::ErrorKind;
        let cases = [
            (ZipError::Cancelled, "cancelled"),
            (ZipError::NotZip, "unsupported"),
            (ZipError::PasswordRequired, "unsupported"),
            (ZipError::Truncated("x"), "corrupt"),
            (ZipError::Corrupt("x"), "corrupt"),
            (ZipError::LimitExceeded("x".into()), "limit"),
            (ZipError::Io(ErrorKind::TimedOut.into()), "other"),
        ];
        for (error, category) in cases {
            assert_eq!(map_error(error).category(), category);
        }
    }
}
