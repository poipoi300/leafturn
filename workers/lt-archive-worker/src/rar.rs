//! RAR sessions preserve header ordinals and retain the forward decode cursor.

use lt_format_api::{
    AccessClass, ByteSource, FormatProvider, MediaClass, ProbeResult, ProviderError, ProviderInfo,
    Session,
};

use super::libarchive::{Format, Reader};
use super::stream::StreamSession;

const RAR4: &[u8] = b"Rar!\x1a\x07\x00";
const RAR5: &[u8] = b"Rar!\x1a\x07\x01\x00";

const RAR4_BLOCK_HEADER_BYTES: usize = 7;
const RAR4_MAIN_HEADER: u8 = 0x73;
const RAR4_MAIN_HEADER_BYTES: usize = 13;
const RAR4_ENCRYPT_HEADERS: u16 = 0x0080;
const RAR4_ENCRYPT_VERSION: u16 = 0x0200;
const RAR4_LONG_BLOCK: u16 = 0x8000;
const RAR4_ENCRYPTED_PREFIX_BYTES: usize = 8 + 16; // Salt and one AES block.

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

    fn member_checkpoints(&self) -> bool {
        true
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
        if has_encrypted_rar4_headers(source.as_ref())? {
            return Err(ProviderError::PasswordRequired);
        }
        StreamSession::open(Reader::new(source, Format::Rar), false)
    }
}

/// Libarchive rejects encrypted RAR4 metadata before checking the main
/// header's checksum. Member encryption is already reported on parsed entries.
fn has_encrypted_rar4_headers(source: &dyn ByteSource) -> Result<bool, ProviderError> {
    let mut prefix = [0; RAR4.len() + RAR4_BLOCK_HEADER_BYTES];
    if source.read_at(0, &mut prefix)? != prefix.len() || !prefix.starts_with(RAR4) {
        return Ok(false);
    }

    let main = &prefix[RAR4.len()..];
    let flags = u16::from_le_bytes([main[3], main[4]]);
    let size = usize::from(u16::from_le_bytes([main[5], main[6]]));
    let minimum = RAR4_MAIN_HEADER_BYTES + usize::from(flags & RAR4_ENCRYPT_VERSION != 0);
    if main[2] != RAR4_MAIN_HEADER
        || flags & (RAR4_ENCRYPT_HEADERS | RAR4_LONG_BLOCK) != RAR4_ENCRYPT_HEADERS
        || size < minimum
    {
        return Ok(false);
    }

    let header_end = RAR4.len() + size;
    // The declared size is a u16. Read at most one header and the smallest
    // following encrypted record, even when the source length is unknown.
    let mut bytes = vec![0; header_end + RAR4_ENCRYPTED_PREFIX_BYTES];
    if source.read_at(0, &mut bytes)? != bytes.len() || !bytes.starts_with(&prefix) {
        return Ok(false);
    }
    Ok(rar4_header_crc(&bytes[RAR4.len() + 2..header_end]) == main[..2])
}

