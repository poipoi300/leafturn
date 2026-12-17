//! Tests for bounded-window lookups of a named entry (`seek_by_name`).

use std::io::{Cursor, Read};
use std::sync::Arc;
use std::time::Duration;

use lt_source::{ByteSource, Cached, Link, LinkProfile, ShapedSource, SpanCache};

use crate::builder::{MemberSpec, SparseMemory, Storage, Zip64, ZipBuilder, crc32_of_zeros};
use crate::{
    DEFAULT_INDEX_BUDGET, NameEncoding, SMALL_DIRECTORY_BYTES, SeekPath, ZipError, ZipIndex,
    locate_directory, seek_by_name,
};

fn read_all<S: ByteSource + ?Sized>(entry: &crate::SeekEntry, source: &S) -> Vec<u8> {
    let mut out = Vec::new();
    entry
        .open_member(source)
        .unwrap()
        .read_to_end(&mut out)
        .unwrap();
    out
}

fn numbered(count: u32, name: impl Fn(u32) -> String) -> Vec<u8> {
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    for i in 0..count {
        zip.add(MemberSpec::stored(name(i).as_bytes()), &i.to_le_bytes())
            .unwrap();
    }
    zip.finish(b"", Zip64::Auto).unwrap().into_inner()
}

/// A stored, generated archive of `count` four-byte members whose central
/// directory is served on demand, so a million entries take no memory.
/// Member `k` holds `k` and is named `stem(k)` followed by one of three
/// suffixes in turn, so records need not share one length.
struct Synthetic {
    count: u64,
    stem: fn(u64) -> String,
    stem_len: u64,
    suffixes: [&'static str; 3],
}

impl Synthetic {
    const DOS: u32 = 0x5021_1863;

    fn name(&self, k: u64) -> Vec<u8> {
        let mut name = (self.stem)(k).into_bytes();
        assert_eq!(name.len() as u64, self.stem_len);
        name.extend_from_slice(self.suffixes[usize::try_from(k % 3).unwrap()].as_bytes());
        name
    }

    fn name_len(&self, k: u64) -> u64 {
        self.stem_len + self.suffixes[usize::try_from(k % 3).unwrap()].len() as u64
    }

    /// Bytes of the first `k` records, each `fixed + name + trailing` long.
    fn prefix(&self, k: u64, fixed: u64) -> u64 {
        let lens: Vec<u64> = (0..3).map(|j| self.name_len(j) + fixed).collect();
        let whole = (k / 3) * lens.iter().sum::<u64>();
        whole + lens[..usize::try_from(k % 3).unwrap()].iter().sum::<u64>()
    }

    fn local(&self, k: u64) -> u64 {
        self.prefix(k, 30 + 4)
    }

    fn cd_offset(&self) -> u64 {
        self.local(self.count)
    }

    fn central(&self, k: u64) -> u64 {
        self.cd_offset() + self.prefix(k, 46)
    }

    fn cd_end(&self) -> u64 {
        self.central(self.count)
    }

