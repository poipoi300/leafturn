use crate::directory::{EntryIter, RawEntry};
use crate::error::ZipError;
use crate::location::{DirectoryLocation, MIN_ENTRY_LEN, locate_directory};
use crate::name::{NameEncoding, decode_name};
use crate::spill::{NameKey, RowWriter, SortedOrdinals, SpilledRows, check_cache_fits, sort_keys};
use lt_source::ByteSource;
use std::cmp::Ordering;
use std::mem::size_of;
use std::path::Path;

/// Resident bytes an index may use unless the caller says otherwise (PLAN §4.4: 64 MiB of index, names and sort data).
pub const DEFAULT_INDEX_BUDGET: usize = 64 * 1024 * 1024;

/// Bytes each entry costs outside its name and outside the wide-value table:
/// three 32-bit offset and size columns, CRC, DOS time, name end, method and flags.
const ROW_BYTES: usize = size_of::<u32>() * 6 + size_of::<u16>() * 2;

/// Marks a row whose offset or sizes do not fit 32 bits; their true values
/// are in the wide table.
const WIDE: u32 = u32::MAX;

/// The true offset and sizes of an entry whose columns hold [`WIDE`].
#[derive(Clone, Copy, Debug)]
struct Wide {
    ordinal: u32,
    header_offset: u64,
    compressed_size: u64,
    uncompressed_size: u64,
}

/// Central-directory entries in archive order.
///
/// The ordinal of an entry is its position in the central directory. It is
/// the entry's identity: duplicate names are kept and keep distinct ordinals.
///
/// An index that fits its budget keeps dense columns in memory: offsets and
/// sizes are 32-bit columns, and the rare entry past 4 GiB keeps its 64-bit
/// values in a side table ordered by ordinal, so a row costs 28 bytes plus
/// its name. [`Self::open_paged`] spills a directory that does not fit to a
/// private temporary file and reads it back through a bounded page cache.
pub struct ZipIndex {
    storage: Storage,
}

enum Storage {
    Resident(Columns),
    Spilled(SpilledRows),
}

struct Columns {
    names: Vec<u8>,
    name_ends: Vec<u32>,
    header_offsets: Vec<u32>,
    compressed_sizes: Vec<u32>,
    uncompressed_sizes: Vec<u32>,
    wide: Vec<Wide>,
    crc32s: Vec<u32>,
    dos_datetimes: Vec<u32>,
    methods: Vec<u16>,
    flags: Vec<u16>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builder::{MemberSpec, SparseMemory, Zip64, ZipBuilder, crc32_of_zeros};

    /// An archive of `narrow` ordinary entries, then `wide` holes whose size needs the 64-bit table
    /// (ordinary entries placed after a hole would need it too, for their offsets).
    fn mixed(wide: u32, narrow: u32) -> (SparseMemory, usize) {
        const HOLE: u64 = (4 << 30) + 1;
        let mut zip = ZipBuilder::new(SparseMemory::default());
        let mut name_bytes = 0;
        for n in 0..narrow {
            let name = format!("n{n}");
            name_bytes += name.len();
            zip.add(MemberSpec::stored(name.as_bytes()), b"x").unwrap();
        }
        for n in 0..wide {
            let name = format!("w{n}");
            name_bytes += name.len();
            zip.add_hole(
                MemberSpec::stored(name.as_bytes()),
                HOLE,
                crc32_of_zeros(HOLE),
            )
            .unwrap();
        }
        (zip.finish(b"", Zip64::Auto).unwrap(), name_bytes)
    }

    #[test]
    fn the_finished_index_fits_the_smallest_budget_that_admits_it_and_that_budget_is_enough() {
        let (memory, names) = mixed(40, 100);
        let exact = names + 140 * ROW_BYTES + 40 * size_of::<Wide>();
        let index = ZipIndex::open(&memory, exact).unwrap();
        assert!(
            index.resident_bytes() <= exact,
            "{} > {exact}",
            index.resident_bytes()
        );
        let refused = ZipIndex::open(&memory, exact - 1).unwrap_err();
        assert!(matches!(refused, ZipError::LimitExceeded(_)), "{refused}");
    }

