use std::fs::File;
use std::io;
use std::os::fd::OwnedFd;

use memmap2::{MmapOptions, MmapRaw};

use super::layout::FrameLayout;

/// The shared memory the frames of one stream travel in.
///
/// The host creates it and passes the descriptor at `Bind`. Ownership of each
/// slot moves by message (see the module docs): a side touches only the slots
/// it owns, so the accessors take `&self` and trust that protocol. A peer that
/// breaks it can tear pixels but cannot cause memory unsafety here, because
/// every access is a bounds-checked byte range inside one mapping.
#[derive(Debug)]
pub struct FrameArena {
    map: MmapRaw,
    layout: FrameLayout,
}

impl FrameArena {
    /// Creates a sealed, zeroed memfd arena and maps it.
    ///
    /// # Errors
    ///
    /// `memfd_create`, `ftruncate` or `mmap` failures.
    #[cfg(target_os = "linux")]
    pub fn create(layout: FrameLayout) -> io::Result<(OwnedFd, Self)> {
        use rustix::fs::{MemfdFlags, SealFlags};
        let fd = rustix::fs::memfd_create(
            "lt-stream-frames",
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
        )?;
        rustix::fs::ftruncate(&fd, layout.total_bytes())?;
        rustix::fs::fcntl_add_seals(&fd, SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL)?;
        let arena = Self::map(&fd, layout)?;
        Ok((fd, arena))
    }

    /// Maps a descriptor received from the peer.
    ///
    /// # Errors
    ///
    /// `InvalidInput` when the descriptor holds fewer bytes than the layout
    /// needs, and `mmap` failures.
    pub fn map(fd: &OwnedFd, layout: FrameLayout) -> io::Result<Self> {
        let file = File::from(fd.try_clone()?);
        if file.metadata()?.len() < layout.total_bytes() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "frame arena is smaller than its layout",
            ));
        }
        let len = usize::try_from(layout.total_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "arena too large"))?;
        let map = MmapOptions::new().len(len).map_raw(&file)?;
        Ok(Self { map, layout })
    }

    /// The layout the arena was created with.
    #[must_use]
    pub const fn layout(&self) -> &FrameLayout {
        &self.layout
    }

    /// The bytes of a frame in a slot the caller owns, or `None` when
    /// `slot`, `width` and `height` do not describe one.
    #[must_use]
    pub fn frame(&self, slot: u32, width: u32, height: u32) -> Option<&[u8]> {
        let range = self.layout.check_frame(slot, width, height).ok()?;
        // SAFETY: the range lies inside the mapping, which lives as long as
        // `self`; the protocol gives the caller the slot, so the peer is not
        // writing it.
        Some(unsafe { std::slice::from_raw_parts(self.map.as_ptr().add(range.start), range.len()) })
    }

    /// Lends the whole of a slot the caller owns for writing.
    ///
    /// Returns `None` past the last slot.
    pub fn with_slot_mut<R>(&self, slot: u32, write: impl FnOnce(&mut [u8]) -> R) -> Option<R> {
        let range = self.layout.slot_range(slot)?;
        // SAFETY: the range lies inside the mapping; the protocol gives the
        // caller exclusive use of the slot until it hands it over.
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(self.map.as_mut_ptr().add(range.start), range.len())
        };
        Some(write(bytes))
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_peer_mapping_sees_what_the_other_wrote() {
        let layout = FrameLayout::new(16, 2, 3).unwrap();
        let (fd, host) = FrameArena::create(layout).unwrap();
        let worker = FrameArena::map(&fd, layout).unwrap();
        worker
            .with_slot_mut(1, |slot| {
                slot[..8].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8])
            })
            .unwrap();
        let frame = host.frame(1, 16, 2).unwrap();
        assert_eq!(&frame[..8], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(frame.len(), layout.row_stride() as usize * 2);
        assert_eq!(host.layout(), &layout);
    }

    #[test]
    fn bad_slots_and_sizes_are_refused_without_touching_memory() {
        let layout = FrameLayout::new(16, 2, 3).unwrap();
        let (_fd, arena) = FrameArena::create(layout).unwrap();
        assert!(arena.frame(3, 1, 1).is_none());
        assert!(arena.frame(0, 17, 1).is_none());
        assert!(arena.with_slot_mut(3, |_| ()).is_none());
    }

    #[test]
    fn a_descriptor_smaller_than_the_layout_is_refused() {
        let layout = FrameLayout::new(16, 2, 3).unwrap();
        let small = rustix::fs::memfd_create("small", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        rustix::fs::ftruncate(&small, 100).unwrap();
        let error = FrameArena::map(&small, layout).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }
}
