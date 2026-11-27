//! Opt-in ZIP recovery: entries are read from their local headers in
//! sequence, so a missing, truncated or lying central directory does not
//! hide them. The host starts this mode only when asked to recover a book;
//! it never stands in for the built-in ZIP reader.

use lt_format_api::{
    AccessClass, ByteSource, FormatProvider, MediaClass, ProbeResult, ProviderError, ProviderInfo,
    Session,
};

use super::libarchive::{Format, Reader};
use super::stream::StreamSession;

const LOCAL_HEADER: &[u8] = b"PK\x03\x04";

pub(crate) struct ZipRecoveryProvider(ProviderInfo);

impl Default for ZipRecoveryProvider {
    fn default() -> Self {
        Self(ProviderInfo {
            id: "org.leafturn.zip-recovery".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            media: vec![MediaClass::Archive],
            extensions: vec!["zip".into(), "cbz".into()],
        })
    }
}

impl FormatProvider for ZipRecoveryProvider {
    fn info(&self) -> &ProviderInfo {
        &self.0
    }

    /// Claims only a stream that starts with a local header: there is
    /// nothing to walk otherwise.
    fn probe(&mut self, head: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
        Ok(if head.starts_with(LOCAL_HEADER) {
            ProbeResult {
                score: 100,
                media: MediaClass::Archive,
                access: AccessClass::Forward,
            }
        } else {
            ProbeResult::NOT_MINE
        })
    }

    fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        StreamSession::open(Reader::new(source, Format::ZipStream), true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::MAX_HEADERS;
    use lt_format_api::{EntryKind, Limit, ReadError};
    use lt_format_host::source::MemorySource;
    use lt_provider_zip::builder::{MemberSpec, Storage, Zip64, ZipBuilder};
    use std::io::Cursor;

    const PNG: &[u8] = include_bytes!("../../../providers/lt-png/tests/fixtures/rgba-41-adam7.png");

    /// Two pages, a text member and a directory; the second page is deflated.
    fn sound() -> (Vec<u8>, usize) {
        let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
        zip.add(MemberSpec::stored(b"page 1.png"), PNG).unwrap();
        zip.add(MemberSpec::stored(b"dir/"), b"").unwrap();
        zip.add(
            MemberSpec {
                storage: Storage::Deflated,
                ..MemberSpec::stored(b"dir/page 2.png")
            },
            PNG,
        )
        .unwrap();
        zip.add(MemberSpec::stored(b"notes.txt"), b"hello").unwrap();
        let bytes = zip.finish(b"", Zip64::Auto).unwrap().into_inner();
        let end = bytes.len() - 22;
        let directory = u32::from_le_bytes(bytes[end + 16..end + 20].try_into().unwrap());
        (bytes, directory as usize)
    }

    fn session(bytes: Vec<u8>) -> Box<dyn Session> {
        ZipRecoveryProvider::default()
            .open(Box::new(MemorySource(bytes.into())))
            .unwrap()
    }

    fn names(session: &mut dyn Session) -> Vec<(u64, Vec<u8>, EntryKind)> {
        session
            .list(0, 100)
            .unwrap()
            .entries
            .into_iter()
            .map(|entry| (entry.token, entry.raw_name, entry.kind))
            .collect()
    }

    #[test]
    fn local_headers_are_listed_without_any_central_directory() {
        let (bytes, directory) = sound();
        let mut provider = ZipRecoveryProvider::default();
        assert_eq!(provider.info().id, "org.leafturn.zip-recovery");
        assert_eq!(provider.probe(&bytes, None).unwrap().score, 100);
        assert_eq!(
            provider.probe(b"PK\x05\x06", Some("x.zip")).unwrap(),
            ProbeResult::NOT_MINE
        );
        for cut in [bytes.clone(), bytes[..directory].to_vec()] {
            let mut session = session(cut);
            assert_eq!(
                names(&mut *session),
                [
                    (0, b"page 1.png".to_vec(), EntryKind::File),
                    (1, b"dir/".to_vec(), EntryKind::Directory),
                    (2, b"dir/page 2.png".to_vec(), EntryKind::File),
                    (3, b"notes.txt".to_vec(), EntryKind::File),
                ]
            );
            assert_eq!(session.read_member(2, 1 << 20).unwrap(), PNG);
            assert_eq!(session.read_member(0, 1 << 20).unwrap(), PNG);
            assert_eq!(session.read_member(3, 5).unwrap(), b"hello");
            assert_eq!(
                session.read_member(0, 10),
                Err(ProviderError::LimitExceeded(Limit::OutputBytes))
            );
            assert!(matches!(
                session.read_member(1, 10),
                Err(ProviderError::OutputRejected(_))
            ));
            assert!(matches!(
                session.read_member(4, 10),
                Err(ProviderError::OutputRejected(_))
            ));
        }
    }

    #[test]
    fn damage_ends_a_recovered_listing_at_the_last_readable_member() {
        let (bytes, directory) = sound();
        // Garbage where the central directory was: the walk stops there.
        let mut zeroed = bytes.clone();
        zeroed[directory..].fill(0);
        let mut zeroed = session(zeroed);
        assert_eq!(names(&mut *zeroed).len(), 4);
        assert!(zeroed.list(4, 10).unwrap().entries.is_empty());
        assert!(matches!(
            zeroed.read_member(4, 10),
            Err(ProviderError::OutputRejected(_))
        ));
        assert_eq!(zeroed.read_member(3, 5).unwrap(), b"hello");

        // Cut inside the deflated page: the members before it survive.
        let second = bytes
            .windows(14)
            .position(|window| window == b"dir/page 2.png")
            .unwrap();
        let mut cut = session(bytes[..second + 40].to_vec());
        let listed = names(&mut *cut);
        assert_eq!(
            listed.iter().map(|(token, ..)| *token).collect::<Vec<_>>(),
            [0, 1]
        );
        assert_eq!(cut.read_member(0, 1 << 20).unwrap(), PNG);
        assert!(cut.read_member(2, 1 << 20).is_err());
        assert_eq!(cut.list(0, 0).unwrap().entries.len(), 0);
        // Past the damage every token is unknown, however large.
        assert!(matches!(
            cut.read_member(MAX_HEADERS + 1, 1),
            Err(ProviderError::OutputRejected(_))
        ));
    }

    #[test]
    fn a_legacy_code_page_name_is_kept_as_stored_instead_of_ending_recovery() {
        // 第1話/001.png in CP932, without the UTF-8 flag.
        const CP932: &[u8] = b"\x91\xe6\x31\x98\x62/001.png";
        let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
        for name in [b"ok1.png".as_slice(), CP932, b"ok2.png"] {
            zip.add(MemberSpec::stored(name), PNG).unwrap();
        }
        let bytes = zip.finish(b"", Zip64::Auto).unwrap().into_inner();
        let mut session = session(bytes);
        let page = session.list(0, 10).unwrap();
        let listed: Vec<_> = page
            .entries
            .iter()
            .map(|entry| (entry.raw_name.as_slice(), entry.encoding_hint.as_deref()))
            .collect();
        assert_eq!(
            listed,
            [
                (b"ok1.png".as_slice(), Some("utf-8")),
                (CP932, None),
                (b"ok2.png".as_slice(), Some("utf-8")),
            ]
        );
        assert_eq!(session.read_member(1, 1 << 20).unwrap(), PNG);
        assert_eq!(session.read_member(2, 1 << 20).unwrap(), PNG);
    }

    #[test]
    fn cancellation_still_fails_a_recovering_session() {
        struct Cancelled(Vec<u8>);
        impl ByteSource for Cancelled {
            fn len(&self) -> Option<u64> {
                Some(self.0.len() as u64)
            }
            fn read_at(&self, _: u64, _: &mut [u8]) -> Result<usize, ReadError> {
                Err(ReadError::Cancelled)
            }
        }
        let (bytes, _) = sound();
        let error = ZipRecoveryProvider::default()
            .open(Box::new(Cancelled(bytes)))
            .err()
            .unwrap();
        assert_eq!(error, ProviderError::Cancelled);
        assert!(matches!(
            ZipRecoveryProvider::default().open(Box::new(MemorySource(b"junk".as_slice().into()))),
            Err(ProviderError::Corrupt(_))
        ));
    }
}
