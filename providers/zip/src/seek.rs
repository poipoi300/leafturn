//! Bounded-window lookups of a named entry in a cold central directory.

use lt_source::{ByteSource, read_exact_at};

use crate::directory::{ENTRY_SIGNATURE, EntryIter, REMOTE_GROWTH, RawEntry, WINDOW, parse_entry};
use crate::error::ZipError;
use crate::location::{DirectoryLocation, EOCD_WINDOW_LEN, MIN_ENTRY_LEN, le16, locate_directory};
use crate::member::{
    LOCAL_FIXED_LEN, MemberLocation, MemberReader, REMOTE_READ, locate_raw_member,
    open_raw_member_in_blocks,
};
use crate::name::{NameEncoding, decode_name};

/// Largest central directory scanned whole rather than searched by window.
///
/// Opening a book already reads the first 64 KiB of the central directory;
/// [`EntryIter`]'s second read on a remote source is 256 KiB. Up to their sum
/// (320 KiB), finishing the whole directory costs at most one more read, no
/// more than a window search, and validates every entry.
pub const SMALL_DIRECTORY_BYTES: u64 = (WINDOW + WINDOW * REMOTE_GROWTH) as u64;

/// Expanded window size above the largest possible central-directory record
/// (`46 + 3 * 65535 = 196,651` bytes), guaranteeing at least one true record
/// boundary inside any valid directory span of this width.
const MAX_ENTRY_WINDOW: usize = 256 * 1024;

/// Minimum usable tail bytes inside [`locate_directory`]'s end-record read
/// before issuing a dedicated tail window read.
const MIN_CACHED_TAIL: u64 = 4 * 1024;

/// How far before a guessed offset a probe starts, so a good guess lands
/// inside the window rather than on its first, discarded, row.
const LEAD: u64 = WINDOW as u64 / 4;

/// How a lookup found its entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekPath {
    /// From windows read inside the directory, without the rows before them.
    Windowed,
    /// From rows read in order from the start of the directory.
    Scanned,
}

/// One central-directory entry found by [`seek_by_name`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeekEntry {
    /// Stored raw entry name bytes.
    pub name: Vec<u8>,
    /// General-purpose bit flags.
    pub flags: u16,
    /// Compression method (`0` stored, `8` deflate).
    pub method: u16,
    /// Packed MS-DOS date and time.
    pub dos_datetime: u32,
    /// Expected CRC-32 of the uncompressed member data.
    pub crc32: u32,
    /// Compressed byte count in the archive.
    pub compressed_size: u64,
    /// Uncompressed byte count after decoding.
    pub uncompressed_size: u64,
    /// Absolute byte offset of the member's local file header.
    pub header_offset: u64,
    path: SeekPath,
}

impl SeekEntry {
    fn new(path: SeekPath, raw: &RawEntry<'_>) -> Self {
        Self {
            name: raw.name.to_vec(),
            flags: raw.flags,
            method: raw.method,
            dos_datetime: raw.dos_datetime,
            crc32: raw.crc32,
            compressed_size: raw.compressed_size,
            uncompressed_size: raw.uncompressed_size,
            header_offset: raw.header_offset,
            path,
        }
    }

    /// How the lookup found this entry. A windowed entry's member is checked
    /// against its name when it is opened.
    #[must_use]
    pub const fn path(&self) -> SeekPath {
        self.path
    }

