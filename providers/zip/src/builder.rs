//! A raw ZIP writer for fixtures and tests.
//!
//! Unlike general-purpose writers it writes whatever it is told: duplicate
//! names, names in any encoding, forced ZIP64 records, data descriptors, and
//! stored members whose bytes are a hole in a sparse file. It is not a
//! provider feature and exists only behind the `builder` feature.

use crc32fast::Hasher;
use flate2::Compression;
use flate2::write::DeflateEncoder;
use std::collections::BTreeMap;
use std::io::{self, Seek, SeekFrom, Write};

const ZIP32_LIMIT: u64 = u32::MAX as u64;

/// How a member is stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Storage {
    /// Method 0.
    Stored,
    /// Method 8.
    Deflated,
}

/// Whether a record uses ZIP64 extra fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zip64 {
    /// Only when a value does not fit in 32 bits.
    Auto,
    /// Always, even for small values.
    Always,
}

/// Everything about a member except its bytes.
#[derive(Clone, Copy, Debug)]
pub struct MemberSpec<'a> {
    /// The name bytes as they will be stored.
    pub name: &'a [u8],
    /// Set general-purpose flag bit 11, declaring the name UTF-8.
    pub utf8_flag: bool,
    /// Method to use.
    pub storage: Storage,
    /// MS-DOS date (high half) and time (low half).
    pub dos_datetime: u32,
    /// ZIP64 behaviour for this member.
    pub zip64: Zip64,
    /// Write sizes and CRC in a data descriptor after the data (flag bit 3).
    pub data_descriptor: bool,
}

impl<'a> MemberSpec<'a> {
    /// A stored, non-ZIP64 member named `name` with a fixed timestamp (2020-01-02 03:04:06).
    pub fn stored(name: &'a [u8]) -> Self {
        Self {
            name,
            utf8_flag: false,
            storage: Storage::Stored,
            dos_datetime: (((2020 - 1980) << 9 | 1 << 5 | 2) << 16) | (3 << 11 | 4 << 5 | 3),
            zip64: Zip64::Auto,
            data_descriptor: false,
        }
    }
}

struct Record {
    spec_name: Vec<u8>,
    flags: u16,
    method: u16,
    dos_datetime: u32,
    crc32: u32,
    compressed: u64,
    uncompressed: u64,
    offset: u64,
    zip64: Zip64,
}

/// Writes a ZIP to `W` one member at a time.
pub struct ZipBuilder<W: Write + Seek> {
    out: W,
    records: Vec<Record>,
}

impl<W: Write + Seek> ZipBuilder<W> {
    /// Starts an archive at the writer's current position, which must be offset 0.
    pub fn new(out: W) -> Self {
        Self {
            out,
            records: Vec::new(),
        }
    }

    /// Adds a member whose bytes are `data`.
    ///
    /// # Errors
    ///
    /// Any IO error from the writer.
    pub fn add(&mut self, spec: MemberSpec<'_>, data: &[u8]) -> io::Result<()> {
        let mut hasher = Hasher::new();
        hasher.update(data);
        let crc32 = hasher.finalize();
        let stored: Vec<u8>;
        let body: &[u8] = match spec.storage {
            Storage::Stored => data,
            Storage::Deflated => {
                let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
                encoder.write_all(data)?;
                stored = encoder.finish()?;
                &stored
            }
        };
        self.write_member(spec, crc32, data.len() as u64, body.len() as u64, |out| {
            out.write_all(body)
        })
    }

