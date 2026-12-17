//! The head of a source as it read at open, held to that by its hashes.
//!
//! A codec that gathers what a head holds, as the gif crate gathers the
//! XMP and ICC extensions before the first image, holds what the scan
//! priced only while the head reads as it did then. [`Pin`] keeps a keyed
//! hash of each block of the head, and [`Pinned`] serves a block only once
//! it hashes the same, so a head changed since open fails before the codec
//! sees a byte of it.

use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::sync::Arc;

use lt_format_api::ProviderError;

use super::{Shared, SharedReader};

/// The bytes hashed together, which a pinned reader holds at once.
const BLOCK: usize = 64 << 10;

/// The hashes of a source's first `len` bytes, a block at a time, under a
/// key no file can know.
#[derive(Debug)]
pub(super) struct Pin {
    len: u64,
    blocks: Vec<u64>,
    keys: RandomState,
}

impl Pin {
    /// Upper bound on overlapping old and new hash tables while building a pin.
    /// The fixed read buffers are covered by the provider margin.
    pub(super) fn peak_bytes(len: u64) -> u64 {
        len.div_ceil(BLOCK as u64).max(4) * 3 * size_of::<u64>() as u64
    }

    pub(super) fn bytes(&self) -> u64 {
        (self.blocks.capacity() * size_of::<u64>()) as u64
    }

    /// Hashes the first `len` bytes of `source`, or as many as it holds,
    /// whether or not it knows its length.
    ///
    /// # Errors
    ///
    /// The source's failure.
    pub(super) fn of(source: &Shared, len: u64) -> Result<Arc<Self>, ProviderError> {
        let keys = RandomState::new();
        let mut blocks = Vec::new();
        let mut block = vec![0; BLOCK];
        let mut reader = source.reader().into_inner();
        let mut at = 0;
        while at < len {
            let want = usize::try_from(len - at).map_or(BLOCK, |left| left.min(BLOCK));
            let mut take = 0;
            while take < want {
                match reader.read(&mut block[take..want]) {
                    Ok(0) => break,
                    Ok(read) => take += read,
                    Err(error) => return Err(super::super::io_error(error)),
                }
            }
            if take == 0 {
                break;
            }
            blocks.push(hash(&keys, &block[..take]));
            at += take as u64;
            if take < want {
                break;
            }
        }
        Ok(Arc::new(Self {
            len: at,
            blocks,
            keys,
        }))
    }

    /// The bytes pinned, fewer than asked for when the source ended first.
    pub(super) const fn len(&self) -> u64 {
        self.len
    }

    /// A reader of `source` from its start that holds its head to the pin.
    pub(super) fn reader(self: &Arc<Self>, source: &Shared) -> BufReader<Pinned> {
        BufReader::with_capacity(
            super::CHUNK,
            Pinned {
                pin: Arc::clone(self),
                inner: source.reader().into_inner(),
                block: Vec::new(),
                served: 0,
                loaded: 0,
                failed: false,
            },
        )
    }
}

fn hash(keys: &RandomState, bytes: &[u8]) -> u64 {
    let mut hasher = keys.build_hasher();
    hasher.write(bytes);
    hasher.finish()
}

/// A source read from its start, a block at a time over the pinned head and
/// straight through after it.
pub(super) struct Pinned {
    pin: Arc<Pin>,
    inner: SharedReader,
    /// The block being served, and how much of it has been.
    block: Vec<u8>,
    served: usize,
    /// Blocks of the head checked so far.
    loaded: usize,
    /// Whether a block failed its check, after which nothing is served.
    failed: bool,
}

impl Pinned {
    /// Reads and checks the next block of the head. Nothing of a block
    /// that fails is served, nor anything after it.
    fn load(&mut self) -> io::Result<()> {
        let start = self.pin.len.min((self.loaded * BLOCK) as u64);
        let take = usize::try_from(self.pin.len - start).map_or(BLOCK, |left| left.min(BLOCK));
        self.block.clear();
        self.served = 0;
        self.block.resize(take, 0);
        let checked = match self.inner.read_exact(&mut self.block) {
            Ok(()) if hash(&self.pin.keys, &self.block) == self.pin.blocks[self.loaded] => Ok(()),
            Ok(()) => Err(changed()),
            Err(error) => Err(error),
        };
        if checked.is_err() {
            self.block.clear();
            self.failed = true;
        } else {
            self.loaded += 1;
        }
        checked
    }

    /// Where the reader stands: after a failed block, at its start, the
    /// last offset checked, however far the read of it went.
    fn position(&self) -> u64 {
        if self.failed {
            return self.pin.len.min((self.loaded * BLOCK) as u64);
        }
        self.inner.position - (self.block.len() - self.served) as u64
    }
}

fn changed() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "the file changed after it opened",
    )
}

impl Read for Pinned {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.failed {
            return Err(changed());
        }
        if self.served == self.block.len() {
            if self.loaded == self.pin.blocks.len() {
                return self.inner.read(buf);
            }
            self.load()?;
        }
        let take = buf.len().min(self.block.len() - self.served);
        buf[..take].copy_from_slice(&self.block[self.served..self.served + take]);
        self.served += take;
        Ok(take)
    }
}

/// Moves forward only, reading what it passes so that the head is checked
/// all the same.
impl Seek for Pinned {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        let SeekFrom::Current(delta) = target else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "a pinned source reads forward",
            ));
        };
        let delta = u64::try_from(delta).map_err(|_| {
            io::Error::new(io::ErrorKind::Unsupported, "a pinned source reads forward")
        })?;
        let skipped = io::copy(&mut self.by_ref().take(delta), &mut io::sink())?;
        if skipped < delta {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(self.position())
    }
}

#[cfg(test)]
mod tests;