    /// Borrows this entry as a [`RawEntry`].
    #[must_use]
    pub(crate) fn as_raw(&self) -> RawEntry<'_> {
        RawEntry {
            name: &self.name,
            flags: self.flags,
            method: self.method,
            dos_datetime: self.dos_datetime,
            crc32: self.crc32,
            compressed_size: self.compressed_size,
            uncompressed_size: self.uncompressed_size,
            header_offset: self.header_offset,
        }
    }

    /// Whether general-purpose flag bit 11 declares [`Self::name`] UTF-8.
    #[must_use]
    pub const fn name_is_utf8(&self) -> bool {
        self.flags & (1 << 11) != 0
    }

    /// Whether general-purpose flag bit 0 marks the member encrypted.
    #[must_use]
    pub const fn is_encrypted(&self) -> bool {
        self.flags & 1 != 0
    }

    /// Whether the decoded entry name ends with `/` or `\`, matching
    /// [`EntryView::is_directory`](crate::EntryView::is_directory).
    #[must_use]
    pub fn is_directory(&self, encoding: NameEncoding) -> bool {
        matches!(self.name.last(), Some(b'/' | b'\\'))
            && decode_name(&self.name, self.name_is_utf8(), encoding).ends_with(['/', '\\'])
    }

    /// Validates the member's local file header and returns its data span.
    /// A [`SeekPath::Windowed`] entry's local header must carry its name.
    ///
    /// # Errors
    ///
    /// Returns [`ZipError::PasswordRequired`], [`ZipError::Unsupported`],
    /// [`ZipError::Corrupt`], [`ZipError::Truncated`], [`ZipError::Cancelled`],
    /// or [`ZipError::Io`], matching [`ZipIndex::locate_member`](crate::ZipIndex::locate_member).
    pub fn locate_member<S: ByteSource + ?Sized>(
        &self,
        source: &S,
    ) -> Result<MemberLocation, ZipError> {
        locate_raw_member(source, &self.as_raw(), self.path == SeekPath::Windowed)
    }

    /// Opens the member as a verified reader of its uncompressed bytes, using
    /// [`REMOTE_READ`] blocks on [`lt_source::SeekClass::Sequential`] sources.
    ///
    /// # Errors
    ///
    /// As [`Self::locate_member`].
    pub fn open_member<'s, S: ByteSource + ?Sized>(
        &self,
        source: &'s S,
    ) -> Result<MemberReader<'s, S>, ZipError> {
        self.open_member_in_blocks(source, REMOTE_READ)
    }

    /// Opens the member, reading [`lt_source::SeekClass::Sequential`] sources
    /// in blocks of `block` bytes starting at the local file header.
    ///
    /// # Errors
    ///
    /// As [`Self::locate_member`].
    pub fn open_member_in_blocks<'s, S: ByteSource + ?Sized>(
        &self,
        source: &'s S,
        block: usize,
    ) -> Result<MemberReader<'s, S>, ZipError> {
        open_raw_member_in_blocks(
            source,
            &self.as_raw(),
            block,
            self.path == SeekPath::Windowed,
        )
    }
}

/// Finds occurrence `duplicate` (zero-based, in directory order) of the entry
/// named `raw_name`, reading bounded windows of a byte-ordered directory when
/// the central directory exceeds [`SMALL_DIRECTORY_BYTES`] and scanning it with
/// [`EntryIter`] otherwise.
///
/// # What the windows establish, and what they assume
///
/// - The entry returned carries exactly the requested name, and opening its
///   member checks that the local header carries it too.
/// - Byte order is checked inside every window and across the bounds between
///   windows, never over rows no window read. On a directory that is sorted
///   except for rows no window saw, `duplicate` can name another copy of the
///   same name. An occurrence the windows do not find is looked up by the
///   full scan, so a `None` is exact.
/// - A window that starts inside the directory is read from the first
///   `PK\x01\x02` at which a chain of plausible records runs to the window's
///   end. A name, extra field or comment crafted to form such a chain can
///   mislead it; the member it points at is still checked against the name.
/// - The entry's ordinal in the directory is not known.
///
/// Every probe narrows the range left to search. A guess by interpolation
/// that does not halve it is followed by a bisection, so at worst a lookup
/// reads about two windows per halving of the directory: on the order of
/// `2 * log2(directory / 64 KiB)`, some twenty for the 60 MiB directory of a
/// million entries, and one or two when the names are evenly spread.
///
/// # Errors
///
/// Returns any [`ZipError`] from locating or reading the central directory.
pub fn seek_by_name<S: ByteSource + ?Sized>(
    source: &S,
    raw_name: &[u8],
    duplicate: u32,
) -> Result<Option<SeekEntry>, ZipError> {
    let location = locate_directory(source)?;
    if location.entry_count == 0 {
        return Ok(None);
    }
    // `locate_directory` already verified `source.len()` and `offset + size <= len`.
    let cd_end = location.offset + location.size;
    let source_len = source.len().unwrap_or(cd_end);
    if location.size > SMALL_DIRECTORY_BYTES {
        let search = Search {
            source,
            location,
            source_len,
            cd_end,
            name: raw_name,
        };
        if let Some(found) = search.run(duplicate)? {
            return Ok(Some(found));
        }
    }
    scan_by_name(source, location, raw_name, duplicate)
}

