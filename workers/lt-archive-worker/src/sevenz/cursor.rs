//! A forward pass over one solid block. The locked sevenz-rust2 BlockDecoder
//! borrows the source and drops its private decode stack after one traversal.
//! The raw LZMA readers own their bounded input and can resume between calls.

use std::io::{self, BufReader, Read};

use crc32fast::Hasher;
use lt_format_api::{MemberCheckpoint, MemberProgress, ProviderError, ReadError};
use lzma_rust2::{Lzma2Reader, LzmaReader, lzma_get_memory_usage_by_props, lzma2_get_memory_usage};
use sevenz_rust2::{Archive, EncoderMethod, Error};

use super::member_codec::{charge, drain_member, pack_streams, packed_offset, verify_crc};
use super::{READ_CHUNK, SharedSource, map_error, read_member_bytes};

pub(super) enum Codec<'a> {
    Copy,
    Lzma(&'a [u8]),
    Lzma2(&'a [u8]),
}

impl<'a> Codec<'a> {
    pub(super) fn for_block(archive: &'a Archive, block: usize) -> Option<Self> {
        let [coder] = archive.blocks[block].coders.as_slice() else {
            return None;
        };
        let map = &archive.stream_map;
        let first = map.block_first_file_index[block];
        // The parser requires one output per coder. A one-coder block with
        // one packed stream therefore has one input and no bind pairs.
        if pack_streams(archive, block).len() != 1
            || map.file_block_index.get(first + 1) != Some(&Some(block))
        {
            return None;
        }
        match coder.encoder_method_id() {
            EncoderMethod::ID_COPY => Some(Self::Copy),
            EncoderMethod::ID_LZMA => Some(Self::Lzma(coder.properties())),
            EncoderMethod::ID_LZMA2 => Some(Self::Lzma2(coder.properties())),
            _ => None,
        }
    }
}

pub(super) struct BlockCursor {
    decoder: Decoder,
    block: usize,
    next: usize,
    remaining: u64,
    crc: Hasher,
}

impl BlockCursor {
    pub(super) fn new(
        source: SharedSource,
        archive: &Archive,
        block: usize,
        codec: Codec<'_>,
        memory_kib: usize,
        read_bytes: u64,
    ) -> Result<Self, ProviderError> {
        let map = &archive.stream_map;
        let packs = pack_streams(archive, block);
        let packed = archive.pack_sizes()[packs.start];
        let position = packed_offset(archive.pack_pos(), &map.pack_stream_offsets()[packs])
            .map_err(map_error)?;
        let input = BufReader::with_capacity(
            READ_CHUNK as usize,
            PackedInput {
                source,
                position,
                packed,
                total: packed,
                budget: read_bytes,
                first_error: None,
            },
        );
        let remaining = archive.blocks[block].get_unpack_size();
        let decoder = Decoder::new(codec, input, remaining, memory_kib).map_err(map_error)?;
        Ok(Self {
            decoder,
            block,
            next: map.block_first_file_index[block],
            remaining,
            crc: Hasher::new(),
        })
    }

    pub(super) fn can_read(&self, block: Option<usize>, index: usize) -> bool {
        block == Some(self.block) && index >= self.next
    }

    #[cfg(test)]
    pub(super) fn remaining(&self) -> u64 {
        self.remaining
    }

    pub(super) fn read_member(
        &mut self,
        archive: &Archive,
        index: usize,
        size: usize,
        checkpoint: &mut MemberCheckpoint<'_>,
    ) -> Result<Vec<u8>, ProviderError> {
        self.decoder.check_source()?;
        let result = self.advance(archive, index, size, checkpoint);
        // The raw LZMA decoder's sticky IO error can lose the source payload.
        if let Some(error) = &self.decoder.input().first_error {
            return Err(error.clone().into());
        }
        result.map_err(map_error)
    }

    fn advance(
        &mut self,
        archive: &Archive,
        index: usize,
        size: usize,
        checkpoint: &mut MemberCheckpoint<'_>,
    ) -> Result<Vec<u8>, Error> {
        let mut reader = CheckpointReader {
            decoder: &mut self.decoder,
            checkpoint,
        };
        for file in archive.files[self.next..index]
            .iter()
            .filter(|file| file.has_stream())
        {
            self.remaining = charge(self.remaining, file.size())?;
            drain_member(&mut reader, file, &mut self.crc)?;
        }
        self.remaining = charge(self.remaining, size as u64)?;
        let file = &archive.files[index];
        let output = read_member_bytes(&mut reader, size)?;
        verify_crc(file.has_crc, file.crc, crc32fast::hash(&output))?;
        self.crc.update(&output);
        if archive.stream_map.file_block_index.get(index + 1) != Some(&Some(self.block)) {
            if self.remaining != 0 || reader.read(&mut [0])? != 0 {
                return Err(Error::Other(
                    "decoded block size does not match its declared size".into(),
                ));
            }
            let folder = &archive.blocks[self.block];
            verify_crc(folder.has_crc, folder.crc, self.crc.clone().finalize())?;
        }
        self.next = index + 1;
        Ok(output)
    }
}

type PackedReader = BufReader<PackedInput>;

struct PackedInput {
    source: SharedSource,
    position: u64,
    packed: u64,
    total: u64,
    budget: u64,
    first_error: Option<ReadError>,
}

struct CheckpointReader<'a, 'checkpoint> {
    decoder: &'a mut Decoder,
    checkpoint: &'a mut MemberCheckpoint<'checkpoint>,
}

impl Read for CheckpointReader<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let input = self.decoder.input();
        (self.checkpoint)(MemberProgress {
            packed: input.total - input.packed,
            total: input.total,
        })
        .map_err(io::Error::other)?;
        self.decoder.read(buf)
    }
}

