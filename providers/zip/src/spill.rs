//! Disk-backed storage for directory rows and name orders that outgrow the
//! resident budget.
//!
//! Rows, names, sort runs and sorted ordinals are written once, in sequence,
//! to private temporary files in a directory the caller names (created
//! `0600` and unlinked, so they vanish with the last handle), synced, then
//! read back through read-only mappings. The directory should be on a disk:
//! a file on tmpfs stays in memory however few of its pages are mapped. A
//! mapping keeps a borrowed name valid for as long as the index lives, which
//! is what [`crate::EntryView`] promises. [`Paged`] bounds how much of the
//! mapping stays resident: it counts the distinct windows read since the last
//! trim and, before one more would exceed its capacity, drops every mapped
//! page. The pages are clean copies of the file, so a dropped page is read
//! back on its next access, even through a name borrowed before the trim.
//!
//! The bound is exact on Linux, where `MADV_DONTNEED` unmaps the pages and
//! windows are aligned to virtual addresses, so the kernel's 64 KiB
//! fault-around never maps a page outside a counted window (a tmpfs mounted
//! with `huge=always` can still map 2 MiB at once). On macOS the advice only
//! deactivates the pages, and Windows has no equivalent: there the clean
//! pages are left to the system's working-set trimming. A page re-read
//! through a name borrowed across a trim, or by a concurrent reader between
//! counting and reading, is resident but uncounted until the next trim.

use std::cmp::Ordering;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::mem::size_of;
use std::ops::Range;
use std::path::Path;
use std::sync::Mutex;

use memmap2::Mmap;

use crate::directory::RawEntry;
use crate::error::ZipError;

/// Bytes of one spilled row: name start, header offset, both sizes, CRC, DOS
/// time, name length, method and flags.
pub(crate) const SPILL_ROW: usize =
    size_of::<u64>() * 4 + size_of::<u32>() * 2 + size_of::<u16>() * 3;

/// The unit a [`Paged`] mapping counts and trims. It is a multiple of every
/// supported page size (16 KiB on Apple silicon) and of Linux's 64 KiB
/// fault-around block. Windows are aligned to virtual addresses, where
/// fault-around aligns too, so a fault in one window never maps its neighbour.
pub(crate) const WINDOW: usize = 64 << 10;

/// Fewest windows a cache holds: one access reads a row and a name, and
/// either may straddle a window boundary.
pub(crate) const MIN_WINDOWS: usize = 4;

/// The most a spilled index or order keeps resident, whatever its budget.
const CACHE_CEILING: usize = 8 << 20;

/// Buffer of each temporary-file writer.
const WRITE_BUFFER: usize = 64 << 10;

/// Header of a sort-run record: ordinal, flags and name length.
const RUN_HEADER: usize = size_of::<u32>() + size_of::<u16>() * 2;

/// In-memory bookkeeping per buffered sort key: arena start, ordinal, flags, name length.
const KEY_SLOT: usize = size_of::<Slot>();

/// Page-cache bytes for a structure allowed `budget` resident bytes: a
/// quarter of the budget up to [`CACHE_CEILING`], in whole windows.
pub(crate) fn cache_bytes(budget: usize) -> usize {
    ((budget / 4).min(CACHE_CEILING) / WINDOW).max(MIN_WINDOWS) * WINDOW
}

/// Refuses, before anything is written, a budget that cannot hold even the
/// smallest page cache.
pub(crate) fn check_cache_fits(budget: usize) -> Result<(), ZipError> {
    if cache_bytes(budget) >= budget {
        return Err(ZipError::LimitExceeded(format!(
            "a paged index needs more than the {budget}-byte index budget"
        )));
    }
    Ok(())
}

fn spill_io(error: io::Error) -> ZipError {
    ZipError::Io(error)
}

