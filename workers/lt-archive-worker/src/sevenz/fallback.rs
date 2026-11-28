//! Reader-only libarchive fallback for member blocks whose method or filter
//! chain the native decoders reject: Deflate, and BCJ, Delta or another filter
//! beside LZMA2. libarchive never sees the live archive. It reads a synthesized
//! single-block 7z whose header comes from the index validated at open, over
//! the block's validated packed range, so later changes to the file's own
//! header, other blocks and symlink entries cannot reach it.
//!
//! libarchive decodes in 64 KiB buffers on demand, except once its output
//! reaches the folder size with a partly filled buffer: then it keeps decoding
//! and discarding whatever input remains. A stream that overproduces can
//! therefore spin there. Reads that stay clear of the block's final partial
//! buffer never reach that point. Reads that need it first run a probe whose
//! folder size ends on a buffer boundary, which proves the stream ends within
//! one buffer of the declared size.

use std::sync::{Arc, atomic::AtomicU64};

use lt_format_api::{EntryKind, Limit, ProviderError};
use lzma_rust2::{lzma_get_memory_usage_by_props, lzma2_get_memory_usage};
use sevenz_rust2::{Archive, Block, EncoderMethod, Error};

use super::cursor::{check_memory, lzma_properties, lzma2_dictionary};
use super::envelope::{Coder, Envelope, EnvelopeSource, Member};
use super::member_codec::{pack_streams, packed_offset, ppmd_memory_kib, ppmd_properties};
use super::{DECODER_MEMORY_KIB, SharedSource, charge_block_work, map_error};
use crate::libarchive::{Format, Reader};

// libbz2 keeps one transform table of 900,000 words plus fixed state.
const BZIP2_MEMORY_KIB: u64 = 4 << 10;
/// libarchive fills its output buffer in units of this many bytes.
const BUFFER_BYTES: u64 = 64 << 10;

/// Decodes one member through libarchive after the worker's own checks.
///
/// `work_bytes` bounds the unpacked bytes of the whole block, including the
/// members libarchive has to decode to reach this one, and `read_bytes` bounds
/// every byte it fetches from the source across all passes. The headers are
/// synthesized and cost nothing.
pub(super) fn read_member(
    source: &SharedSource,
    archive: &Archive,
    block: usize,
    index: usize,
    size: usize,
    work_bytes: u64,
    read_bytes: u64,
) -> Result<Vec<u8>, ProviderError> {
    let folder = &archive.blocks[block];
    // Never hand encrypted data to libarchive.
    if folder
        .coders
        .iter()
        .any(|coder| coder.encoder_method_id() == EncoderMethod::ID_AES256_SHA256)
    {
        return Err(ProviderError::PasswordRequired);
    }
    charge_block_work(folder, work_bytes)?;
    let chain = chain(folder)?;
    charge_memory(&chain)?;

    let packs = pack_streams(archive, block);
    if packs.len() != 1 {
        return Err(ProviderError::Unsupported);
    }
    let packed_start = packed_offset(
        archive.pack_pos(),
        &archive.stream_map.pack_stream_offsets()[packs.clone()],
    )
    .map_err(map_error)?;
    let block_members = block_members(archive, block, index, size)?;
    let view = View {
        source: SharedSource::clone(source),
        budget: Arc::new(AtomicU64::new(read_bytes)),
        packed_start,
        packed_len: archive.pack_sizes()[packs.start],
        chain: &chain,
        members: &block_members.members,
    };

    let total = folder.get_unpack_size();
    let aligned = total - total % BUFFER_BYTES;
    if block_members.end > aligned {
        view.probe(aligned)?;
    }
    // libarchive checks the member against the index's checksum, which the
    // envelope carries, as it reads the member's last byte.
    view.read(block_members.target)
}

