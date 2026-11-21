//! The TIFF decoder parses its first directory before accepting custom limits.

use std::io::{self, Read, Seek, SeekFrom};

use lt_format_api::{ByteSource, Limit, ProviderError, SourceReader};
use tiff::tags::Tag;

use super::{DECODE_READ_BYTES, MAX_EDGE, READ_CHUNK};
use crate::io_error;

pub(crate) struct Input<'a> {
    source: SourceReader<'a>,
    header: Vec<u8>,
    directory: Vec<u8>,
    offset: u64,
    position: u64,
}

impl<'a> Input<'a> {
    pub(crate) fn new(source: &'a dyn ByteSource) -> Result<Self, ProviderError> {
        let mut source = SourceReader::new(source, READ_CHUNK).with_read_budget(DECODE_READ_BYTES);
        let mut header = vec![0; 8];
        source.read_exact(&mut header).map_err(io_error)?;
        let le = match &header[..2] {
            b"II" => true,
            b"MM" => false,
            _ => return Err(ProviderError::Corrupt("invalid TIFF byte order".into())),
        };
        let number = |bytes: &[u8]| {
            let mut value = [0; 8];
            if le {
                value[..bytes.len()].copy_from_slice(bytes);
                u64::from_le_bytes(value)
            } else {
                value[8 - bytes.len()..].copy_from_slice(bytes);
                u64::from_be_bytes(value)
            }
        };
        let (offset, count_size, value_size) = match number(&header[2..4]) {
            42 => (number(&header[4..8]), 2, 4),
            43 => {
                if number(&header[4..6]) != 8 || number(&header[6..8]) != 0 {
                    return Err(ProviderError::Corrupt(
                        "invalid BigTIFF pointer size".into(),
                    ));
                }
                header.resize(16, 0);
                source.read_exact(&mut header[8..]).map_err(io_error)?;
                (number(&header[8..]), 8, 8)
            }
            _ => return Err(ProviderError::Corrupt("invalid TIFF version".into())),
        };
        if offset < header.len() as u64 {
            return Err(ProviderError::Corrupt(
                "TIFF directory overlaps header".into(),
            ));
        }
        source.seek(SeekFrom::Start(offset)).map_err(io_error)?;
        let mut count = [0; 8];
        source
            .read_exact(&mut count[..count_size])
            .map_err(io_error)?;
        let entries = number(&count[..count_size]);
        if entries > 4096 {
            return Err(ProviderError::LimitExceeded(Limit::Memory));
        }
        let entry_size = 4 + 2 * value_size;
        let end = count_size + usize::try_from(entries).unwrap() * entry_size;
        let mut directory = vec![0; end + value_size];
        offset
            .checked_add(directory.len() as u64)
            .ok_or(ProviderError::Truncated)?;
        directory[..count_size].copy_from_slice(&count[..count_size]);
        source
            .read_exact(&mut directory[count_size..])
            .map_err(io_error)?;
        for entry in directory[count_size..end].chunks_exact(entry_size) {
            let tag = Tag::from_u16_exhaustive(u16::try_from(number(&entry[..2])).unwrap());
            let count = number(&entry[4..4 + value_size]);
            let max = match tag {
                Tag::TileOffsets
                | Tag::TileByteCounts
                | Tag::StripOffsets
                | Tag::StripByteCounts
                | Tag::JPEGTables => 65_536,
                Tag::BitsPerSample | Tag::ExtraSamples | Tag::SampleFormat => 64,
                Tag::ChromaSubsampling => 2,
                Tag::ImageWidth
                | Tag::ImageLength
                | Tag::TileWidth
                | Tag::TileLength
                | Tag::RowsPerStrip
                | Tag::PhotometricInterpretation
                | Tag::Compression
                | Tag::SamplesPerPixel
                | Tag::PlanarConfiguration
                | Tag::Predictor
                | Tag::Orientation => 1,
                _ => continue,
            };
            if count > max {
                return Err(ProviderError::LimitExceeded(Limit::Memory));
            }
            let maximum = match tag {
                Tag::ImageWidth | Tag::ImageLength => u64::from(MAX_EDGE),
                Tag::SamplesPerPixel => 64,
                // Even a partial tile may allocate a full stored predictor row.
                Tag::TileWidth | Tag::TileLength => 16_384,
                _ => continue,
            };
            let width = match number(&entry[2..4]) {
                1 => 1,
                3 => 2,
                4 => 4,
                16 if value_size == 8 => 8,
                _ => return Err(ProviderError::Corrupt("invalid TIFF geometry field".into())),
            };
            let start = 4 + value_size;
            let value = number(&entry[start..start + width]);
            if count != 1 || value == 0 || value > maximum {
                return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
            }
        }
        Ok(Self {
            source,
            header,
            directory,
            offset,
            position: 0,
        })
    }

    pub(super) fn read_pixels(
        &mut self,
        offset: u64,
        bytes: &mut [u8],
    ) -> Result<(), ProviderError> {
        if self.source.read_at_bounded(offset, bytes)? != bytes.len() {
            return Err(ProviderError::Truncated);
        }
        Ok(())
    }
}

impl Read for Input<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let directory_start = self
            .position
            .checked_sub(self.offset)
            .and_then(|start| usize::try_from(start).ok());
        let count = if self.position < self.header.len() as u64 {
            let start = usize::try_from(self.position).unwrap();
            (&self.header[start..]).read(bytes)?
        } else if let Some(start) = directory_start.filter(|&start| start < self.directory.len()) {
            (&self.directory[start..]).read(bytes)?
        } else {
            self.source.seek(SeekFrom::Start(self.position))?;
            let len = if self.position < self.offset {
                usize::try_from(self.offset - self.position)
                    .unwrap_or(usize::MAX)
                    .min(bytes.len())
            } else {
                bytes.len()
            };
            self.source.read(&mut bytes[..len])?
        };
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for Input<'_> {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        if matches!(target, SeekFrom::Current(_)) {
            self.source.seek(SeekFrom::Start(self.position))?;
        }
        self.position = self.source.seek(target)?;
        Ok(self.position)
    }
}