    #[test]
    fn the_wide_table_is_charged_for_the_row_about_to_be_added() {
        let (memory, names) = mixed(3, 0);
        let without_last_row = names + 3 * ROW_BYTES + 2 * size_of::<Wide>();
        let refused = ZipIndex::open(&memory, without_last_row).unwrap_err();
        assert!(matches!(refused, ZipError::LimitExceeded(_)), "{refused}");
    }
}

#[cfg(test)]
#[test]
fn a_prefix_preserves_directory_ordinals_without_charging_for_unread_rows() {
    use crate::builder::{MemberSpec, SparseMemory, Zip64, ZipBuilder};

    let mut zip = ZipBuilder::new(SparseMemory::default());
    for name in [b"p2", b"p1", b"p2"] {
        zip.add(MemberSpec::stored(name), b"x").unwrap();
    }
    let memory = zip.finish(b"", Zip64::Always).unwrap();
    let budget = 2 * (ROW_BYTES + 2);
    let (prefix, complete) = ZipIndex::open_prefix(&memory, budget, 2).unwrap();
    assert!(!complete);
    assert_eq!(prefix.raw_name(0), Some(b"p2".as_slice()));
    assert_eq!(prefix.raw_name(1), Some(b"p1".as_slice()));
    assert_eq!(prefix.raw_name(2), None);
    let (same_prefix, complete) =
        ZipIndex::open_prefix_until(&memory, budget, 1, |view| view.entry.name == b"p1").unwrap();
    assert!(!complete);
    assert_eq!(
        same_prefix.iter().collect::<Vec<_>>(),
        prefix.iter().collect::<Vec<_>>()
    );
    assert!(matches!(
        ZipIndex::open_prefix_until(&memory, budget, 3, |_| true),
        Err(ZipError::LimitExceeded(_))
    ));
    assert!(matches!(
        ZipIndex::open(&memory, budget),
        Err(ZipError::LimitExceeded(_))
    ));
    let (index, complete) = ZipIndex::open_prefix(&memory, DEFAULT_INDEX_BUDGET, 3).unwrap();
    assert!(complete);
    assert_eq!(
        prefix.iter().collect::<Vec<_>>(),
        index.iter().take(2).collect::<Vec<_>>()
    );
}

impl std::fmt::Debug for ZipIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let wide = match &self.storage {
            Storage::Resident(columns) => columns.wide.len(),
            Storage::Spilled(_) => 0,
        };
        f.debug_struct("ZipIndex")
            .field("entries", &self.len())
            .field("wide_entries", &wide)
            .field("spilled", &self.is_spilled())
            .field("resident_bytes", &self.resident_bytes())
            .finish()
    }
}

/// One row of a [`ZipIndex`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntryView<'a> {
    /// Position in the central directory.
    pub ordinal: usize,
    /// The entry as stored.
    pub entry: RawEntry<'a>,
}

impl EntryView<'_> {
    /// Whether the writer declared the name UTF-8 (flag bit 11).
    pub fn name_is_utf8(&self) -> bool {
        self.entry.flags & (1 << 11) != 0
    }

    /// Whether the member is encrypted (flag bit 0).
    pub fn is_encrypted(&self) -> bool {
        self.entry.flags & 1 != 0
    }

    /// Whether the entry is a directory marker: a decoded name ending in `/`
    /// or `\`, as NeeView decides. The decoded name matters: in Shift_JIS,
    /// Big5 and GBK the byte `0x5C` also ends many ordinary characters.
    pub fn is_directory(&self, encoding: NameEncoding) -> bool {
        matches!(self.entry.name.last(), Some(b'/' | b'\\'))
            && decode_name(self.entry.name, self.name_is_utf8(), encoding).ends_with(['/', '\\'])
    }
}