impl Read for PackedInput {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.packed == 0 {
            return Ok(0);
        }
        let limit = self.budget.min(self.packed).min(u64::from(READ_CHUNK));
        let count = buf
            .len()
            .min(usize::try_from(limit).expect("at most one input chunk"));
        let result = if count == 0 {
            Err(ReadError::BudgetExhausted)
        } else {
            self.source
                .lock()
                .expect("archive source lock poisoned")
                .read_at(self.position, &mut buf[..count])
        };
        let read = result
            .inspect_err(|error| {
                self.first_error.get_or_insert_with(|| error.clone());
            })
            .map_err(io::Error::other)?;
        self.position += read as u64;
        self.packed -= read as u64;
        self.budget -= read as u64;
        Ok(read)
    }
}

enum Decoder {
    Copy(PackedReader),
    Lzma(Box<LzmaReader<PackedReader>>),
    Lzma2(Box<Lzma2Reader<PackedReader>>),
}

impl Decoder {
    fn new(
        codec: Codec<'_>,
        input: PackedReader,
        output_bytes: u64,
        memory_kib: usize,
    ) -> Result<Self, Error> {
        match codec {
            Codec::Copy => Ok(Self::Copy(input)),
            Codec::Lzma(properties) => {
                let (props, dictionary) = lzma_properties(properties)?;
                check_memory(
                    lzma_get_memory_usage_by_props(dictionary, props)?,
                    memory_kib,
                )?;
                let mut reader =
                    LzmaReader::new_with_props(input, output_bytes, props, dictionary, None)?;
                reader.set_relaxed_end_condition(false);
                Ok(Self::Lzma(Box::new(reader)))
            }
            Codec::Lzma2(properties) => {
                let dictionary = lzma2_dictionary(properties)?;
                check_memory(lzma2_get_memory_usage(dictionary), memory_kib)?;
                Ok(Self::Lzma2(Box::new(Lzma2Reader::new(
                    input, dictionary, None,
                ))))
            }
        }
    }

