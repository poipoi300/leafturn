//! RAR sessions preserve header ordinals and retain the forward decode cursor.

use lt_format_api::{
    AccessClass, ByteSource, FormatProvider, MediaClass, ProbeResult, ProviderError, ProviderInfo,
    Session,
};

use super::libarchive::{Format, Reader};
use super::stream::StreamSession;

const RAR4: &[u8] = b"Rar!\x1a\x07\x00";
const RAR5: &[u8] = b"Rar!\x1a\x07\x01\x00";

pub(crate) struct RarProvider(ProviderInfo);

impl Default for RarProvider {
    fn default() -> Self {
        Self(ProviderInfo {
            id: "org.leafturn.rar".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            media: vec![MediaClass::Archive],
            extensions: vec!["rar".into(), "cbr".into()],
        })
    }
}

impl FormatProvider for RarProvider {
    fn info(&self) -> &ProviderInfo {
        &self.0
    }

    fn probe(&mut self, head: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
        Ok(if head.starts_with(RAR4) || head.starts_with(RAR5) {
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
        StreamSession::open(Reader::new(source, Format::Rar), false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::MAX_HEADERS;
    use lt_format_api::Limit;
    use lt_format_host::source::MemorySource;

    const SAMPLE: &[u8] = include_bytes!("../../../fixtures/kill-test/sample.cbr");

    #[test]
    fn native_rar_reads_and_bounds_ordinals_without_using_names_as_paths() {
        let mut provider = RarProvider::default();
        let mut session = provider
            .open(Box::new(MemorySource(SAMPLE.into())))
            .unwrap();
        assert!(session.list(0, 0).unwrap().entries.is_empty());
        let first = session.list(0, 1).unwrap();
        assert_eq!(first.next, Some(1));
        assert_eq!(first.entries[0].raw_name, b"page 10.png");
        let entries = session.list(1, 10).unwrap();
        assert_eq!(entries.entries[2].raw_name, first.entries[0].raw_name);
        assert_eq!(entries.next, None);
        assert_eq!(
            session.read_member(1, 128).unwrap(),
            b"Leafturn generated fixture\n"
        );
        let second = session.read_member(2, 8192).unwrap();
        assert!(second.starts_with(b"\x89PNG"));
        assert_eq!(
            session.read_member(0, 1),
            Err(ProviderError::LimitExceeded(Limit::OutputBytes))
        );
        assert_ne!(session.read_member(0, 8192).unwrap(), second);
        assert!(matches!(
            session.read_member(4, 8192),
            Err(ProviderError::OutputRejected(_))
        ));
        assert_eq!(
            session.read_member(MAX_HEADERS + 1, 8192),
            Err(ProviderError::LimitExceeded(Limit::Entries))
        );
        assert_eq!(session.describe(), Err(ProviderError::Unsupported));
        assert_eq!(provider.probe(RAR4, Some("comic.cbr")).unwrap().score, 100);
        assert_eq!(
            provider.probe(RAR5, None).unwrap().media,
            MediaClass::Archive
        );
        assert_eq!(provider.info().extensions, ["rar", "cbr"]);
        assert_eq!(provider.probe(b"bad", None).unwrap(), ProbeResult::NOT_MINE);
    }

    #[test]
    fn malformed_and_truncated_rar_data_is_a_typed_error() {
        let mut provider = RarProvider::default();
        assert!(matches!(
            provider.open(Box::new(MemorySource(b"bad archive".as_slice().into()))),
            Err(ProviderError::Corrupt(_))
        ));
        let mut session = provider
            .open(Box::new(MemorySource(SAMPLE[..100].into())))
            .unwrap();
        assert!(matches!(
            session.read_member(0, 8192),
            Err(ProviderError::Corrupt(_))
        ));
    }
}
