//! Spilled indexes and name orders, from a few windows to five million entries.

use crate::builder::{MemberSpec, SparseMemory, Zip64, ZipBuilder, crc32_of_zeros};
use crate::spill::{MIN_WINDOWS, SPILL_ROW, WINDOW, cache_bytes};
use crate::{DEFAULT_INDEX_BUDGET, NameKey, ZipError, ZipIndex};
use lt_source::{ByteSource, CancelToken, CancellableSource};
use std::cmp::Ordering;
use std::io::{self, Cursor, Read};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering as Atomic};
use std::time::Instant;

fn spill_dir() -> PathBuf {
    std::env::temp_dir()
}

/// `count` stored members whose names are `pad` bytes long, listed in an order
/// unrelated to their names, with every seventh name a duplicate of the one
/// before it.
fn archive(count: usize, pad: usize) -> Vec<u8> {
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    for ordinal in 0..count {
        let key = if ordinal % 7 == 6 {
            ordinal - 1
        } else {
            ordinal
        };
        let name = format!("{:0>pad$}.png", (key * 7919) % count, pad = pad);
        zip.add(MemberSpec::stored(name.as_bytes()), &ordinal.to_le_bytes())
            .unwrap();
    }
    zip.finish(b"", Zip64::Auto).unwrap().into_inner()
}

fn assert_same_entries(spilled: &ZipIndex, reference: &ZipIndex, source: &impl ByteSource) {
    assert_eq!(spilled.len(), reference.len());
    for (left, right) in spilled.iter().zip(reference.iter()) {
        assert_eq!(left, right);
    }
    for ordinal in [0, reference.len() / 2, reference.len() - 1] {
        assert_eq!(spilled.raw_name(ordinal), reference.raw_name(ordinal));
        let mut data = Vec::new();
        spilled
            .open_member(source, ordinal)
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        assert_eq!(data, ordinal.to_le_bytes());
    }
    assert_eq!(spilled.get(reference.len()), None);
    assert_eq!(spilled.raw_name(reference.len()), None);
}

#[test]
fn a_directory_that_fits_stays_resident_and_matches_the_refusing_reader() {
    let bytes = archive(300, 4);
    let paged = ZipIndex::open_paged(&bytes, DEFAULT_INDEX_BUDGET, &spill_dir()).unwrap();
    let resident = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    assert!(!paged.is_spilled() && paged.spilled_rows().is_none());
    assert_eq!(paged.resident_bytes(), resident.resident_bytes());
    assert_same_entries(&paged, &resident, &bytes);
    assert!(format!("{paged:?}").contains("spilled: false"));
}

#[test]
fn rows_that_cross_the_budget_mid_directory_move_to_disk_in_the_same_pass() {
    let bytes = archive(20_000, 8);
    let reference = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    // The rows fit, so the resident build starts; the names then overflow.
    let budget = 600 << 10;
    assert!(20_000 * 28 < budget && reference.resident_bytes() > budget);
    assert!(matches!(
        ZipIndex::open(&bytes, budget),
        Err(ZipError::LimitExceeded(_))
    ));
    let spilled = ZipIndex::open_paged(&bytes, budget, &spill_dir()).unwrap();
    assert!(spilled.is_spilled());
    assert!(spilled.resident_bytes() <= budget);
    assert_same_entries(&spilled, &reference, &bytes);
    assert!(format!("{spilled:?}").contains("spilled: true"));
}

#[test]
fn a_spilled_index_bounds_its_resident_windows_and_keeps_borrowed_names_valid() {
    let bytes = archive(20_000, 8);
    let reference = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    // Too small even for the rows: the directory goes straight to disk.
    let budget = 400 << 10;
    let spilled = ZipIndex::open_paged(&bytes, budget, &spill_dir()).unwrap();
    let rows = spilled.spilled_rows().unwrap();
    let paged = rows.paged();
    assert_eq!(rows.len(), 20_000);
    assert_eq!(cache_bytes(budget), MIN_WINDOWS * WINDOW);
    // A name borrowed before many trims still reads the same bytes after them.
    let first = spilled.raw_name(0).unwrap();
    let mut seen = 0;
    for ordinal in (0..spilled.len()).rev() {
        let view = spilled.get(ordinal).unwrap();
        assert_eq!(Some(view), reference.get(ordinal));
        assert!(paged.resident_windows() <= MIN_WINDOWS);
        seen += 1;
    }
    assert_eq!(seen, 20_000);
    assert!(paged.trims() >= (20_000 * SPILL_ROW / WINDOW / MIN_WINDOWS) as u64);
    assert_eq!(first, reference.raw_name(0).unwrap());
    // Distant lookups alternate between the ends of both files.
    for step in 0..1000 {
        let ordinal = if step % 2 == 0 { step } else { 19_999 - step };
        assert_eq!(spilled.get(ordinal), reference.get(ordinal));
        assert!(paged.resident_windows() <= MIN_WINDOWS);
    }
    #[cfg(unix)]
    assert_eq!(paged.modes().map(|mode| mode & 0o777), [0o600; 2]);
}