fn writer(dir: &Path) -> Result<BufWriter<File>, ZipError> {
    // `tempfile_in()` opens an unnamed file (O_TMPFILE, or unlinked at once),
    // deleted when the last handle closes.
    let file = tempfile::tempfile_in(dir).map_err(spill_io)?;
    // O_TMPFILE applies the umask to 0o666, and the file can still be linked
    // back into the tree; it holds nothing before this narrows it.
    #[cfg(unix)]
    file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))
        .map_err(spill_io)?;
    Ok(BufWriter::with_capacity(WRITE_BUFFER, file))
}

/// One finished temporary file, mapped read-only.
struct Region {
    /// `None` for an empty file, which cannot be mapped.
    map: Option<Mmap>,
    #[cfg(test)]
    mode: u32,
}

impl Region {
    fn seal(writer: BufWriter<File>) -> Result<Self, ZipError> {
        let file = writer
            .into_inner()
            .map_err(|error| spill_io(error.into_error()))?;
        #[cfg(all(test, unix))]
        let mode = std::os::unix::fs::PermissionsExt::mode(
            &file.metadata().map_err(spill_io)?.permissions(),
        );
        #[cfg(all(test, not(unix)))]
        let mode = 0;
        // A write that fails later, on writeback, would fault as SIGBUS when
        // a trimmed page is read back; syncing reports it here instead.
        file.sync_data().map_err(spill_io)?;
        let map = if file.metadata().map_err(spill_io)?.len() == 0 {
            None
        } else {
            // SAFETY: the file is unnamed and only this process holds it, so
            // nothing resizes or rewrites it while it is mapped.
            Some(unsafe { Mmap::map(&file) }.map_err(spill_io)?)
        };
        Ok(Self {
            map,
            #[cfg(test)]
            mode,
        })
    }

    fn bytes(&self) -> &[u8] {
        self.map.as_deref().unwrap_or_default()
    }

    /// Bytes from the window boundary below the mapping to its start.
    fn lead(&self) -> usize {
        self.bytes().as_ptr() as usize % WINDOW
    }

    fn windows(&self) -> usize {
        (self.lead() + self.bytes().len()).div_ceil(WINDOW)
    }

    fn trim(&self) {
        #[cfg(unix)]
        if let Some(map) = &self.map {
            // SAFETY: DONTNEED on a read-only shared file mapping only drops
            // page-table entries; the next read faults the same file contents
            // back. It cannot fail on a live, unlocked mapping of our own, and
            // a failure would only leave clean pages for the kernel to reclaim.
            let _ = unsafe { map.unchecked_advise(memmap2::UncheckedAdvice::DontNeed) };
        }
    }
}

/// The windows read since the last trim.
struct Touched {
    bits: Vec<u64>,
    count: usize,
    trims: u64,
}

/// Read-only mappings of `N` files behind one bounded page cache.
pub(crate) struct Paged<const N: usize> {
    regions: [Region; N],
    /// Index of each region's first window in `touched.bits`.
    bases: [usize; N],
    /// Each mapping's offset into its first window.
    leads: [usize; N],
    /// Windows that may be resident at once.
    capacity: usize,
    touched: Mutex<Touched>,
}

impl<const N: usize> Paged<N> {
    fn new(regions: [Region; N], cache: usize) -> Self {
        let mut bases = [0; N];
        let mut windows = 0;
        for (base, region) in bases.iter_mut().zip(&regions) {
            *base = windows;
            windows += region.windows();
        }
        let leads = std::array::from_fn(|region| regions[region].lead());
        Self {
            regions,
            bases,
            leads,
            capacity: (cache / WINDOW).max(MIN_WINDOWS),
            touched: Mutex::new(Touched {
                bits: vec![0; windows.div_ceil(64)],
                count: 0,
                trims: 0,
            }),
        }
    }

    /// Bytes `range` of region `region`, counted against the cache first.
    fn read(&self, region: usize, range: Range<usize>) -> &[u8] {
        if !range.is_empty() {
            self.touch(region, range.start, range.end);
        }
        &self.regions[region].bytes()[range]
    }