    /// Adds a stored member of `len` bytes without writing them: the writer
    /// seeks over the span, which stays a hole in a sparse file. `crc32` must
    /// be the checksum of the bytes the hole reads as.
    ///
    /// # Errors
    ///
    /// Any IO error from the writer.
    pub fn add_hole(&mut self, spec: MemberSpec<'_>, len: u64, crc32: u32) -> io::Result<()> {
        let spec = MemberSpec {
            storage: Storage::Stored,
            ..spec
        };
        self.write_member(spec, crc32, len, len, |out| {
            let delta = i64::try_from(len)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "hole too large"))?;
            out.seek(SeekFrom::Current(delta)).map(drop)
        })
    }

    fn write_member(
        &mut self,
        spec: MemberSpec<'_>,
        crc32: u32,
        uncompressed: u64,
        compressed: u64,
        write_body: impl FnOnce(&mut W) -> io::Result<()>,
    ) -> io::Result<()> {
        let offset = self.out.stream_position()?;
        let zip64 =
            spec.zip64 == Zip64::Always || uncompressed >= ZIP32_LIMIT || compressed >= ZIP32_LIMIT;
        let mut flags = 0_u16;
        if spec.utf8_flag {
            flags |= 1 << 11;
        }
        if spec.data_descriptor {
            flags |= 1 << 3;
        }
        let method: u16 = match spec.storage {
            Storage::Stored => 0,
            Storage::Deflated => 8,
        };
        let name_len = u16::try_from(spec.name.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "name too long"))?;
        let mut header = Vec::with_capacity(30 + spec.name.len() + 20);
        header.extend_from_slice(b"PK\x03\x04");
        header.extend_from_slice(&(if zip64 { 45_u16 } else { 20 }).to_le_bytes());
        header.extend_from_slice(&flags.to_le_bytes());
        header.extend_from_slice(&method.to_le_bytes());
        header.extend_from_slice(&((spec.dos_datetime & 0xFFFF) as u16).to_le_bytes());
        header.extend_from_slice(&((spec.dos_datetime >> 16) as u16).to_le_bytes());
        let described = spec.data_descriptor;
        let (local_crc, local_compressed, local_uncompressed) = if described {
            (0, 0, 0)
        } else if zip64 {
            (crc32, u32::MAX, u32::MAX)
        } else {
            (crc32, narrow(compressed), narrow(uncompressed))
        };
        header.extend_from_slice(&local_crc.to_le_bytes());
        header.extend_from_slice(&local_compressed.to_le_bytes());
        header.extend_from_slice(&local_uncompressed.to_le_bytes());
        header.extend_from_slice(&name_len.to_le_bytes());
        let extra_len: u16 = if zip64 { 20 } else { 0 };
        header.extend_from_slice(&extra_len.to_le_bytes());
        header.extend_from_slice(spec.name);
        if zip64 {
            header.extend_from_slice(&1_u16.to_le_bytes());
            header.extend_from_slice(&16_u16.to_le_bytes());
            let (first, second) = if described {
                (0, 0)
            } else {
                (uncompressed, compressed)
            };
            header.extend_from_slice(&first.to_le_bytes());
            header.extend_from_slice(&second.to_le_bytes());
        }
        self.out.write_all(&header)?;
        write_body(&mut self.out)?;
        if described {
            let mut descriptor = Vec::new();
            descriptor.extend_from_slice(b"PK\x07\x08");
            descriptor.extend_from_slice(&crc32.to_le_bytes());
            if zip64 {
                descriptor.extend_from_slice(&compressed.to_le_bytes());
                descriptor.extend_from_slice(&uncompressed.to_le_bytes());
            } else {
                descriptor.extend_from_slice(&narrow(compressed).to_le_bytes());
                descriptor.extend_from_slice(&narrow(uncompressed).to_le_bytes());
            }
            self.out.write_all(&descriptor)?;
        }
        self.records.push(Record {
            spec_name: spec.name.to_vec(),
            flags,
            method,
            dos_datetime: spec.dos_datetime,
            crc32,
            compressed,
            uncompressed,
            offset,
            zip64: spec.zip64,
        });
        Ok(())
    }

    /// Writes the central directory and end records and returns the writer.
    ///
    /// `zip64_end` writes the ZIP64 end records even when 32-bit fields would do.
    ///
    /// # Errors
    ///
    /// Any IO error from the writer.
    pub fn finish(self, comment: &[u8], zip64_end: Zip64) -> io::Result<W> {
        let order: Vec<usize> = (0..self.records.len()).collect();
        self.finish_ordered(comment, zip64_end, &order)
    }

    /// Like [`Self::finish`], listing the members in the central directory in
    /// the order of `order` (indices of members as added), which need not
    /// match the order of their data in the file.
    ///
    /// # Errors
    ///
    /// Any IO error from the writer, or `InvalidInput` for an index that names
    /// no member.
    pub fn finish_ordered(
        mut self,
        comment: &[u8],
        zip64_end: Zip64,
        order: &[usize],
    ) -> io::Result<W> {
        let directory_offset = self.out.stream_position()?;
        let mut directory = Vec::new();
        for &index in order {
            let record = self.records.get(index).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "no such member to list")
            })?;
            write_central(&mut directory, record)?;
        }
        self.out.write_all(&directory)?;
        let directory_size = directory.len() as u64;
        let count = order.len() as u64;
        let zip64 = zip64_end == Zip64::Always
            || count >= u64::from(u16::MAX)
            || directory_offset >= ZIP32_LIMIT
            || directory_size >= ZIP32_LIMIT;
        if zip64 {
            let record_offset = self.out.stream_position()?;
            let mut tail = Vec::new();
            tail.extend_from_slice(b"PK\x06\x06");
            tail.extend_from_slice(&44_u64.to_le_bytes());
            tail.extend_from_slice(&45_u16.to_le_bytes());
            tail.extend_from_slice(&45_u16.to_le_bytes());
            tail.extend_from_slice(&0_u32.to_le_bytes());
            tail.extend_from_slice(&0_u32.to_le_bytes());
            tail.extend_from_slice(&count.to_le_bytes());
            tail.extend_from_slice(&count.to_le_bytes());
            tail.extend_from_slice(&directory_size.to_le_bytes());
            tail.extend_from_slice(&directory_offset.to_le_bytes());
            tail.extend_from_slice(b"PK\x06\x07");
            tail.extend_from_slice(&0_u32.to_le_bytes());
            tail.extend_from_slice(&record_offset.to_le_bytes());
            tail.extend_from_slice(&1_u32.to_le_bytes());
            self.out.write_all(&tail)?;
        }
        let comment_len = u16::try_from(comment.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "comment too long"))?;
        let mut end = Vec::new();
        end.extend_from_slice(b"PK\x05\x06");
        end.extend_from_slice(&0_u16.to_le_bytes());
        end.extend_from_slice(&0_u16.to_le_bytes());
        let (shown_count, shown_size, shown_offset) = if zip64 {
            (u16::MAX, u32::MAX, u32::MAX)
        } else {
            (
                u16::try_from(count).unwrap_or(u16::MAX),
                narrow(directory_size),
                narrow(directory_offset),
            )
        };
        end.extend_from_slice(&shown_count.to_le_bytes());
        end.extend_from_slice(&shown_count.to_le_bytes());
        end.extend_from_slice(&shown_size.to_le_bytes());
        end.extend_from_slice(&shown_offset.to_le_bytes());
        end.extend_from_slice(&comment_len.to_le_bytes());
        end.extend_from_slice(comment);
        self.out.write_all(&end)?;
        Ok(self.out)
    }
}