#[derive(Clone, Debug)]
pub(crate) struct WindowEntry {
    directory_offset: u64,
    entry_len: usize,
    raw: SeekEntry,
}

impl WindowEntry {
    fn from_raw(directory_offset: u64, entry_len: usize, raw: RawEntry<'_>) -> Self {
        Self {
            directory_offset,
            entry_len,
            raw: SeekEntry::new(SeekPath::Windowed, &raw),
        }
    }

    fn name(&self) -> &[u8] {
        &self.raw.name
    }

    fn end_offset(&self) -> u64 {
        self.directory_offset + self.entry_len as u64
    }
}

/// One lookup over a directory larger than [`SMALL_DIRECTORY_BYTES`]. Every
/// `None` it returns hands the lookup to the full scan.
struct Search<'a, S: ?Sized> {
    source: &'a S,
    location: DirectoryLocation,
    source_len: u64,
    cd_end: u64,
    name: &'a [u8],
}

impl<S: ByteSource + ?Sized> Search<'_, S> {
    fn run(&self, duplicate: u32) -> Result<Option<SeekEntry>, ZipError> {
        let Some(head) = self.window(self.location.offset, WINDOW)? else {
            return Ok(None);
        };
        if !names_in_order(&head) {
            return Ok(None);
        }
        // The head starts at the directory, so the rows before a match in it
        // are all known and its occurrences count exactly.
        if let Some(at) = head.iter().position(|entry| entry.name() >= self.name) {
            return self.occurrence(head, at, duplicate, SeekPath::Scanned);
        }
        if head.len() as u64 == self.location.entry_count {
            return Ok(None);
        }
        let head_last = head.last().expect("a window holds an entry");
        let mut low = head_last.end_offset();
        let mut low_name = head_last.name().to_vec();

        let Some(tail) = self.tail()? else {
            return Ok(None);
        };
        if tail[0].directory_offset < low || low_name.as_slice() > tail[0].name() {
            return Ok(None);
        }
        if tail[0].name() < self.name {
            // Every row from the tail's first on is known, so the first one
            // at or past the name, if any, is where its occurrences begin.
            return match tail.iter().position(|entry| entry.name() >= self.name) {
                Some(at) => self.occurrence(tail, at, duplicate, SeekPath::Windowed),
                None => Ok(None),
            };
        }
        let mut high = tail[0].directory_offset;
        let mut high_name = tail[0].name().to_vec();

        // The occurrences begin in `[low, high]`: the row ending at `low` sorts
        // before the name and the row at `high` does not.
        let mut interpolate = true;
        loop {
            let span = high - low;
            if span <= WINDOW as u64 {
                return self.finish_range(low, &low_name, high, duplicate);
            }
            let guess = if interpolate {
                interpolate_offset(low, high, &low_name, &high_name, self.name)
            } else {
                low + span / 2
            };
            // Keep half a window before `high`, so the window holds rows of
            // the range rather than only the row at `high`.
            let start = guess
                .saturating_sub(LEAD)
                .clamp(low, high - WINDOW as u64 / 2);
            let Some(mut rows) = self.window(start, WINDOW)? else {
                return Ok(None);
            };
            if start > low && rows.len() > 1 {
                // The window may begin inside a record that holds a plausible
                // chain of its own; the rows after the first are the true chain.
                rows.remove(0);
            }
            if rows
                .iter()
                .any(|entry| entry.directory_offset < high && entry.end_offset() > high)
            {
                return Ok(None);
            }
            rows.retain(|entry| entry.directory_offset >= low && entry.end_offset() <= high);
            if rows.is_empty() {
                if span <= MAX_ENTRY_WINDOW as u64 {
                    return self.finish_range(low, &low_name, high, duplicate);
                }
                if interpolate {
                    interpolate = false;
                    continue;
                }
                return Ok(None);
            }
            if !names_in_order(&rows)
                || low_name.as_slice() > rows[0].name()
                || rows.last().expect("checked").name() > high_name.as_slice()
            {
                return Ok(None);
            }
            let last = rows.last().expect("checked");
            if last.name() < self.name {
                low = last.end_offset();
                low_name = last.name().to_vec();
            } else if rows[0].name() >= self.name {
                high = rows[0].directory_offset;
                high_name = rows[0].name().to_vec();
            } else {
                let at = rows
                    .iter()
                    .position(|entry| entry.name() >= self.name)
                    .expect("the last row sorts at or past the name");
                return self.occurrence(rows, at, duplicate, SeekPath::Windowed);
            }
            // A guess that did not halve the range is followed by a bisection.
            interpolate = !interpolate || high - low <= span / 2;
        }
    }

    /// Reads the remaining small range `[low, high]` in sequence from the
    /// verified record boundary `low`, plus one trailing window so the entry
    /// at `high` is included.
    fn finish_range(
        &self,
        low: u64,
        low_name: &[u8],
        high: u64,
        duplicate: u32,
    ) -> Result<Option<SeekEntry>, ZipError> {
        let len = usize::try_from(high - low).expect("span fits finish_range") + WINDOW;
        let Some(rows) = self.window(low, len)? else {
            return Ok(None);
        };
        if rows[0].directory_offset != low || !names_in_order(&rows) || low_name > rows[0].name() {
            return Ok(None);
        }
        match rows.iter().position(|entry| entry.name() >= self.name) {
            Some(at) if rows[at].directory_offset <= high => {
                self.occurrence(rows, at, duplicate, SeekPath::Windowed)
            }
            _ => Ok(None),
        }
    }

    /// The tail of the directory: rows read back from its end, reusing the
    /// span [`locate_directory`] read for the end record when it holds enough
    /// and widening backward up to [`MAX_ENTRY_WINDOW`] for oversized trailing
    /// records or long archive comments.
    fn tail(&self) -> Result<Option<Vec<WindowEntry>>, ZipError> {
        let eocd_start = self.source_len.saturating_sub(EOCD_WINDOW_LEN);
        let mut starts = [None; 3];
        let mut count = 0;
        let mut push = |start: u64| {
            let clamped = start.max(self.location.offset);
            if count == 0 || starts[count - 1].is_none_or(|prev| clamped < prev) {
                starts[count] = Some(clamped);
                count += 1;
            }
        };
        if self.cd_end > eocd_start && self.cd_end - eocd_start >= MIN_CACHED_TAIL {
            push(eocd_start);
        }
        push(self.cd_end.saturating_sub(WINDOW as u64));
        push(self.cd_end.saturating_sub(MAX_ENTRY_WINDOW as u64));

        for start in starts.into_iter().take(count).flatten() {
            let len = usize::try_from(self.cd_end - start).unwrap_or(MAX_ENTRY_WINDOW);
            let Some(mut tail) = read_window_exact(
                self.source,
                self.location,
                self.cd_end,
                self.source_len,
                start,
                len,
            )?
            else {
                continue;
            };
            if start > self.location.offset && tail.len() > 1 {
                tail.remove(0);
            }
            if tail
                .last()
                .is_some_and(|last| last.end_offset() == self.cd_end)
            {
                return Ok(names_in_order(&tail).then_some(tail));
            }
        }
        Ok(None)
    }

    /// Counts occurrences from `rows[at]`, the first row at or past the name,
    /// reading on in sequence while the run of the name continues.
    fn occurrence(
        &self,
        mut rows: Vec<WindowEntry>,
        mut at: usize,
        duplicate: u32,
        path: SeekPath,
    ) -> Result<Option<SeekEntry>, ZipError> {
        let mut seen = 0_u32;
        loop {
            let mut end = None;
            for row in rows.drain(at..) {
                if row.name() != self.name {
                    return Ok(None);
                }
                if seen == duplicate {
                    let mut found = row.raw;
                    found.path = path;
                    return Ok(Some(found));
                }
                seen += 1;
                end = Some(row.end_offset());
            }
            let Some(end) = end.filter(|&end| end < self.cd_end) else {
                return Ok(None);
            };
            let Some(next) = self.window(end, WINDOW)? else {
                return Ok(None);
            };
            if next[0].directory_offset != end {
                return Ok(None);
            }
            rows = next;
            at = 0;
        }
    }

    fn window(&self, start: u64, len: usize) -> Result<Option<Vec<WindowEntry>>, ZipError> {
        let rows = read_synced_window(
            self.source,
            self.location,
            self.cd_end,
            self.source_len,
            start,
            len,
        )?;
        Ok(rows.filter(|rows| !rows.is_empty()))
    }
}