    fn touch(&self, region: usize, start: usize, end: usize) {
        let lead = self.leads[region];
        let first = self.bases[region] + (lead + start) / WINDOW;
        let last = self.bases[region] + (lead + end - 1) / WINDOW;
        let is_set = |bits: &[u64], window: usize| bits[window / 64] & (1 << (window % 64)) != 0;
        let mut touched = self.touched.lock().expect("page cache lock poisoned");
        let mut new = (first..=last)
            .filter(|&window| !is_set(&touched.bits, window))
            .count();
        if new == 0 {
            return;
        }
        // The whole range is counted before it is read, so one access never
        // leaves part of itself resident but uncounted.
        if touched.count + new > self.capacity {
            for region in &self.regions {
                region.trim();
            }
            touched.bits.fill(0);
            touched.count = 0;
            touched.trims += 1;
            new = last - first + 1;
        }
        for window in first..=last {
            touched.bits[window / 64] |= 1 << (window % 64);
        }
        touched.count += new;
    }

    fn len(&self, region: usize) -> usize {
        self.regions[region].bytes().len()
    }

    /// Heap bytes plus the most mapped bytes the cache lets stay resident.
    pub(crate) fn resident_bytes(&self) -> usize {
        let bits = self
            .touched
            .lock()
            .expect("page cache lock poisoned")
            .bits
            .capacity();
        size_of::<Self>() + bits * size_of::<u64>() + self.capacity * WINDOW
    }

    #[cfg(test)]
    pub(crate) fn trims(&self) -> u64 {
        self.touched.lock().expect("page cache lock poisoned").trims
    }

    #[cfg(test)]
    pub(crate) fn resident_windows(&self) -> usize {
        self.touched.lock().expect("page cache lock poisoned").count
    }

    #[cfg(test)]
    pub(crate) fn modes(&self) -> [u32; N] {
        std::array::from_fn(|region| self.regions[region].mode)
    }
}

fn le16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
}

fn le64(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().expect("eight bytes"))
}

fn mapped(offset: u64) -> usize {
    usize::try_from(offset).expect("an offset inside a mapping fits usize")
}

/// Writes directory rows to two temporary files in archive order.
pub(crate) struct RowWriter {
    rows: BufWriter<File>,
    names: BufWriter<File>,
    names_len: u64,
    len: usize,
}

impl RowWriter {
    pub(crate) fn new(dir: &Path) -> Result<Self, ZipError> {
        Ok(Self {
            rows: writer(dir)?,
            names: writer(dir)?,
            names_len: 0,
            len: 0,
        })
    }

    pub(crate) fn push(&mut self, entry: &RawEntry<'_>) -> Result<(), ZipError> {
        if u32::try_from(self.len).is_err() {
            return Err(ZipError::LimitExceeded("more than 2^32 entries".into()));
        }
        let name_len = u16::try_from(entry.name.len())
            .map_err(|_| ZipError::Corrupt("entry name is longer than 64 KiB"))?;
        let mut row = [0_u8; SPILL_ROW];
        row[0..8].copy_from_slice(&self.names_len.to_le_bytes());
        row[8..16].copy_from_slice(&entry.header_offset.to_le_bytes());
        row[16..24].copy_from_slice(&entry.compressed_size.to_le_bytes());
        row[24..32].copy_from_slice(&entry.uncompressed_size.to_le_bytes());
        row[32..36].copy_from_slice(&entry.crc32.to_le_bytes());
        row[36..40].copy_from_slice(&entry.dos_datetime.to_le_bytes());
        row[40..42].copy_from_slice(&name_len.to_le_bytes());
        row[42..44].copy_from_slice(&entry.method.to_le_bytes());
        row[44..46].copy_from_slice(&entry.flags.to_le_bytes());
        self.rows.write_all(&row).map_err(spill_io)?;
        self.names.write_all(entry.name).map_err(spill_io)?;
        self.names_len += u64::from(name_len);
        self.len += 1;
        Ok(())
    }

