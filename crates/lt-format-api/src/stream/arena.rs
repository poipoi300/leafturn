#[cfg(not(target_os = "linux"))]
use std::fs::File;
use std::io;
use std::os::fd::OwnedFd;

use memmap2::{MmapOptions, MmapRaw};

use super::layout::FrameLayout;

/// The shared memory the frames of one stream travel in.
///
/// The host creates it and passes the descriptor at `Bind`. Ownership of each
/// slot moves by message (see the module docs): a side touches only the slots
/// it owns. The accessors are `unsafe` because their soundness rests on that
/// protocol and on the caller keeping its own references to a slot from
/// overlapping, which no type here can check. Every access is a bounds-checked
/// byte range inside one mapping, so a peer that breaks the protocol tears
/// pixels; nothing derives a length, an offset or a pointer from slot
/// contents, so it cannot make the other side read or write elsewhere.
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
        if descriptor_len(fd)? < layout.total_bytes() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "frame arena is smaller than its layout",
            ));
        }
        let len = usize::try_from(layout.total_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "arena too large"))?;
        let map = MmapOptions::new().len(len).map_raw(fd)?;
        Ok(Self { map, layout })
    }

    /// The layout the arena was created with.
    #[must_use]
    pub const fn layout(&self) -> &FrameLayout {
        &self.layout
    }

    /// The bytes of a frame in a slot the caller owns, or `None` when
    /// `slot`, `width` and `height` do not describe one.
    ///
    /// # Safety
    ///
    /// The protocol must give the caller the slot, so the peer is not
    /// writing it, and no `&mut` to any part of the slot may exist in this
    /// process while the slice is alive.
    #[must_use]
    pub unsafe fn frame(&self, slot: u32, width: u32, height: u32) -> Option<&[u8]> {
        let range = self.layout.check_frame(slot, width, height).ok()?;
        // SAFETY: the range lies inside the mapping, which lives as long as
        // `self`; the caller upholds the rest.
        Some(unsafe { std::slice::from_raw_parts(self.map.as_ptr().add(range.start), range.len()) })
    }

    /// Lends the whole of a slot the caller owns for writing.
    ///
    /// Returns `None` past the last slot.
    ///
    /// # Safety
    ///
    /// The protocol must give the caller exclusive use of the slot until it
    /// hands it over, and no other reference to any part of the slot may
    /// exist in this process during the call.
    pub unsafe fn with_slot_mut<R>(
        &self,
        slot: u32,
        write: impl FnOnce(&mut [u8]) -> R,
    ) -> Option<R> {
        let range = self.layout.slot_range(slot)?;
        // SAFETY: the range lies inside the mapping; the caller upholds the
        // rest.
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(self.map.as_mut_ptr().add(range.start), range.len())
        };
        Some(write(bytes))
    }
}

#[cfg(target_os = "linux")]
fn descriptor_len(fd: &OwnedFd) -> io::Result<u64> {
    let stat = rustix::fs::fstat(fd)?;
    Ok(u64::try_from(stat.st_size).unwrap_or(0))
}

#[cfg(not(target_os = "linux"))]
fn descriptor_len(fd: &OwnedFd) -> io::Result<u64> {
    Ok(File::from(fd.try_clone()?).metadata()?.len())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_peer_mapping_sees_what_the_other_wrote() {
        let layout = FrameLayout::new(16, 2, 3).unwrap();
        let (fd, host) = FrameArena::create(layout).unwrap();
        let worker = FrameArena::map(&fd, layout).unwrap();
        // SAFETY: this test is the only writer and reader of the arena, and
        // the two never overlap in time.
        let frame = unsafe {
            worker
                .with_slot_mut(1, |slot| {
                    slot[..8].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
                })
                .unwrap();
            host.frame(1, 16, 2).unwrap()
        };
        assert_eq!(&frame[..8], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(frame.len(), layout.row_stride() as usize * 2);
        assert_eq!(host.layout(), &layout);
    }

    #[test]
    fn bad_slots_and_sizes_are_refused_without_touching_memory() {
        let layout = FrameLayout::new(16, 2, 3).unwrap();
        let (_fd, arena) = FrameArena::create(layout).unwrap();
        // SAFETY: the calls are refused before any slice exists.
        unsafe {
            assert!(arena.frame(3, 1, 1).is_none());
            assert!(arena.frame(0, 17, 1).is_none());
            assert!(arena.with_slot_mut(3, |_| ()).is_none());
        }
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
