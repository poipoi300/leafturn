//! Optional codecs for single-coder member blocks. Enabling them in
//! sevenz-rust2 would also enable them in encoded-header coder chains,
//! where the memory limit applies per coder and the header output limit
//! applies to the final stream.

use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::ops::Range;

use bzip2::{Decompress, Status};
use crc32fast::Hasher;
use lt_format_api::ProviderError;
use ppmd_rust::Ppmd7Decoder;
use sevenz_rust2::{Archive, ArchiveEntry, Block, EncoderMethod, Error};

use super::cursor::check_memory;
use super::{
    ArchiveSource, CheckedOutput, DECODE_CHUNK, DECODER_MEMORY_KIB, MAX_SOURCE_BYTES,
    read_member_bytes,
};

pub(super) const SIGNATURE_HEADER_BYTES: u64 = 32;
const BUFFER_BYTES: usize = 8 << 10;

pub(super) enum Codec<'a> {
    Ppmd(&'a [u8]),
    Bzip2,
}

impl<'a> Codec<'a> {
    pub(super) fn for_block(folder: &'a Block) -> Option<Self> {
        let [coder] = folder.coders.as_slice() else {
            return None;
        };
        match coder.encoder_method_id() {
            EncoderMethod::ID_PPMD => Some(Self::Ppmd(coder.properties())),
            EncoderMethod::ID_BZIP2 => Some(Self::Bzip2),
            _ => None,
        }
    }

    pub(super) fn read_member(
        self,
        source: &mut ArchiveSource<'_>,
        archive: &Archive,
        block: usize,
        index: usize,
        size: usize,
        poll: &mut dyn FnMut() -> Result<(), ProviderError>,
    ) -> Result<Vec<u8>, Error> {
        let map = &archive.stream_map;
        let packs = pack_streams(archive, block);
        let first_pack = packs.start;
        let offset = packed_offset(archive.pack_pos(), &map.pack_stream_offsets()[packs])?;
        source.seek(SeekFrom::Start(offset))?;
        let packed = source.take(archive.pack_sizes()[first_pack]);

        let folder = &archive.blocks[block];
        let start = map.block_first_file_index[block];
        let last = map.file_block_index.get(index + 1) != Some(&Some(block));
        let output_size = folder.get_unpack_size();
        let mut decoder: Box<dyn Read + '_> = match self {
            Self::Ppmd(properties) => {
                // 7z PPMd streams can omit the end marker. The folder size frames
                // the range decoder and has already passed the work limit.
                Box::new(CheckedOutput {
                    data: ppmd_decoder(packed, properties)?.take(output_size),
                    poll,
                })
            }
            Self::Bzip2 => Box::new(Bzip2Reader {
                input: BufReader::with_capacity(BUFFER_BYTES, packed),
                decoder: Decompress::new(false),
                finished: false,
                poll,
            }),
        };

        let mut remaining = output_size;
        let mut block_crc = Hasher::new();
        for file in archive.files[start..index]
            .iter()
            .filter(|file| file.has_stream())
        {
            remaining = charge(remaining, file.size())?;
            drain_member(&mut *decoder, file, &mut block_crc)?;
        }
        let file = &archive.files[index];
        remaining = charge(remaining, size as u64)?;
        let output = read_member_bytes(&mut *decoder, size)?;
        verify_crc(file.has_crc, file.crc, crc32fast::hash(&output))?;
        if last {
            // Decode at most one extra byte to verify bzip2's stream end and CRC.
            if remaining != 0 || decoder.read(&mut [0])? != 0 {
                return Err(Error::Other(
                    "decoded block size does not match its declared size".into(),
                ));
            }
            block_crc.update(&output);
            verify_crc(folder.has_crc, folder.crc, block_crc.finalize())?;
        }
        Ok(output)
    }
}

pub(super) fn pack_streams(archive: &Archive, block: usize) -> Range<usize> {
    let indices = archive.stream_map.block_first_pack_stream_index();
    let end = indices
        .get(block + 1)
        .copied()
        .unwrap_or(archive.pack_sizes().len());
    indices[block]..end
}

pub(super) fn packed_offset(pack_pos: u64, offsets: &[u64]) -> Result<u64, Error> {
    // With one output and no bind pairs, each packed stream supplies one input.
    let &[stream_offset] = offsets else {
        return Err(Error::Unsupported(
            "member codec requires one packed stream".into(),
        ));
    };
    SIGNATURE_HEADER_BYTES
        .checked_add(pack_pos)
        .and_then(|pos| pos.checked_add(stream_offset))
        .filter(|&pos| pos <= MAX_SOURCE_BYTES)
        .ok_or_else(|| Error::Other("block offset out of range".into()))
}

pub(super) fn charge(remaining: u64, bytes: u64) -> Result<u64, Error> {
    remaining
        .checked_sub(bytes)
        .ok_or_else(|| Error::Other("member sizes exceed their declared block size".into()))
}

pub(super) fn drain_member(
    decoder: &mut dyn Read,
    file: &ArchiveEntry,
    block_crc: &mut Hasher,
) -> Result<(), Error> {
    let mut scratch = [0; BUFFER_BYTES];
    let mut crc = Hasher::new();
    let mut unread = file.size();
    while unread != 0 {
        let chunk = unread.min(scratch.len() as u64);
        let bytes = &mut scratch[..usize::try_from(chunk).expect("fits in scratch buffer")];
        decoder.read_exact(bytes)?;
        crc.update(bytes);
        block_crc.update(bytes);
        unread -= chunk;
    }
    verify_crc(file.has_crc, file.crc, crc.finalize())
}

