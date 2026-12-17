//! ZIP and CBZ reading over a positional [`lt_source::ByteSource`].
//!
//! The central directory is read in bounded windows and validated against the
//! source length. [`EntryIter`] streams entries in archive order with constant
//! memory; [`ZipIndex`] keeps them in dense columns under an explicit byte
//! budget, or spills them to a private temporary file read back through a
//! bounded page cache when they do not fit; [`seek_by_name`] finds a named
//! entry of a large, byte-ordered directory with bounded window reads before
//! the full directory is transferred. Members are located by
//! central-directory ordinal, so duplicate names stay distinct.
//! Stored members are read as byte spans and deflated members are streamed;
//! both are verified against the recorded size and CRC.
//!
//! Names are returned as raw bytes. [`NamePolicy`] turns them into labels the
//! way NeeView's `Local`, `UTF8` and `Auto` settings do.

#[cfg(any(test, feature = "builder"))]
pub mod builder;
mod directory;
mod error;
mod index;
mod location;
mod member;
mod name;
mod provider;
mod seek;
#[cfg(test)]
mod seek_tests;
mod spill;
#[cfg(test)]
mod spill_tests;
#[cfg(test)]
mod tests;
pub mod write;

pub use directory::{EntryIter, RawEntry};
pub use error::ZipError;
pub use index::{DEFAULT_INDEX_BUDGET, EntryView, ZipIndex};
pub use location::{DirectoryLocation, locate_directory};
pub use member::{LOCAL_EXTRA_SLACK, MemberLocation, MemberReader, Method, REMOTE_READ};
pub use name::{NameEncoding, NamePolicy, decode_name};
pub use seek::{SMALL_DIRECTORY_BYTES, SeekEntry, SeekPath, seek_by_name};

pub use encoding_rs::Encoding;
pub use provider::ZipProvider;
pub use spill::{NameKey, SortedOrdinals};