/// The offset and sizes as 32-bit columns, or `None` when one does not fit
/// (or collides with the [`WIDE`] marker) and the entry belongs in the wide table.
fn narrow_values(entry: &RawEntry<'_>) -> Option<(u32, u32, u32)> {
    let narrow = |value: u64| u32::try_from(value).ok().filter(|&value| value != WIDE);
    Some((
        narrow(entry.header_offset)?,
        narrow(entry.compressed_size)?,
        narrow(entry.uncompressed_size)?,
    ))
}

impl ZipIndex {
    /// Reads the whole central directory of `source` into columns.
    ///
    /// The finished index never exceeds `budget` bytes ([`Self::resident_bytes`]):
    /// when the next entry would cross it the build stops with
    /// [`ZipError::LimitExceeded`], and the caller can stream the directory
    /// with [`EntryIter`] instead or call [`Self::open_paged`]. Names are
    /// reserved once at their largest possible size within the budget, so
    /// they are never copied by growth; the rare table of 64-bit values may
    /// briefly hold twice its size.
    ///
    /// # Errors
    ///
    /// Any [`ZipError`] from locating or reading the directory, or
    /// `LimitExceeded` as above.
    pub fn open<S: ByteSource + ?Sized>(source: &S, budget: usize) -> Result<Self, ZipError> {
        Self::open_prefix(source, budget, usize::MAX).map(|(index, _)| index)
    }

    /// Reads the whole central directory, like [`Self::open`], but spills a
    /// directory that does not fit `budget` instead of refusing it.
    ///
    /// A directory that fits is read exactly as [`Self::open`] reads it. One
    /// that does not is written, in the same single pass over the source, to
    /// private temporary files in `spill_dir` (owner-only, unlinked, removed
    /// when the index is dropped) and read back through a page cache: a
    /// quarter of `budget`, at most 8 MiB. [`Self::resident_bytes`] stays
    /// within `budget` either way. `spill_dir` should be disk-backed: the
    /// files are about as large as the central directory, and on tmpfs they
    /// would occupy memory however little of them is mapped.
    ///
    /// # Errors
    ///
    /// Any [`ZipError`] from locating or reading the directory, an IO error
    /// from the temporary files, or `LimitExceeded` for a budget smaller
    /// than the smallest page cache.
    pub fn open_paged<S: ByteSource + ?Sized>(
        source: &S,
        budget: usize,
        spill_dir: &Path,
    ) -> Result<Self, ZipError> {
        let location = locate_directory(source)?;
        Self::read_prefix(source, location, budget, usize::MAX, Some(spill_dir))
            .map(|(index, _)| index)
    }

    /// Materializes at most `limit` leading directory rows, in archive order.
    /// The boolean reports whether the directory was consumed and validated.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::open`] for the rows read so far.
    pub fn open_prefix<S: ByteSource + ?Sized>(
        source: &S,
        budget: usize,
        limit: usize,
    ) -> Result<(Self, bool), ZipError> {
        let location = locate_directory(source)?;
        Self::read_prefix(source, location, budget, limit, None)
    }

