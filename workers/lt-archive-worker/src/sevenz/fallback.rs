//! Reader-only libarchive fallback for member blocks whose method or filter
//! chain the native decoders reject: Deflate, and a branch or Delta filter in
//! front of LZMA2. libarchive never sees the live archive. It reads a
//! synthesized single-block 7z whose header comes from the index validated at
//! open, over the block's validated packed range, so later changes to the
//! file's own header, other blocks and symlink entries cannot reach it.
//!
//! libarchive decodes in 64 KiB buffers on demand, except once its output
//! reaches the folder size with a partly filled buffer: then it keeps decoding
//! and discarding whatever input remains, so a stream that overproduces could
//! spin in one call. Reads that end before the block's final partial buffer
//! never reach that point. Reads that need it first run a probe whose folder
//! size ends on a buffer boundary past the block, which proves the stream ends
//! within one buffer of the declared size, over packed bytes held in memory so
//! that both passes decode the same stream. Padding the one real pass instead
//! does not work: a stream that ends before its folder does fails with the
//! buffer it was filling, so the block's last bytes are lost. The worker
//! verifies every checksum itself.

use std::fmt::{self, Write as _};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use crc32fast::Hasher;
use lt_format_api::{EntryKind, Limit, MemberCheckpoint, MemberProgress, ProviderError};
use lzma_rust2::lzma2_get_memory_usage;
use sevenz_rust2::{Archive, Block, EncoderMethod};

use super::cursor::{check_memory, lzma2_dictionary};
use super::envelope::{Coder, Envelope, EnvelopeSource, Packed, fetch};
use super::member_codec::{pack_streams, packed_offset, verify_crc};
use super::{DECODER_MEMORY_KIB, MAX_SOURCE_BYTES, SharedSource, map_error};
use crate::libarchive::{Format, Reader};

// libbz2 keeps one transform table of 900,000 words plus fixed state.
const BZIP2_MEMORY_KIB: u64 = 4 << 10;
/// libarchive fills its output buffer in units of this many bytes.
const BUFFER_BYTES: u64 = 64 << 10;
/// The longest coder properties any admitted method has.
const MAX_PROPERTY_BYTES: usize = 8;
/// The validated archive a block comes from.
pub(super) struct Source<'a> {
    pub source: &'a SharedSource,
    pub archive: &'a Archive,
    /// Where the archive's own header starts, which no packed stream may reach,
    /// when the start header said.
    pub header_start: Option<u64>,
}