pub(super) fn verify_crc(has_crc: bool, expected: u64, actual: u32) -> Result<(), Error> {
    if has_crc && expected != u64::from(actual) {
        return Err(Error::ChecksumVerificationFailed);
    }
    Ok(())
}

pub(super) fn ppmd_properties(properties: &[u8]) -> Result<(u32, u32), Error> {
    let [order, a, b, c, d, ..] = *properties else {
        return Err(Error::Other("PPMd properties too short".into()));
    };
    Ok((u32::from(order), u32::from_le_bytes([a, b, c, d])))
}

pub(super) fn ppmd_memory_kib(memory: u32) -> u32 {
    memory.div_ceil(1024)
}

fn ppmd_decoder<R: Read>(input: R, properties: &[u8]) -> Result<Ppmd7Decoder<R>, Error> {
    let (order, memory) = ppmd_properties(properties)?;
    check_memory(ppmd_memory_kib(memory), DECODER_MEMORY_KIB)?;
    Ppmd7Decoder::new(input, order, memory).map_err(|error| match error {
        ppmd_rust::Error::MemoryAllocation => io::Error::from(io::ErrorKind::OutOfMemory).into(),
        ppmd_rust::Error::IoError(error) => error.into(),
        _ => Error::Other(error.to_string().into()),
    })
}

struct Bzip2Reader<'a, R> {
    input: R,
    decoder: Decompress,
    finished: bool,
    poll: &'a mut dyn FnMut() -> Result<(), ProviderError>,
}

impl<R: BufRead> Read for Bzip2Reader<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.finished || out.is_empty() {
            return Ok(0);
        }
        let count = out.len().min(DECODE_CHUNK);
        let out = &mut out[..count];
        // libbz2-rs-sys uses one transform table of at most 900,000 u32s
        // and fixed state. Bubble up MemNeeded to avoid retrying allocation.
        loop {
            (self.poll)().map_err(io::Error::other)?;
            let input = self.input.fill_buf()?;
            let input_len = input.len();
            let before_in = self.decoder.total_in();
            let before_out = self.decoder.total_out();
            let status = self
                .decoder
                .decompress(input, out)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            if status == Status::MemNeeded {
                return Err(io::ErrorKind::OutOfMemory.into());
            }
            let consumed = usize::try_from(self.decoder.total_in() - before_in)
                .expect("decoder consumes from the input buffer");
            let written = usize::try_from(self.decoder.total_out() - before_out)
                .expect("decoder writes to the output buffer");
            self.input.consume(consumed);
            self.finished = status == Status::StreamEnd;
            if self.finished || written != 0 {
                return Ok(written);
            }
            if consumed == 0 {
                return Err(if input_len == 0 {
                    io::ErrorKind::UnexpectedEof
                } else {
                    io::ErrorKind::InvalidData
                }
                .into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sevenz::map_error;
    use lt_format_api::ProviderError;

    #[test]
    fn member_codec_requires_one_packed_stream_at_a_signed_offset() {
        assert_eq!(packed_offset(16, &[42]).unwrap(), 90);
        assert_eq!(
            packed_offset(0, &[MAX_SOURCE_BYTES - SIGNATURE_HEADER_BYTES]).unwrap(),
            MAX_SOURCE_BYTES
        );
        for offsets in [&[][..], &[0, 1][..]] {
            assert_eq!(
                packed_offset(0, offsets).map_err(map_error),
                Err(ProviderError::Unsupported)
            );
        }
        for offset in [MAX_SOURCE_BYTES, u64::MAX] {
            assert!(matches!(
                packed_offset(0, &[offset]).map_err(map_error),
                Err(ProviderError::Corrupt(_))
            ));
        }
    }

    #[test]
    fn malformed_or_incomplete_bzip2_streams_return_typed_errors() {
        for (input, kind) in [
            (b"not a bzip2 stream".as_slice(), io::ErrorKind::InvalidData),
            (b"BZh9".as_slice(), io::ErrorKind::UnexpectedEof),
        ] {
            let mut reader = Bzip2Reader {
                input,
                decoder: Decompress::new(false),
                finished: false,
                poll: &mut || Ok(()),
            };
            assert_eq!(reader.read(&mut [0; 8]).unwrap_err().kind(), kind);
        }
    }

    #[test]
    fn bzip2_polls_between_packed_refills_without_output() {
        let mut checks = 0;
        let mut reader = Bzip2Reader {
            input: BufReader::with_capacity(1, b"BZh9".as_slice()),
            decoder: Decompress::new(false),
            finished: false,
            poll: &mut || {
                checks += 1;
                if checks == 2 {
                    return Err(ProviderError::Cancelled);
                }
                Ok(())
            },
        };
        assert_eq!(
            map_error(reader.read(&mut [0; 8]).unwrap_err().into()),
            ProviderError::Cancelled
        );
        assert_eq!(reader.decoder.total_in(), 1);
        assert_eq!(reader.decoder.total_out(), 0);
    }

    #[test]
    fn ppmd_distinguishes_invalid_properties_from_incomplete_input() {
        let empty = &[][..];
        for properties in [b"".as_slice(), &[0, 0, 0, 16, 0]] {
            assert!(matches!(
                ppmd_decoder(empty, properties).map_err(map_error),
                Err(ProviderError::Corrupt(_))
            ));
        }
        assert!(matches!(
            ppmd_decoder(empty, &[6, 0, 0, 16, 0]).map_err(map_error),
            Err(ProviderError::Truncated)
        ));
    }
}