    /// Maps both files behind a cache sized for `budget`.
    ///
    /// # Errors
    ///
    /// An IO error from the temporary files, or `LimitExceeded` when even
    /// the smallest cache and its bookkeeping exceed `budget`.
    pub(crate) fn finish(self, budget: usize) -> Result<SpilledRows, ZipError> {
        let paged = Paged::new(
            [Region::seal(self.rows)?, Region::seal(self.names)?],
            cache_bytes(budget),
        );
        let rows = SpilledRows {
            paged,
            len: self.len,
        };
        if rows.resident_bytes() > budget {
            return Err(ZipError::LimitExceeded(format!(
                "a paged index needs more than the {budget}-byte index budget"
            )));
        }
        Ok(rows)
    }
}

/// Directory rows in archive order, read through a bounded page cache.
pub(crate) struct SpilledRows {
    paged: Paged<2>,
    len: usize,
}

impl SpilledRows {
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn names_len(&self) -> usize {
        self.paged.len(1)
    }

    pub(crate) fn resident_bytes(&self) -> usize {
        size_of::<Self>() - size_of::<Paged<2>>() + self.paged.resident_bytes()
    }

    #[cfg(test)]
    pub(crate) fn paged(&self) -> &Paged<2> {
        &self.paged
    }

    fn row(&self, ordinal: usize) -> &[u8] {
        let start = ordinal * SPILL_ROW;
        self.paged.read(0, start..start + SPILL_ROW)
    }

    /// The name of row `ordinal`, which must be below [`Self::len`].
    pub(crate) fn name(&self, ordinal: usize) -> &[u8] {
        let row = self.row(ordinal);
        let (start, len) = (mapped(le64(row, 0)), usize::from(le16(row, 40)));
        self.paged.read(1, start..start + len)
    }

    /// Row `ordinal`, which must be below [`Self::len`].
    pub(crate) fn entry(&self, ordinal: usize) -> RawEntry<'_> {
        let row = self.row(ordinal);
        let (start, len) = (mapped(le64(row, 0)), usize::from(le16(row, 40)));
        // Every fixed field is copied out before the name is read, since
        // reading the name may trim the row's window.
        let fields = RawEntry {
            name: &[],
            header_offset: le64(row, 8),
            compressed_size: le64(row, 16),
            uncompressed_size: le64(row, 24),
            crc32: le32(row, 32),
            dos_datetime: le32(row, 36),
            method: le16(row, 42),
            flags: le16(row, 44),
        };
        RawEntry {
            name: self.paged.read(1, start..start + len),
            ..fields
        }
    }
}

/// What a name order needs from one entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NameKey<'a> {
    /// Position in the central directory.
    pub ordinal: usize,
    /// The name exactly as stored.
    pub name: &'a [u8],
    /// General-purpose flags; bit 11 declares the name UTF-8.
    pub flags: u16,
}

impl NameKey<'_> {
    /// Whether the writer declared the name UTF-8 (flag bit 11).
    pub fn name_is_utf8(&self) -> bool {
        self.flags & (1 << 11) != 0
    }
}

/// Entry ordinals in a caller's order, resident when they fit their budget
/// and otherwise read back from a temporary file through a bounded cache.
pub struct SortedOrdinals {
    storage: Sorted,
}

enum Sorted {
    Resident(Vec<u32>),
    Spilled { paged: Paged<1>, len: usize },
}

impl std::fmt::Debug for SortedOrdinals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SortedOrdinals")
            .field("len", &self.len())
            .field("spilled", &self.is_spilled())
            .field("resident_bytes", &self.resident_bytes())
            .finish()
    }
}

