//! RAR sessions preserve header ordinals and retain the forward decode cursor.

use lt_format_api::{
    AccessClass, ByteSource, DecodeRequest, Description, Entry, EntryKind, FormatProvider,
    FrameSink, Limit, ListPage, MediaClass, ProbeResult, ProviderError, ProviderInfo, Session,
};

use super::libarchive::{Header, Reader};

const RAR4: &[u8] = b"Rar!\x1a\x07\x00";
const RAR5: &[u8] = b"Rar!\x1a\x07\x01\x00";
const MAX_HEADERS: u64 = 100_000;
const MAX_LIST_NAME_BYTES: usize = 2 << 20;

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
        let mut session = RarSession {
            reader: Reader::new(source),
            next: None,
        };
        session.position(0)?;
        Ok(Box::new(session))
    }
}

struct RarSession {
    reader: Reader,
    next: Option<u64>,
}

impl RarSession {
    fn position(&mut self, target: u64) -> Result<(), ProviderError> {
        if target > MAX_HEADERS {
            return Err(ProviderError::LimitExceeded(Limit::Entries));
        }
        if self.next.is_none_or(|next| next > target) {
            self.next = None;
            self.reader.restart()?;
            self.next = Some(0);
        }
        while self.next.is_some_and(|next| next < target) {
            self.next_header()?.ok_or_else(unknown_member)?;
            self.skip()?;
        }
        Ok(())
    }

    fn next_header(&mut self) -> Result<Option<(u64, Header)>, ProviderError> {
        let ordinal = self.next.take().expect("cursor positioned");
        let Some(header) = self.reader.next()? else {
            return Ok(None);
        };
        if ordinal == MAX_HEADERS {
            return Err(ProviderError::LimitExceeded(Limit::Entries));
        }
        self.next = Some(ordinal + 1);
        Ok(Some((ordinal, header)))
    }

    fn skip(&mut self) -> Result<(), ProviderError> {
        self.reader.skip().inspect_err(|_| self.next = None)
    }
}

impl Session for RarSession {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn decode(&mut self, _: &DecodeRequest, _: &mut dyn FrameSink) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn list(&mut self, cursor: u64, limit: u32) -> Result<ListPage, ProviderError> {
        if limit == 0 {
            return Ok(ListPage::default());
        }
        self.position(cursor)?;
        let mut entries = Vec::new();
        let mut names = 0;
        while let Some((token, header)) = self.next_header()? {
            self.skip()?;
            if let Some(kind) = header.kind {
                names += header.name.len();
                entries.push(Entry {
                    token,
                    raw_name: header.name,
                    kind,
                    size: header.size,
                    encoding_hint: Some("utf-8".into()),
                    packed_size: None,
                    access: AccessClass::Forward,
                });
                if entries.len() == limit as usize || names >= MAX_LIST_NAME_BYTES {
                    return Ok(ListPage {
                        entries,
                        next: self.next,
                    });
                }
            }
        }
        Ok(ListPage {
            entries,
            next: None,
        })
    }

    fn read_member(&mut self, token: u64, max_bytes: u32) -> Result<Vec<u8>, ProviderError> {
        self.position(token)?;
        let (_, header) = self.next_header()?.ok_or_else(unknown_member)?;
        if header.kind != Some(EntryKind::File) {
            self.next = None;
            return Err(unknown_member());
        }
        if header.encrypted {
            self.next = None;
            return Err(ProviderError::PasswordRequired);
        }
        if header.size.is_some_and(|size| size > u64::from(max_bytes)) {
            self.next = None;
            return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
        }
        self.reader
            .member(max_bytes)
            .inspect_err(|_| self.next = None)
    }
}

fn unknown_member() -> ProviderError {
    ProviderError::OutputRejected("unknown RAR member".into())
}

#[cfg(test)]
mod tests {
    use super::*;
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