/// Decodes one member through libarchive after the worker's own checks.
///
/// `work_bytes` bounds the unpacked bytes of the whole block, counted once for
/// each pass over it, and `read_bytes` bounds every byte it fetches from the
/// source.
pub(super) fn read_member(
    from: Source,
    block: usize,
    index: usize,
    size: usize,
    work_bytes: u64,
    read_bytes: u64,
    checkpoint: &mut MemberCheckpoint<'_>,
) -> Result<Vec<u8>, ProviderError> {
    let archive = from.archive;
    let folder = &archive.blocks[block];
    // Never hand encrypted data to libarchive.
    if folder
        .coders
        .iter()
        .any(|coder| coder.encoder_method_id() == EncoderMethod::ID_AES256_SHA256)
    {
        return Err(ProviderError::PasswordRequired);
    }
    let chain = chain(folder)?;
    let decoder_kib = decoder_memory_kib(&chain)?;
    check_memory(decoder_kib, DECODER_MEMORY_KIB).map_err(map_error)?;
    let packs = pack_streams(archive, block);
    if packs.len() != 1 {
        return Err(ProviderError::Unsupported);
    }
    let packed_start = packed_offset(
        archive.pack_pos(),
        &archive.stream_map.pack_stream_offsets()[packs.clone()],
    )
    .map_err(map_error)?;
    let packed_len = archive.pack_sizes()[packs.start];
    // The packed stream must lie wholly between the start header and the
    // archive's own header, and within what the source holds. Without the
    // header's offset there is no telling.
    let header_start = from.header_start.ok_or(ProviderError::Unsupported)?;
    packed_start
        .checked_add(packed_len)
        .filter(|&end| end <= header_start && end <= MAX_SOURCE_BYTES)
        .ok_or_else(|| ProviderError::Corrupt("packed stream lies outside its archive".into()))?;
    let block_members = block_members(archive, block, index, size)?;

    // A target that ends in the final partial buffer needs the probe, and so
    // a second pass over a snapshot of the packed stream.
    let total = folder.get_unpack_size();
    let aligned = total - total % BUFFER_BYTES;
    let probe = block_members.end > aligned;
    // Every coder's output is the block's size, once per pass; the probe
    // decodes up to the buffer boundary past the block.
    let decoded = if probe {
        aligned
            .checked_add(BUFFER_BYTES)
            .and_then(|boundary| total.checked_add(boundary))
    } else {
        Some(total)
    };
    decoded
        .and_then(|bytes| bytes.checked_mul(chain.len() as u64))
        .filter(|&work| work <= work_bytes)
        .ok_or(ProviderError::LimitExceeded(Limit::OutputBytes))?;
    if probe {
        // The snapshot is memory next to the decoders', and must come out of
        // the same limit before a byte of it is reserved.
        if packed_len > read_bytes {
            return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
        }
        let snapshot_kib = packed_len.div_ceil(1024);
        let kib = u64::from(decoder_kib)
            .saturating_add(snapshot_kib)
            .min(u64::from(u32::MAX));
        check_memory(
            u32::try_from(kib).expect("clamped to u32"),
            DECODER_MEMORY_KIB,
        )
        .map_err(map_error)?;
    }

    let budget = Arc::new(AtomicU64::new(read_bytes));
    let mut poll = || {
        checkpoint(MemberProgress {
            packed: (read_bytes - budget.load(Ordering::Relaxed)).min(packed_len),
            total: packed_len,
        })
    };
    let sizes: Vec<_> = block_members
        .members
        .iter()
        .map(|member| member.size)
        .collect();
    let open = |extra: u64, packed: Packed| -> Result<Reader, ProviderError> {
        let envelope = Envelope::new(&chain, packed_len, &sizes, extra);
        let source = EnvelopeSource::new(packed, packed_len, envelope)?;
        let mut reader = Reader::new(Box::new(source), Format::SevenZip);
        reader.restart()?;
        Ok(reader)
    };
    let live = || Packed::Live {
        source: SharedSource::clone(from.source),
        budget: Arc::clone(&budget),
        start: packed_start,
    };
    if !probe {
        poll()?;
        return read(&mut open(0, live())?, folder, &block_members, &mut poll);
    }
    let bytes = fetch(from.source, &budget, packed_start, packed_len, &mut poll)?;
    poll()?;
    let extra = aligned + BUFFER_BYTES - total;
    probe_stream(
        &mut open(extra, Packed::Memory(Arc::clone(&bytes)))?,
        &sizes,
        extra,
        aligned,
        &mut poll,
    )?;
    read(
        &mut open(0, Packed::Memory(bytes))?,
        folder,
        &block_members,
        &mut poll,
    )
}

/// The decoders in decode order: one main codec that reads the packed stream,
/// and at most one filter that reads the main codec's output.
fn chain(folder: &Block) -> Result<Vec<Coder<'_>>, ProviderError> {
    // No admitted coder has more than a few bytes of properties, so a long
    // one is refused before anything formats or copies it.
    if folder
        .coders
        .iter()
        .any(|coder| coder.properties().len() > MAX_PROPERTY_BYTES)
    {
        return Err(ProviderError::Unsupported);
    }
    // Every coder takes one stream and gives one, so the bind pairs are exactly
    // the links of one chain and the walk below visits each coder once.
    if !folder.coders.iter().all(has_one_stream_each_way) {
        return Err(ProviderError::Unsupported);
    }
    let ordered: Vec<_> = folder.ordered_coder_iter().collect();
    if ordered.len() != folder.coders.len() {
        return Err(ProviderError::Unsupported);
    }
    let main = ordered[0].1;
    let filter = ordered.get(1).map(|(_, coder)| *coder);
    if ordered.len() > 2 || !admits(main, filter) {
        return Err(ProviderError::Unsupported);
    }
    let chain: Vec<_> = ordered
        .into_iter()
        .map(|(position, coder)| Coder {
            id: coder.encoder_method_id(),
            properties: coder.properties(),
            unpack_size: folder.get_unpack_size_at_index(position),
        })
        .collect();
    // A filter keeps the length of what it reads.
    if chain
        .iter()
        .any(|coder| coder.unpack_size != chain[0].unpack_size)
    {
        return Err(ProviderError::Corrupt(
            "a filter's size differs from its compressor's".into(),
        ));
    }
    Ok(chain)
}