#[test]
fn spilled_rows_keep_64_bit_offsets_and_sizes() {
    const HOLE: u64 = (4 << 30) + 1;
    let mut zip = ZipBuilder::new(SparseMemory::default());
    for n in 0..10_000 {
        zip.add(MemberSpec::stored(format!("n{n}").as_bytes()), b"x")
            .unwrap();
    }
    for n in 0..3 {
        zip.add_hole(
            MemberSpec::stored(format!("w{n}").as_bytes()),
            HOLE,
            crc32_of_zeros(HOLE),
        )
        .unwrap();
        // Every member after the first hole starts past 4 GiB.
        zip.add(MemberSpec::stored(format!("a{n}").as_bytes()), b"y")
            .unwrap();
    }
    let memory = zip.finish(b"", Zip64::Auto).unwrap();
    let reference = ZipIndex::open(&memory, DEFAULT_INDEX_BUDGET).unwrap();
    // A budget below the smallest page cache cannot hold a spilled index.
    let refused = ZipIndex::open_paged(&memory, 200_000, &spill_dir()).unwrap_err();
    assert!(matches!(refused, ZipError::LimitExceeded(_)), "{refused}");
    let budget = cache_bytes(0) + 4096;
    assert!(reference.resident_bytes() > budget);
    let spilled = ZipIndex::open_paged(&memory, budget, &spill_dir()).unwrap();
    assert!(spilled.is_spilled());
    let last = spilled.get(10_005).unwrap().entry;
    assert!(last.header_offset > u64::from(u32::MAX));
    assert_eq!(spilled.get(10_004).unwrap().entry.uncompressed_size, HOLE);
    assert_eq!(
        spilled.iter().collect::<Vec<_>>(),
        reference.iter().collect::<Vec<_>>()
    );
}

#[test]
fn a_spilled_build_keeps_directory_validation_and_cancellation() {
    let mut bytes = archive(20_000, 8);
    // Announce one entry fewer than the directory holds.
    let end = bytes.len() - 22;
    assert_eq!(
        u16::from_le_bytes([bytes[end + 10], bytes[end + 11]]),
        20_000
    );
    for field in [end + 8, end + 10] {
        bytes[field..field + 2].copy_from_slice(&19_999_u16.to_le_bytes());
    }
    let error = ZipIndex::open_paged(&bytes, 400 << 10, &spill_dir()).unwrap_err();
    assert!(matches!(error, ZipError::Corrupt(_)), "{error}");
    let nowhere = spill_dir().join("lt-provider-zip-no-such-directory");
    let error = ZipIndex::open_paged(&bytes, 400 << 10, &nowhere).unwrap_err();
    assert!(matches!(error, ZipError::Io(_)), "{error}");

    struct CancelAfter<'a> {
        bytes: Vec<u8>,
        reads: AtomicUsize,
        token: &'a CancelToken,
    }
    impl ByteSource for CancelAfter<'_> {
        fn len(&self) -> Option<u64> {
            Some(self.bytes.len() as u64)
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
            if self.reads.fetch_add(1, Atomic::Relaxed) == 7 {
                self.token.cancel();
            }
            self.bytes.as_slice().read_at(offset, buf)
        }
    }
    let token = CancelToken::new();
    let source = CancellableSource::new(
        CancelAfter {
            bytes: archive(20_000, 8),
            reads: AtomicUsize::new(0),
            token: &token,
        },
        token.clone(),
    );
    let error = ZipIndex::open_paged(&source, 400 << 10, &spill_dir()).unwrap_err();
    assert!(matches!(error, ZipError::Cancelled), "{error}");
}

/// A stable byte-order reference: (name, ordinal) pairs sorted by name.
fn reference_order(index: &ZipIndex, keep: impl Fn(usize) -> bool, descending: bool) -> Vec<usize> {
    let mut order: Vec<_> = index
        .iter()
        .filter(|view| keep(view.ordinal))
        .map(|view| (view.entry.name.to_vec(), view.ordinal))
        .collect();
    order.sort_by(|a, b| {
        let by_name = a.0.cmp(&b.0);
        if descending {
            by_name.reverse()
        } else {
            by_name
        }
    });
    order.into_iter().map(|(_, ordinal)| ordinal).collect()
}

