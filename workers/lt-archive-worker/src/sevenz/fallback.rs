//! Reader-only libarchive fallback for member blocks whose method or filter
//! chain the native decoders reject: Deflate, BCJ, Delta and similar filters
//! in front of LZMA2, and multi-coder chains. The worker validates the block
//! first, so libarchive never sees encrypted data and every dictionary it
//! allocates is accounted against the same budget as the native decoders.

use std::sync::atomic::{AtomicU64, Ordering};

use lt_format_api::{ByteSource, EntryKind, Limit, ProviderError, ReadError};
use lzma_rust2::{lzma_get_memory_usage_by_props, lzma2_get_memory_usage};
use sevenz_rust2::{Archive, Block, EncoderMethod, Error};

use super::cursor::{check_memory, lzma_properties, lzma2_dictionary};
use super::member_codec::{ppmd_memory_kib, ppmd_properties, verify_crc};
use super::{BCJ2_MEMORY_KIB, DECODER_MEMORY_KIB, SharedSource, charge_block_work, map_error};
use crate::libarchive::{Format, Reader};

// libbz2 keeps one transform table of 900,000 words plus fixed state.
const BZIP2_MEMORY_KIB: u64 = 4 << 10;

/// Decodes one member through libarchive after the worker's own checks.
///
/// `work_bytes` bounds the unpacked bytes of the whole block, including the
/// members libarchive has to decode to reach this one, and `read_bytes` bounds
/// every byte it fetches from the source, headers included.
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
    charge_memory(folder)?;

    let file = &archive.files[index];
    let mut reader = Reader::new(
        Box::new(BudgetedSource {
            source: SharedSource::clone(source),
            remaining: AtomicU64::new(read_bytes),
        }),
        Format::SevenZip,
    );
    reader.restart()?;
    // libarchive lists every header the index does, including anti-items
    // and directories, so a header's position is the index.
    let mut position = 0;
    let header = loop {
        let header = reader
            .next()?
            .ok_or_else(|| ProviderError::Corrupt("libarchive omitted the member".into()))?;
        if position == index {
            break header;
        }
        position += 1;
        reader.skip()?;
    };
    if header.kind != Some(EntryKind::File)
        || header.size != Some(file.size())
        || (header.utf8 && header.name != file.name().as_bytes())
    {
        return Err(ProviderError::Corrupt(
            "libarchive and the archive index disagree about the member".into(),
        ));
    }
    let limit =
        u32::try_from(size).map_err(|_| ProviderError::LimitExceeded(Limit::OutputBytes))?;
    let bytes = reader.member(limit)?;
    if bytes.len() != size {
        return Err(ProviderError::Corrupt(
            "member is shorter than its declared size".into(),
        ));
    }
    verify_crc(file.has_crc, file.crc, crc32fast::hash(&bytes)).map_err(map_error)?;
    Ok(bytes)
}

/// Adds up the declared memory of every coder in the chain. libarchive builds
/// all of them at once, so a filter does not hide the dictionary behind it.
fn charge_memory(folder: &Block) -> Result<(), ProviderError> {
    let mut total_kib = 0_u64;
    for coder in &folder.coders {
        let properties = coder.properties();
        total_kib += match coder.encoder_method_id() {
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
            EncoderMethod::ID_BCJ2 => BCJ2_MEMORY_KIB as u64,
            EncoderMethod::ID_LZMA => {
                let (props, dictionary) = lzma_properties(properties).map_err(map_error)?;
                u64::from(
                    lzma_get_memory_usage_by_props(dictionary, props)
                        .map_err(Error::from)
                        .map_err(map_error)?,
                )
            }
            EncoderMethod::ID_LZMA2 => {
                let dictionary = lzma2_dictionary(properties).map_err(map_error)?;
                u64::from(lzma2_get_memory_usage(dictionary))
            }
            EncoderMethod::ID_PPMD => {
                let (_, memory) = ppmd_properties(properties).map_err(map_error)?;
                u64::from(ppmd_memory_kib(memory))
            }
            // Anything else is a method libarchive may implement without a
            // bound this worker can check.
            _ => return Err(ProviderError::Unsupported),
        };
    }
    let total_kib = u32::try_from(total_kib).unwrap_or(u32::MAX);
    check_memory(total_kib, DECODER_MEMORY_KIB).map_err(map_error)
}

/// Spends one shared read budget across every read libarchive makes, so a
/// hostile stream cannot make the fallback fetch unbounded input.
struct BudgetedSource {
    source: SharedSource,
    remaining: AtomicU64,
}

impl ByteSource for BudgetedSource {
    fn len(&self) -> Option<u64> {
        self.source
            .lock()
            .expect("archive source lock poisoned")
            .len()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        let remaining = self.remaining.load(Ordering::Relaxed);
        let count = buf
            .len()
            .min(usize::try_from(remaining).unwrap_or(usize::MAX));
        if count == 0 && !buf.is_empty() {
            return Err(ReadError::BudgetExhausted);
        }
        let read = self
            .source
            .lock()
            .expect("archive source lock poisoned")
            .read_at(offset, &mut buf[..count])?;
        self.remaining
            .store(remaining - read as u64, Ordering::Relaxed);
        Ok(read)
    }
}