fn names_in_order(entries: &[WindowEntry]) -> bool {
    entries
        .windows(2)
        .all(|pair| pair[0].name() <= pair[1].name())
}

/// Guesses where `target` sits between the rows ending at `low` (named
/// `low_name`) and starting at `high` (named `high_name`), reading the names
/// past their common prefix as numbers: a position where all three hold a
/// decimal digit counts in base 10, any other in base 256, so numbered pages
/// interpolate by their numbers. A target outside the two names bisects.
pub(crate) fn interpolate_offset(
    low: u64,
    high: u64,
    low_name: &[u8],
    high_name: &[u8],
    target: &[u8],
) -> u64 {
    // Ten positions in base 256 at most fill 80 bits, and the product with a
    // span below 2^40 stays inside a u128.
    const POSITIONS: usize = 10;
    let common = low_name
        .iter()
        .zip(high_name)
        .zip(target)
        .take_while(|((a, b), c)| a == b && b == c)
        .count();
    let (mut lo, mut hi, mut tg) = (0_u128, 0_u128, 0_u128);
    for at in common..common + POSITIONS {
        let bytes = [low_name.get(at), high_name.get(at), target.get(at)];
        let digits = bytes
            .iter()
            .all(|byte| byte.is_some_and(u8::is_ascii_digit));
        let (radix, base) = if digits { (10, b'0') } else { (256, 0) };
        let value = |byte: Option<&u8>| u128::from(byte.map_or(0, |&byte| byte - base));
        lo = lo * radix + value(bytes[0]);
        hi = hi * radix + value(bytes[1]);
        tg = tg * radix + value(bytes[2]);
    }
    let span = high - low;
    if !(lo < tg && tg < hi) || span >= 1 << 40 {
        return low + span / 2;
    }
    let ahead = u128::from(span) * (tg - lo) / (hi - lo);
    low + u64::try_from(ahead).expect("the fraction of a span fits the span")
}

