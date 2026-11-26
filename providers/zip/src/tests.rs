use crate::builder::{MemberSpec, SparseMemory, Storage, Zip64, ZipBuilder, crc32_of_zeros};
use crate::{
    DEFAULT_INDEX_BUDGET, EntryIter, Method, NameEncoding, ZipError, ZipIndex, locate_directory,
};
use lt_source::{ByteSource, CancelToken, CancellableSource};
use std::io::{Cursor, Read};

fn spec(name: &[u8]) -> MemberSpec<'_> {
    MemberSpec::stored(name)
}

fn deflated(name: &[u8]) -> MemberSpec<'_> {
    MemberSpec {
        storage: Storage::Deflated,
        ..MemberSpec::stored(name)
    }
}

fn build(members: &[(MemberSpec<'_>, &[u8])]) -> Vec<u8> {
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    for (spec, data) in members {
        zip.add(*spec, data).unwrap();
    }
    zip.finish(b"", Zip64::Auto).unwrap().into_inner()
}

fn read_member(index: &ZipIndex, source: &impl ByteSource, ordinal: usize) -> Vec<u8> {
    let mut data = Vec::new();
    index
        .open_member(source, ordinal)
        .unwrap()
        .read_to_end(&mut data)
        .unwrap();
    data
}

fn sample() -> Vec<u8> {
    build(&[
        (spec(b"b/2.txt"), b"second"),
        (
            deflated(b"a/1.txt"),
            &b"first first first first first".repeat(20),
        ),
        (spec(b"dir/"), b""),
    ])
}

#[test]
fn entries_come_back_in_archive_order_not_sorted_order() {
    let bytes = sample();
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    let names: Vec<_> = index.iter().map(|view| view.entry.name.to_vec()).collect();
    assert_eq!(
        names,
        [b"b/2.txt".to_vec(), b"a/1.txt".to_vec(), b"dir/".to_vec()]
    );
    assert_eq!(index.len(), 3);
    assert!(!index.is_empty());
    assert!(index.get(3).is_none());
    assert!(index.get(2).unwrap().is_directory(NameEncoding::Utf8));
    assert!(!index.get(0).unwrap().is_directory(NameEncoding::Utf8));
}

#[test]
fn stored_and_deflated_members_round_trip_with_verification() {
    let bytes = sample();
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    assert_eq!(read_member(&index, &bytes, 0), b"second");
    assert_eq!(
        read_member(&index, &bytes, 1),
        b"first first first first first".repeat(20)
    );
    assert_eq!(read_member(&index, &bytes, 2), b"");
    assert_eq!(
        index.locate_member(&bytes, 0).unwrap().method,
        Method::Stored
    );
    assert_eq!(
        index.locate_member(&bytes, 1).unwrap().method,
        Method::Deflate
    );
}

#[test]
fn duplicate_names_keep_distinct_ordinals_and_contents() {
    let bytes = build(&[
        (spec(b"same.png"), b"one"),
        (spec(b"same.png"), b"two"),
        (spec(b"same.png"), b"three"),
    ]);
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    let contents: Vec<_> = (0..3)
        .map(|ordinal| read_member(&index, &bytes, ordinal))
        .collect();
    assert_eq!(
        contents,
        [b"one".to_vec(), b"two".to_vec(), b"three".to_vec()]
    );
}

#[test]
fn utf8_flag_and_raw_name_bytes_are_preserved() {
    let sjis: &[u8] = &[0x89, 0xE6, 0x91, 0x9C, b'.', b'p', b'n', b'g'];
    let utf8 = MemberSpec {
        utf8_flag: true,
        ..spec("画像.png".as_bytes())
    };
    let bytes = build(&[(spec(sjis), b"a"), (utf8, b"b")]);
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    assert_eq!(index.get(0).unwrap().entry.name, sjis);
    assert!(!index.get(0).unwrap().name_is_utf8());
    assert!(index.get(1).unwrap().name_is_utf8());
}

#[test]
fn data_descriptors_and_forced_zip64_records_are_read() {
    let described = MemberSpec {
        data_descriptor: true,
        ..spec(b"d.bin")
    };
    let wide = MemberSpec {
        zip64: Zip64::Always,
        ..deflated(b"w.bin")
    };
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    zip.add(described, b"described").unwrap();
    zip.add(wide, &b"wide ".repeat(100)).unwrap();
    let bytes = zip
        .finish(b"a comment", Zip64::Always)
        .unwrap()
        .into_inner();
    let location = locate_directory(bytes.as_slice()).unwrap();
    assert!(location.zip64);
    assert_eq!(location.entry_count, 2);
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    assert_eq!(read_member(&index, &bytes, 0), b"described");
    assert_eq!(read_member(&index, &bytes, 1), b"wide ".repeat(100));
}

#[test]
fn offsets_beyond_four_gibibytes_are_resolved_without_reading_the_hole() {
    const HOLE: u64 = (4 << 30) + 1;
    let mut zip = ZipBuilder::new(SparseMemory::default());
    zip.add(spec(b"head.txt"), b"head").unwrap();
    zip.add_hole(spec(b"zeros.bin"), HOLE, crc32_of_zeros(HOLE))
        .unwrap();
    zip.add(spec(b"tail.txt"), b"tail data").unwrap();
    let memory = zip.finish(b"", Zip64::Auto).unwrap();
    assert!(memory.len().unwrap() > HOLE);
    let index = ZipIndex::open(&memory, DEFAULT_INDEX_BUDGET).unwrap();
    assert_eq!(index.len(), 3);
    assert!(index.get(2).unwrap().entry.header_offset > u64::from(u32::MAX));
    assert_eq!(read_member(&index, &memory, 0), b"head");
    assert_eq!(read_member(&index, &memory, 2), b"tail data");
    let zeros = index.locate_member(&memory, 1).unwrap();
    assert_eq!(zeros.uncompressed_size, HOLE);
    let mut head = vec![0_u8; 2 << 20];
    index
        .open_member(&memory, 1)
        .unwrap()
        .read_exact(&mut head)
        .unwrap();
    assert!(head.iter().all(|&byte| byte == 0));
}

#[test]
fn the_checksum_of_a_zero_hole_matches_hashing_the_zeros() {
    for len in [0_u64, 1, 2, 3, 1000, 65_536, (1 << 20) + 7] {
        let mut hasher = crc32fast::Hasher::new();
        hasher.update(&vec![0_u8; usize::try_from(len).unwrap()]);
        assert_eq!(crc32_of_zeros(len), hasher.finalize(), "{len}");
    }
}

#[test]
fn a_hole_member_is_verified_when_read_to_the_end() {
    const HOLE: u64 = 3 << 20;
    let mut zip = ZipBuilder::new(SparseMemory::default());
    zip.add_hole(spec(b"zeros.bin"), HOLE, crc32_of_zeros(HOLE))
        .unwrap();
    zip.add_hole(spec(b"wrong.bin"), HOLE, 12345).unwrap();
    let memory = zip.finish(b"", Zip64::Auto).unwrap();
    let index = ZipIndex::open(&memory, DEFAULT_INDEX_BUDGET).unwrap();
    let mut total = Vec::new();
    index
        .open_member(&memory, 0)
        .unwrap()
        .read_to_end(&mut total)
        .unwrap();
    assert_eq!(total.len() as u64, HOLE);
    let error = index
        .open_member(&memory, 1)
        .unwrap()
        .read_to_end(&mut Vec::new())
        .unwrap_err();
    assert!(matches!(
        ZipError::from_member_io(error),
        ZipError::Corrupt(_)
    ));
}

#[test]
fn the_streaming_iterator_matches_the_index_and_reports_remaining() {
    let bytes = sample();
    let location = locate_directory(bytes.as_slice()).unwrap();
    let mut entries = EntryIter::new(bytes.as_slice(), location).unwrap();
    assert_eq!(entries.remaining(), 3);
    let first = entries.next_entry().unwrap().unwrap().name.to_vec();
    assert_eq!(first, b"b/2.txt");
    assert_eq!(entries.remaining(), 2);
    assert!(entries.next_entry().unwrap().is_some());
    assert!(entries.next_entry().unwrap().is_some());
    assert!(entries.next_entry().unwrap().is_none());
}

#[test]
fn an_entry_larger_than_one_window_is_streamed() {
    let long = vec![b'x'; 65_535];
    let bytes = build(&[(spec(&long), b"big"), (spec(b"after"), b"x")]);
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    assert_eq!(index.get(0).unwrap().entry.name.len(), 65_535);
    assert_eq!(index.get(1).unwrap().entry.name, b"after");
}

#[test]
fn many_entries_cross_window_boundaries_in_order() {
    let names: Vec<Vec<u8>> = (0..5000)
        .map(|n| format!("folder/page_{n:05}.jpg").into_bytes())
        .collect();
    let members: Vec<_> = names
        .iter()
        .map(|name| (spec(name), b"".as_slice()))
        .collect();
    let bytes = build(&members);
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    assert_eq!(index.len(), 5000);
    for (ordinal, name) in names.iter().enumerate() {
        assert_eq!(index.get(ordinal).unwrap().entry.name, name.as_slice());
    }
    assert!(index.resident_bytes() < DEFAULT_INDEX_BUDGET);
}

#[test]
fn an_index_over_budget_is_refused_not_truncated() {
    let names: Vec<Vec<u8>> = (0..200).map(|n| format!("p{n}").into_bytes()).collect();
    let members: Vec<_> = names
        .iter()
        .map(|name| (spec(name), b"".as_slice()))
        .collect();
    let bytes = build(&members);
    let error = ZipIndex::open(&bytes, 100 * 28).unwrap_err();
    assert!(matches!(error, ZipError::LimitExceeded(_)), "{error}");
    let tight_names = ZipIndex::open(&bytes, 200 * 28 + 10).unwrap_err();
    assert!(
        matches!(tight_names, ZipError::LimitExceeded(_)),
        "{tight_names}"
    );
}

#[test]
fn a_comment_embedding_an_end_signature_that_cannot_fit_does_not_hide_the_real_record() {
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    zip.add(spec(b"a"), b"1").unwrap();
    let mut comment = b"PK\x05\x06".to_vec();
    comment.extend_from_slice(&[0xFF; 18]);
    let bytes = zip.finish(&comment, Zip64::Auto).unwrap().into_inner();
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    assert_eq!(index.len(), 1);
}

#[test]
fn trailing_bytes_after_the_end_record_are_tolerated() {
    let mut bytes = sample();
    bytes.extend_from_slice(&[0; 7]);
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    assert_eq!(index.len(), 3);
}

#[test]
fn bytes_that_are_not_a_zip_are_reported_as_such() {
    for bytes in [vec![], vec![1; 10], vec![7; 100], b"PK\x05\x06".to_vec()] {
        let error = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap_err();
        assert!(matches!(error, ZipError::NotZip), "{error}");
    }
}

#[test]
fn every_truncation_of_an_archive_is_reported_as_truncated_once_it_looks_like_a_zip() {
    let bytes = sample();
    for cut in 0..bytes.len() {
        let error = ZipIndex::open(&bytes[..cut], DEFAULT_INDEX_BUDGET).unwrap_err();
        if cut < 4 {
            assert!(matches!(error, ZipError::NotZip), "{cut}: {error}");
        } else {
            assert!(matches!(error, ZipError::Truncated(_)), "{cut}: {error}");
        }
    }
}

#[test]
fn flipping_any_single_byte_never_panics_or_over_reads() {
    let bytes = sample();
    for position in 0..bytes.len() {
        let mut damaged = bytes.clone();
        damaged[position] ^= 0xFF;
        let Ok(index) = ZipIndex::open(&damaged, DEFAULT_INDEX_BUDGET) else {
            continue;
        };
        for ordinal in 0..index.len() {
            let Ok(mut reader) = index.open_member(&damaged, ordinal) else {
                continue;
            };
            let mut sink = Vec::new();
            let _ = reader.read_to_end(&mut sink);
            assert!(sink.len() <= damaged.len() * 1024);
        }
    }
}

#[test]
fn a_count_that_cannot_fit_the_directory_is_corrupt() {
    let mut bytes = sample();
    let eocd = bytes.len() - 22;
    bytes[eocd + 10..eocd + 12].copy_from_slice(&60_000_u16.to_le_bytes());
    bytes[eocd + 8..eocd + 10].copy_from_slice(&60_000_u16.to_le_bytes());
    let error = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap_err();
    assert!(matches!(error, ZipError::Corrupt(_)), "{error}");
}

#[test]
fn a_directory_offset_past_the_end_records_is_corrupt() {
    let mut bytes = sample();
    let eocd = bytes.len() - 22;
    let past = u32::try_from(bytes.len()).unwrap();
    bytes[eocd + 16..eocd + 20].copy_from_slice(&past.to_le_bytes());
    let error = locate_directory(bytes.as_slice()).unwrap_err();
    assert!(matches!(error, ZipError::Corrupt(_)), "{error}");
}

#[test]
fn unflagged_sentinels_without_zip64_records_are_corrupt() {
    let mut bytes = sample();
    let eocd = bytes.len() - 22;
    bytes[eocd + 16..eocd + 20].copy_from_slice(&u32::MAX.to_le_bytes());
    let error = locate_directory(bytes.as_slice()).unwrap_err();
    assert!(matches!(error, ZipError::Corrupt(_)), "{error}");
}

#[test]
fn multi_disk_archives_are_unsupported() {
    let mut bytes = sample();
    let eocd = bytes.len() - 22;
    bytes[eocd + 4] = 1;
    let error = locate_directory(bytes.as_slice()).unwrap_err();
    assert!(matches!(error, ZipError::Unsupported(_)), "{error}");
}

/// Puts `prefix` before `zip` and shifts every offset by its length, as
/// `zip -A` and most self-extractor writers do.
fn with_adjusted_prefix(zip: &[u8], prefix: &[u8]) -> Vec<u8> {
    let shift = u32::try_from(prefix.len()).unwrap();
    let mut bytes = zip.to_vec();
    let eocd = bytes.len() - 22;
    let count = u16::from_le_bytes([bytes[eocd + 10], bytes[eocd + 11]]);
    let directory = u32::from_le_bytes(bytes[eocd + 16..eocd + 20].try_into().unwrap());
    let mut at = directory as usize;
    for _ in 0..count {
        let local = u32::from_le_bytes(bytes[at + 42..at + 46].try_into().unwrap());
        bytes[at + 42..at + 46].copy_from_slice(&(local + shift).to_le_bytes());
        let variable: usize = [28, 30, 32]
            .iter()
            .map(|&field| {
                usize::from(u16::from_le_bytes([
                    bytes[at + field],
                    bytes[at + field + 1],
                ]))
            })
            .sum();
        at += 46 + variable;
    }
    bytes[eocd + 16..eocd + 20].copy_from_slice(&(directory + shift).to_le_bytes());
    [prefix, &bytes].concat()
}

#[test]
fn a_zip_whose_offsets_are_adjusted_for_a_prefix_opens_normally() {
    let plain = sample();
    let prefixed = with_adjusted_prefix(&plain, b"MZ self-extractor stub");
    let expected = ZipIndex::open(&plain, DEFAULT_INDEX_BUDGET).unwrap();
    let index = ZipIndex::open(&prefixed, DEFAULT_INDEX_BUDGET).unwrap();
    assert_eq!(index.len(), expected.len());
    for ordinal in 0..index.len() {
        assert_eq!(
            index.get(ordinal).unwrap().entry.name,
            expected.get(ordinal).unwrap().entry.name
        );
        if !index.get(ordinal).unwrap().is_directory(NameEncoding::Utf8) {
            assert_eq!(
                read_member(&index, &prefixed, ordinal),
                read_member(&expected, &plain, ordinal)
            );
        }
    }
}

#[test]
fn a_zip_with_bytes_before_it_is_refused_instead_of_misread() {
    let mut bytes = b"MZ self-extractor stub".to_vec();
    bytes.extend(sample());
    let error = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap_err();
    assert!(matches!(error, ZipError::Corrupt(_)), "{error}");
}

#[test]
fn a_zip64_locator_pointing_outside_the_archive_is_corrupt() {
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    zip.add(spec(b"a"), b"1").unwrap();
    let mut bytes = zip.finish(b"", Zip64::Always).unwrap().into_inner();
    let locator = bytes.len() - 22 - 20;
    bytes[locator + 8..locator + 16].copy_from_slice(&u64::MAX.to_le_bytes());
    let error = locate_directory(bytes.as_slice()).unwrap_err();
    assert!(matches!(error, ZipError::Corrupt(_)), "{error}");
    bytes[locator + 8..locator + 16].copy_from_slice(&0_u64.to_le_bytes());
    bytes[0] = b'X';
    assert!(matches!(
        locate_directory(bytes.as_slice()).unwrap_err(),
        ZipError::Corrupt(_)
    ));
}

#[test]
fn encrypted_and_exotic_members_are_refused_by_name() {
    let mut bytes = build(&[(spec(b"enc"), b"x"), (spec(b"lzma"), b"y")]);
    let location = locate_directory(bytes.as_slice()).unwrap();
    let directory = usize::try_from(location.offset).unwrap();
    bytes[directory + 8] |= 1;
    let second = directory + 46 + 3;
    bytes[second + 10] = 14;
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    assert!(index.get(0).unwrap().is_encrypted());
    assert!(matches!(
        index.locate_member(&bytes, 0).unwrap_err(),
        ZipError::PasswordRequired
    ));
    assert!(matches!(
        index.locate_member(&bytes, 1).unwrap_err(),
        ZipError::Unsupported(_)
    ));
}

#[test]
fn a_wrong_checksum_is_reported_when_the_member_is_fully_read() {
    let mut bytes = build(&[(spec(b"a.txt"), b"payload")]);
    let data = 30 + 5;
    bytes[data] ^= 1;
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    let error = index
        .open_member(&bytes, 0)
        .unwrap()
        .read_to_end(&mut Vec::new())
        .unwrap_err();
    assert!(matches!(
        ZipError::from_member_io(error),
        ZipError::Corrupt(_)
    ));
}

#[test]
fn a_member_larger_than_declared_is_cut_off_with_an_error() {
    let mut bytes = build(&[(deflated(b"a.bin"), &[7_u8; 4096])]);
    let location = locate_directory(bytes.as_slice()).unwrap();
    let directory = usize::try_from(location.offset).unwrap();
    bytes[directory + 24..directory + 28].copy_from_slice(&10_u32.to_le_bytes());
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    let error = index
        .open_member(&bytes, 0)
        .unwrap()
        .read_to_end(&mut Vec::new())
        .unwrap_err();
    assert!(matches!(
        ZipError::from_member_io(error),
        ZipError::Corrupt(_)
    ));
}

#[test]
fn a_member_shorter_than_declared_is_reported_at_the_end() {
    let mut bytes = build(&[(deflated(b"a.bin"), &[7_u8; 4096])]);
    let location = locate_directory(bytes.as_slice()).unwrap();
    let directory = usize::try_from(location.offset).unwrap();
    bytes[directory + 24..directory + 28].copy_from_slice(&5000_u32.to_le_bytes());
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    let error = index
        .open_member(&bytes, 0)
        .unwrap()
        .read_to_end(&mut Vec::new())
        .unwrap_err();
    assert!(matches!(
        ZipError::from_member_io(error),
        ZipError::Corrupt(_)
    ));
}

#[test]
fn stored_members_with_unequal_sizes_and_local_mismatches_are_corrupt() {
    let mut bytes = build(&[(spec(b"a"), b"abc"), (spec(b"b"), b"def")]);
    let location = locate_directory(bytes.as_slice()).unwrap();
    let directory = usize::try_from(location.offset).unwrap();
    bytes[directory + 20..directory + 24].copy_from_slice(&1_u32.to_le_bytes());
    let second = directory + 46 + 1;
    bytes[second + 42..second + 46].copy_from_slice(&0_u32.to_le_bytes());
    bytes[0] = b'X';
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    for ordinal in 0..2 {
        assert!(matches!(
            index.locate_member(&bytes, ordinal).unwrap_err(),
            ZipError::Corrupt(_)
        ));
    }
}

#[test]
fn a_member_whose_data_runs_past_the_archive_is_corrupt() {
    let mut bytes = build(&[(spec(b"a"), b"abc")]);
    let location = locate_directory(bytes.as_slice()).unwrap();
    let directory = usize::try_from(location.offset).unwrap();
    bytes[directory + 20..directory + 24].copy_from_slice(&u32::MAX.to_le_bytes().map(|_| 0xFE));
    bytes[directory + 24..directory + 28].copy_from_slice(&u32::MAX.to_le_bytes().map(|_| 0xFE));
    let error = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET)
        .and_then(|index| index.locate_member(&bytes, 0));
    assert!(matches!(error.unwrap_err(), ZipError::Corrupt(_)));
}

#[test]
fn a_cancelled_source_stops_indexing_with_a_cancelled_error() {
    let token = CancelToken::new();
    let source = CancellableSource::new(sample(), token.clone());
    token.cancel();
    assert!(matches!(
        ZipIndex::open(&source, DEFAULT_INDEX_BUDGET).unwrap_err(),
        ZipError::Cancelled
    ));
}

#[test]
fn a_source_of_unknown_length_is_unsupported() {
    struct Stream;
    impl ByteSource for Stream {
        fn len(&self) -> Option<u64> {
            None
        }
        fn read_at(&self, _: u64, _: &mut [u8]) -> std::io::Result<usize> {
            Ok(0)
        }
    }
    assert!(matches!(
        locate_directory(&Stream).unwrap_err(),
        ZipError::Unsupported(_)
    ));
}

#[test]
fn reading_into_an_empty_buffer_or_after_the_end_returns_zero() {
    let bytes = build(&[(spec(b"a"), b"abc")]);
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    let mut reader = index.open_member(&bytes, 0).unwrap();
    assert_eq!(reader.read(&mut []).unwrap(), 0);
    let mut data = Vec::new();
    reader.read_to_end(&mut data).unwrap();
    assert_eq!(reader.read(&mut [0; 4]).unwrap(), 0);
    assert!(format!("{reader:?}").contains("MemberReader"));
}

#[test]
fn the_directory_may_list_members_in_a_different_order_than_their_data() {
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    zip.add(spec(b"first"), b"1").unwrap();
    zip.add(spec(b"second"), b"22").unwrap();
    zip.add(spec(b"third"), b"333").unwrap();
    let bytes = zip
        .finish_ordered(b"", Zip64::Auto, &[2, 0, 1])
        .unwrap()
        .into_inner();
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    let names: Vec<_> = index.iter().map(|view| view.entry.name.to_vec()).collect();
    assert_eq!(
        names,
        [b"third".to_vec(), b"first".to_vec(), b"second".to_vec()]
    );
    assert_eq!(read_member(&index, &bytes, 0), b"333");
    assert_eq!(read_member(&index, &bytes, 2), b"22");
}

#[test]
fn listing_a_member_that_was_never_added_is_an_error() {
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    zip.add(spec(b"only"), b"1").unwrap();
    let error = zip.finish_ordered(b"", Zip64::Auto, &[0, 1]).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
}

#[test]
fn the_debug_form_of_an_index_is_a_summary_not_a_dump() {
    let bytes = sample();
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    let shown = format!("{index:?}");
    assert!(shown.contains("entries: 3") && shown.len() < 200, "{shown}");
}

#[test]
fn an_index_costs_under_sixty_bytes_a_row_with_thirty_byte_names() {
    let names: Vec<Vec<u8>> = (0..20_000)
        .map(|n| format!("vol_0000/ch_{:03}/page_{n:05}.jpg", n / 100 % 1000).into_bytes())
        .collect();
    let members: Vec<_> = names
        .iter()
        .map(|name| (spec(name), b"".as_slice()))
        .collect();
    let bytes = build(&members);
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    let per_row = index.resident_bytes() / index.len();
    assert!(per_row <= 28 + 31, "{per_row} bytes per row");
}

#[test]
fn entries_needing_wide_values_keep_them_beside_narrow_neighbours() {
    const HOLE: u64 = (4 << 30) + 5;
    let mut zip = ZipBuilder::new(SparseMemory::default());
    zip.add(spec(b"narrow-before"), b"abc").unwrap();
    zip.add_hole(spec(b"wide-size"), HOLE, crc32_of_zeros(HOLE))
        .unwrap();
    zip.add(spec(b"wide-offset-1"), b"defg").unwrap();
    zip.add(spec(b"wide-offset-2"), b"hi").unwrap();
    let memory = zip.finish(b"", Zip64::Auto).unwrap();
    let index = ZipIndex::open(&memory, DEFAULT_INDEX_BUDGET).unwrap();
    let sizes: Vec<u64> = index
        .iter()
        .map(|view| view.entry.uncompressed_size)
        .collect();
    assert_eq!(sizes, [3, HOLE, 4, 2]);
    let wide_offsets: Vec<bool> = index
        .iter()
        .map(|view| view.entry.header_offset > u64::from(u32::MAX))
        .collect();
    assert_eq!(wide_offsets, [false, false, true, true]);
    assert_eq!(read_member(&index, &memory, 3), b"hi");
}

/// Offset of the first member's data in an archive built by `build`.
fn first_data(name_len: usize) -> usize {
    30 + name_len
}

#[test]
fn a_damaged_deflate_stream_is_corrupt_not_an_unclassified_io_error() {
    let mut bytes = build(&[(deflated(b"a.bin"), &[7_u8; 4096])]);
    let at = first_data(5);
    bytes[at..at + 8].fill(0xFF);
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    let error = index
        .open_member(&bytes, 0)
        .unwrap()
        .read_to_end(&mut Vec::new())
        .unwrap_err();
    assert!(matches!(
        ZipError::from_member_io(error),
        ZipError::Corrupt(_)
    ));
}

#[test]
fn a_member_that_cannot_be_read_from_the_source_keeps_its_io_cause() {
    struct Failing(Vec<u8>);
    impl ByteSource for Failing {
        fn len(&self) -> Option<u64> {
            ByteSource::len(&self.0)
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            if offset >= first_data(5) as u64 {
                return Err(std::io::Error::from_raw_os_error(5));
            }
            self.0.read_at(offset, buf)
        }
    }
    let bytes = build(&[(deflated(b"a.bin"), &[7_u8; 4096])]);
    let source = Failing(bytes.clone());
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    let error = index
        .open_member(&source, 0)
        .unwrap()
        .read_to_end(&mut Vec::new())
        .unwrap_err();
    assert!(matches!(
        ZipError::from_member_io(error),
        ZipError::Io(inner) if inner.raw_os_error() == Some(5)
    ));
}

#[test]
fn reading_exactly_the_declared_size_reports_a_wrong_checksum() {
    // The directory's CRC is wrong while the data is intact, so only the
    // checksum comparison can notice, and it must at the declared size.
    for member in [spec(b"a.bin"), deflated(b"a.bin")] {
        let mut bytes = build(&[(member, &[9_u8; 64])]);
        let location = locate_directory(bytes.as_slice()).unwrap();
        bytes[usize::try_from(location.offset).unwrap() + 16] ^= 1;
        let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
        let mut reader = index.open_member(&bytes, 0).unwrap();
        let mut exact = [0_u8; 64];
        let error = reader.read_exact(&mut exact).unwrap_err();
        assert!(
            matches!(
                ZipError::from_member_io(error),
                ZipError::Corrupt("member CRC-32 does not match")
            ),
            "{member:?}"
        );
    }
}

#[test]
fn damaged_stored_data_is_reported_when_the_declared_size_is_read() {
    let mut bytes = build(&[(spec(b"a.bin"), &[9_u8; 64])]);
    bytes[first_data(5) + 1] ^= 1;
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    let error = index
        .open_member(&bytes, 0)
        .unwrap()
        .read_exact(&mut [0_u8; 64])
        .unwrap_err();
    assert!(matches!(
        ZipError::from_member_io(error),
        ZipError::Corrupt(_)
    ));
}

#[test]
fn a_member_that_failed_verification_keeps_failing_instead_of_ending_cleanly() {
    let mut bytes = build(&[(spec(b"a.bin"), b"payload")]);
    bytes[first_data(5)] ^= 1;
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    let mut reader = index.open_member(&bytes, 0).unwrap();
    let mut buf = [0_u8; 16];
    for _ in 0..3 {
        assert!(reader.read(&mut buf).is_err());
    }
}

#[test]
fn a_local_header_with_a_different_method_is_corrupt() {
    let mut bytes = build(&[(spec(b"a.bin"), b"payload")]);
    bytes[8] = 8;
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    assert!(matches!(
        index.locate_member(&bytes, 0).unwrap_err(),
        ZipError::Corrupt("local and central methods differ")
    ));
}

#[test]
fn a_header_offset_past_the_end_of_an_intact_archive_is_corrupt_not_truncated() {
    let mut bytes = build(&[(spec(b"a"), b"abc")]);
    let location = locate_directory(bytes.as_slice()).unwrap();
    let directory = usize::try_from(location.offset).unwrap();
    bytes[directory + 42..directory + 46].copy_from_slice(&(u32::MAX - 1).to_le_bytes());
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    assert!(matches!(
        index.locate_member(&bytes, 0).unwrap_err(),
        ZipError::Corrupt(_)
    ));
}

#[test]
fn a_directory_too_small_for_its_entries_is_corrupt_not_truncated() {
    let mut bytes = sample();
    let eocd = bytes.len() - 22;
    // Three entries need more than the 3 * 46 bytes claimed, so the last one runs past the directory.
    bytes[eocd + 12..eocd + 16].copy_from_slice(&138_u32.to_le_bytes());
    let error = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap_err();
    assert!(matches!(error, ZipError::Corrupt(_)), "{error}");
}

#[test]
fn a_count_smaller_than_the_directory_does_not_hide_entries() {
    let mut bytes = sample();
    let eocd = bytes.len() - 22;
    bytes[eocd + 8..eocd + 10].copy_from_slice(&2_u16.to_le_bytes());
    bytes[eocd + 10..eocd + 12].copy_from_slice(&2_u16.to_le_bytes());
    let error = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap_err();
    assert!(matches!(error, ZipError::Corrupt(_)), "{error}");
}

#[test]
fn zip64_records_that_disagree_about_the_count_are_corrupt() {
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    zip.add(spec(b"a"), b"1").unwrap();
    let mut bytes = zip.finish(b"", Zip64::Always).unwrap().into_inner();
    let record = bytes.len() - 22 - 20 - 56;
    bytes[record + 24..record + 32].copy_from_slice(&2_u64.to_le_bytes());
    let error = locate_directory(bytes.as_slice()).unwrap_err();
    assert!(matches!(error, ZipError::Corrupt(_)), "{error}");
}

#[test]
fn directory_markers_are_decided_on_the_decoded_name() {
    let shift_jis = NameEncoding::Legacy(encoding_rs::SHIFT_JIS);
    // 一覧表 ends in 表, whose Shift_JIS trail byte is 0x5C: a backslash to a byte scanner.
    let table: &[u8] = &[0x88, 0xEA, 0x97, 0x97, 0x95, 0x5C];
    let folder: &[u8] = &[0x95, 0x5C, b'/'];
    let bytes = build(&[
        (spec(table), b"1"),
        (spec(folder), b""),
        (spec(b"dir\\"), b""),
    ]);
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    assert!(!index.get(0).unwrap().is_directory(shift_jis));
    assert!(index.get(1).unwrap().is_directory(shift_jis));
    assert!(index.get(2).unwrap().is_directory(shift_jis));
}

#[test]
fn a_sparse_buffer_refuses_to_overwrite_what_it_holds() {
    use std::io::{Seek, SeekFrom, Write};
    let mut memory = SparseMemory::default();
    memory.write_all(b"abcdef").unwrap();
    memory.seek(SeekFrom::Start(2)).unwrap();
    let error = memory.write(b"X").unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    memory.seek(SeekFrom::Start(10)).unwrap();
    memory.write_all(b"tail").unwrap();
    memory.seek(SeekFrom::Start(6)).unwrap();
    memory.write_all(b"gh").unwrap();
    memory.seek(SeekFrom::Start(8)).unwrap();
    assert!(memory.write(b"ijkl").is_err());
    assert_eq!(memory.write(b"ij").unwrap(), 2);
}

/// Fails reads at or after `from` once per listed error, then behaves.
struct Flaky {
    bytes: Vec<u8>,
    from: u64,
    failures: std::sync::Mutex<Vec<std::io::Error>>,
}

impl ByteSource for Flaky {
    fn len(&self) -> Option<u64> {
        ByteSource::len(&self.bytes)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        if offset >= self.from
            && let Some(error) = self.failures.lock().unwrap().pop()
        {
            return Err(error);
        }
        self.bytes.read_at(offset, buf)
    }
}

#[test]
fn a_transient_source_error_does_not_poison_a_healthy_member() {
    for member in [spec(b"a.bin"), deflated(b"a.bin")] {
        let data: Vec<u8> = (0..200_000_u32).map(|n| (n % 251) as u8).collect();
        let bytes = build(&[(member, &data)]);
        let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
        let source = Flaky {
            bytes: bytes.clone(),
            from: first_data(5) as u64,
            failures: std::sync::Mutex::new(vec![std::io::ErrorKind::Interrupted.into()]),
        };
        let mut out = Vec::new();
        index
            .open_member(&source, 0)
            .unwrap()
            .read_to_end(&mut out)
            .unwrap();
        assert_eq!(out, data, "{member:?}");
    }
}

#[test]
fn a_source_error_that_carries_a_zip_error_does_not_latch_the_member() {
    for member in [spec(b"a.bin"), deflated(b"a.bin")] {
        let data: Vec<u8> = (0..200_000_u32).map(|n| (n % 251) as u8).collect();
        let bytes = build(&[(member, &data)]);
        let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
        let source = Flaky {
            bytes: bytes.clone(),
            from: first_data(5) as u64,
            failures: std::sync::Mutex::new(vec![ZipError::Cancelled.into()]),
        };
        let mut reader = index.open_member(&source, 0).unwrap();
        let first = reader.read(&mut [0_u8; 4096]).unwrap_err();
        assert!(
            matches!(ZipError::from_member_io(first), ZipError::Cancelled),
            "{member:?}"
        );
        let mut out = Vec::new();
        reader.read_to_end(&mut out).unwrap();
        assert_eq!(out, data, "{member:?}");
    }
}

#[test]
fn a_source_failure_of_any_kind_keeps_its_cause_on_stored_and_deflated_members() {
    let make: [fn() -> std::io::Error; 3] = [
        || std::io::Error::from_raw_os_error(5),
        || std::io::Error::from_raw_os_error(22),
        || std::io::Error::new(std::io::ErrorKind::InvalidData, "source says no"),
    ];
    for member in [spec(b"a.bin"), deflated(b"a.bin")] {
        let bytes = build(&[(member, &[7_u8; 4096])]);
        let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
        for failure in make {
            let source = Flaky {
                bytes: bytes.clone(),
                from: first_data(5) as u64,
                failures: std::sync::Mutex::new(vec![failure()]),
            };
            let error = index
                .open_member(&source, 0)
                .unwrap()
                .read_to_end(&mut Vec::new())
                .unwrap_err();
            let expected = failure();
            match ZipError::from_member_io(error) {
                ZipError::Io(cause) => {
                    assert_eq!(cause.kind(), expected.kind(), "{member:?}");
                    assert_eq!(cause.raw_os_error(), expected.raw_os_error(), "{member:?}");
                }
                other => panic!("{member:?}: {other}"),
            }
        }
    }
}

#[test]
fn a_deflate_stream_that_ends_inside_its_declared_span_is_corrupt_not_truncated() {
    let data: Vec<u8> = (0..60_000_u32).map(|n| (n * 31 % 253) as u8).collect();
    let mut bytes = build(&[(deflated(b"a.bin"), &data)]);
    let location = locate_directory(bytes.as_slice()).unwrap();
    let directory = usize::try_from(location.offset).unwrap();
    let declared = u32::from_le_bytes(bytes[directory + 20..directory + 24].try_into().unwrap());
    bytes[directory + 20..directory + 24].copy_from_slice(&(declared / 2).to_le_bytes());
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    let error = index
        .open_member(&bytes, 0)
        .unwrap()
        .read_to_end(&mut Vec::new())
        .unwrap_err();
    assert!(matches!(
        ZipError::from_member_io(error),
        ZipError::Corrupt(_)
    ));
}

#[test]
fn a_failing_probe_of_the_first_bytes_is_not_reported_as_not_a_zip() {
    struct NoStart(Vec<u8>);
    impl ByteSource for NoStart {
        fn len(&self) -> Option<u64> {
            ByteSource::len(&self.0)
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            if offset == 0 {
                return Err(std::io::Error::from_raw_os_error(5));
            }
            self.0.read_at(offset, buf)
        }
    }
    let error = locate_directory(&NoStart(vec![0x55; 100])).unwrap_err();
    assert!(
        matches!(&error, ZipError::Io(cause) if cause.raw_os_error() == Some(5)),
        "{error}"
    );
    assert!(matches!(
        locate_directory(vec![0x55_u8; 3].as_slice()).unwrap_err(),
        ZipError::NotZip
    ));
}

#[test]
fn a_count_check_that_fails_keeps_failing_on_the_next_call() {
    let mut bytes = sample();
    let eocd = bytes.len() - 22;
    bytes[eocd + 8..eocd + 10].copy_from_slice(&2_u16.to_le_bytes());
    bytes[eocd + 10..eocd + 12].copy_from_slice(&2_u16.to_le_bytes());
    let location = locate_directory(bytes.as_slice()).unwrap();
    let mut entries = EntryIter::new(bytes.as_slice(), location).unwrap();
    assert!(entries.next_entry().unwrap().is_some());
    assert!(entries.next_entry().unwrap().is_some());
    for _ in 0..3 {
        assert!(matches!(entries.next_entry(), Err(ZipError::Corrupt(_))));
    }
}

/// Records what a ZIP reader asked of a source that charges a round trip per read.
mod remote {
    use super::*;
    use crate::REMOTE_READ;
    use lt_source::{Link, LinkProfile, ShapedSource};
    use std::sync::Arc;

    fn shaped(bytes: Vec<u8>) -> (ShapedSource<Vec<u8>>, Arc<Link>) {
        let link = Link::new(LinkProfile::SHARE_40MS_20MIB);
        (ShapedSource::new(bytes, Arc::clone(&link)), link)
    }

    /// Enough entries for the directory to span several megabytes.
    fn long_directory() -> (Vec<u8>, usize) {
        let names: Vec<String> = (0..40_000).map(|n| format!("page-{n:07}.png")).collect();
        let members: Vec<_> = names
            .iter()
            .map(|name| (spec(name.as_bytes()), b"x".as_slice()))
            .collect();
        (build(&members), names.len())
    }

    #[test]
    fn a_remote_directory_is_read_in_growing_windows_that_stay_inside_it() {
        let (bytes, count) = long_directory();
        let location = locate_directory(bytes.as_slice()).unwrap();
        assert!(
            location.size > 2 << 20,
            "the directory spans several windows"
        );
        let (source, link) = shaped(bytes.clone());
        let index = ZipIndex::open(&source, DEFAULT_INDEX_BUDGET).unwrap();
        assert_eq!(index.len(), count);
        let local = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
        assert!(
            index
                .iter()
                .map(|v| v.entry.name)
                .eq(local.iter().map(|v| v.entry.name))
        );

        let directory_reads: Vec<_> = link
            .reads()
            .into_iter()
            .filter(|read| {
                let end = read.offset + read.bytes as u64;
                read.offset >= location.offset && end <= location.offset + location.size
            })
            .collect();
        let sizes: Vec<_> = directory_reads.iter().map(|read| read.bytes).collect();
        // A window refills what the previous one left, so sizes are a little under 64 KiB, 256 KiB, 1 MiB.
        assert_eq!(sizes[0], 64 << 10);
        assert!((200 << 10..=256 << 10).contains(&sizes[1]), "{sizes:?}");
        assert!((900 << 10..=1 << 20).contains(&sizes[2]), "{sizes:?}");
        assert!(sizes.iter().all(|&size| size <= 1 << 20));
        // Windows tile the directory without re-reading or reading past it.
        assert_eq!(sizes.iter().sum::<usize>() as u64, location.size);
        assert!(
            directory_reads.len() < 10,
            "a handful of round trips: {}",
            directory_reads.len()
        );
    }

    #[test]
    fn a_local_directory_keeps_the_constant_window() {
        let (bytes, _) = long_directory();
        let location = locate_directory(bytes.as_slice()).unwrap();
        let mut entries = EntryIter::new(&bytes, location).unwrap();
        let mut count = 0;
        while entries.next_entry().unwrap().is_some() {
            count += 1;
        }
        assert_eq!(count, 40_000);
    }

    #[test]
    fn a_remote_member_is_fetched_in_large_reads_that_stop_at_its_end() {
        let page = vec![0xA5_u8; 3 * REMOTE_READ + 1000];
        let bytes = build(&[
            (spec(b"before"), b"x"),
            (spec(b"stored"), &page),
            (deflated(b"deflated"), &page),
        ]);
        let (source, link) = shaped(bytes.clone());
        let index = ZipIndex::open(&source, DEFAULT_INDEX_BUDGET).unwrap();
        for ordinal in [1, 2] {
            link.reset();
            let location = index.locate_member(&source, ordinal).unwrap();
            let mut reader = index.open_member(&source, ordinal).unwrap();
            let mut out = vec![0; page.len()];
            // The caller's buffer sets the stored read size, as the host's chunk does.
            for chunk in out.chunks_mut(REMOTE_READ) {
                reader.read_exact(chunk).unwrap();
            }
            assert!(reader.read(&mut [0]).unwrap() == 0);
            assert_eq!(out, page);
            let reads = link.reads();
            let data_reads: Vec<_> = reads
                .iter()
                .filter(|read| read.offset >= location.data_offset)
                .collect();
            let fetched: u64 = data_reads.iter().map(|read| read.bytes as u64).sum();
            assert!(
                fetched <= location.compressed_size,
                "no byte past the member: {fetched}"
            );
            assert!(data_reads.iter().all(|read| read.bytes <= REMOTE_READ));
            assert!(
                reads.len()
                    <= 2 + usize::try_from(location.compressed_size)
                        .unwrap()
                        .div_ceil(REMOTE_READ),
                "ordinal {ordinal}: {} reads",
                reads.len()
            );
        }
    }

    /// Bytes deflate cannot shrink, so a deflated member spans as many blocks as a stored one.
    fn noise(len: usize) -> Vec<u8> {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state.to_le_bytes()[0]
            })
            .collect()
    }

    /// Reads every byte of member `ordinal` in the host's chunks and returns
    /// the reads the link saw.
    fn fetch(
        index: &ZipIndex,
        source: &ShapedSource<Vec<u8>>,
        link: &Link,
        ordinal: usize,
    ) -> (Vec<u8>, Vec<lt_source::ReadRecord>) {
        fetch_in(index, source, link, ordinal, REMOTE_READ)
    }

    fn fetch_in(
        index: &ZipIndex,
        source: &ShapedSource<Vec<u8>>,
        link: &Link,
        ordinal: usize,
        block: usize,
    ) -> (Vec<u8>, Vec<lt_source::ReadRecord>) {
        link.reset();
        let len = usize::try_from(index.get(ordinal).unwrap().entry.uncompressed_size).unwrap();
        let mut reader = index.open_member_in_blocks(source, ordinal, block).unwrap();
        let mut out = vec![0; len];
        for chunk in out.chunks_mut(block) {
            reader.read_exact(chunk).unwrap();
        }
        assert_eq!(reader.read(&mut [0]).unwrap(), 0);
        (out, link.reads())
    }

    #[test]
    fn a_remote_member_reads_its_local_header_with_its_first_block() {
        let page = noise(3 * REMOTE_READ + 1000);
        let bytes = build(&[
            (spec(b"before"), b"x"),
            (spec(b"stored"), &page),
            (deflated(b"deflated"), &page),
        ]);
        let (source, link) = shaped(bytes.clone());
        let index = ZipIndex::open(&source, DEFAULT_INDEX_BUDGET).unwrap();
        for (ordinal, block) in [1, 2]
            .into_iter()
            .flat_map(|o| [(o, REMOTE_READ), (o, 64 << 10)])
        {
            let header = index.get(ordinal).unwrap().entry.header_offset;
            let location = index.locate_member(&bytes, ordinal).unwrap();
            let end = location.data_offset + location.compressed_size;
            let (out, reads) = fetch_in(&index, &source, &link, ordinal, block);
            assert_eq!(out, page);
            // Blocks tile the member from its header to its last byte: no read
            // of the header alone, none past the member, none twice.
            let span = usize::try_from(end - header).unwrap();
            assert_eq!(reads.len(), span.div_ceil(block), "ordinal {ordinal}");
            let mut at = header;
            for read in &reads {
                assert_eq!(read.offset, at);
                assert!(read.bytes <= block);
                at += read.bytes as u64;
            }
            assert_eq!(at, end);
        }
    }

    #[test]
    fn a_small_remote_member_is_one_read_that_ends_near_it() {
        let bytes = build(&[(spec(b"small.png"), b"tiny page"), (spec(b"next"), b"y")]);
        let (source, link) = shaped(bytes.clone());
        let index = ZipIndex::open(&source, DEFAULT_INDEX_BUDGET).unwrap();
        let (out, reads) = fetch(&index, &source, &link, 0);
        assert_eq!(out, b"tiny page");
        assert_eq!(reads.len(), 1);
        assert_eq!(reads[0].offset, 0);
        // The slack reads into the next record without returning it.
        let span = first_data(9) + 9;
        assert!(reads[0].bytes > span && reads[0].bytes <= span + 1024);
        let (out, _) = fetch(&index, &source, &link, 1);
        assert_eq!(out, b"y");
    }

    #[test]
    fn a_local_extra_field_longer_than_the_slack_is_skipped_unread() {
        // Grow member 0's local extra field over the first 3000 bytes of its
        // data, and shrink its directory entry to the rest.
        let data: Vec<u8> = (0..4000_u32).map(|n| (n % 241) as u8).collect();
        let mut bytes = build(&[(spec(b"a.bin"), &data)]);
        bytes[28..30].copy_from_slice(&3000_u16.to_le_bytes());
        let tail = &data[3000..];
        let directory =
            usize::try_from(locate_directory(bytes.as_slice()).unwrap().offset).unwrap();
        let crc = crc32fast::hash(tail).to_le_bytes();
        bytes[directory + 16..directory + 20].copy_from_slice(&crc);
        for field in [20, 24] {
            bytes[directory + field..directory + field + 4]
                .copy_from_slice(&u32::try_from(tail.len()).unwrap().to_le_bytes());
        }
        let (source, link) = shaped(bytes);
        let index = ZipIndex::open(&source, DEFAULT_INDEX_BUDGET).unwrap();
        let (out, reads) = fetch(&index, &source, &link, 0);
        assert_eq!(out, tail);
        let data_offset = (first_data(5) + 3000) as u64;
        assert_eq!(reads.len(), 2, "{reads:?}");
        assert!(reads[0].offset == 0 && (reads[0].bytes as u64) < data_offset);
        assert_eq!(reads[1].offset, data_offset);
        assert_eq!(reads[1].bytes, tail.len());
    }

    /// A [`Flaky`] source that reads as a network mount does.
    struct Remote(Flaky);

    impl ByteSource for Remote {
        fn len(&self) -> Option<u64> {
            self.0.len()
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            self.0.read_at(offset, buf)
        }

        fn seek_class(&self) -> lt_source::SeekClass {
            lt_source::SeekClass::Sequential
        }
    }

    #[test]
    fn a_failed_remote_block_is_read_again_by_the_next_read() {
        let data = noise(2 * REMOTE_READ);
        for member in [spec(b"a.bin"), deflated(b"a.bin")] {
            let bytes = build(&[(member, &data)]);
            let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
            let failures = vec![
                std::io::Error::from_raw_os_error(5),
                std::io::ErrorKind::Interrupted.into(),
            ];
            let source = Remote(Flaky {
                bytes: bytes.clone(),
                // Past the first block, so the header has arrived.
                from: REMOTE_READ as u64,
                failures: std::sync::Mutex::new(failures),
            });
            let mut reader = index.open_member(&source, 0).unwrap();
            let mut out = Vec::new();
            // The interruption is retried; the I/O error is the caller's.
            let error = reader.read_to_end(&mut out).unwrap_err();
            assert_eq!(error.raw_os_error(), Some(5), "{member:?}");
            reader.read_to_end(&mut out).unwrap();
            assert_eq!(out, data, "{member:?}");
        }
    }

    #[test]
    fn a_remote_header_that_fails_to_arrive_is_a_header_error() {
        let bytes = build(&[(spec(b"a.bin"), b"data")]);
        let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
        let source = Remote(Flaky {
            bytes,
            from: 0,
            failures: std::sync::Mutex::new(vec![std::io::Error::from_raw_os_error(5)]),
        });
        let error = index.open_member(&source, 0).unwrap_err();
        assert!(
            matches!(&error, ZipError::Io(cause) if cause.raw_os_error() == Some(5)),
            "{error}"
        );
    }
}