    /// Streams directory rows through `ready` until the minimum number has
    /// been observed and the callback reports the prefix is ready. Materializes
    /// only the observed rows, or the whole directory if it ends first.
    ///
    /// # Errors
    ///
    /// Returns a directory error or a limit error if the observed rows
    /// exceed the index budget.
    pub fn open_prefix_until<S: ByteSource + ?Sized>(
        source: &S,
        budget: usize,
        minimum: usize,
        mut ready: impl FnMut(EntryView<'_>) -> bool,
    ) -> Result<(Self, bool), ZipError> {
        let location = locate_directory(source)?;
        let mut entries = EntryIter::new(source, location)?;
        let mut room = budget;
        let mut rows = 0;
        while let Some(entry) = entries.next_entry()? {
            let bytes = ROW_BYTES
                + entry.name.len()
                + usize::from(narrow_values(&entry).is_none()) * size_of::<Wide>();
            room = room
                .checked_sub(bytes)
                .ok_or_else(|| budget_error(budget))?;
            let ready = ready(EntryView {
                ordinal: rows,
                entry,
            });
            rows += 1;
            if ready && rows >= minimum {
                break;
            }
        }
        drop(entries);
        Self::read_prefix(source, location, budget, rows, None)
    }

    fn read_prefix<S: ByteSource + ?Sized>(
        source: &S,
        location: DirectoryLocation,
        budget: usize,
        limit: usize,
        spill_dir: Option<&Path>,
    ) -> Result<(Self, bool), ZipError> {
        let rows = usize::try_from(location.entry_count)
            .unwrap_or(usize::MAX)
            .min(limit);
        let complete = rows as u64 == location.entry_count;
        let mut entries = EntryIter::new(source, location)?;
        let row_bytes = rows.checked_mul(ROW_BYTES).filter(|&bytes| bytes <= budget);
        let Some(row_bytes) = row_bytes else {
            if let Some(dir) = spill_dir {
                check_cache_fits(budget)?;
                let spilled =
                    spill_rest(&mut entries, RowWriter::new(dir)?, rows, complete, budget)?;
                return Ok((Self::spilled(spilled), complete));
            }
            return Err(ZipError::LimitExceeded(format!(
                "{rows} entries need more than the {budget}-byte index budget"
            )));
        };
        // The directory cannot hold more name bytes than its size less the
        // fixed part of each entry.
        let names_bound = location
            .size
            .saturating_sub(location.entry_count.saturating_mul(MIN_ENTRY_LEN as u64));
        let names_bound = names_bound.min((rows as u64).saturating_mul(u64::from(u16::MAX)));
        let names_room = budget - row_bytes;
        let mut index = Columns {
            names: Vec::with_capacity(
                usize::try_from(names_bound).map_or(names_room, |bound| bound.min(names_room)),
            ),
            name_ends: Vec::with_capacity(rows),
            header_offsets: Vec::with_capacity(rows),
            compressed_sizes: Vec::with_capacity(rows),
            uncompressed_sizes: Vec::with_capacity(rows),
            wide: Vec::new(),
            crc32s: Vec::with_capacity(rows),
            dos_datetimes: Vec::with_capacity(rows),
            methods: Vec::with_capacity(rows),
            flags: Vec::with_capacity(rows),
        };
        for read in 0..rows {
            let entry = entries
                .next_entry()?
                .expect("the iterator has announced rows");
            let wide_after = index.wide.len() + usize::from(narrow_values(&entry).is_none());
            if index.names.len() + entry.name.len() + wide_after * size_of::<Wide>() > names_room {
                let Some(dir) = spill_dir else {
                    return Err(budget_error(budget));
                };
                check_cache_fits(budget)?;
                // Move the rows read so far to disk and carry on from here,
                // so the source is still read once.
                let mut writer = RowWriter::new(dir)?;
                for ordinal in 0..index.len() {
                    writer.push(&index.view(ordinal).entry)?;
                }
                writer.push(&entry)?;
                drop(index);
                let spilled = spill_rest(&mut entries, writer, rows - read - 1, complete, budget)?;
                return Ok((Self::spilled(spilled), complete));
            }
            index.push(&entry)?;
        }
        if complete {
            entries.next_entry()?;
        }
        index.names.shrink_to_fit();
        index.wide.shrink_to_fit();
        Ok((
            Self {
                storage: Storage::Resident(index),
            },
            complete,
        ))
    }

    fn spilled(rows: SpilledRows) -> Self {
        Self {
            storage: Storage::Spilled(rows),
        }
    }

    /// Whether the rows live in a temporary file behind a page cache.
    pub fn is_spilled(&self) -> bool {
        matches!(self.storage, Storage::Spilled(_))
    }

    /// The original name of a directory row, without looking up wide fields.
    pub fn raw_name(&self, ordinal: usize) -> Option<&[u8]> {
        match &self.storage {
            Storage::Resident(columns) => columns.raw_name(ordinal),
            Storage::Spilled(rows) => (ordinal < rows.len()).then(|| rows.name(ordinal)),
        }
    }

    /// Number of entries, directories included.
    pub fn len(&self) -> usize {
        match &self.storage {
            Storage::Resident(columns) => columns.len(),
            Storage::Spilled(rows) => rows.len(),
        }
    }

    /// Whether the archive has no entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Heap bytes the columns hold, the figure to charge against a budget.
    /// A spilled index counts its bookkeeping and the most mapped bytes its
    /// page cache lets stay resident.
    pub fn resident_bytes(&self) -> usize {
        match &self.storage {
            Storage::Resident(columns) => columns.resident_bytes(),
            Storage::Spilled(rows) => rows.resident_bytes(),
        }
    }

    /// The entry at `ordinal`, or `None` past the end.
    pub fn get(&self, ordinal: usize) -> Option<EntryView<'_>> {
        (ordinal < self.len()).then(|| self.view(ordinal))
    }