/// Reads `[win_start, min(win_start + win_len, cd_end))` and resynchronizes to
/// a validated chain of central-directory entries, widening once to
/// [`MAX_ENTRY_WINDOW`] if a single oversized entry spanned the smaller window.
fn read_synced_window<S: ByteSource + ?Sized>(
    source: &S,
    location: DirectoryLocation,
    cd_end: u64,
    source_len: u64,
    win_start: u64,
    win_len: usize,
) -> Result<Option<Vec<WindowEntry>>, ZipError> {
    let available = cd_end - win_start;
    for requested in [win_len, MAX_ENTRY_WINDOW] {
        let take = usize::try_from(available).map_or(requested, |avail| avail.min(requested));
        if let Some(entries) =
            read_window_exact(source, location, cd_end, source_len, win_start, take)?
        {
            return Ok(Some(entries));
        }
        if take as u64 == available || requested >= MAX_ENTRY_WINDOW {
            break;
        }
    }
    Ok(None)
}

fn read_window_exact<S: ByteSource + ?Sized>(
    source: &S,
    location: DirectoryLocation,
    cd_end: u64,
    source_len: u64,
    win_start: u64,
    len: usize,
) -> Result<Option<Vec<WindowEntry>>, ZipError> {
    let mut buf = vec![0_u8; len];
    read_exact_at(source, win_start, &mut buf)
        .map_err(|error| ZipError::from_io(error, "central directory"))?;
    resync_buffer(&buf, win_start, location, cd_end, source_len)
}