/// The coder's stream counts are not public, but they are in its debug text.
/// Only the start of the text is kept, so a long property list is never
/// formatted in full.
pub(super) fn has_one_stream_each_way(coder: &sevenz_rust2::Coder) -> bool {
    struct Prefix {
        bytes: [u8; 256],
        len: usize,
    }

    impl fmt::Write for Prefix {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            let kept = text.len().min(self.bytes.len() - self.len);
            self.bytes[self.len..self.len + kept].copy_from_slice(&text.as_bytes()[..kept]);
            self.len += kept;
            // Stop formatting once the buffer is full.
            if kept < text.len() {
                Err(fmt::Error)
            } else {
                Ok(())
            }
        }
    }

    let mut prefix = Prefix {
        bytes: [0; 256],
        len: 0,
    };
    // Running out of room is expected: the stream counts come first.
    let _ = write!(prefix, "{coder:?}");
    let text = &prefix.bytes[..prefix.len];
    let has = |needle: &[u8]| text.windows(needle.len()).any(|window| window == needle);
    has(b"num_in_streams: 1,") && has(b"num_out_streams: 1,")
}

/// Whether libarchive decodes this chain where the probe's reasoning holds. A
/// filter that libarchive runs itself, rather than inside liblzma, can end an
/// output buffer short, so Deflate and BZip2 take none.
fn admits(main: &sevenz_rust2::Coder, filter: Option<&sevenz_rust2::Coder>) -> bool {
    let main = main.encoder_method_id();
    let Some(filter) = filter else {
        return [
            EncoderMethod::ID_DEFLATE,
            EncoderMethod::ID_BZIP2,
            EncoderMethod::ID_LZMA2,
        ]
        .contains(&main);
    };
    if main != EncoderMethod::ID_LZMA2 {
        return false;
    }
    let id = filter.encoder_method_id();
    let branch = [
        EncoderMethod::ID_BCJ_X86,
        EncoderMethod::ID_BCJ_ARM,
        EncoderMethod::ID_BCJ_ARM64,
        EncoderMethod::ID_BCJ_PPC,
        EncoderMethod::ID_BCJ_SPARC,
        EncoderMethod::ID_BCJ_ARM_THUMB,
        EncoderMethod::ID_BCJ_IA64,
    ];
    // libarchive ignores a branch filter's start offset and reads a Delta
    // distance from exactly one byte, so any other properties are rejected.
    if branch.contains(&id) {
        filter.properties().is_empty()
    } else {
        id == EncoderMethod::ID_DELTA && filter.properties().len() == 1
    }
}

/// Adds up the declared memory of every coder in the chain.
fn decoder_memory_kib(chain: &[Coder]) -> Result<u32, ProviderError> {
    let mut total_kib = 0_u64;
    for coder in chain {
        if coder.id == EncoderMethod::ID_BZIP2 {
            total_kib += BZIP2_MEMORY_KIB;
        } else if coder.id == EncoderMethod::ID_LZMA2 {
            let dictionary = lzma2_dictionary(coder.properties).map_err(map_error)?;
            total_kib += u64::from(lzma2_get_memory_usage(dictionary));
        }
    }
    Ok(u32::try_from(total_kib).unwrap_or(u32::MAX))
}

struct BlockMember {
    size: u64,
    crc: Option<u32>,
}