impl SortedOrdinals {
    /// Number of ordinals.
    pub fn len(&self) -> usize {
        match &self.storage {
            Sorted::Resident(ordinals) => ordinals.len(),
            Sorted::Spilled { len, .. } => *len,
        }
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether the ordinals live in a temporary file.
    pub fn is_spilled(&self) -> bool {
        matches!(self.storage, Sorted::Spilled { .. })
    }

    /// The ordinal at `rank`, or `None` past the end.
    pub fn get(&self, rank: usize) -> Option<usize> {
        match &self.storage {
            Sorted::Resident(ordinals) => ordinals.get(rank).map(|&ordinal| ordinal as usize),
            Sorted::Spilled { paged, len } => (rank < *len).then(|| {
                let at = rank * size_of::<u32>();
                le32(paged.read(0, at..at + size_of::<u32>()), 0) as usize
            }),
        }
    }

    /// Every ordinal in order.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = usize> + '_ {
        (0..self.len()).map(|rank| self.get(rank).expect("rank is below the length"))
    }

    /// Heap bytes, plus the mapped bytes a spilled order lets stay resident.
    pub fn resident_bytes(&self) -> usize {
        size_of::<Self>()
            + match &self.storage {
                Sorted::Resident(ordinals) => ordinals.capacity() * size_of::<u32>(),
                Sorted::Spilled { paged, .. } => paged.resident_bytes(),
            }
    }

    #[cfg(test)]
    pub(crate) fn paged(&self) -> Option<&Paged<1>> {
        match &self.storage {
            Sorted::Resident(_) => None,
            Sorted::Spilled { paged, .. } => Some(paged),
        }
    }
}

/// One buffered sort key; its name lives in the run arena.
#[derive(Clone, Copy)]
struct Slot {
    start: usize,
    ordinal: u32,
    flags: u16,
    len: u16,
}

impl Slot {
    fn key<'a>(&self, arena: &'a [u8]) -> NameKey<'a> {
        NameKey {
            ordinal: self.ordinal as usize,
            name: &arena[self.start..self.start + usize::from(self.len)],
            flags: self.flags,
        }
    }
}

/// A run of records in a run file: where it starts and how many it holds.
#[derive(Clone, Copy)]
struct Run {
    start: usize,
    count: usize,
}

