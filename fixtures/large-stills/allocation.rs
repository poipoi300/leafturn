// SPDX-License-Identifier: MIT OR Apache-2.0

use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicUsize, Ordering},
};

struct MeteredAllocator;
pub static LIVE: AtomicUsize = AtomicUsize::new(0);
pub static PEAK: AtomicUsize = AtomicUsize::new(0);

#[global_allocator]
static ALLOCATOR: MeteredAllocator = MeteredAllocator;

// SAFETY: System supplies the storage and alignment. The counters only observe
// allocations made by this single-test binary.
unsafe impl GlobalAlloc for MeteredAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: The caller supplies a valid allocation layout.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            let previous = LIVE.fetch_add(layout.size(), Ordering::Relaxed);
            PEAK.fetch_max(previous + layout.size(), Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: This pointer and layout came from System in alloc.
        unsafe { System.dealloc(ptr, layout) };
    }
}