/// Finds the first offset in `buf` that begins a valid chain of central
/// directory headers running cleanly to the end of `buf` (or `cd_end`), in
/// linear time over `buf.len()`.
pub(crate) fn resync_buffer(
    buf: &[u8],
    win_start: u64,
    location: DirectoryLocation,
    cd_end: u64,
    source_len: u64,
) -> Result<Option<Vec<WindowEntry>>, ZipError> {
    if win_start == location.offset {
        return parse_from_directory_start(buf, win_start, location, cd_end);
    }

    if buf.len() < MIN_ENTRY_LEN {
        return Ok(None);
    }

    const UNKNOWN: u32 = 0;
    const DEAD: u32 = u32::MAX;

    let mut memo = vec![UNKNOWN; buf.len()];
    let mut spans = Vec::new();
    for pos in 0..=buf.len() - MIN_ENTRY_LEN {
        if memo[pos] == DEAD || buf[pos..pos + 4] != ENTRY_SIGNATURE {
            continue;
        }
        spans.clear();
        match validate_chain_from(
            buf, pos, win_start, location, cd_end, source_len, &memo, &mut spans,
        ) {
            ChainOutcome::Valid => {
                let mut entries = Vec::with_capacity(spans.len());
                for &(cursor, total) in &spans {
                    let header = &buf[cursor..cursor + MIN_ENTRY_LEN];
                    let name_len = usize::from(le16(header, 28));
                    let extra_len = usize::from(le16(header, 30));
                    let raw = parse_entry(&buf[cursor..cursor + total], name_len, extra_len)?;
                    entries.push(WindowEntry::from_raw(win_start + cursor as u64, total, raw));
                }
                return Ok(Some(entries));
            }
            ChainOutcome::MonotonicFail => {
                memo[pos] = DEAD;
                for &(cursor, _) in &spans {
                    memo[cursor] = DEAD;
                }
            }
            ChainOutcome::TooManyEntries { suffix_len } => {
                // Record exact suffix lengths for offsets in this chain: any
                // prefix exceeding `entry_count` is dead, and valid-length
                // suffixes let future fan-in chains reject in O(1).
                let total_len = spans.len() + suffix_len;
                memo[pos] = DEAD;
                for (idx, &(cursor, _)) in spans.iter().enumerate() {
                    let rem = total_len - idx;
                    memo[cursor] = if rem as u64 > location.entry_count {
                        DEAD
                    } else {
                        u32::try_from(rem).unwrap_or(DEAD)
                    };
                }
            }
        }
    }
    Ok(None)
}