/// Sorts `keys` with `compare`, stably, in about `budget` resident bytes:
/// the run buffers, page cache and writer are charged; the list of runs and
/// the merge heap, a few bytes per run, are not. `hint` bounds the keys and
/// their name bytes; runs go to temporary files in `dir`.
///
/// Keys that fit are sorted in memory. Otherwise sorted runs go to a
/// temporary file and are merged, as many at once as the page cache has
/// windows, until one pass writes the final ordinals to a file of their own.
pub(crate) fn sort_keys<'k>(
    keys: impl Iterator<Item = NameKey<'k>>,
    hint: (usize, usize),
    budget: usize,
    dir: &Path,
    mut compare: impl FnMut(NameKey<'_>, NameKey<'_>) -> Ordering,
) -> Result<SortedOrdinals, ZipError> {
    let (count, names) = hint;
    let in_memory = count
        .checked_mul(KEY_SLOT + size_of::<u32>())
        .and_then(|bytes| bytes.checked_add(names))
        .is_some_and(|bytes| bytes <= budget);
    let cache = cache_bytes(budget);
    if !in_memory && cache + WRITE_BUFFER > budget {
        return Err(ZipError::LimitExceeded(format!(
            "sorting needs more than the {budget}-byte budget"
        )));
    }
    let (slot_room, arena_room) = if in_memory {
        (count, names)
    } else {
        // Size both buffers for runs of the average name, leaving room for
        // the run writer and for one name of the longest kind.
        let per_key = KEY_SLOT + names.div_ceil(count.max(1));
        let usable = budget - WRITE_BUFFER;
        let slots = ((usable - usize::from(u16::MAX)) / per_key).max(1);
        (slots, usable - slots * KEY_SLOT)
    };
    let mut slots: Vec<Slot> = Vec::with_capacity(slot_room);
    let mut arena: Vec<u8> = Vec::with_capacity(arena_room);
    let mut runs = Vec::new();
    let mut file = None;
    let mut written = 0;
    for key in keys {
        if slots.len() == slot_room || arena.len() + key.name.len() > arena_room {
            if in_memory {
                return Err(ZipError::Corrupt("sort keys exceed their announced size"));
            }
            let out = match &mut file {
                Some(out) => out,
                None => file.insert(writer(dir)?),
            };
            runs.push(write_run(
                out,
                &mut slots,
                &mut arena,
                &mut written,
                &mut compare,
            )?);
        }
        let len = u16::try_from(key.name.len())
            .map_err(|_| ZipError::Corrupt("entry name is longer than 64 KiB"))?;
        let ordinal = u32::try_from(key.ordinal)
            .map_err(|_| ZipError::LimitExceeded("more than 2^32 entries".into()))?;
        slots.push(Slot {
            start: arena.len(),
            ordinal,
            flags: key.flags,
            len,
        });
        arena.extend_from_slice(key.name);
    }
    let Some(mut out) = file else {
        sort_slots(&mut slots, &arena, &mut compare);
        drop(arena);
        let mut ordinals = Vec::with_capacity(slots.len());
        ordinals.extend(slots.iter().map(|slot| slot.ordinal));
        return Ok(SortedOrdinals {
            storage: Sorted::Resident(ordinals),
        });
    };
    if !slots.is_empty() {
        runs.push(write_run(
            &mut out,
            &mut slots,
            &mut arena,
            &mut written,
            &mut compare,
        )?);
    }
    drop((slots, arena));
    merge_runs(out, runs, cache, dir, &mut compare)
}

/// Sorts in place without the scratch buffer a stable sort allocates. Ties
/// fall back to the ordinal, which is unique, so the result is the stable order.
fn sort_slots(
    slots: &mut [Slot],
    arena: &[u8],
    compare: &mut impl FnMut(NameKey<'_>, NameKey<'_>) -> Ordering,
) {
    slots.sort_unstable_by(|a, b| {
        compare(a.key(arena), b.key(arena)).then(a.ordinal.cmp(&b.ordinal))
    });
}

fn write_run(
    out: &mut BufWriter<File>,
    slots: &mut Vec<Slot>,
    arena: &mut Vec<u8>,
    written: &mut usize,
    compare: &mut impl FnMut(NameKey<'_>, NameKey<'_>) -> Ordering,
) -> Result<Run, ZipError> {
    sort_slots(slots, arena, compare);
    let run = Run {
        start: *written,
        count: slots.len(),
    };
    for slot in slots.iter() {
        let key = slot.key(arena);
        write_record(out, key)?;
        *written += RUN_HEADER + key.name.len();
    }
    slots.clear();
    arena.clear();
    Ok(run)
}

fn write_record(out: &mut BufWriter<File>, key: NameKey<'_>) -> Result<(), ZipError> {
    let ordinal = u32::try_from(key.ordinal).expect("run ordinals came from u32");
    let len = u16::try_from(key.name.len()).expect("run names came from u16 lengths");
    out.write_all(&ordinal.to_le_bytes()).map_err(spill_io)?;
    out.write_all(&key.flags.to_le_bytes()).map_err(spill_io)?;
    out.write_all(&len.to_le_bytes()).map_err(spill_io)?;
    out.write_all(key.name).map_err(spill_io)
}

/// A position in one run of a mapped run file.
struct Cursor {
    at: usize,
    left: usize,
}

fn record_at(runs: &Paged<1>, at: usize) -> (NameKey<'_>, usize) {
    let header = runs.read(0, at..at + RUN_HEADER);
    let (ordinal, flags, len) = (
        le32(header, 0),
        le16(header, 4),
        usize::from(le16(header, 6)),
    );
    let name = runs.read(0, at + RUN_HEADER..at + RUN_HEADER + len);
    (
        NameKey {
            ordinal: ordinal as usize,
            name,
            flags,
        },
        RUN_HEADER + len,
    )
}

