use std::io;
use std::ops::Range;
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, OwnedHandle};
use std::ptr::null;
use std::sync::atomic::{AtomicU8, Ordering, fence};

use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE,
    UnmapViewOfFile,
};

/// A fixed-length view of an unnamed, page-file-backed section.
pub struct Arena {
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    bytes: usize,
}

// SAFETY: moving a mapped view between threads does not invalidate its address.
// Rust only accesses it through a borrow of the owning view.
unsafe impl Send for Arena {}

impl Arena {
    /// Creates a section for a worker and maps the host view for reading.
    ///
    /// # Errors
    ///
    /// Invalid size or section creation/mapping failure.
    pub fn create(bytes: usize) -> io::Result<(OwnedHandle, Self)> {
        if bytes == 0 || bytes > isize::MAX as usize {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let bytes64 = bytes as u64;
        let lo = u32::try_from(bytes64 & u64::from(u32::MAX)).expect("low 32 bits");
        let hi = u32::try_from(bytes64 >> 32).expect("high 32 bits");
        // SAFETY: no file, name or security attributes are passed. The kernel
        // creates a new page-file section with fixed length and zeroed pages.
        let section = super::own(unsafe {
            CreateFileMappingW(INVALID_HANDLE_VALUE, null(), PAGE_READWRITE, hi, lo, null())
        })?;
        let view = Self::map(section.as_handle(), bytes)?;
        Ok((section, view))
    }

    fn map(section: BorrowedHandle<'_>, bytes: usize) -> io::Result<Self> {
        if bytes == 0 || bytes > isize::MAX as usize {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        // SAFETY: the kernel validates the section handle, requested rights and
        // range. The mapped view keeps the backing section alive on its own.
        let view = unsafe { MapViewOfFile(section.as_raw_handle(), FILE_MAP_WRITE, 0, 0, bytes) };
        if view.Value.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { view, bytes })
    }

    /// The logical capacity announced in the worker handshake.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.bytes
    }

    /// Copies a published range into process-owned memory.
    #[must_use]
    pub fn snapshot(&self, range: Range<usize>) -> Option<Vec<u8>> {
        if range.start > range.end || range.end > self.bytes {
            return None;
        }
        fence(Ordering::Acquire);
        Some(
            range
                .map(|offset| self.byte(offset).load(Ordering::Relaxed))
                .collect(),
        )
    }

    fn byte(&self, offset: usize) -> &AtomicU8 {
        debug_assert!(offset < self.bytes);
        // SAFETY: the section is mapped read-write and AtomicU8 has byte
        // alignment. The public API only uses atomic access and never hands
        // out references to the underlying byte storage.
        unsafe { AtomicU8::from_ptr(self.view.Value.cast::<u8>().add(offset)) }
    }
}

impl Drop for Arena {
    fn drop(&mut self) {
        // SAFETY: this is the view returned by MapViewOfFile, owned by self.
        unsafe { UnmapViewOfFile(self.view) };
    }
}

/// The worker's writable view of its output section.
pub struct OutputArena(Arena);

impl OutputArena {
    /// Maps the worker's section for writing decoded pixels.
    ///
    /// # Safety
    ///
    /// The section must be a dedicated `Arena::create` section. All section
    /// access uses the arena API so both views use atomic byte operations.
    ///
    /// # Errors
    ///
    /// Invalid size or mapping failure.
    pub unsafe fn map(section: BorrowedHandle<'_>, bytes: usize) -> io::Result<Self> {
        Arena::map(section, bytes).map(Self)
    }

    /// The logical capacity announced in the worker handshake.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.0.capacity()
    }

    /// Copies pixels into the arena if they fit. The worker publishes the
    /// completed writes via its next protocol message.
    pub fn write(&mut self, offset: usize, bytes: &[u8]) {
        let Some(end) = offset
            .checked_add(bytes.len())
            .filter(|&end| end <= self.capacity())
        else {
            return;
        };
        for (index, &byte) in (offset..end).zip(bytes) {
            self.0.byte(index).store(byte, Ordering::Relaxed);
        }
        fence(Ordering::Release);
    }
}