fn parse_from_directory_start(
    buf: &[u8],
    win_start: u64,
    location: DirectoryLocation,
    cd_end: u64,
) -> Result<Option<Vec<WindowEntry>>, ZipError> {
    let mut entries = Vec::new();
    let mut cursor = 0;
    while (entries.len() as u64) < location.entry_count {
        let abs_cursor = win_start + cursor as u64;
        let rem_buf = buf.len() - cursor;
        if rem_buf < MIN_ENTRY_LEN {
            if rem_buf >= 4 && buf[cursor..cursor + 4] != ENTRY_SIGNATURE {
                return Err(ZipError::Corrupt(
                    "central directory entry signature missing",
                ));
            }
            return Ok((!entries.is_empty()).then_some(entries));
        }
        let header = &buf[cursor..cursor + MIN_ENTRY_LEN];
        if header[..4] != ENTRY_SIGNATURE {
            return Err(ZipError::Corrupt(
                "central directory entry signature missing",
            ));
        }
        let name_len = usize::from(le16(header, 28));
        let extra_len = usize::from(le16(header, 30));
        let comment_len = usize::from(le16(header, 32));
        let total = MIN_ENTRY_LEN + name_len + extra_len + comment_len;
        if total as u64 > cd_end - abs_cursor {
            return Err(ZipError::Corrupt(
                "central directory entry runs past the end of the directory",
            ));
        }
        if cursor + total > buf.len() {
            return Ok((!entries.is_empty()).then_some(entries));
        }
        let raw = parse_entry(&buf[cursor..cursor + total], name_len, extra_len)?;
        entries.push(WindowEntry::from_raw(abs_cursor, total, raw));
        cursor += total;
    }
    let unread = buf.len() - cursor;
    if unread >= ENTRY_SIGNATURE.len()
        && buf[cursor..cursor + ENTRY_SIGNATURE.len()] == ENTRY_SIGNATURE
    {
        return Err(ZipError::Corrupt(
            "directory holds more entries than the end record announces",
        ));
    }
    if unread < ENTRY_SIGNATURE.len()
        && cd_end - (win_start + cursor as u64) >= ENTRY_SIGNATURE.len() as u64
        && buf[cursor..] == ENTRY_SIGNATURE[..unread]
    {
        return Ok(None);
    }
    Ok(Some(entries))
}

enum ChainOutcome {
    Valid,
    MonotonicFail,
    TooManyEntries { suffix_len: usize },
}

#[allow(clippy::too_many_arguments)]
fn validate_chain_from(
    buf: &[u8],
    start_pos: usize,
    win_start: u64,
    location: DirectoryLocation,
    cd_end: u64,
    source_len: u64,
    memo: &[u32],
    spans: &mut Vec<(usize, usize)>,
) -> ChainOutcome {
    let mut cursor = start_pos;
    let mut verified_transitions = 0_usize;

    let min_complete = if win_start + buf.len() as u64 == cd_end || buf.len() >= MAX_ENTRY_WINDOW {
        1
    } else {
        2
    };

    loop {
        let abs_cursor = win_start + cursor as u64;
        if abs_cursor == cd_end {
            if spans.is_empty() || (verified_transitions == 0 && buf.len() < MAX_ENTRY_WINDOW) {
                return ChainOutcome::MonotonicFail;
            }
            if spans.len() as u64 > location.entry_count {
                return ChainOutcome::TooManyEntries { suffix_len: 0 };
            }
            return ChainOutcome::Valid;
        }
        let rem_cd = cd_end - abs_cursor;
        if rem_cd < MIN_ENTRY_LEN as u64 {
            return ChainOutcome::MonotonicFail;
        }
        let rem_buf = buf.len() - cursor;
        if rem_buf < MIN_ENTRY_LEN {
            if rem_buf >= 4 {
                if buf[cursor..cursor + 4] != ENTRY_SIGNATURE {
                    return ChainOutcome::MonotonicFail;
                }
                verified_transitions += 1;
            }
            if spans.len() < min_complete || verified_transitions == 0 {
                return ChainOutcome::MonotonicFail;
            }
            if spans.len() as u64 > location.entry_count {
                return ChainOutcome::TooManyEntries { suffix_len: 0 };
            }
            return ChainOutcome::Valid;
        }
        match memo[cursor] {
            0 => {}
            u32::MAX => return ChainOutcome::MonotonicFail,
            known => {
                if (spans.len() + known as usize) as u64 > location.entry_count {
                    return ChainOutcome::TooManyEntries {
                        suffix_len: known as usize,
                    };
                }
            }
        }

        let header = &buf[cursor..cursor + MIN_ENTRY_LEN];
        if header[..4] != ENTRY_SIGNATURE {
            return ChainOutcome::MonotonicFail;
        }
        let name_len = usize::from(le16(header, 28));
        let extra_len = usize::from(le16(header, 30));
        let comment_len = usize::from(le16(header, 32));
        let total = MIN_ENTRY_LEN + name_len + extra_len + comment_len;
        if total as u64 > rem_cd {
            return ChainOutcome::MonotonicFail;
        }
        let disk = le16(header, 34);
        if disk != 0 && disk != u16::MAX {
            return ChainOutcome::MonotonicFail;
        }

        if cursor + total > buf.len() {
            if cursor + MIN_ENTRY_LEN + name_len + extra_len <= buf.len() {
                let partial = &buf[cursor..cursor + MIN_ENTRY_LEN + name_len + extra_len];
                let Ok(raw) = parse_entry(partial, name_len, extra_len) else {
                    return ChainOutcome::MonotonicFail;
                };
                if !plausible_raw(&raw, location, cd_end, source_len) {
                    return ChainOutcome::MonotonicFail;
                }
            } else if !plausible_fixed_header(header, name_len, location, cd_end, source_len) {
                return ChainOutcome::MonotonicFail;
            }
            if !spans.is_empty() {
                verified_transitions += 1;
            }
            if spans.len() < min_complete || verified_transitions == 0 {
                return ChainOutcome::MonotonicFail;
            }
            if spans.len() as u64 > location.entry_count {
                return ChainOutcome::TooManyEntries { suffix_len: 0 };
            }
            return ChainOutcome::Valid;
        }

        let Ok(raw) = parse_entry(&buf[cursor..cursor + total], name_len, extra_len) else {
            return ChainOutcome::MonotonicFail;
        };
        if !plausible_raw(&raw, location, cd_end, source_len) {
            return ChainOutcome::MonotonicFail;
        }
        if !spans.is_empty() {
            verified_transitions += 1;
        }
        spans.push((cursor, total));
        cursor += total;
    }
}