/// The decoders in decode order. libarchive takes one main codec, then at most
/// one filter, from the shapes below.
fn chain(folder: &Block) -> Result<Vec<Coder<'_>>, ProviderError> {
    let ordered: Vec<_> = folder.ordered_coder_iter().collect();
    // The walk must visit every coder, or the bind pairs are not one chain.
    if ordered.len() != folder.coders.len() {
        return Err(ProviderError::Unsupported);
    }
    let [main, rest @ ..] = ordered.as_slice() else {
        return Err(ProviderError::Unsupported);
    };
    let main_id = main.1.encoder_method_id();
    let admitted = match rest {
        [] => true,
        [(_, filter)] => {
            let filter = filter.encoder_method_id();
            let common = [
                EncoderMethod::ID_BCJ_ARM,
                EncoderMethod::ID_BCJ_ARM64,
                EncoderMethod::ID_BCJ_PPC,
                EncoderMethod::ID_BCJ_SPARC,
                EncoderMethod::ID_BCJ_X86,
            ];
            match main_id {
                EncoderMethod::ID_COPY
                | EncoderMethod::ID_BZIP2
                | EncoderMethod::ID_DEFLATE
                | EncoderMethod::ID_PPMD => common.contains(&filter),
                EncoderMethod::ID_LZMA | EncoderMethod::ID_LZMA2 => {
                    common.contains(&filter)
                        || filter == EncoderMethod::ID_DELTA
                        || filter == EncoderMethod::ID_BCJ_IA64
                        || filter == EncoderMethod::ID_BCJ_ARM_THUMB
                }
                _ => false,
            }
        }
        _ => false,
    };
    if !admitted {
        return Err(ProviderError::Unsupported);
    }
    Ok(ordered
        .into_iter()
        .map(|(position, coder)| Coder {
            id: coder.encoder_method_id(),
            properties: coder.properties(),
            unpack_size: folder.get_unpack_size_at_index(position),
        })
        .collect())
}

/// Adds up the declared memory of every coder in the chain. libarchive builds
/// all of them at once, so a filter does not hide the dictionary behind it.
fn charge_memory(chain: &[Coder]) -> Result<(), ProviderError> {
    let mut total_kib = 0_u64;
    for coder in chain {
        total_kib += match coder.id {
            EncoderMethod::ID_COPY
            | EncoderMethod::ID_DELTA
            | EncoderMethod::ID_BCJ_X86
            | EncoderMethod::ID_BCJ_PPC
            | EncoderMethod::ID_BCJ_IA64
            | EncoderMethod::ID_BCJ_ARM
            | EncoderMethod::ID_BCJ_ARM_THUMB
            | EncoderMethod::ID_BCJ_ARM64
            | EncoderMethod::ID_BCJ_SPARC
            | EncoderMethod::ID_DEFLATE => 0,
            EncoderMethod::ID_BZIP2 => BZIP2_MEMORY_KIB,
            EncoderMethod::ID_LZMA => {
                let (props, dictionary) = lzma_properties(coder.properties).map_err(map_error)?;
                let kib = lzma_get_memory_usage_by_props(dictionary, props)
                    .map_err(Error::from)
                    .map_err(map_error)?;
                u64::from(kib)
            }
            EncoderMethod::ID_LZMA2 => {
                let dictionary = lzma2_dictionary(coder.properties).map_err(map_error)?;
                u64::from(lzma2_get_memory_usage(dictionary))
            }
            EncoderMethod::ID_PPMD => {
                let (_, memory) = ppmd_properties(coder.properties).map_err(map_error)?;
                u64::from(ppmd_memory_kib(memory))
            }
            _ => return Err(ProviderError::Unsupported),
        };
    }
    let total_kib = u32::try_from(total_kib).unwrap_or(u32::MAX);
    check_memory(total_kib, DECODER_MEMORY_KIB).map_err(map_error)
}

struct BlockMembers {
    members: Vec<Member>,
    /// The position of the requested member among the block's streams.
    target: usize,
    /// Where the requested member ends in the block's output.
    end: u64,
}