fn by_name(descending: bool) -> impl FnMut(NameKey<'_>, NameKey<'_>) -> Ordering {
    move |a, b| {
        let order = a.name.cmp(b.name);
        if descending { order.reverse() } else { order }
    }
}

#[test]
fn keys_that_fit_are_sorted_in_memory_and_ties_keep_archive_order() {
    let bytes = archive(2000, 6);
    let index = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    let sorted = index
        .sorted_ordinals(DEFAULT_INDEX_BUDGET, &spill_dir(), |_| true, by_name(false))
        .unwrap();
    assert!(!sorted.is_spilled() && sorted.paged().is_none());
    assert!(sorted.resident_bytes() >= 2000 * 4);
    assert_eq!(
        sorted.iter().collect::<Vec<_>>(),
        reference_order(&index, |_| true, false)
    );
    // Every seventh name repeats its predecessor; the earlier ordinal stays first.
    let six = sorted.iter().position(|ordinal| ordinal == 6).unwrap();
    assert_eq!(sorted.get(six - 1), Some(5));
    assert_eq!(sorted.get(2000), None);
    let flagged = NameKey {
        ordinal: 0,
        name: b"x",
        flags: 1 << 11,
    };
    assert!(flagged.name_is_utf8());
    assert!(format!("{sorted:?}").contains("spilled: false"));
}

#[test]
fn keys_beyond_the_budget_are_merged_from_runs_in_one_or_several_passes() {
    let bytes = archive(20_000, 96);
    let resident = ZipIndex::open(&bytes, DEFAULT_INDEX_BUDGET).unwrap();
    let spilled = ZipIndex::open_paged(&bytes, 512 << 10, &spill_dir()).unwrap();
    assert!(spilled.is_spilled());
    let smallest = cache_bytes(0) + (64 << 10);
    for (index, budget) in [
        (&resident, smallest),
        (&spilled, smallest),
        (&spilled, 2 << 20),
    ] {
        for descending in [false, true] {
            let keep = |ordinal: usize| ordinal % 3 != 1;
            let sorted = index
                .sorted_ordinals(
                    budget,
                    &spill_dir(),
                    |view| keep(view.ordinal),
                    by_name(descending),
                )
                .unwrap();
            assert!(sorted.resident_bytes() <= budget);
            let expected = reference_order(index, keep, descending);
            assert_eq!(sorted.len(), expected.len());
            assert_eq!(sorted.iter().collect::<Vec<_>>(), expected);
            assert_eq!(sorted.get(expected.len()), None);
            // The filtered keys fit one run buffer of the larger budget, so
            // only the smallest budget writes runs.
            assert_eq!(sorted.is_spilled(), budget == smallest, "{sorted:?}");
            if let Some(paged) = sorted.paged() {
                assert!(paged.resident_windows() <= budget / WINDOW);
                #[cfg(unix)]
                assert_eq!(paged.modes()[0] & 0o777, 0o600);
            }
        }
    }
    // Unfiltered, the keys need two runs of the larger budget.
    let all = spilled
        .sorted_ordinals(2 << 20, &spill_dir(), |_| true, by_name(false))
        .unwrap();
    assert!(all.is_spilled());
    assert_eq!(
        all.iter().collect::<Vec<_>>(),
        reference_order(&spilled, |_| true, false)
    );
    assert!(matches!(
        resident.sorted_ordinals(smallest - 1, &spill_dir(), |_| true, by_name(false)),
        Err(ZipError::LimitExceeded(_))
    ));
    let empty = spilled
        .sorted_ordinals(smallest, &spill_dir(), |_| false, by_name(false))
        .unwrap();
    assert!(empty.is_empty() && !empty.is_spilled());
}

/// A ZIP of `count` four-byte stored members generated on demand: nothing is
/// held or written but the bytes of the record a read touches.
///
/// Member `i` is named `p/NNNNNNNN.png` for `NNNNNNNN = (i * STRIDE + OFFSET) % count`,
/// so name order is a fixed permutation of archive order, and holds `i` as
/// four little-endian bytes.
struct Synthetic {
    count: u64,
}

const STRIDE: u64 = 2_654_437;
const OFFSET: u64 = 1_234_567;
const NAME: usize = 14;
const NAME_LEN: u16 = 14;
const LOCAL: u64 = 30 + NAME as u64 + 4;
const CENTRAL: u64 = 46 + NAME as u64;
const DOS: u32 = 0x5021_1863;

impl Synthetic {
    fn directory(&self) -> u64 {
        self.count * LOCAL
    }