/// Narrows a value known to fit; a larger one is written as the ZIP64 sentinel.
fn narrow(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn write_central(out: &mut Vec<u8>, record: &Record) -> io::Result<()> {
    let sizes_wide = record.zip64 == Zip64::Always
        || record.compressed >= ZIP32_LIMIT
        || record.uncompressed >= ZIP32_LIMIT;
    let offset_wide = record.offset >= ZIP32_LIMIT;
    let mut extra = Vec::new();
    if sizes_wide || offset_wide {
        let mut data = Vec::new();
        if sizes_wide {
            data.extend_from_slice(&record.uncompressed.to_le_bytes());
            data.extend_from_slice(&record.compressed.to_le_bytes());
        }
        if offset_wide {
            data.extend_from_slice(&record.offset.to_le_bytes());
        }
        extra.extend_from_slice(&1_u16.to_le_bytes());
        extra.extend_from_slice(
            &u16::try_from(data.len())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "extra too long"))?
                .to_le_bytes(),
        );
        extra.extend_from_slice(&data);
    }
    let name_len = u16::try_from(record.spec_name.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "name too long"))?;
    out.extend_from_slice(b"PK\x01\x02");
    out.extend_from_slice(&45_u16.to_le_bytes());
    out.extend_from_slice(
        &(if sizes_wide || offset_wide {
            45_u16
        } else {
            20
        })
        .to_le_bytes(),
    );
    out.extend_from_slice(&record.flags.to_le_bytes());
    out.extend_from_slice(&record.method.to_le_bytes());
    out.extend_from_slice(&((record.dos_datetime & 0xFFFF) as u16).to_le_bytes());
    out.extend_from_slice(&((record.dos_datetime >> 16) as u16).to_le_bytes());
    out.extend_from_slice(&record.crc32.to_le_bytes());
    let (compressed, uncompressed) = if sizes_wide {
        (u32::MAX, u32::MAX)
    } else {
        (narrow(record.compressed), narrow(record.uncompressed))
    };
    out.extend_from_slice(&compressed.to_le_bytes());
    out.extend_from_slice(&uncompressed.to_le_bytes());
    out.extend_from_slice(&name_len.to_le_bytes());
    out.extend_from_slice(
        &u16::try_from(extra.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "extra too long"))?
            .to_le_bytes(),
    );
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    let offset = if offset_wide {
        u32::MAX
    } else {
        narrow(record.offset)
    };
    out.extend_from_slice(&offset.to_le_bytes());
    out.extend_from_slice(&record.spec_name);
    out.extend_from_slice(&extra);
    Ok(())
}