/// The stream-bearing members of `block`, which together fill it.
fn block_members(
    archive: &Archive,
    block: usize,
    index: usize,
    size: usize,
) -> Result<BlockMembers, ProviderError> {
    let map = &archive.stream_map;
    let mut members = Vec::new();
    let (mut target, mut end, mut offset) = (None, 0_u64, 0_u64);
    for (position, file) in archive
        .files
        .iter()
        .enumerate()
        .skip(map.block_first_file_index[block])
        .filter(|(_, file)| file.has_stream())
    {
        if map.file_block_index[position] != Some(block) {
            break;
        }
        let crc = file
            .has_crc
            .then(|| u32::try_from(file.crc))
            .transpose()
            .map_err(|_| ProviderError::Corrupt("member checksum is out of range".into()))?;
        offset = offset
            .checked_add(file.size())
            .ok_or_else(|| ProviderError::Corrupt("member sizes overflow".into()))?;
        if position == index {
            target = Some(members.len());
            end = offset;
        }
        members.push(Member {
            size: file.size(),
            crc,
        });
    }
    let target = target.ok_or_else(|| ProviderError::Corrupt("block omits its member".into()))?;
    if offset != archive.blocks[block].get_unpack_size() {
        return Err(ProviderError::Corrupt(
            "member sizes do not fill their compression block".into(),
        ));
    }
    if members[target].size != size as u64 {
        return Err(ProviderError::Corrupt(
            "member size disagrees with the archive index".into(),
        ));
    }
    Ok(BlockMembers {
        members,
        target,
        end,
    })
}

struct View<'a> {
    source: SharedSource,
    budget: Arc<AtomicU64>,
    packed_start: u64,
    packed_len: u64,
    chain: &'a [Coder<'a>],
    members: &'a [Member],
}

impl View<'_> {
    fn reader(&self, extra: u64) -> Result<Reader, ProviderError> {
        let envelope = Envelope::new(self.chain, self.packed_len, self.members, extra);
        let source = EnvelopeSource::new(
            SharedSource::clone(&self.source),
            Arc::clone(&self.budget),
            self.packed_start,
            self.packed_len,
            envelope,
        );
        let mut reader = Reader::new(Box::new(source), Format::SevenZip);
        reader.restart()?;
        Ok(reader)
    }

    /// Opens the member at `ordinal` and checks libarchive's view of it.
    fn open(&self, reader: &mut Reader, ordinal: usize, size: u64) -> Result<(), ProviderError> {
        let header = reader
            .next()?
            .ok_or_else(|| ProviderError::Corrupt("libarchive omitted a member".into()))?;
        let name = if ordinal < self.members.len() {
            Envelope::name(ordinal)
        } else {
            Envelope::EXTRA.into()
        };
        if header.kind != Some(EntryKind::File)
            || header.size != Some(size)
            || header.name != name.as_bytes()
        {
            return Err(ProviderError::Corrupt(
                "libarchive and the archive index disagree about a member".into(),
            ));
        }
        Ok(())
    }

    /// Reads the members before `target`, then `target` itself, in order.
    fn read(&self, target: usize) -> Result<Vec<u8>, ProviderError> {
        let mut reader = self.reader(0)?;
        let mut drained = 0;
        for (ordinal, member) in self.members[..target].iter().enumerate() {
            self.open(&mut reader, ordinal, member.size)?;
            reader.drain(member.size, &mut drained)?;
        }
        let size = self.members[target].size;
        self.open(&mut reader, target, size)?;
        let limit =
            u32::try_from(size).map_err(|_| ProviderError::LimitExceeded(Limit::OutputBytes))?;
        let bytes = reader.member(limit)?;
        if bytes.len() as u64 != size {
            return Err(ProviderError::Corrupt(
                "member is shorter than its declared size".into(),
            ));
        }
        Ok(bytes)
    }

    /// Decodes the whole block under a folder size that ends on a buffer
    /// boundary beyond its real end. An honest stream ends inside the final
    /// buffer, which libarchive reports as damage after `aligned` bytes. A
    /// stream with more than a buffer of surplus fills it instead.
    fn probe(&self, aligned: u64) -> Result<(), ProviderError> {
        let total: u64 = self.members.iter().map(|member| member.size).sum();
        let extra = aligned + BUFFER_BYTES - total;
        let mut reader = self.reader(extra)?;
        let mut drained = 0;
        let result = (|| {
            for (ordinal, size) in self
                .members
                .iter()
                .map(|member| member.size)
                .chain([extra])
                .enumerate()
            {
                self.open(&mut reader, ordinal, size)?;
                reader.drain(size, &mut drained)?;
            }
            Ok(())
        })();
        probe_outcome(result, drained, aligned)
    }
}