    fn view(&self, ordinal: usize) -> EntryView<'_> {
        match &self.storage {
            Storage::Resident(columns) => columns.view(ordinal),
            Storage::Spilled(rows) => EntryView {
                ordinal,
                entry: rows.entry(ordinal),
            },
        }
    }

    /// Every entry in archive order.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = EntryView<'_>> {
        (0..self.len()).map(|ordinal| self.view(ordinal))
    }

    /// The ordinals of the entries `keep` accepts, ordered by `compare`.
    ///
    /// The sort is stable: entries `compare` finds equal stay in archive
    /// order. Apart from this index it holds about `budget` resident bytes
    /// (the list of runs and the merge heap, a few bytes per run, are not
    /// charged). Keys that fit are sorted in memory; otherwise sorted runs of
    /// them are written to a private temporary file in `spill_dir` and
    /// merged, and the result is read back through a page cache. `keep` sees the entries
    /// once each, in archive order, so a spilled index reads its file in
    /// sequence.
    ///
    /// # Errors
    ///
    /// An IO error from the temporary files, or `LimitExceeded` for a budget
    /// smaller than the smallest page cache and run buffer.
    pub fn sorted_ordinals(
        &self,
        budget: usize,
        spill_dir: &Path,
        mut keep: impl FnMut(EntryView<'_>) -> bool,
        compare: impl FnMut(NameKey<'_>, NameKey<'_>) -> Ordering,
    ) -> Result<SortedOrdinals, ZipError> {
        let names = match &self.storage {
            Storage::Resident(columns) => columns.names.len(),
            Storage::Spilled(rows) => rows.names_len(),
        };
        let keys = self.iter().filter(|&view| keep(view)).map(|view| NameKey {
            ordinal: view.ordinal,
            name: view.entry.name,
            flags: view.entry.flags,
        });
        sort_keys(keys, (self.len(), names), budget, spill_dir, compare)
    }

    #[cfg(test)]
    pub(crate) fn spilled_rows(&self) -> Option<&SpilledRows> {
        match &self.storage {
            Storage::Resident(_) => None,
            Storage::Spilled(rows) => Some(rows),
        }
    }
}

/// Streams the `left` rows after those already in `writer` to disk, checks
/// the directory end when the whole directory was announced, and maps the result.
fn spill_rest<S: ByteSource + ?Sized>(
    entries: &mut EntryIter<'_, S>,
    mut writer: RowWriter,
    left: usize,
    complete: bool,
    budget: usize,
) -> Result<SpilledRows, ZipError> {
    for _ in 0..left {
        let entry = entries
            .next_entry()?
            .expect("the iterator has announced rows");
        writer.push(&entry)?;
    }
    if complete {
        entries.next_entry()?;
    }
    writer.finish(budget)
}

