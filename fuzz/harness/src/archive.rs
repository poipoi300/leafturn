//! ZIP and CBZ archives: the end records, the streamed central directory,
//! the budgeted index, name decoding and member bytes, then the same archive
//! through the format provider the reader registers.
//!
//! Member reads are capped the way the reader caps pages, so a bomb costs at
//! most [`MEMBER_CAP`] bytes of inflation per member and [`ARCHIVE_CAP`] per
//! archive, however many directory entries share one compressed member.
//! Within the cap the reader's promises are checked exactly: the index stays
//! inside its byte budget, a member never yields more than its directory
//! entry declares, and a member read to its end matches both its declared
//! size and its CRC-32, which the harness computes itself.

use std::io::Read;

use lt_format_api::{FormatProvider, Limit, MAX_PROBE_HEAD, ProviderError};
use lt_provider_zip::{
    DEFAULT_INDEX_BUDGET, Encoding, EntryIter, NamePolicy, ZipIndex, ZipProvider, decode_name,
    locate_directory,
};

use crate::Verdict;
use crate::input::{MemorySource, Remote};

/// Uncompressed bytes read from one member.
const MEMBER_CAP: u64 = 1 << 20;
/// Uncompressed bytes read from one archive.
const ARCHIVE_CAP: u64 = 8 << 20;
/// Members opened per archive.
const MEMBERS: usize = 64;
/// Directory entries streamed per archive.
const ENTRIES: usize = 1 << 16;
/// A budget that only a handful of entries fit.
const SMALL_BUDGET: usize = 1024;

pub(crate) fn run(data: &[u8]) -> Verdict {
    stream_directory(data);
    // The remote windows grow between reads; they must agree with the local reader.
    let local = ZipIndex::open(data, DEFAULT_INDEX_BUDGET);
    let remote = ZipIndex::open(&Remote(data), DEFAULT_INDEX_BUDGET);
    assert_eq!(
        local.as_ref().map(ZipIndex::len).ok(),
        remote.as_ref().map(ZipIndex::len).ok(),
        "local and remote directory reads disagree"
    );
    let small = ZipIndex::open(data, SMALL_BUDGET);
    for (budget, index) in [(SMALL_BUDGET, &small), (DEFAULT_INDEX_BUDGET, &local)] {
        if let Ok(index) = index {
            assert!(
                index.resident_bytes() <= budget,
                "the index outgrew its budget"
            );
        }
    }
    let mut budget = ARCHIVE_CAP;
    let members = match &local {
        Ok(index) => read_members(index, data, &mut budget),
        Err(_) => false,
    };
    let listed = through_provider(data, &mut budget);
    Verdict::of(local.is_ok() && (members || listed))
}

/// The streaming iterator on its own, which the index builds on.
fn stream_directory(data: &[u8]) {
    let Ok(location) = locate_directory(data) else {
        return;
    };
    assert!(location.offset.saturating_add(location.size) <= data.len() as u64);
    let Ok(mut entries) = EntryIter::new(data, location) else {
        return;
    };
    for _ in 0..ENTRIES {
        match entries.next_entry() {
            Ok(Some(entry)) => assert!(entry.name.len() <= usize::from(u16::MAX)),
            Ok(None) | Err(_) => break,
        }
    }
}

/// Every member up to the caps, each verified against its directory entry.
fn read_members(index: &ZipIndex, data: &[u8], budget: &mut u64) -> bool {
    let fallback = Encoding::for_label(b"shift_jis").expect("a WHATWG label");
    let encoding = NamePolicy::Auto { fallback }.resolve_index(index);
    let mut verified = false;
    for entry in index.iter().take(MEMBERS) {
        let name = decode_name(entry.entry.name, entry.name_is_utf8(), encoding);
        assert!(!name.is_empty() || entry.entry.name.is_empty());
        let _ = (entry.is_directory(encoding), entry.is_encrypted());
        let Ok(location) = index.locate_member(data, entry.ordinal) else {
            continue;
        };
        assert!(
            location
                .data_offset
                .saturating_add(location.compressed_size)
                <= data.len() as u64
        );
        let Ok(mut reader) = index.open_member(data, entry.ordinal) else {
            continue;
        };
        let declared = entry.entry.uncompressed_size;
        let mut produced = 0_u64;
        let mut crc = crc32fast::Hasher::new();
        let mut buf = [0; 16 << 10];
        let ended = loop {
            if produced >= MEMBER_CAP.min(*budget) {
                break false;
            }
            match reader.read(&mut buf) {
                Ok(0) => break true,
                Ok(count) => {
                    produced += count as u64;
                    crc.update(&buf[..count]);
                }
                Err(_) => break false,
            }
            assert!(produced <= declared, "member yielded more than it declared");
        };
        *budget -= produced.min(*budget);
        if ended {
            assert_eq!(
                produced, declared,
                "a member ended short of its declared size"
            );
            assert_eq!(
                crc.finalize(),
                entry.entry.crc32,
                "a member ended with bytes its CRC-32 does not match"
            );
            verified = true;
        }
    }
    verified
}

/// The registered provider: probe, open, every listing page, and member reads.
fn through_provider(data: &[u8], budget: &mut u64) -> bool {
    let mut provider = ZipProvider::new(NamePolicy::Utf8);
    let head = &data[..data.len().min(MAX_PROBE_HEAD)];
    let Ok(probe) = provider.probe(head, Some("book.cbz")) else {
        return false;
    };
    assert!(probe.score > 0, "a .cbz name always scores");
    let Ok(mut session) = provider.open(Box::new(MemorySource::new(data, u64::MAX))) else {
        return false;
    };
    let _ = session.describe();
    let mut cursor = 0;
    let mut tokens = Vec::new();
    for _ in 0..ENTRIES {
        let limit = 7;
        let Ok(page) = session.list(cursor, limit) else {
            return false;
        };
        let page = page
            .checked(cursor, limit)
            .expect("the provider's listing honours its own contract");
        tokens.extend(page.entries.iter().map(|entry| (entry.token, entry.size)));
        match page.next {
            Some(next) => cursor = next,
            None => break,
        }
    }
    for (token, size) in tokens.into_iter().take(MEMBERS) {
        let cap = MEMBER_CAP.min(*budget);
        if cap == 0 {
            break;
        }
        match session.read_member(token, u32::try_from(cap).expect("the cap fits u32")) {
            Ok(bytes) => {
                assert_eq!(
                    Some(bytes.len() as u64),
                    size,
                    "a member read differs from its listing"
                );
                *budget -= bytes.len() as u64;
            }
            Err(ProviderError::LimitExceeded(Limit::OutputBytes)) => {
                assert!(
                    size.is_some_and(|size| size > cap),
                    "a member within the cap was refused"
                );
            }
            Err(_) => {}
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_that_are_no_archive_are_refused_everywhere() {
        assert_eq!(run(b"PK\x03\x04 but nothing else"), Verdict::Rejected);
        assert!(!through_provider(b"", &mut ARCHIVE_CAP.clone()));
    }
}
