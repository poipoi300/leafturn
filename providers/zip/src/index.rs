use crate::directory::{EntryIter, RawEntry};
use crate::error::ZipError;
use crate::location::locate_directory;
use lt_source::ByteSource;
use std::mem::size_of;

/// Resident bytes an index may use unless the caller says otherwise (PLAN §4.4: 64 MiB of index, names and sort data).
pub const DEFAULT_INDEX_BUDGET: usize = 64 * 1024 * 1024;

/// Bytes each entry costs outside its name.
const ROW_BYTES: usize = size_of::<u64>() * 3 + size_of::<u32>() * 3 + size_of::<u16>() * 2;

/// Central-directory entries in dense columns, in archive order.
///
/// The ordinal of an entry is its position in the central directory. It is
/// the entry's identity: duplicate names are kept and keep distinct ordinals.
#[derive(Debug)]
pub struct ZipIndex {
    names: Vec<u8>,
    name_ends: Vec<u32>,
    header_offsets: Vec<u64>,
    compressed_sizes: Vec<u64>,
    uncompressed_sizes: Vec<u64>,
    crc32s: Vec<u32>,
    dos_datetimes: Vec<u32>,
    methods: Vec<u16>,
    flags: Vec<u16>,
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
            crc32s: Vec::with_capacity(announced),
            dos_datetimes: Vec::with_capacity(announced),
            methods: Vec::with_capacity(announced),
            flags: Vec::with_capacity(announced),
        };
        let mut entries = EntryIter::new(source, location)?;
        while let Some(entry) = entries.next_entry()? {
            let resident = index.names.len() + entry.name.len() + announced * ROW_BYTES;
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
        self.name_ends.push(end);
        self.header_offsets.push(entry.header_offset);
        self.compressed_sizes.push(entry.compressed_size);
        self.uncompressed_sizes.push(entry.uncompressed_size);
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
            + self.header_offsets.capacity() * size_of::<u64>()
            + self.compressed_sizes.capacity() * size_of::<u64>()
            + self.uncompressed_sizes.capacity() * size_of::<u64>()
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
        EntryView {
            ordinal,
            entry: RawEntry {
                name: &self.names[start..end],
                flags: self.flags[ordinal],
                method: self.methods[ordinal],
                dos_datetime: self.dos_datetimes[ordinal],
                crc32: self.crc32s[ordinal],
                compressed_size: self.compressed_sizes[ordinal],
                uncompressed_size: self.uncompressed_sizes[ordinal],
                header_offset: self.header_offsets[ordinal],
            },
        }
    }

    /// Every entry in archive order.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = EntryView<'_>> {
        (0..self.len()).map(|ordinal| self.view(ordinal))
    }
}