    fn input(&self) -> &PackedInput {
        match self {
            Self::Copy(reader) => reader.get_ref(),
            Self::Lzma(reader) => reader.inner().get_ref(),
            Self::Lzma2(reader) => reader.inner().get_ref(),
        }
    }

    fn check_source(&self) -> Result<(), ReadError> {
        let input = self.input();
        let result = input
            .source
            .lock()
            .expect("archive source lock poisoned")
            .read_at(input.position, &mut []);
        // Polling consumes no input. An exhausted source budget only matters
        // when the decoder needs more packed bytes than it has buffered.
        match result {
            Ok(_) | Err(ReadError::BudgetExhausted) => Ok(()),
            Err(error) => Err(error),
        }
    }
}

impl Read for Decoder {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // Packed input can stay buffered while we expand many output chunks.
        // Poll the source even when the decoder needs no new packed bytes.
        self.check_source().map_err(io::Error::other)?;
        let count = buf.len().min(READ_CHUNK as usize);
        let buf = &mut buf[..count];
        match self {
            Self::Copy(reader) => reader.read(buf),
            Self::Lzma(reader) => reader.read(buf),
            Self::Lzma2(reader) => reader.read(buf),
        }
    }
}

pub(super) fn lzma_properties(properties: &[u8]) -> Result<(u8, u32), Error> {
    let &[props, a, b, c, d, ..] = properties else {
        return Err(Error::Other("LZMA properties too short".into()));
    };
    Ok((props, u32::from_le_bytes([a, b, c, d])))
}

pub(super) fn check_memory(actual_kib: u32, limit_kib: usize) -> Result<(), Error> {
    if actual_kib as usize > limit_kib {
        return Err(Error::MaxMemLimited {
            max_kb: limit_kib,
            actaul_kb: actual_kib as usize,
        });
    }
    Ok(())
}

pub(super) fn lzma2_dictionary(properties: &[u8]) -> Result<u32, Error> {
    // Raw 7z LZMA2 stores a dictionary-size code in the coder properties.
    match properties.first().copied() {
        None => Err(Error::Other("LZMA2 properties too short".into())),
        Some(bits @ 0..=39) => Ok((2 | u32::from(bits & 1)) << (bits / 2 + 11)),
        Some(40) => Ok(u32::MAX),
        Some(41..=63) => Err(Error::Other(
            "Dictionary larger than 4GiB maximum size".into(),
        )),
        _ => Err(Error::Other("Unsupported LZMA2 property bits".into())),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use lt_format_api::{ByteSource, Limit};

    use super::*;
    use crate::sevenz::DECODER_MEMORY_KIB;

    #[test]
    fn validates_lzma_properties_and_memory_before_reading_packed_bytes() {
        struct NoReads;

        impl ByteSource for NoReads {
            fn len(&self) -> Option<u64> {
                Some(1)
            }

            fn read_at(&self, _: u64, _: &mut [u8]) -> Result<usize, ReadError> {
                panic!("invalid coder settings must fail before reading packed bytes");
            }
        }

        let build = |codec| {
            let input = PackedReader::new(PackedInput {
                source: Arc::new(Mutex::new(Box::new(NoReads))),
                position: 0,
                packed: 1,
                total: 1,
                budget: 1,
                first_error: None,
            });
            Decoder::new(codec, input, 1, DECODER_MEMORY_KIB)
                .err()
                .map(map_error)
        };
        for codec in [Codec::Lzma(&[0x5d, 0, 0, 0, 8]), Codec::Lzma2(&[40])] {
            assert_eq!(
                build(codec),
                Some(ProviderError::LimitExceeded(Limit::Memory))
            );
        }
        for codec in [
            Codec::Lzma(&[]),
            Codec::Lzma2(&[]),
            Codec::Lzma2(&[41]),
            Codec::Lzma2(&[64]),
        ] {
            assert!(matches!(build(codec), Some(ProviderError::Corrupt(_))));
        }
    }
}