    fn tail(&self) -> u64 {
        self.directory() + self.count * CENTRAL
    }

    fn label(&self, ordinal: u64) -> u64 {
        (ordinal * STRIDE + OFFSET) % self.count
    }

    /// The ordinal named `label`: the inverse of [`Self::label`].
    fn ordinal(&self, label: u64, inverse: u64) -> u64 {
        ((label + self.count - OFFSET % self.count) % self.count * inverse) % self.count
    }

    fn name(&self, ordinal: u64) -> [u8; NAME] {
        let mut name = *b"p/00000000.png";
        let mut label = self.label(ordinal);
        for digit in name[2..10].iter_mut().rev() {
            *digit = b'0' + (label % 10) as u8;
            label /= 10;
        }
        name
    }

    fn record(&self, offset: u64, out: &mut Vec<u8>) -> u64 {
        out.clear();
        let put16 = |out: &mut Vec<u8>, v: u16| out.extend_from_slice(&v.to_le_bytes());
        let put32 = |out: &mut Vec<u8>, v: u32| out.extend_from_slice(&v.to_le_bytes());
        if offset < self.directory() {
            let ordinal = offset / LOCAL;
            let data = u32::try_from(ordinal).unwrap().to_le_bytes();
            out.extend_from_slice(b"PK\x03\x04");
            put16(out, 20);
            put16(out, 0);
            put16(out, 0);
            put32(out, DOS);
            put32(out, crc32fast::hash(&data));
            put32(out, 4);
            put32(out, 4);
            put16(out, NAME_LEN);
            put16(out, 0);
            out.extend_from_slice(&self.name(ordinal));
            out.extend_from_slice(&data);
            return ordinal * LOCAL;
        }
        if offset < self.tail() {
            let ordinal = (offset - self.directory()) / CENTRAL;
            let data = u32::try_from(ordinal).unwrap().to_le_bytes();
            out.extend_from_slice(b"PK\x01\x02");
            put16(out, 45);
            put16(out, 20);
            put16(out, 0);
            put16(out, 0);
            put32(out, DOS);
            put32(out, crc32fast::hash(&data));
            put32(out, 4);
            put32(out, 4);
            put16(out, NAME_LEN);
            for _ in 0..4 {
                put16(out, 0);
            }
            put32(out, 0);
            put32(out, u32::try_from(ordinal * LOCAL).unwrap());
            out.extend_from_slice(&self.name(ordinal));
            return self.directory() + ordinal * CENTRAL;
        }
        let size = self.count * CENTRAL;
        out.extend_from_slice(b"PK\x06\x06");
        out.extend_from_slice(&44_u64.to_le_bytes());
        put16(out, 45);
        put16(out, 45);
        put32(out, 0);
        put32(out, 0);
        out.extend_from_slice(&self.count.to_le_bytes());
        out.extend_from_slice(&self.count.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&self.directory().to_le_bytes());
        out.extend_from_slice(b"PK\x06\x07");
        put32(out, 0);
        out.extend_from_slice(&self.tail().to_le_bytes());
        put32(out, 1);
        out.extend_from_slice(b"PK\x05\x06");
        put32(out, 0);
        put16(out, u16::MAX);
        put16(out, u16::MAX);
        put32(out, u32::MAX);
        put32(out, u32::MAX);
        put16(out, 0);
        self.tail()
    }
}

impl ByteSource for Synthetic {
    fn len(&self) -> Option<u64> {
        Some(self.tail() + 56 + 20 + 22)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let len = self.len().unwrap();
        let mut filled = 0;
        let mut record = Vec::with_capacity(128);
        while filled < buf.len() && offset + (filled as u64) < len {
            let at = offset + filled as u64;
            let start = self.record(at, &mut record);
            let skip = usize::try_from(at - start).unwrap();
            let take = (record.len() - skip).min(buf.len() - filled);
            buf[filled..filled + take].copy_from_slice(&record[skip..skip + take]);
            filled += take;
        }
        Ok(filled)
    }
}

fn at(ordinal: u64) -> usize {
    usize::try_from(ordinal).unwrap()
}

/// The multiplicative inverse of `value` modulo `modulus`.
fn inverse(value: u64, modulus: u64) -> u64 {
    let (mut old, mut r) = (i128::from(value), i128::from(modulus));
    let (mut s_old, mut s) = (1_i128, 0_i128);
    while r != 0 {
        let q = old / r;
        (old, r) = (r, old - q * r);
        (s_old, s) = (s, s_old - q * s);
    }
    assert_eq!(old, 1, "the stride must be coprime with the count");
    u64::try_from(s_old.rem_euclid(i128::from(modulus))).unwrap()
}