/// CRC-32 of `len` zero bytes, by combining powers of two so that a
/// multi-gigabyte hole costs a few dozen steps.
pub fn crc32_of_zeros(len: u64) -> u32 {
    let mut result = Hasher::new();
    let mut power = Hasher::new();
    power.update(&[0]);
    let mut remaining = len;
    while remaining > 0 {
        if remaining & 1 == 1 {
            result.combine(&power);
        }
        let copy = power.clone();
        power.combine(&copy);
        remaining >>= 1;
    }
    result.finalize()
}

/// An in-memory `Write + Seek` that keeps only the extents written to it.
///
/// A seek over a span leaves a hole that reads as zeros, so a multi-gigabyte
/// logical archive costs only the bytes actually written. It is also a
/// [`lt_source::ByteSource`].
#[derive(Debug, Default)]
pub struct SparseMemory {
    extents: BTreeMap<u64, Vec<u8>>,
    position: u64,
    len: u64,
}

impl Write for SparseMemory {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let end = self.position + buf.len() as u64;
        let overlaps = self
            .extents
            .range(..end)
            .next_back()
            .is_some_and(|(start, bytes)| start + bytes.len() as u64 > self.position);
        if overlaps {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a sparse buffer takes appends and writes into holes, not overwrites",
            ));
        }
        let continues = self
            .extents
            .range(..=self.position)
            .next_back()
            .filter(|(start, bytes)| *start + bytes.len() as u64 == self.position)
            .map(|(start, _)| *start);
        match continues {
            Some(start) => self
                .extents
                .get_mut(&start)
                .expect("extent was just found")
                .extend_from_slice(buf),
            None => {
                self.extents.insert(self.position, buf.to_vec());
            }
        }
        self.position += buf.len() as u64;
        self.len = self.len.max(self.position);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for SparseMemory {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        let next = match target {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
        };
        let Some(next) = next else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        self.position = next;
        Ok(next)
    }
}

impl lt_source::ByteSource for SparseMemory {
    fn len(&self) -> Option<u64> {
        Some(self.len)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset >= self.len {
            return Ok(0);
        }
        let count =
            usize::try_from(self.len - offset).map_or(buf.len(), |left| left.min(buf.len()));
        let count = count.min(lt_source::MAX_READ_AT);
        buf[..count].fill(0);
        let end = offset + count as u64;
        for (start, bytes) in self.extents.range(..end) {
            let extent_end = start + bytes.len() as u64;
            if extent_end <= offset {
                continue;
            }
            let from = offset.max(*start);
            let to = end.min(extent_end);
            let source = &bytes[usize::try_from(from - start).expect("extent offset fits")..]
                [..usize::try_from(to - from).expect("span fits")];
            let target = usize::try_from(from - offset).expect("span fits in the buffer");
            buf[target..target + source.len()].copy_from_slice(source);
        }
        Ok(count)
    }
}