struct BlockMembers {
    members: Vec<BlockMember>,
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
    let (mut target, mut end, mut total) = (None, 0_u64, 0_u64);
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
        total = total
            .checked_add(file.size())
            .ok_or_else(|| ProviderError::Corrupt("member sizes overflow".into()))?;
        if position == index {
            target = Some(members.len());
            end = total;
        }
        members.push(BlockMember {
            size: file.size(),
            crc,
        });
    }
    let target = target.ok_or_else(|| ProviderError::Corrupt("block omits its member".into()))?;
    if total != archive.blocks[block].get_unpack_size() {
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

/// Opens the member at `ordinal` and checks libarchive's view of it.
fn open(reader: &mut Reader, ordinal: usize, size: u64, extra: bool) -> Result<(), ProviderError> {
    let header = reader
        .next()?
        .ok_or_else(|| ProviderError::Corrupt("libarchive omitted a member".into()))?;
    let name = if extra {
        Envelope::EXTRA.into()
    } else {
        Envelope::name(ordinal)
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

/// Reads the members up to and including the target in one pass, checking each
/// member's checksum, and the block's when the target ends it.
fn read(
    reader: &mut Reader,
    folder: &Block,
    block: &BlockMembers,
    poll: &mut dyn FnMut() -> Result<(), ProviderError>,
) -> Result<Vec<u8>, ProviderError> {
    let mut folder_crc = Hasher::new();
    let mut output = Vec::new();
    let mut position = 0;
    for (ordinal, member) in block.members[..=block.target].iter().enumerate() {
        poll()?;
        open(reader, ordinal, member.size, false)?;
        let mut crc = Hasher::new();
        let keep = ordinal == block.target;
        if keep {
            let size = usize::try_from(member.size)
                .ok()
                .filter(|&size| u32::try_from(size).is_ok())
                .ok_or(ProviderError::LimitExceeded(Limit::OutputBytes))?;
            output
                .try_reserve_exact(size)
                .map_err(|_| ProviderError::LimitExceeded(Limit::Memory))?;
        }
        reader.read_exact_with(member.size, &mut position, BUFFER_BYTES, |chunk| {
            crc.update(chunk);
            folder_crc.update(chunk);
            if keep {
                output.extend_from_slice(chunk);
            }
            poll()
        })?;
        if let Some(expected) = member.crc {
            verify_crc(true, u64::from(expected), crc.finalize()).map_err(map_error)?;
        }
    }
    if block.target + 1 == block.members.len() {
        verify_crc(folder.has_crc, folder.crc, folder_crc.finalize()).map_err(map_error)?;
    }
    Ok(output)
}

/// Decodes the whole block under a folder size that ends on a buffer boundary
/// past it, with `extra` bytes more than the block. An honest stream ends
/// inside the final buffer, which libarchive reports as damage after exactly
/// `aligned` bytes. A stream with more than a buffer of surplus fills it instead.
fn probe_stream(
    reader: &mut Reader,
    sizes: &[u64],
    extra: u64,
    aligned: u64,
    poll: &mut dyn FnMut() -> Result<(), ProviderError>,
) -> Result<(), ProviderError> {
    let mut position = 0;
    let mut rejected = None;
    let mut poll = || poll().inspect_err(|error| rejected = Some(error.clone()));
    let result = (|| {
        for (ordinal, size) in sizes.iter().copied().chain([extra]).enumerate() {
            poll()?;
            open(reader, ordinal, size, ordinal == sizes.len())?;
            reader.read_exact_with(size, &mut position, BUFFER_BYTES, |_| poll())?;
        }
        Ok(())
    })();
    if let Some(error) = rejected {
        return Err(error);
    }
    probe_outcome(result, position, aligned)
}

fn probe_outcome(
    result: Result<(), ProviderError>,
    position: u64,
    aligned: u64,
) -> Result<(), ProviderError> {
    match result {
        Ok(()) => Err(ProviderError::Corrupt(
            "decoded block exceeds declared size".into(),
        )),
        Err(ProviderError::Truncated) if position == aligned => Ok(()),
        Err(ProviderError::Corrupt(message))
            if position == aligned && message == "Damaged 7-Zip archive" =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_probe_does_not_treat_checkpoint_rejection_as_expected_eof() {
        use lt_format_host::source::MemorySource;

        let mut reader = Reader::new(Box::new(MemorySource(Arc::from([]))), Format::SevenZip);
        assert_eq!(
            probe_stream(&mut reader, &[1], BUFFER_BYTES - 1, 0, &mut || Err(
                ProviderError::Truncated
            )),
            Err(ProviderError::Truncated)
        );
    }

    #[test]
    fn the_probe_accepts_only_a_stream_that_ends_where_the_final_buffer_starts() {
        let damaged = || ProviderError::Corrupt("Damaged 7-Zip archive".into());
        assert_eq!(probe_outcome(Err(damaged()), 65536, 65536), Ok(()));
        assert_eq!(
            probe_outcome(Err(ProviderError::Truncated), 65536, 65536),
            Ok(())
        );
        for (result, position) in [
            (Err(damaged()), 100),
            (Err(ProviderError::Truncated), 100),
            (Err(ProviderError::Cancelled), 65536),
            (
                Err(ProviderError::Corrupt("File decompression failed".into())),
                65536,
            ),
        ] {
            assert_eq!(
                probe_outcome(result.clone(), position, 65536),
                result,
                "{position}"
            );
        }
        assert!(matches!(
            probe_outcome(Ok(()), 70000, 65536),
            Err(ProviderError::Corrupt(ref message)) if message.contains("exceeds declared size")
        ));
    }
}