fn rar4_header_crc(bytes: &[u8]) -> [u8; 2] {
    let mut crc = u32::MAX;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let bit = crc & 1;
            crc >>= 1;
            if bit != 0 {
                crc ^= 0xedb8_8320;
            }
        }
    }
    // RAR4 stores the low 16 bits of the CRC-32.
    let [low, high, ..] = (!crc).to_le_bytes();
    [low, high]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::MAX_HEADERS;
    use lt_format_api::{Limit, ReadError};
    use lt_format_host::source::MemorySource;

    const SAMPLE: &[u8] = include_bytes!("../../../fixtures/kill-test/sample.cbr");
    const ENCRYPTED_HEADERS: &[u8] = include_bytes!("../tests/fixtures/rar4-encrypted-headers.rar");
    const ENCRYPTED_MEMBERS: &[u8] = include_bytes!("../tests/fixtures/rar4-encrypted-members.rar");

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

    #[test]
    fn encrypted_main_header_accepts_the_optional_version_byte() {
        let mut bytes = ENCRYPTED_HEADERS.to_vec();
        let size = RAR4_MAIN_HEADER_BYTES + 1;
        let end = RAR4.len() + size;
        bytes.insert(end - 1, 0);
        let flags = RAR4_ENCRYPT_HEADERS | RAR4_ENCRYPT_VERSION;
        let main = &mut bytes[RAR4.len()..end];
        main[3..5].copy_from_slice(&flags.to_le_bytes());
        main[5..7].copy_from_slice(&u16::try_from(size).unwrap().to_le_bytes());
        let crc = rar4_header_crc(&main[2..]);
        main[..2].copy_from_slice(&crc);
        assert_eq!(
            RarProvider::default()
                .open(Box::new(MemorySource(bytes.into())))
                .err(),
            Some(ProviderError::PasswordRequired)
        );
    }

    #[test]
    fn malformed_encryption_candidate_keeps_the_native_corrupt_error() {
        let mut bad_crc = ENCRYPTED_HEADERS.to_vec();
        bad_crc[RAR4.len()] ^= 1;
        let mut missing_version = ENCRYPTED_HEADERS.to_vec();
        missing_version[RAR4.len() + 4] |= 2;
        let crc =
            rar4_header_crc(&missing_version[RAR4.len() + 2..RAR4.len() + RAR4_MAIN_HEADER_BYTES]);
        missing_version[RAR4.len()..][..2].copy_from_slice(&crc);
        let mut bad_type = ENCRYPTED_HEADERS.to_vec();
        bad_type[RAR4.len() + 2] = 0x74;
        let mut overlong_header = ENCRYPTED_HEADERS.to_vec();
        overlong_header[RAR4.len() + 5..][..2].copy_from_slice(&u16::MAX.to_le_bytes());

        let mut provider = RarProvider::default();
        for bytes in [
            bad_crc.as_slice(),
            missing_version.as_slice(),
            bad_type.as_slice(),
            overlong_header.as_slice(),
            &ENCRYPTED_HEADERS[..RAR4.len() + RAR4_MAIN_HEADER_BYTES - 1],
            &ENCRYPTED_HEADERS
                [..RAR4.len() + RAR4_MAIN_HEADER_BYTES + RAR4_ENCRYPTED_PREFIX_BYTES - 1],
        ] {
            let mut session = provider.open(Box::new(MemorySource(bytes.into()))).unwrap();
            assert!(matches!(session.list(0, 1), Err(ProviderError::Corrupt(_))));
        }
    }

    #[test]
    fn corrupt_encrypted_member_header_does_not_request_a_password() {
        let mut bytes = ENCRYPTED_MEMBERS.to_vec();
        // Change the filename while leaving the encryption flag and CRC intact.
        let name = bytes.windows(5).position(|part| part == b"b.txt").unwrap();
        bytes[name] = b'B';
        let mut session = RarProvider::default()
            .open(Box::new(MemorySource(bytes.into())))
            .unwrap();
        assert!(matches!(
            session.read_member(1, 1024),
            Err(ProviderError::Corrupt(_))
        ));
        assert_eq!(session.read_member(0, 1024).unwrap(), b"This is from a.txt");
    }

    #[test]
    fn encryption_check_preserves_typed_source_failures() {
        struct FailingSource(ReadError);

        impl ByteSource for FailingSource {
            fn len(&self) -> Option<u64> {
                None
            }

            fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
                assert_eq!(offset, 0);
                if buf.len() == RAR4.len() + RAR4_BLOCK_HEADER_BYTES {
                    buf.copy_from_slice(&ENCRYPTED_HEADERS[..buf.len()]);
                    Ok(buf.len())
                } else {
                    Err(self.0.clone())
                }
            }
        }

        let mut provider = RarProvider::default();
        for (read_error, expected) in [
            (ReadError::Cancelled, ProviderError::Cancelled),
            (
                ReadError::BudgetExhausted,
                ProviderError::LimitExceeded(Limit::ReadBytes),
            ),
            (
                ReadError::Io("unreadable source".into()),
                ProviderError::Truncated,
            ),
        ] {
            let error = provider.open(Box::new(FailingSource(read_error))).err();
            assert_eq!(error, Some(expected));
        }
    }
}
