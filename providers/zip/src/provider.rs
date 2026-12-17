use std::io::{self, Read as _};
use std::sync::Mutex;

use lt_format_api::{
    AccessClass, ByteSource, DecodeRequest, Description, Entry, EntryKind, FormatProvider,
    FrameSink, Limit, ListPage, MediaClass, ProbeResult, ProviderError, ProviderInfo, ReadError,
    Session,
};

use crate::{DEFAULT_INDEX_BUDGET, NameEncoding, NamePolicy, ZipError, ZipIndex};

/// The built-in ZIP provider backed by Leafturn's central-directory reader.
pub struct ZipProvider {
    info: ProviderInfo,
    policy: NamePolicy,
}

impl ZipProvider {
    /// Registry ID of Leafturn's bundled ZIP provider.
    pub const ID: &str = "org.leafturn.zip";

    /// Version of Leafturn's bundled ZIP provider.
    pub const VERSION: &str = env!("CARGO_PKG_VERSION");

    /// Uses a fixed policy for the names of entries without the UTF-8 flag.
    #[must_use]
    pub fn new(policy: NamePolicy) -> Self {
        Self::with_extensions(policy, vec!["zip".into(), "cbz".into()])
    }

    /// Uses the configured ZIP extensions for extension-based probes.
    #[must_use]
    pub fn with_extensions(policy: NamePolicy, extensions: Vec<String>) -> Self {
        Self {
            info: ProviderInfo {
                id: Self::ID.into(),
                version: Self::VERSION.into(),
                media: vec![MediaClass::Archive],
                extensions,
            },
            policy,
        }
    }
}

impl FormatProvider for ZipProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn probe(
        &mut self,
        head: &[u8],
        name_hint: Option<&str>,
    ) -> Result<ProbeResult, ProviderError> {
        let score = if [b"PK\x03\x04", b"PK\x05\x06"]
            .iter()
            .any(|magic| head.starts_with(*magic))
        {
            100
        } else if name_hint
            .and_then(|name| name.rsplit_once('.'))
            .is_some_and(|(_, extension)| {
                self.info
                    .extensions
                    .iter()
                    .any(|ext| ext.eq_ignore_ascii_case(extension))
            })
        {
            // A self-extracting or concatenated ZIP can have a leading prefix.
            10
        } else {
            return Ok(ProbeResult::NOT_MINE);
        };
        Ok(ProbeResult {
            score,
            media: MediaClass::Archive,
            access: AccessClass::Random,
        })
    }

    fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        let source = Positional::new(source);
        let index = ZipIndex::open_paged(&source, DEFAULT_INDEX_BUDGET, &std::env::temp_dir())
            .map_err(zip_error)?;
        let encoding = self.policy.resolve_index(&index);
        Ok(Box::new(ZipSession {
            source,
            index,
            encoding,
        }))
    }
}

/// A provider source is only required to be Send. Serialize its calls for
/// the underlying ZIP reader, whose positional source can also be shared.
struct Positional(Mutex<Box<dyn ByteSource>>);

impl Positional {
    fn new(source: Box<dyn ByteSource>) -> Self {
        Self(Mutex::new(source))
    }
}

impl lt_source::ByteSource for Positional {
    fn len(&self) -> Option<u64> {
        self.0.lock().expect("source mutex poisoned").len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.0
            .lock()
            .expect("source mutex poisoned")
            .read_at(offset, buf)
            .map_err(io::Error::other)
    }
}

struct ZipSession {
    source: Positional,
    index: ZipIndex,
    encoding: NameEncoding,
}

impl Session for ZipSession {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn decode(&mut self, _: &DecodeRequest, _: &mut dyn FrameSink) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn list(&mut self, cursor: u64, limit: u32) -> Result<ListPage, ProviderError> {
        let start = usize::try_from(cursor)
            .unwrap_or(usize::MAX)
            .min(self.index.len());
        let end = start.saturating_add(limit as usize).min(self.index.len());
        let entries = (start..end)
            .map(|ordinal| {
                let entry = self
                    .index
                    .get(ordinal)
                    .expect("ordinal is within the index");
                let encoding = match self.encoding {
                    NameEncoding::Utf8 => "utf-8",
                    NameEncoding::Legacy(_) if entry.name_is_utf8() => "utf-8",
                    NameEncoding::Legacy(encoding) => encoding.name(),
                };
                Entry {
                    token: ordinal as u64,
                    raw_name: entry.entry.name.to_vec(),
                    encoding_hint: Some(encoding.into()),
                    kind: if entry.is_directory(self.encoding) {
                        EntryKind::Directory
                    } else {
                        EntryKind::File
                    },
                    size: Some(entry.entry.uncompressed_size),
                    packed_size: Some(entry.entry.compressed_size),
                    access: AccessClass::Random,
                }
            })
            .collect();
        Ok(ListPage {
            entries,
            next: (end > start && end < self.index.len()).then_some(end as u64),
        })
    }