fn plausible_fixed_header(
    header: &[u8],
    name_len: usize,
    location: DirectoryLocation,
    cd_end: u64,
    source_len: u64,
) -> bool {
    let method = le16(header, 10);
    let compressed = crate::location::le32(header, 20);
    let uncompressed = crate::location::le32(header, 24);
    if method == 0
        && compressed != u32::MAX
        && uncompressed != u32::MAX
        && compressed != uncompressed
    {
        return false;
    }
    let offset32 = crate::location::le32(header, 42);
    offset32 == u32::MAX
        || plausible_local_span(u64::from(offset32), name_len, location, cd_end, source_len)
}

fn plausible_raw(
    raw: &RawEntry<'_>,
    location: DirectoryLocation,
    cd_end: u64,
    source_len: u64,
) -> bool {
    !(raw.method == 0 && raw.compressed_size != raw.uncompressed_size)
        && plausible_local_span(
            raw.header_offset,
            raw.name.len(),
            location,
            cd_end,
            source_len,
        )
}

fn plausible_local_span(
    header_offset: u64,
    name_len: usize,
    location: DirectoryLocation,
    cd_end: u64,
    source_len: u64,
) -> bool {
    let Some(local_min_end) = header_offset.checked_add(LOCAL_FIXED_LEN as u64 + name_len as u64)
    else {
        return false;
    };
    local_min_end <= source_len && (local_min_end <= location.offset || header_offset >= cd_end)
}

fn scan_by_name<S: ByteSource + ?Sized>(
    source: &S,
    location: DirectoryLocation,
    raw_name: &[u8],
    duplicate: u32,
) -> Result<Option<SeekEntry>, ZipError> {
    let mut entries = EntryIter::new(source, location)?;
    let mut seen = 0_u32;
    let mut found = None;

    while let Some(raw) = entries.next_entry()? {
        if raw.name == raw_name {
            if seen == duplicate {
                found = Some(SeekEntry::new(SeekPath::Scanned, &raw));
                // Keep stepping after the last announced entry so `next_entry()`
                // runs `check_directory_end()` and rejects trailing records.
                if entries.remaining() > 0 {
                    return Ok(found);
                }
            }
            seen = seen.saturating_add(1);
        }
    }
    Ok(found)
}