/// Peak and current resident set of this process, from `/proc`.
#[cfg(target_os = "linux")]
fn resident_kib() -> (u64, u64) {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let field = |name: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|rest| rest.trim().trim_end_matches(" kB").trim().parse().ok())
            .unwrap()
    };
    (field("VmHWM:"), field("VmRSS:"))
}

#[test]
fn five_million_entries_stay_within_the_resident_budget_in_every_order() {
    const COUNT: u64 = 5_000_000;
    let source = Synthetic { count: COUNT };
    let inverse = inverse(STRIDE, COUNT);
    #[cfg(target_os = "linux")]
    // The peak only rises past its value at the start, which a test sharing
    // the process may already have set above the current resident set.
    let baseline = {
        let (peak, now) = resident_kib();
        peak.max(now)
    };
    let started = Instant::now();

    let index = ZipIndex::open_paged(&source, DEFAULT_INDEX_BUDGET, &spill_dir()).unwrap();
    let opened = started.elapsed();
    assert!(index.is_spilled());
    assert_eq!(index.len(), 5_000_000);
    let index_bytes = index.resident_bytes();
    assert!(index_bytes <= DEFAULT_INDEX_BUDGET, "{index_bytes}");

    // Entry order, every row.
    for (ordinal, view) in index.iter().enumerate() {
        assert_eq!(view.ordinal, ordinal);
        assert_eq!(view.entry.header_offset, ordinal as u64 * LOCAL);
        assert_eq!(view.entry.name, source.name(ordinal as u64));
    }
    let traversed = started.elapsed();

    // Distant and pseudo-random lookups, and members read across the range.
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    for step in 0..20_000_u64 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let ordinal = if step % 2 == 0 {
            state % COUNT
        } else {
            COUNT - 1 - step
        };
        let view = index.get(at(ordinal)).unwrap();
        assert_eq!(view.entry.name, source.name(ordinal));
        assert_eq!(
            index.raw_name(at(ordinal)),
            Some(source.name(ordinal).as_slice())
        );
    }
    for ordinal in [0, 1, COUNT / 2, COUNT - 2, COUNT - 1] {
        let mut data = Vec::new();
        index
            .open_member(&source, at(ordinal))
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        assert_eq!(data, u32::try_from(ordinal).unwrap().to_le_bytes());
    }
    assert_eq!(index.get(at(COUNT)), None);

    // File-name order, every rank, in half of what the index leaves of the
    // budget, as the book reader sorts.
    let sort_budget = (DEFAULT_INDEX_BUDGET - index_bytes) / 2;
    let sorted = index
        .sorted_ordinals(
            sort_budget,
            &spill_dir(),
            |_| true,
            |a, b| a.name.cmp(b.name),
        )
        .unwrap();
    let sort_done = started.elapsed();
    assert!(sorted.is_spilled());
    assert_eq!(sorted.len(), 5_000_000);
    let order_bytes = sorted.resident_bytes();
    assert!(index_bytes + order_bytes <= DEFAULT_INDEX_BUDGET);
    for (rank, ordinal) in sorted.iter().enumerate() {
        assert_eq!(
            ordinal as u64,
            source.ordinal(rank as u64, inverse),
            "rank {rank}"
        );
    }
    for rank in [0, 4_999_999, 2_500_000, 17, 4_000_001] {
        let ordinal = sorted.get(rank).unwrap();
        assert_eq!(source.label(ordinal as u64), rank as u64);
    }
    let finished = started.elapsed();

    eprintln!(
        "5M entries: open {opened:?}, entry-order traversal {:?}, name sort {:?}, \
         name-order traversal {:?}; resident metadata: index {index_bytes} B, \
         name order {order_bytes} B, total {} B of {DEFAULT_INDEX_BUDGET}",
        traversed - opened,
        sort_done - traversed,
        finished - sort_done,
        index_bytes + order_bytes,
    );
    #[cfg(target_os = "linux")]
    {
        let (peak, now) = resident_kib();
        eprintln!("RSS: baseline {baseline} KiB, peak {peak} KiB, now {now} KiB");
        // Everything this test holds besides the two structures is a few
        // windows of source records, so the process's peak growth is the
        // honest bound on the metadata it kept resident at any moment. In a
        // fresh process (nextest) it measures this test alone. Sharing one,
        // an earlier test's peak no longer counts against it, though tests
        // running alongside it still can.
        assert!(
            (peak - baseline) * 1024 <= DEFAULT_INDEX_BUDGET as u64,
            "peak RSS grew by {} KiB",
            peak - baseline
        );
    }
}