    fn read_member(&mut self, token: u64, max_bytes: u32) -> Result<Vec<u8>, ProviderError> {
        let ordinal = usize::try_from(token).unwrap_or(usize::MAX);
        let entry = self
            .index
            .get(ordinal)
            .ok_or_else(|| ProviderError::OutputRejected("unknown ZIP member".into()))?;
        if entry.entry.uncompressed_size > u64::from(max_bytes) {
            return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
        }
        let mut reader = self
            .index
            .open_member(&self.source, ordinal)
            .map_err(zip_error)?;
        let mut bytes = Vec::new();
        reader
            .read_to_end(&mut bytes)
            .map_err(|error| zip_error(ZipError::from_member_io(error)))?;
        Ok(bytes)
    }
}

fn zip_error(error: ZipError) -> ProviderError {
    match error {
        ZipError::NotZip | ZipError::Unsupported(_) => ProviderError::Unsupported,
        ZipError::PasswordRequired => ProviderError::PasswordRequired,
        ZipError::Cancelled => ProviderError::Cancelled,
        ZipError::LimitExceeded(_) => ProviderError::LimitExceeded(Limit::Memory),
        ZipError::Truncated(_) => ProviderError::Truncated,
        ZipError::Corrupt(detail) => ProviderError::Corrupt(detail.into()),
        ZipError::Io(error) => error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<ReadError>())
            .map_or_else(
                || ProviderError::Corrupt(error.to_string()),
                |cause| cause.clone().into(),
            ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &[u8] = include_bytes!("../../../fixtures/kill-test/sample.cbz");

    struct Bytes(&'static [u8]);

    impl ByteSource for Bytes {
        fn len(&self) -> Option<u64> {
            Some(self.0.len() as u64)
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
            Ok(lt_source::ByteSource::read_at(self.0, offset, buf).unwrap())
        }
    }

    #[test]
    fn list_tokens_follow_the_central_directory_and_select_legacy_names() {
        let encoding = crate::Encoding::for_label(b"windows-1252").unwrap();
        let mut provider = ZipProvider::new(NamePolicy::Legacy(encoding));
        assert_eq!(
            provider.probe(b"prefix", Some("Book.CBZ")).unwrap().score,
            10
        );
        assert_eq!(
            provider.probe(b"junk", Some("Book.cbr")).unwrap(),
            ProbeResult::NOT_MINE
        );
        assert_eq!(
            provider.probe(SAMPLE, None).unwrap().media,
            MediaClass::Archive
        );
        assert!(matches!(
            provider.open(Box::new(Bytes(b"not zip"))),
            Err(ProviderError::Unsupported)
        ));

        let mut book = provider.open(Box::new(Bytes(SAMPLE))).unwrap();
        assert_eq!(book.describe(), Err(ProviderError::Unsupported));
        let first = book.list(0, 2).unwrap();
        assert_eq!(first.next, Some(2));
        let second = book.list(2, 2).unwrap();
        assert_eq!(second.next, None);
        assert_eq!(first.entries[0].raw_name, second.entries[1].raw_name);
        assert_eq!(
            first.entries[0].encoding_hint.as_deref(),
            Some("windows-1252")
        );
        assert_ne!(first.entries[0].token, second.entries[1].token);
        assert!(book.list(4, 2).unwrap().entries.is_empty());
        assert!(matches!(
            book.read_member(4, 8192),
            Err(ProviderError::OutputRejected(_))
        ));
        assert_eq!(
            book.read_member(0, 1),
            Err(ProviderError::LimitExceeded(Limit::OutputBytes))
        );
        assert_eq!(
            book.read_member(1, 27).unwrap(),
            b"Leafturn generated fixture\n"
        );
    }

    #[test]
    fn the_format_boundary_preserves_password_cancellation_and_limit_errors() {
        assert_eq!(
            zip_error(ZipError::PasswordRequired),
            ProviderError::PasswordRequired
        );
        assert_eq!(zip_error(ZipError::Cancelled), ProviderError::Cancelled);
        assert_eq!(
            zip_error(ZipError::Truncated("entry")),
            ProviderError::Truncated
        );
        assert_eq!(
            zip_error(ZipError::Corrupt("entry")),
            ProviderError::Corrupt("entry".into())
        );
        assert_eq!(
            zip_error(ZipError::LimitExceeded("index".into())),
            ProviderError::LimitExceeded(Limit::Memory)
        );
        assert_eq!(
            zip_error(ZipError::Io(io::Error::other(ReadError::Cancelled))),
            ProviderError::Cancelled
        );
        assert!(matches!(
            zip_error(ZipError::Io(io::Error::other("read failed"))),
            ProviderError::Corrupt(_)
        ));
    }
}