/// An honest stream ends inside the final buffer, so libarchive fails after
/// exactly `aligned` bytes; a stream that fills the buffer overproduces.
fn probe_outcome(
    result: Result<(), ProviderError>,
    drained: u64,
    aligned: u64,
) -> Result<(), ProviderError> {
    match result {
        Ok(()) => Err(ProviderError::Corrupt(
            "compressed stream is longer than its declared size".into(),
        )),
        Err(ProviderError::Truncated) if drained == aligned => Ok(()),
        Err(ProviderError::Corrupt(message))
            if drained == aligned && message == "Damaged 7-Zip archive" =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    fn with_view(check: impl FnOnce(&View)) {
        let id: &[u8] = EncoderMethod::ID_DEFLATE;
        let chain = [Coder {
            id,
            properties: &[],
            unpack_size: 7,
        }];
        let members = [Member { size: 3, crc: None }, Member { size: 4, crc: None }];
        // One stored Deflate block holding both members.
        let packed = [&[1, 7, 0, 0xf8, 0xff][..], b"AAABBBB"].concat();
        struct Bytes(Vec<u8>);
        impl lt_format_api::ByteSource for Bytes {
            fn len(&self) -> Option<u64> {
                Some(self.0.len() as u64)
            }
            fn read_at(
                &self,
                offset: u64,
                buf: &mut [u8],
            ) -> Result<usize, lt_format_api::ReadError> {
                let start = usize::try_from(offset).unwrap().min(self.0.len());
                let count = buf.len().min(self.0.len() - start);
                buf[..count].copy_from_slice(&self.0[start..start + count]);
                Ok(count)
            }
        }
        let packed_len = packed.len() as u64;
        check(&View {
            source: Arc::new(Mutex::new(Box::new(Bytes(packed)))),
            budget: Arc::new(AtomicU64::new(1 << 20)),
            packed_start: 0,
            packed_len,
            chain: &chain,
            members: &members,
        });
    }

    #[test]
    fn a_member_must_match_libarchives_header() {
        with_view(|view| {
            let mut reader = view.reader(0).unwrap();
            // The first header is member 0, three bytes long.
            for (ordinal, size) in [(0, 4), (1, 3)] {
                let mut reader = view.reader(0).unwrap();
                assert!(matches!(
                    view.open(&mut reader, ordinal, size),
                    Err(ProviderError::Corrupt(ref message)) if message.contains("disagree")
                ));
            }
            view.open(&mut reader, 0, 3).unwrap();
            let mut drained = 0;
            // The entry holds three bytes, not five.
            assert_eq!(reader.drain(5, &mut drained), Err(ProviderError::Truncated));
            assert_eq!(drained, 3);
            view.open(&mut reader, 1, 4).unwrap();
            assert_eq!(reader.member(4).unwrap(), b"BBBB");
        });
    }

    #[test]
    fn the_probe_accepts_only_a_stream_that_ends_where_the_buffer_starts() {
        let damaged = || ProviderError::Corrupt("Damaged 7-Zip archive".into());
        assert_eq!(probe_outcome(Err(damaged()), 65536, 65536), Ok(()));
        assert_eq!(
            probe_outcome(Err(ProviderError::Truncated), 65536, 65536),
            Ok(())
        );
        for (result, drained) in [
            (Err(damaged()), 100),
            (Err(ProviderError::Truncated), 100),
            (Err(ProviderError::Cancelled), 65536),
            (Err(ProviderError::Corrupt("7-Zip bad CRC".into())), 65536),
        ] {
            assert_eq!(
                probe_outcome(result.clone(), drained, 65536),
                result,
                "{drained}"
            );
        }
        assert!(matches!(
            probe_outcome(Ok(()), 70000, 65536),
            Err(ProviderError::Corrupt(ref message)) if message.contains("longer")
        ));
    }

    #[test]
    fn reads_return_each_member_after_draining_its_predecessors() {
        with_view(|view| {
            assert_eq!(view.read(1).unwrap(), b"BBBB");
            assert_eq!(view.read(0).unwrap(), b"AAA");
            // The probe accepts a stream that ends inside the final buffer.
            view.probe(0).unwrap();
        });
    }
}