impl Columns {
    /// The original name of a directory row, without looking up wide fields.
    fn raw_name(&self, ordinal: usize) -> Option<&[u8]> {
        let &end = self.name_ends.get(ordinal)?;
        let start = ordinal.checked_sub(1).map_or(0, |i| self.name_ends[i]);
        Some(&self.names[start as usize..end as usize])
    }

    fn push(&mut self, entry: &RawEntry<'_>) -> Result<(), ZipError> {
        self.names.extend_from_slice(entry.name);
        let end = u32::try_from(self.names.len())
            .map_err(|_| ZipError::LimitExceeded("names exceed 4 GiB".into()))?;
        let ordinal = u32::try_from(self.name_ends.len())
            .map_err(|_| ZipError::LimitExceeded("more than 2^32 entries".into()))?;
        self.name_ends.push(end);
        match narrow_values(entry) {
            Some((offset, compressed, uncompressed)) => {
                self.header_offsets.push(offset);
                self.compressed_sizes.push(compressed);
                self.uncompressed_sizes.push(uncompressed);
            }
            None => {
                self.header_offsets.push(WIDE);
                self.compressed_sizes.push(WIDE);
                self.uncompressed_sizes.push(WIDE);
                self.wide.push(Wide {
                    ordinal,
                    header_offset: entry.header_offset,
                    compressed_size: entry.compressed_size,
                    uncompressed_size: entry.uncompressed_size,
                });
            }
        }
        self.crc32s.push(entry.crc32);
        self.dos_datetimes.push(entry.dos_datetime);
        self.methods.push(entry.method);
        self.flags.push(entry.flags);
        Ok(())
    }

    fn len(&self) -> usize {
        self.name_ends.len()
    }

    fn resident_bytes(&self) -> usize {
        self.names.capacity()
            + self.name_ends.capacity() * size_of::<u32>()
            + self.header_offsets.capacity() * size_of::<u32>()
            + self.compressed_sizes.capacity() * size_of::<u32>()
            + self.uncompressed_sizes.capacity() * size_of::<u32>()
            + self.wide.capacity() * size_of::<Wide>()
            + self.crc32s.capacity() * size_of::<u32>()
            + self.dos_datetimes.capacity() * size_of::<u32>()
            + self.methods.capacity() * size_of::<u16>()
            + self.flags.capacity() * size_of::<u16>()
    }

    fn view(&self, ordinal: usize) -> EntryView<'_> {
        let (header_offset, compressed_size, uncompressed_size) =
            if self.header_offsets[ordinal] == WIDE {
                let wanted = u32::try_from(ordinal).expect("wide rows exist only below 2^32");
                let at = self
                    .wide
                    .binary_search_by_key(&wanted, |row| row.ordinal)
                    .expect("a WIDE row has a wide-table entry");
                let row = self.wide[at];
                (
                    row.header_offset,
                    row.compressed_size,
                    row.uncompressed_size,
                )
            } else {
                (
                    u64::from(self.header_offsets[ordinal]),
                    u64::from(self.compressed_sizes[ordinal]),
                    u64::from(self.uncompressed_sizes[ordinal]),
                )
            };
        EntryView {
            ordinal,
            entry: RawEntry {
                name: self.raw_name(ordinal).expect("ordinal is within the index"),
                flags: self.flags[ordinal],
                method: self.methods[ordinal],
                dos_datetime: self.dos_datetimes[ordinal],
                crc32: self.crc32s[ordinal],
                compressed_size,
                uncompressed_size,
                header_offset,
            },
        }
    }
}

fn budget_error(budget: usize) -> ZipError {
    ZipError::LimitExceeded(format!(
        "names and rows need more than the {budget}-byte index budget"
    ))
}
