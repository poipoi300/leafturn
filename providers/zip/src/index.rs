use crate::directory::{EntryIter, RawEntry};
use crate::error::ZipError;
use crate::location::locate_directory;
use lt_source::ByteSource;
use std::mem::size_of;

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

/// Central-directory entries in dense columns, in archive order.
///
/// The ordinal of an entry is its position in the central directory. It is
/// the entry's identity: duplicate names are kept and keep distinct ordinals.
///
/// Offsets and sizes are 32-bit columns; the rare entry past 4 GiB keeps its
/// 64-bit values in a side table ordered by ordinal, so an index costs 28
/// bytes a row plus the names.
pub struct ZipIndex {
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

impl std::fmt::Debug for ZipIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ZipIndex")
            .field("entries", &self.len())
            .field("wide_entries", &self.wide.len())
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

    /// Whether the entry is a directory marker: a name ending in a separator, as NeeView decides.
    pub fn is_directory(&self) -> bool {
        matches!(self.entry.name.last(), Some(b'/' | b'\\'))
    }
}

impl ZipIndex {
    /// Reads the whole central directory of `source` into columns.
    ///
    /// The index never exceeds `budget` bytes: when the next entry would
    /// cross it the build stops with [`ZipError::LimitExceeded`], and the
    /// caller can stream the directory with [`EntryIter`] instead.
    ///
    /// # Errors
    ///
    /// Any [`ZipError`] from locating or reading the directory, or
    /// `LimitExceeded` as above.
    pub fn open<S: ByteSource + ?Sized>(source: &S, budget: usize) -> Result<Self, ZipError> {
        let location = locate_directory(source)?;
        let announced = usize::try_from(location.entry_count).unwrap_or(usize::MAX);
        if announced.saturating_mul(ROW_BYTES) > budget {
            return Err(ZipError::LimitExceeded(format!(
                "{announced} entries need more than the {budget}-byte index budget"
            )));
        }
        let mut index = Self {
            names: Vec::new(),
            name_ends: Vec::with_capacity(announced),
            header_offsets: Vec::with_capacity(announced),
            compressed_sizes: Vec::with_capacity(announced),
            uncompressed_sizes: Vec::with_capacity(announced),
            wide: Vec::new(),
            crc32s: Vec::with_capacity(announced),
            dos_datetimes: Vec::with_capacity(announced),
            methods: Vec::with_capacity(announced),
            flags: Vec::with_capacity(announced),
        };
        let mut entries = EntryIter::new(source, location)?;
        while let Some(entry) = entries.next_entry()? {
            let resident = index.names.len()
                + entry.name.len()
                + announced * ROW_BYTES
                + index.wide.len() * size_of::<Wide>();
            if resident > budget {
                return Err(ZipError::LimitExceeded(format!(
                    "names and rows need more than the {budget}-byte index budget"
                )));
            }
            index.push(&entry)?;
        }
        index.names.shrink_to_fit();
        Ok(index)
    }

    fn push(&mut self, entry: &RawEntry<'_>) -> Result<(), ZipError> {
        self.names.extend_from_slice(entry.name);
        let end = u32::try_from(self.names.len())
            .map_err(|_| ZipError::LimitExceeded("names exceed 4 GiB".into()))?;
        let ordinal = u32::try_from(self.name_ends.len())
            .map_err(|_| ZipError::LimitExceeded("more than 2^32 entries".into()))?;
        self.name_ends.push(end);
        let narrow = |value: u64| u32::try_from(value).ok().filter(|&value| value != WIDE);
        match (
            narrow(entry.header_offset),
            narrow(entry.compressed_size),
            narrow(entry.uncompressed_size),
        ) {
            (Some(offset), Some(compressed), Some(uncompressed)) => {
                self.header_offsets.push(offset);
                self.compressed_sizes.push(compressed);
                self.uncompressed_sizes.push(uncompressed);
            }
            _ => {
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

    /// Number of entries, directories included.
    pub fn len(&self) -> usize {
        self.name_ends.len()
    }

    /// Whether the archive has no entries.
    pub fn is_empty(&self) -> bool {
        self.name_ends.is_empty()
    }

    /// Heap bytes the columns hold, the figure to charge against a budget.
    pub fn resident_bytes(&self) -> usize {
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

    /// The entry at `ordinal`, or `None` past the end.
    pub fn get(&self, ordinal: usize) -> Option<EntryView<'_>> {
        (ordinal < self.len()).then(|| self.view(ordinal))
    }

    fn view(&self, ordinal: usize) -> EntryView<'_> {
        let end = self.name_ends[ordinal] as usize;
        let start = match ordinal.checked_sub(1) {
            Some(previous) => self.name_ends[previous] as usize,
            None => 0,
        };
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
                name: &self.names[start..end],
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

    /// Every entry in archive order.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = EntryView<'_>> {
        (0..self.len()).map(|ordinal| self.view(ordinal))
    }
}