/// Merges sorted runs until one pass writes the final ordinals.
fn merge_runs(
    mut out: BufWriter<File>,
    mut runs: Vec<Run>,
    cache: usize,
    dir: &Path,
    compare: &mut impl FnMut(NameKey<'_>, NameKey<'_>) -> Ordering,
) -> Result<SortedOrdinals, ZipError> {
    // Each open run reads its current window and, at a boundary, the next:
    // half the windows per run keeps the cursors from trimming each other's
    // windows on every step.
    let fan_in = (cache / WINDOW / 2).max(2);
    loop {
        out.flush().map_err(spill_io)?;
        let mapped = Paged::new([Region::seal(out)?], cache);
        let last = runs.len() <= fan_in;
        let mut next = writer(dir)?;
        let mut written = 0;
        let mut merged = Vec::new();
        let mut total = 0;
        for group in runs.chunks(fan_in) {
            let start = written;
            let count = group.iter().map(|run| run.count).sum();
            merge_group(&mapped, group, compare, |key| {
                if last {
                    let ordinal = u32::try_from(key.ordinal).expect("run ordinals came from u32");
                    next.write_all(&ordinal.to_le_bytes()).map_err(spill_io)
                } else {
                    written += RUN_HEADER + key.name.len();
                    write_record(&mut next, key)
                }
            })?;
            merged.push(Run { start, count });
            total += count;
        }
        if last {
            let paged = Paged::new([Region::seal(next)?], cache);
            return Ok(SortedOrdinals {
                storage: Sorted::Spilled { paged, len: total },
            });
        }
        runs = merged;
        out = next;
    }
}

/// Merges `group` into `emit`, breaking ties by run, which keeps the sort stable.
fn merge_group(
    runs: &Paged<1>,
    group: &[Run],
    compare: &mut impl FnMut(NameKey<'_>, NameKey<'_>) -> Ordering,
    mut emit: impl FnMut(NameKey<'_>) -> Result<(), ZipError>,
) -> Result<(), ZipError> {
    let mut cursors: Vec<Cursor> = group
        .iter()
        .map(|run| Cursor {
            at: run.start,
            left: run.count,
        })
        .collect();
    let mut heap: Vec<usize> = (0..cursors.len())
        .filter(|&run| cursors[run].left > 0)
        .collect();
    let mut before = |cursors: &[Cursor], a: usize, b: usize| {
        let order = compare(
            record_at(runs, cursors[a].at).0,
            record_at(runs, cursors[b].at).0,
        );
        order.then(a.cmp(&b)) == Ordering::Less
    };
    for at in (0..heap.len() / 2).rev() {
        sift_down(&mut heap, at, |a, b| before(&cursors, a, b));
    }
    while let Some(&run) = heap.first() {
        let (key, len) = record_at(runs, cursors[run].at);
        emit(key)?;
        let cursor = &mut cursors[run];
        cursor.at += len;
        cursor.left -= 1;
        if cursor.left == 0 {
            heap.swap_remove(0);
        }
        sift_down(&mut heap, 0, |a, b| before(&cursors, a, b));
    }
    Ok(())
}

/// Restores the min-heap property below `at`.
fn sift_down(heap: &mut [usize], mut at: usize, mut before: impl FnMut(usize, usize) -> bool) {
    loop {
        let (left, right) = (2 * at + 1, 2 * at + 2);
        let mut least = at;
        if left < heap.len() && before(heap[left], heap[least]) {
            least = left;
        }
        if right < heap.len() && before(heap[right], heap[least]) {
            least = right;
        }
        if least == at {
            return;
        }
        heap.swap(at, least);
        at = least;
    }
}