    /// The last record starting at or before `offset`.
    fn record_at(&self, offset: u64, start: impl Fn(u64) -> u64) -> u64 {
        let (mut lo, mut hi) = (0, self.count - 1);
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            if start(mid) <= offset {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        lo
    }

    /// Writes the record holding `offset` into `out` and returns its start.
    fn record(&self, offset: u64, out: &mut Vec<u8>) -> u64 {
        out.clear();
        let put16 = |out: &mut Vec<u8>, v: u16| out.extend_from_slice(&v.to_le_bytes());
        let put32 = |out: &mut Vec<u8>, v: u32| out.extend_from_slice(&v.to_le_bytes());
        if offset < self.cd_offset() {
            let k = self.record_at(offset, |k| self.local(k));
            let payload = u32::try_from(k).unwrap().to_le_bytes();
            let name = self.name(k);
            out.extend_from_slice(b"PK\x03\x04");
            put16(out, 20);
            put16(out, 1 << 11);
            put16(out, 0);
            put32(out, Self::DOS);
            put32(out, crc32fast::hash(&payload));
            put32(out, 4);
            put32(out, 4);
            put16(out, u16::try_from(name.len()).unwrap());
            put16(out, 0);
            out.extend_from_slice(&name);
            out.extend_from_slice(&payload);
            return self.local(k);
        }
        if offset < self.cd_end() {
            let k = self.record_at(offset, |k| self.central(k));
            let payload = u32::try_from(k).unwrap().to_le_bytes();
            let name = self.name(k);
            out.extend_from_slice(b"PK\x01\x02");
            put16(out, 45);
            put16(out, 20);
            put16(out, 1 << 11);
            put16(out, 0);
            put32(out, Self::DOS);
            put32(out, crc32fast::hash(&payload));
            put32(out, 4);
            put32(out, 4);
            put16(out, u16::try_from(name.len()).unwrap());
            for _ in 0..4 {
                put16(out, 0);
            }
            put32(out, 0);
            put32(out, u32::try_from(self.local(k)).unwrap());
            out.extend_from_slice(&name);
            return self.central(k);
        }
        let size = self.cd_end() - self.cd_offset();
        out.extend_from_slice(b"PK\x06\x06");
        out.extend_from_slice(&44_u64.to_le_bytes());
        put16(out, 45);
        put16(out, 45);
        put32(out, 0);
        put32(out, 0);
        out.extend_from_slice(&self.count.to_le_bytes());
        out.extend_from_slice(&self.count.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&self.cd_offset().to_le_bytes());
        out.extend_from_slice(b"PK\x06\x07");
        put32(out, 0);
        out.extend_from_slice(&self.cd_end().to_le_bytes());
        put32(out, 1);
        out.extend_from_slice(b"PK\x05\x06");
        put32(out, 0);
        put16(out, u16::MAX);
        put16(out, u16::MAX);
        put32(out, u32::MAX);
        put32(out, u32::MAX);
        put16(out, 0);
        self.cd_end()
    }
}

impl ByteSource for Synthetic {
    fn len(&self) -> Option<u64> {
        Some(self.cd_end() + 56 + 20 + 22)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        let len = self.len().unwrap();
        let mut filled = 0;
        let mut rec = Vec::with_capacity(128);
        while filled < buf.len() && offset + (filled as u64) < len {
            let at = offset + filled as u64;
            let start = self.record(at, &mut rec);
            let skip = usize::try_from(at - start).unwrap();
            let take = (rec.len() - skip).min(buf.len() - filled);
            buf[filled..filled + take].copy_from_slice(&rec[skip..skip + take]);
            filled += take;
        }
        Ok(filled)
    }
}

/// Looks up the given members of `archive` cold over the reference share and
/// returns the most directory reads one lookup took.
fn cold_lookups(archive: &Synthetic, targets: &[u64]) -> usize {
    let mut most = 0;
    for &target in targets {
        let link = Link::new(LinkProfile::SHARE_40MS_20MIB);
        let shaped = ShapedSource::new(archive, Arc::clone(&link));
        let cache = SpanCache::new();
        let cached = Cached::new(&shaped, &cache);

        let entry = seek_by_name(&cached, &archive.name(target), 0)
            .unwrap()
            .unwrap();
        assert_eq!(entry.path(), SeekPath::Windowed, "target {target}");
        assert_eq!(entry.name, archive.name(target));
        assert!(entry.name_is_utf8() && !entry.is_encrypted());
        assert!(!entry.is_directory(NameEncoding::Utf8));
        let lookup = link.reads().len();

        cache.clear();
        assert_eq!(
            read_all(&entry, &shaped),
            u32::try_from(target).unwrap().to_le_bytes(),
            "target {target}"
        );
        most = most.max(lookup);
    }
    most
}

const TARGETS: [u64; 6] = [1_100, 263_743, 500_000, 500_001, 789_012, 999_998];

#[test]
fn evenly_spread_names_in_a_million_entries_resolve_in_three_reads() {
    let archive = Synthetic {
        count: 1_000_000,
        stem: |k| format!("page-{k:07}"),
        stem_len: 12,
        suffixes: [".png", ".png", ".png"],
    };
    assert!(archive.cd_end() - archive.cd_offset() > 50 << 20);
    // The end record (whose span holds the directory's tail), the head
    // window and one guessed window.
    assert_eq!(cold_lookups(&archive, &TARGETS), 3);

    let link = Link::new(LinkProfile::SHARE_40MS_20MIB);
    let shaped = ShapedSource::new(&archive, Arc::clone(&link));
    let cache = SpanCache::new();
    let entry = seek_by_name(&Cached::new(&shaped, &cache), &archive.name(500_000), 0)
        .unwrap()
        .unwrap();
    let _ = read_all(&entry, &shaped);
    // Three directory reads and a member that fits one block.
    assert!(
        link.elapsed() <= Duration::from_millis(170),
        "{:?}",
        link.elapsed()
    );
}

#[test]
fn names_of_varying_length_in_a_million_entries_resolve_in_a_few_reads() {
    let archive = Synthetic {
        count: 1_000_000,
        stem: |k| format!("vol/page-{k:07}"),
        stem_len: 16,
        suffixes: [".png", ".scan.jpeg", ".scan.final.webp"],
    };
    assert_ne!(
        archive.central(1) - archive.central(0),
        archive.central(2) - archive.central(1)
    );
    assert!(cold_lookups(&archive, &TARGETS) <= 4);
}

#[test]
fn skewed_names_in_a_million_entries_resolve_by_bisection_within_the_bound() {
    // Squares spread the names so unevenly that guesses by interpolation
    // keep missing; the bisections that follow still bound the reads.
    let archive = Synthetic {
        count: 1_000_000,
        stem: |k| format!("p{:013}", k * k),
        stem_len: 14,
        suffixes: [".png", ".jpeg", ".webp"],
    };
    let reads = cold_lookups(&archive, &TARGETS);
    // 2 * log2(60 MiB / 64 KiB) = 20 probes, the end record and the head.
    assert!(reads <= 22, "{reads} reads");
}

#[test]
fn small_directories_are_scanned_and_resolve_every_name() {
    let bytes = numbered(500, |i| format!("page-{i:04}.png"));
    assert!(locate_directory(bytes.as_slice()).unwrap().size <= SMALL_DIRECTORY_BYTES);

    for ordinal in [0_u32, 1, 250, 499] {
        let name = format!("page-{ordinal:04}.png");
        let entry = seek_by_name(&bytes, name.as_bytes(), 0).unwrap().unwrap();
        assert_eq!(entry.path(), SeekPath::Scanned);
        assert_eq!(entry.name, name.into_bytes());
        assert_eq!(read_all(&entry, &bytes), ordinal.to_le_bytes());
    }
    assert!(seek_by_name(&bytes, b"page-0500.png", 0).unwrap().is_none());
    assert!(seek_by_name(&bytes, b"page-0001.png", 1).unwrap().is_none());
}

#[test]
fn a_name_the_windows_do_not_find_is_settled_by_the_full_scan() {
    let bytes = numbered(10_000, |i| format!("page-{:07}.png", i * 2));
    assert!(locate_directory(bytes.as_slice()).unwrap().size > SMALL_DIRECTORY_BYTES);
    // Absent names before the head's end, between the windows, and past the tail.
    for absent in [
        "page-0000001.png",
        "page-0010001.png",
        "page-0099999.png",
        "zzz",
    ] {
        assert!(
            seek_by_name(&bytes, absent.as_bytes(), 0)
                .unwrap()
                .is_none(),
            "{absent}"
        );
    }
    assert!(seek_by_name(&bytes, b"", 0).unwrap().is_none());
    let present = seek_by_name(&bytes, b"page-0010000.png", 0)
        .unwrap()
        .unwrap();
    assert_eq!(present.path(), SeekPath::Windowed);
    assert_eq!(read_all(&present, &bytes), 5_000_u32.to_le_bytes());
}

#[test]
fn a_name_repeated_across_the_head_window_resolves_every_occurrence_in_order() {
    // The head window (about 1,057 records of 62 bytes) ends inside a run of
    // one repeated name, so occurrences sit both inside and past it. The
    // second layout starts the run well before the head's end.
    for (run_start, run_len) in [(1_000_u32, 200_u32), (700, 500)] {
        let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
        let mut payloads = Vec::new();
        let mut next = 0_u32;
        let repeated = format!("page-{run_start:07}.png");
        for n in 0..10_000_u32 {
            let copies = if n == run_start { run_len } else { 1 };
            for _ in 0..copies {
                let name = format!("page-{n:07}.png");
                zip.add(MemberSpec::stored(name.as_bytes()), &next.to_le_bytes())
                    .unwrap();
                if n == run_start {
                    payloads.push(next);
                }
                next += 1;
            }
        }
        let bytes = zip.finish(b"", Zip64::Auto).unwrap().into_inner();
        assert!(locate_directory(bytes.as_slice()).unwrap().size > SMALL_DIRECTORY_BYTES);

        for (duplicate, payload) in payloads.iter().enumerate() {
            let entry = seek_by_name(
                &bytes,
                repeated.as_bytes(),
                u32::try_from(duplicate).unwrap(),
            )
            .unwrap()
            .unwrap();
            assert_eq!(entry.path(), SeekPath::Scanned);
            assert_eq!(
                read_all(&entry, &bytes),
                payload.to_le_bytes(),
                "run at {run_start}: occurrence {duplicate}"
            );
        }
        assert!(
            seek_by_name(&bytes, repeated.as_bytes(), run_len)
                .unwrap()
                .is_none()
        );
    }
}

#[test]
fn a_run_of_one_name_longer_than_a_window_is_counted_across_windows() {
    // 3,000 copies of one name (186 KB of records) in the middle of the
    // directory: a probe lands inside the run, and counting continues past
    // the window it was found in.
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    let mut payloads = Vec::new();
    let mut next = 0_u32;
    for n in 0..12_000_u32 {
        let copies = if n == 6_000 { 3_000 } else { 1 };
        for _ in 0..copies {
            zip.add(
                MemberSpec::stored(format!("page-{n:07}.png").as_bytes()),
                &next.to_le_bytes(),
            )
            .unwrap();
            if n == 6_000 {
                payloads.push(next);
            }
            next += 1;
        }
    }
    let bytes = zip.finish(b"", Zip64::Auto).unwrap().into_inner();
    for duplicate in [0_usize, 1, 1_499, 2_998, 2_999] {
        let entry = seek_by_name(
            &bytes,
            b"page-0006000.png",
            u32::try_from(duplicate).unwrap(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(entry.path(), SeekPath::Windowed, "occurrence {duplicate}");
        assert_eq!(read_all(&entry, &bytes), payloads[duplicate].to_le_bytes());
    }
    assert!(
        seek_by_name(&bytes, b"page-0006000.png", 3_000)
            .unwrap()
            .is_none()
    );
    let after = seek_by_name(&bytes, b"page-0006001.png", 0)
        .unwrap()
        .unwrap();
    assert_eq!(read_all(&after, &bytes), (6_000_u32 + 3_000).to_le_bytes());
}

#[test]
fn names_in_the_tail_window_resolve_with_their_duplicates() {
    let mut names: Vec<String> = (0..10_000_u32)
        .map(|i| format!("page-{i:07}.png"))
        .collect();
    names.insert(9_990, "page-0009989.png".to_owned());
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    for (i, name) in names.iter().enumerate() {
        zip.add(
            MemberSpec::stored(name.as_bytes()),
            &u32::try_from(i).unwrap().to_le_bytes(),
        )
        .unwrap();
    }
    let bytes = zip.finish(b"", Zip64::Auto).unwrap().into_inner();
    let first = seek_by_name(&bytes, b"page-0009989.png", 0)
        .unwrap()
        .unwrap();
    let second = seek_by_name(&bytes, b"page-0009989.png", 1)
        .unwrap()
        .unwrap();
    assert_eq!(first.path(), SeekPath::Windowed);
    assert_eq!(read_all(&first, &bytes), 9_989_u32.to_le_bytes());
    assert_eq!(read_all(&second, &bytes), 9_990_u32.to_le_bytes());
    let last = seek_by_name(&bytes, b"page-0009999.png", 0)
        .unwrap()
        .unwrap();
    assert_eq!(read_all(&last, &bytes), 10_000_u32.to_le_bytes());
}

#[test]
fn false_positive_central_signatures_inside_names_extras_and_comments_never_mislead_a_window() {
    // Build a >320 KiB central directory where EVERY entry's filename embeds `PK\x01\x02`
    // AND every entry carries a custom extra field + comment embedding a crafted 46-byte
    // fake `PK\x01\x02` header.
    let count = 6_000_usize;
    let mut raw_archive = Vec::new();
    let mut records = Vec::new();

    for i in 0..count {
        let mut name = Vec::with_capacity(28);
        name.extend_from_slice(b"dir/PK\x01\x02_");
        name.extend_from_slice(format!("{i:07}.png").as_bytes());
        assert_eq!(name.len(), 20);

        let data = u32::try_from(i).unwrap().to_le_bytes();
        let crc = crc32fast::hash(&data);
        let offset = u32::try_from(raw_archive.len()).unwrap();

        // Local file header + data.
        raw_archive.extend_from_slice(b"PK\x03\x04");
        raw_archive.extend_from_slice(&20_u16.to_le_bytes());
        raw_archive.extend_from_slice(&0_u16.to_le_bytes());
        raw_archive.extend_from_slice(&0_u16.to_le_bytes());
        raw_archive.extend_from_slice(&0_u32.to_le_bytes());
        raw_archive.extend_from_slice(&crc.to_le_bytes());
        raw_archive.extend_from_slice(&4_u32.to_le_bytes());
        raw_archive.extend_from_slice(&4_u32.to_le_bytes());
        raw_archive.extend_from_slice(&20_u16.to_le_bytes());
        raw_archive.extend_from_slice(&0_u16.to_le_bytes());
        raw_archive.extend_from_slice(&name);
        raw_archive.extend_from_slice(&data);

        records.push((name, crc, offset));
    }

    let cd_offset = u32::try_from(raw_archive.len()).unwrap();
    // Custom 50-byte extra field (0xCAFE, len 46) holding a fake `PK\x01\x02` header,
    // plus a 12-byte comment also containing `PK\x01\x02`.
    let mut fake_extra = Vec::with_capacity(50);
    fake_extra.extend_from_slice(&0xCAFE_u16.to_le_bytes());
    fake_extra.extend_from_slice(&46_u16.to_le_bytes());
    fake_extra.extend_from_slice(b"PK\x01\x02");
    fake_extra.extend_from_slice(&[0_u8; 42]);
    let fake_comment = b"PK\x01\x02comment!";

    for (name, crc, offset) in &records {
        raw_archive.extend_from_slice(b"PK\x01\x02");
        raw_archive.extend_from_slice(&45_u16.to_le_bytes());
        raw_archive.extend_from_slice(&20_u16.to_le_bytes());
        raw_archive.extend_from_slice(&0_u16.to_le_bytes());
        raw_archive.extend_from_slice(&0_u16.to_le_bytes());
        raw_archive.extend_from_slice(&0_u32.to_le_bytes());
        raw_archive.extend_from_slice(&crc.to_le_bytes());
        raw_archive.extend_from_slice(&4_u32.to_le_bytes());
        raw_archive.extend_from_slice(&4_u32.to_le_bytes());
        raw_archive.extend_from_slice(&20_u16.to_le_bytes());
        raw_archive.extend_from_slice(&u16::try_from(fake_extra.len()).unwrap().to_le_bytes());
        raw_archive.extend_from_slice(&u16::try_from(fake_comment.len()).unwrap().to_le_bytes());
        raw_archive.extend_from_slice(&0_u16.to_le_bytes());
        raw_archive.extend_from_slice(&0_u16.to_le_bytes());
        raw_archive.extend_from_slice(&0_u32.to_le_bytes());
        raw_archive.extend_from_slice(&offset.to_le_bytes());
        raw_archive.extend_from_slice(name);
        raw_archive.extend_from_slice(&fake_extra);
        raw_archive.extend_from_slice(fake_comment);
    }
    let cd_size = u32::try_from(raw_archive.len()).unwrap() - cd_offset;
    assert!(u64::from(cd_size) > SMALL_DIRECTORY_BYTES);

    raw_archive.extend_from_slice(b"PK\x05\x06");
    raw_archive.extend_from_slice(&0_u16.to_le_bytes());
    raw_archive.extend_from_slice(&0_u16.to_le_bytes());
    raw_archive.extend_from_slice(&u16::try_from(count).unwrap().to_le_bytes());
    raw_archive.extend_from_slice(&u16::try_from(count).unwrap().to_le_bytes());
    raw_archive.extend_from_slice(&cd_size.to_le_bytes());
    raw_archive.extend_from_slice(&cd_offset.to_le_bytes());
    raw_archive.extend_from_slice(&0_u16.to_le_bytes());

    for &target in &[1_500_usize, 3_333, 4_800, 5_999] {
        let by_name = seek_by_name(&raw_archive, &records[target].0, 0)
            .unwrap()
            .unwrap();
        assert_eq!(by_name.path(), SeekPath::Windowed, "name {target}");
        assert_eq!(by_name.name, records[target].0);
        assert_eq!(
            read_all(&by_name, &raw_archive),
            u32::try_from(target).unwrap().to_le_bytes()
        );
    }
}

#[test]
fn zip64_offsets_beyond_four_gibibytes_resolve_by_name() {
    const HOLE: u64 = (4 << 30) + 17;
    let mut zip = ZipBuilder::new(SparseMemory::default());
    // 4,000 narrow entries before 4 GiB, one >4 GiB sparse hole, then 6,000 wide-offset entries.
    for i in 0..4_000_u32 {
        let name = format!("page-{i:06}.png");
        zip.add(MemberSpec::stored(name.as_bytes()), &i.to_le_bytes())
            .unwrap();
    }
    zip.add_hole(
        MemberSpec::stored(b"page-004000.png"),
        HOLE,
        crc32_of_zeros(HOLE),
    )
    .unwrap();
    for i in 4_001..10_000_u32 {
        let name = format!("page-{i:06}.png");
        zip.add(MemberSpec::stored(name.as_bytes()), &i.to_le_bytes())
            .unwrap();
    }
    let memory = zip.finish(b"", Zip64::Auto).unwrap();
    let location = locate_directory(&memory).unwrap();
    assert!(location.zip64 && location.size > SMALL_DIRECTORY_BYTES);

    for ordinal in [2_500_u32, 4_001, 7_500, 9_999] {
        let name = format!("page-{ordinal:06}.png");
        let entry = seek_by_name(&memory, name.as_bytes(), 0).unwrap().unwrap();
        assert_eq!(entry.path(), SeekPath::Windowed, "{name}");
        assert_eq!(entry.header_offset > u64::from(u32::MAX), ordinal > 4_000);
        assert_eq!(read_all(&entry, &memory), ordinal.to_le_bytes());
    }
}

#[test]
fn unsorted_directories_fall_back_to_the_full_scan() {
    // Members written in reverse name order.
    let count = 8_000_usize;
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    for i in 0..count {
        let name = format!("page-{i:06}.png");
        zip.add(
            MemberSpec::stored(name.as_bytes()),
            &u32::try_from(i).unwrap().to_le_bytes(),
        )
        .unwrap();
    }
    let order: Vec<usize> = (0..count).rev().collect();
    let reversed = zip
        .finish_ordered(b"", Zip64::Auto, &order)
        .unwrap()
        .into_inner();
    assert!(locate_directory(reversed.as_slice()).unwrap().size > SMALL_DIRECTORY_BYTES);
    let by_name = seek_by_name(&reversed, b"page-001234.png", 0)
        .unwrap()
        .unwrap();
    assert_eq!(by_name.path(), SeekPath::Scanned);
    assert_eq!(read_all(&by_name, &reversed), 1_234_u32.to_le_bytes());

    // Sorted except for one row inside the head window.
    let mut names: Vec<String> = (0..10_000_u32)
        .map(|i| format!("page-{i:07}.png"))
        .collect();
    names.swap(10, 11);
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    for (i, name) in names.iter().enumerate() {
        zip.add(
            MemberSpec::stored(name.as_bytes()),
            &u32::try_from(i).unwrap().to_le_bytes(),
        )
        .unwrap();
    }
    let bytes = zip.finish(b"", Zip64::Auto).unwrap().into_inner();
    let entry = seek_by_name(&bytes, b"page-0007000.png", 0)
        .unwrap()
        .unwrap();
    assert_eq!(entry.path(), SeekPath::Scanned);
    assert_eq!(read_all(&entry, &bytes), 7_000_u32.to_le_bytes());
}

#[test]
fn sorted_names_of_varying_length_and_their_duplicates_resolve_by_window() {
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    let mut expected = Vec::new();
    for i in 0..8_000_u32 {
        let pad = (i as usize * 7) % 37;
        let name = format!("ch-{i:06}/{}/p.png", "x".repeat(pad));
        zip.add(MemberSpec::stored(name.as_bytes()), &i.to_le_bytes())
            .unwrap();
        expected.push((name.clone(), i));
        if i == 4_200 {
            // A second member of the same name, with its own payload.
            zip.add(
                MemberSpec::stored(name.as_bytes()),
                &(i + 1_000_000).to_le_bytes(),
            )
            .unwrap();
            expected.push((name, i + 1_000_000));
        }
    }
    let bytes = zip.finish(b"", Zip64::Auto).unwrap().into_inner();
    assert!(locate_directory(bytes.as_slice()).unwrap().size > SMALL_DIRECTORY_BYTES);

    let (name, payload) = &expected[5_500];
    let entry = seek_by_name(&bytes, name.as_bytes(), 0).unwrap().unwrap();
    assert_eq!(entry.path(), SeekPath::Windowed);
    assert_eq!(read_all(&entry, &bytes), payload.to_le_bytes());

    let repeated = expected[4_200].0.as_bytes();
    let first = seek_by_name(&bytes, repeated, 0).unwrap().unwrap();
    let second = seek_by_name(&bytes, repeated, 1).unwrap().unwrap();
    assert_eq!(first.path(), SeekPath::Windowed);
    assert_eq!(second.path(), SeekPath::Windowed);
    assert_eq!(read_all(&first, &bytes), 4_200_u32.to_le_bytes());
    assert_eq!(read_all(&second, &bytes), 1_004_200_u32.to_le_bytes());
    assert!(seek_by_name(&bytes, repeated, 2).unwrap().is_none());
}

#[test]
fn a_windowed_entry_checks_encryption_method_local_name_and_corruption() {
    let count = 7_000_usize;
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    for i in 0..count {
        let name = format!("page-{i:06}.png");
        let spec = MemberSpec {
            storage: if i == 4_003 {
                Storage::Deflated
            } else {
                Storage::Stored
            },
            ..MemberSpec::stored(name.as_bytes())
        };
        zip.add(spec, b"payload-bytes").unwrap();
    }
    let mut bytes = zip.finish(b"", Zip64::Auto).unwrap().into_inner();
    let ref_index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    let location = locate_directory(bytes.as_slice()).unwrap();
    let stride = usize::try_from(location.size / location.entry_count).unwrap();
    let cd_at = |ord: usize| usize::try_from(location.offset).unwrap() + ord * stride;
    let seek = |bytes: &Vec<u8>, i: usize| {
        seek_by_name(bytes, format!("page-{i:06}.png").as_bytes(), 0)
            .unwrap()
            .unwrap()
    };

    // 4_000: encrypted central flag
    bytes[cd_at(4_000) + 8] |= 1;
    // 4_001: unsupported compression method 14 (LZMA)
    bytes[cd_at(4_001) + 10] = 14;
    // 4_002: local filename tampered so it disagrees with the central filename
    let local_4002 = usize::try_from(ref_index.get(4_002).unwrap().entry.header_offset).unwrap();
    bytes[local_4002 + 30] ^= 0xFF;

    let enc = seek(&bytes, 4_000);
    assert!(enc.is_encrypted());
    assert!(matches!(
        enc.locate_member(&bytes),
        Err(ZipError::PasswordRequired)
    ));

    let lzma = seek(&bytes, 4_001);
    assert!(matches!(
        lzma.open_member(&bytes),
        Err(ZipError::Unsupported(_))
    ));

    let tampered_name = seek(&bytes, 4_002);
    assert_eq!(tampered_name.path(), SeekPath::Windowed);
    assert!(matches!(
        tampered_name.locate_member(&bytes),
        Err(ZipError::Corrupt("local and central file names differ"))
    ));
    let link = Link::new(LinkProfile::SHARE_40MS_20MIB);
    let remote = ShapedSource::new(bytes.clone(), link);
    assert!(matches!(
        tampered_name.open_member(&remote),
        Err(ZipError::Corrupt("local and central file names differ"))
    ));

    let ok_deflated = seek(&bytes, 4_003);
    assert_eq!(read_all(&ok_deflated, &bytes), b"payload-bytes");

    // A last entry running past the directory's end is reported by the scan.
    let last_cd = cd_at(count - 1);
    bytes[last_cd + 32..last_cd + 34].copy_from_slice(&500_u16.to_le_bytes());
    assert!(matches!(
        seek_by_name(&bytes, format!("page-{:06}.png", count - 1).as_bytes(), 0),
        Err(ZipError::Corrupt(_))
    ));
}

#[test]
fn empty_archive_returns_none() {
    let zip = ZipBuilder::new(Cursor::new(Vec::new()));
    let bytes = zip.finish(b"", Zip64::Auto).unwrap().into_inner();
    assert!(seek_by_name(&bytes, b"page-0001.png", 0).unwrap().is_none());
}

#[test]
fn large_archive_comment_reads_dedicated_tail_window_and_resolves_by_window() {
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    for i in 0..8_000_u32 {
        let name = format!("page-{i:06}.png");
        zip.add(MemberSpec::stored(name.as_bytes()), &i.to_le_bytes())
            .unwrap();
    }
    // A 64 KiB archive comment pushes the central directory outside the EOCD read.
    let comment = vec![b'c'; 65_000];
    let bytes = zip.finish(&comment, Zip64::Auto).unwrap().into_inner();
    assert!(locate_directory(bytes.as_slice()).unwrap().size > SMALL_DIRECTORY_BYTES);

    let entry = seek_by_name(&bytes, b"page-005000.png", 0)
        .unwrap()
        .unwrap();
    assert_eq!(entry.path(), SeekPath::Windowed);
    assert_eq!(read_all(&entry, &bytes), 5_000_u32.to_le_bytes());

    let last = seek_by_name(&bytes, b"page-007999.png", 0)
        .unwrap()
        .unwrap();
    assert_eq!(last.path(), SeekPath::Windowed);
    assert_eq!(read_all(&last, &bytes), 7_999_u32.to_le_bytes());
}

#[test]
fn oversized_central_directory_entry_widens_window_and_recognizes_directories() {
    // Build a >320 KiB directory where entries have >64 KiB comments so the
    // initial 64 KiB window holds no complete record and widens to 256 KiB.
    let count = 12_usize;
    let mut raw_archive = Vec::new();
    let mut records = Vec::new();
    for i in 0..count {
        let name = if i == 5 {
            format!("dir-{i:04}/")
        } else {
            format!("dir-{i:04}.png")
        };
        let data = u32::try_from(i).unwrap().to_le_bytes();
        let crc = crc32fast::hash(&data);
        let offset = u32::try_from(raw_archive.len()).unwrap();
        let name_len = u16::try_from(name.len()).unwrap();
        raw_archive.extend_from_slice(b"PK\x03\x04");
        raw_archive.extend_from_slice(&20_u16.to_le_bytes());
        raw_archive.extend_from_slice(&(1_u16 << 11).to_le_bytes());
        raw_archive.extend_from_slice(&0_u16.to_le_bytes());
        raw_archive.extend_from_slice(&0_u32.to_le_bytes());
        raw_archive.extend_from_slice(&crc.to_le_bytes());
        raw_archive.extend_from_slice(&4_u32.to_le_bytes());
        raw_archive.extend_from_slice(&4_u32.to_le_bytes());
        raw_archive.extend_from_slice(&name_len.to_le_bytes());
        raw_archive.extend_from_slice(&0_u16.to_le_bytes());
        raw_archive.extend_from_slice(name.as_bytes());
        raw_archive.extend_from_slice(&data);
        records.push((name, crc, offset));
    }
    let cd_offset = u32::try_from(raw_archive.len()).unwrap();
    // 65,500 bytes of comment + 46 fixed + 12 name = 65,558 > 65,536 (WINDOW).
    let long_comment = vec![b'x'; 65_500];
    for (name, crc, offset) in &records {
        let name_len = u16::try_from(name.len()).unwrap();
        raw_archive.extend_from_slice(b"PK\x01\x02");
        raw_archive.extend_from_slice(&45_u16.to_le_bytes());
        raw_archive.extend_from_slice(&20_u16.to_le_bytes());
        raw_archive.extend_from_slice(&(1_u16 << 11).to_le_bytes());
        raw_archive.extend_from_slice(&0_u16.to_le_bytes());
        raw_archive.extend_from_slice(&0_u32.to_le_bytes());
        raw_archive.extend_from_slice(&crc.to_le_bytes());
        raw_archive.extend_from_slice(&4_u32.to_le_bytes());
        raw_archive.extend_from_slice(&4_u32.to_le_bytes());
        raw_archive.extend_from_slice(&name_len.to_le_bytes());
        raw_archive.extend_from_slice(&0_u16.to_le_bytes());
        raw_archive.extend_from_slice(&u16::try_from(long_comment.len()).unwrap().to_le_bytes());
        raw_archive.extend_from_slice(&0_u16.to_le_bytes());
        raw_archive.extend_from_slice(&0_u16.to_le_bytes());
        raw_archive.extend_from_slice(&0_u32.to_le_bytes());
        raw_archive.extend_from_slice(&offset.to_le_bytes());
        raw_archive.extend_from_slice(name.as_bytes());
        raw_archive.extend_from_slice(&long_comment);
    }
    let cd_size = u32::try_from(raw_archive.len()).unwrap() - cd_offset;
    assert!(u64::from(cd_size) > SMALL_DIRECTORY_BYTES);
    raw_archive.extend_from_slice(b"PK\x05\x06");
    raw_archive.extend_from_slice(&0_u16.to_le_bytes());
    raw_archive.extend_from_slice(&0_u16.to_le_bytes());
    raw_archive.extend_from_slice(&u16::try_from(count).unwrap().to_le_bytes());
    raw_archive.extend_from_slice(&u16::try_from(count).unwrap().to_le_bytes());
    raw_archive.extend_from_slice(&cd_size.to_le_bytes());
    raw_archive.extend_from_slice(&cd_offset.to_le_bytes());
    raw_archive.extend_from_slice(&0_u16.to_le_bytes());

    let dir_entry = seek_by_name(&raw_archive, b"dir-0005/", 0)
        .unwrap()
        .unwrap();
    assert_eq!(dir_entry.path(), SeekPath::Windowed);
    assert!(dir_entry.is_directory(NameEncoding::Utf8));
    assert_eq!(read_all(&dir_entry, &raw_archive), 5_u32.to_le_bytes());

    let page_entry = seek_by_name(&raw_archive, b"dir-0008.png", 0)
        .unwrap()
        .unwrap();
    assert_eq!(page_entry.path(), SeekPath::Windowed);
    assert!(!page_entry.is_directory(NameEncoding::Utf8));
    assert_eq!(read_all(&page_entry, &raw_archive), 8_u32.to_le_bytes());
}

#[test]
fn corrupt_head_signature_in_large_directory_returns_corrupt() {
    let mut bytes = numbered(8_000, |i| format!("page-{i:06}.png"));
    let location = locate_directory(bytes.as_slice()).unwrap();
    assert!(location.size > SMALL_DIRECTORY_BYTES);
    let start = usize::try_from(location.offset).unwrap();
    bytes[start..start + 4].copy_from_slice(b"XXXX");
    assert!(matches!(
        seek_by_name(&bytes, b"page-004000.png", 0),
        Err(ZipError::Corrupt(_))
    ));
}

#[test]
fn span_within_window_convergence_finds_boundary_entries_and_settles_absence() {
    // Cluster all names into two halves ("a-..." and "c-...") with one "b-..."
    // entry right at the split: interpolation guesses near the middle while
    // every probe on the left has "a-..." and on the right has "c-...",
    // narrowing `[low, high]` until `span <= WINDOW` runs the final sequence.
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    let total = 10_000_u32;
    let split = 4_321_u32;
    for i in 0..total {
        let name = if i < split {
            format!("a-{i:06}.png")
        } else if i == split {
            "b-000000.png".to_owned()
        } else {
            format!("c-{i:06}.png")
        };
        zip.add(MemberSpec::stored(name.as_bytes()), &i.to_le_bytes())
            .unwrap();
    }
    let bytes = zip.finish(b"", Zip64::Auto).unwrap().into_inner();
    assert!(locate_directory(bytes.as_slice()).unwrap().size > SMALL_DIRECTORY_BYTES);

    let found = seek_by_name(&bytes, b"b-000000.png", 0).unwrap().unwrap();
    assert_eq!(found.path(), SeekPath::Windowed);
    assert_eq!(read_all(&found, &bytes), split.to_le_bytes());

    // An absent key right beside the split also converges into `span <= WINDOW`
    // and settles via scan to `None`.
    assert!(seek_by_name(&bytes, b"b-000001.png", 0).unwrap().is_none());
}

#[test]
fn duplicates_straddling_tail_and_past_last_entry_resolve_in_order() {
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    let mut payloads = Vec::new();
    let mut next = 0_u32;
    // Place a 2,500-entry run at 9,500 (leaving 499 entries = ~31 KiB after it)
    // so the 64 KiB tail window lands inside the duplicate run itself.
    for n in 0..10_000_u32 {
        let copies = if n == 9_500 { 2_500 } else { 1 };
        for _ in 0..copies {
            let name = format!("page-{n:07}.png");
            zip.add(MemberSpec::stored(name.as_bytes()), &next.to_le_bytes())
                .unwrap();
            if n == 9_500 {
                payloads.push(next);
            }
            next += 1;
        }
    }
    let bytes = zip.finish(b"", Zip64::Auto).unwrap().into_inner();
    assert!(locate_directory(bytes.as_slice()).unwrap().size > SMALL_DIRECTORY_BYTES);

    for idx in [0_usize, 1_250, 2_499] {
        let entry = seek_by_name(&bytes, b"page-0009500.png", u32::try_from(idx).unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(entry.path(), SeekPath::Windowed, "idx {idx}");
        assert_eq!(read_all(&entry, &bytes), payloads[idx].to_le_bytes());
    }
    // Past the very last entry (`end == cd_end`).
    assert!(
        seek_by_name(&bytes, b"page-0009999.png", 1)
            .unwrap()
            .is_none()
    );
}

#[test]
fn head_tail_inversion_and_mid_directory_disorder_fall_back_to_scan() {
    // 1. Head and tail individually sorted, but head sorts after tail.
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    for i in 0..8_000_u32 {
        let name = if i < 4_000 {
            format!("m-{i:06}.png")
        } else {
            format!("a-{i:06}.png")
        };
        zip.add(MemberSpec::stored(name.as_bytes()), &i.to_le_bytes())
            .unwrap();
    }
    let bytes = zip.finish(b"", Zip64::Auto).unwrap().into_inner();
    let entry = seek_by_name(&bytes, b"a-005000.png", 0).unwrap().unwrap();
    assert_eq!(entry.path(), SeekPath::Scanned);
    assert_eq!(read_all(&entry, &bytes), 5_000_u32.to_le_bytes());

    // 2. Head and tail sorted with `low_name < tail[0].name()`, disorder only in middle.
    let mut names: Vec<String> = (0..10_000_u32)
        .map(|i| format!("page-{i:07}.png"))
        .collect();
    names.swap(5_000, 5_001);
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    for (i, name) in names.iter().enumerate() {
        zip.add(
            MemberSpec::stored(name.as_bytes()),
            &u32::try_from(i).unwrap().to_le_bytes(),
        )
        .unwrap();
    }
    let bytes = zip.finish(b"", Zip64::Auto).unwrap().into_inner();
    let entry = seek_by_name(&bytes, b"page-0005001.png", 0)
        .unwrap()
        .unwrap();
    assert_eq!(entry.path(), SeekPath::Scanned);
    assert_eq!(read_all(&entry, &bytes), 5_000_u32.to_le_bytes());
}

#[test]
fn local_header_length_mismatch_and_truncation_are_rejected_on_both_source_classes() {
    let mut bytes = numbered(7_000, |i| format!("page-{i:06}.png"));
    let ref_index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    let entry = seek_by_name(&bytes, b"page-004000.png", 0)
        .unwrap()
        .unwrap();
    assert_eq!(entry.path(), SeekPath::Windowed);

    // Mutate the local header's filename length (offset +26..+28) to disagree.
    let local = usize::try_from(ref_index.get(4_000).unwrap().entry.header_offset).unwrap();
    let mut bad_len = bytes.clone();
    bad_len[local + 26..local + 28].copy_from_slice(&3_u16.to_le_bytes());
    assert!(matches!(
        entry.locate_member(&bad_len),
        Err(ZipError::Corrupt("local and central file names differ"))
    ));
    let remote = ShapedSource::new(bad_len, Link::new(LinkProfile::SHARE_40MS_20MIB));
    assert!(matches!(
        entry.open_member(&remote),
        Err(ZipError::Corrupt("local and central file names differ"))
    ));

    // Truncate the source so `header_offset + 30 + name_len > source_len`.
    bytes.truncate(local + 32);
    assert!(matches!(
        entry.locate_member(&bytes),
        Err(ZipError::Corrupt(_))
    ));
}

#[test]
fn resync_buffer_handles_crafted_fake_chains_in_linear_time_and_rejects_implausible_records() {
    use crate::seek::{interpolate_offset, resync_buffer};

    // Build a 256 KiB buffer of ~5,500 adjacent plausible 47-byte fake CD records
    // terminated by `XXXX` so every suffix fails monotonically.
    let mut fake = Vec::with_capacity(256 * 1024);
    while fake.len() + 47 + 4 <= 256 * 1024 {
        fake.extend_from_slice(b"PK\x01\x02");
        fake.extend_from_slice(&45_u16.to_le_bytes());
        fake.extend_from_slice(&20_u16.to_le_bytes());
        fake.extend_from_slice(&0_u16.to_le_bytes());
        fake.extend_from_slice(&0_u16.to_le_bytes());
        fake.extend_from_slice(&0_u32.to_le_bytes());
        fake.extend_from_slice(&0_u32.to_le_bytes());
        fake.extend_from_slice(&0_u32.to_le_bytes());
        fake.extend_from_slice(&0_u32.to_le_bytes());
        fake.extend_from_slice(&1_u16.to_le_bytes()); // name_len = 1
        fake.extend_from_slice(&0_u16.to_le_bytes());
        fake.extend_from_slice(&0_u16.to_le_bytes());
        fake.extend_from_slice(&0_u16.to_le_bytes());
        fake.extend_from_slice(&0_u16.to_le_bytes());
        fake.extend_from_slice(&0_u32.to_le_bytes());
        fake.extend_from_slice(&0_u32.to_le_bytes()); // header_offset = 0
        fake.push(b'a');
    }
    fake.extend_from_slice(b"XXXX");
    let location = crate::DirectoryLocation {
        offset: 1000,
        size: 512 * 1024,
        entry_count: 10_000,
        zip64: false,
    };
    let cd_end = location.offset + location.size;
    let source_len = cd_end + 22;
    assert!(
        resync_buffer(&fake, location.offset + 64, location, cd_end, source_len)
            .unwrap()
            .is_none()
    );

    // TooManyEntries branch: chain reaches end cleanly with more records than entry_count.
    let small_count_loc = crate::DirectoryLocation {
        entry_count: 2,
        ..location
    };
    let clean_len = 47 * 10;
    assert!(
        resync_buffer(
            &fake[..clean_len],
            location.offset + 64,
            small_count_loc,
            location.offset + 64 + clean_len as u64,
            source_len,
        )
        .unwrap()
        .is_some()
    );

    // Implausible fixed header & raw entry rejections:
    // 1. disk != 0
    let mut bad_disk = fake[..94].to_vec();
    bad_disk[34..36].copy_from_slice(&2_u16.to_le_bytes());
    assert!(
        resync_buffer(
            &bad_disk,
            location.offset + 64,
            location,
            cd_end,
            source_len
        )
        .unwrap()
        .is_none()
    );
    // 2. stored compressed != uncompressed (truncated trailing record exercises plausible_fixed_header)
    let mut bad_stored = fake[..94].to_vec();
    bad_stored[47 + 20..47 + 24].copy_from_slice(&5_u32.to_le_bytes());
    bad_stored[47 + 28..47 + 30].copy_from_slice(&100_u16.to_le_bytes());
    assert!(
        resync_buffer(
            &bad_stored,
            location.offset + 64,
            location,
            cd_end,
            source_len
        )
        .unwrap()
        .is_none()
    );
    // 3. local header overlapping central directory
    let mut overlap = fake[..94].to_vec();
    overlap[42..46].copy_from_slice(&1000_u32.to_le_bytes());
    assert!(
        resync_buffer(&overlap, location.offset + 64, location, cd_end, source_len)
            .unwrap()
            .is_none()
    );
    // 4. local header past source_len
    let mut past_eof = fake[..94].to_vec();
    past_eof[42..46].copy_from_slice(&u32::try_from(source_len).unwrap().to_le_bytes());
    assert!(
        resync_buffer(
            &past_eof,
            location.offset + 64,
            location,
            cd_end,
            source_len
        )
        .unwrap()
        .is_none()
    );
    // 5. short buffer < MIN_ENTRY_LEN
    assert!(
        resync_buffer(
            &fake[..10],
            location.offset + 64,
            location,
            cd_end,
            source_len
        )
        .unwrap()
        .is_none()
    );

    // Converging fan-in DAG: 2,800 headers in [0, 128 KiB) all jump to offset
    // 128 KiB, where a chain of ~2,800 adjacent headers ends in `XXXX`. Checking
    // `dead[cursor]` inside `validate_chain_from` keeps this O(buf.len()).
    let mid_off = 128 * 1024_usize;
    let mut fanin = vec![0_u8; 256 * 1024];
    let mut off = 0_usize;
    while off + 46 <= mid_off {
        let jump = mid_off - off - 46;
        let extra = jump.min(u16::MAX as usize);
        let comment = jump - extra;
        if comment <= u16::MAX as usize {
            fanin[off..off + 4].copy_from_slice(b"PK\x01\x02");
            fanin[off + 4..off + 6].copy_from_slice(&45_u16.to_le_bytes());
            fanin[off + 6..off + 8].copy_from_slice(&20_u16.to_le_bytes());
            fanin[off + 30..off + 32].copy_from_slice(&u16::try_from(extra).unwrap().to_le_bytes());
            fanin[off + 32..off + 34]
                .copy_from_slice(&u16::try_from(comment).unwrap().to_le_bytes());
        }
        off += 46;
    }
    let mut tail_off = mid_off;
    while tail_off + 46 + 4 <= fanin.len() {
        fanin[tail_off..tail_off + 4].copy_from_slice(b"PK\x01\x02");
        fanin[tail_off + 4..tail_off + 6].copy_from_slice(&45_u16.to_le_bytes());
        fanin[tail_off + 6..tail_off + 8].copy_from_slice(&20_u16.to_le_bytes());
        tail_off += 46;
    }
    fanin[tail_off..tail_off + 4].copy_from_slice(b"XXXX");
    assert!(
        resync_buffer(&fanin, location.offset + 64, location, cd_end, source_len)
            .unwrap()
            .is_none()
    );
    // Same fan-in DAG ending cleanly at `cd_end` with `entry_count` equal to
    // the exact suffix length (2,849) exercises O(1) TooManyEntries memoization
    // before resolving on the clean suffix at `mid_off`.
    let suffix_count = (tail_off - mid_off) / 46;
    let fanin_loc = crate::DirectoryLocation {
        entry_count: suffix_count as u64,
        ..location
    };
    let clean_fanin_end = location.offset + 64 + tail_off as u64;
    let clean_fanin = resync_buffer(
        &fanin[..tail_off],
        location.offset + 64,
        fanin_loc,
        clean_fanin_end,
        clean_fanin_end + 22,
    )
    .unwrap()
    .unwrap();
    assert_eq!(clean_fanin.len(), suffix_count);

    // `parse_from_directory_start` trailing extra entry rejection and <4-byte
    // partial-signature boundary fallback.
    let trailing_loc = crate::DirectoryLocation {
        entry_count: 1,
        ..location
    };
    assert!(matches!(
        resync_buffer(
            &fake[..94],
            location.offset,
            trailing_loc,
            cd_end,
            source_len
        ),
        Err(ZipError::Corrupt(_))
    ));
    // When `entry_count` ends 2 bytes before the head buffer's end and those 2
    // bytes match `b"PK"`, `parse_from_directory_start` yields `Ok(None)` so
    // `seek_by_name` falls back to `EntryIter` to check the trailing entry.
    assert!(
        resync_buffer(
            &fake[..49],
            location.offset,
            trailing_loc,
            cd_end,
            source_len
        )
        .unwrap()
        .is_none()
    );

    // `interpolate_offset` edge cases: huge span (>= 1 << 40) and out-of-range target bisect.
    assert_eq!(interpolate_offset(0, 1 << 41, b"a", b"z", b"m"), 1 << 40);
    assert_eq!(interpolate_offset(100, 300, b"m", b"z", b"a"), 200);
    // Non-digit base-256 interpolation.
    let mid = interpolate_offset(0, 1000, b"aaa", b"zzz", b"mmm");
    assert!(mid > 400 && mid < 600, "mid={mid}");
}
