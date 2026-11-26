//! The fixed mmap threshold, observed through glibc's own counters. Its own
//! test binary, because the threshold is process-wide.

#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod glibc {
    use std::hint::black_box;

    use lt_platform::allocator::{MMAP_THRESHOLD, fix_mmap_threshold};

    /// Bytes glibc currently holds in mapped blocks.
    fn mapped_bytes() -> usize {
        // SAFETY: `mallinfo2` only reads allocator statistics.
        unsafe { libc::mallinfo2() }.hblkhd
    }

    /// Whether a page-sized buffer gets its own mapping while it is alive.
    fn page_buffer_is_mapped() -> bool {
        let before = mapped_bytes();
        let page = black_box(vec![1_u8; 4 * MMAP_THRESHOLD]);
        let mapped = mapped_bytes() >= before + page.len();
        drop(page);
        mapped
    }

    #[test]
    fn freed_page_buffers_do_not_move_later_ones_into_the_heap() {
        // glibc's default raises its threshold to the size of each mapped
        // block the program frees, so the second buffer here would come from
        // the heap and stay resident after it is dropped.
        assert!(
            fix_mmap_threshold(),
            "the environment set its own threshold, or glibc rejected 1 MiB"
        );
        assert!(page_buffer_is_mapped());
        assert!(page_buffer_is_mapped());
        assert!(page_buffer_is_mapped());
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
#[test]
fn other_allocators_are_left_alone() {
    assert!(!lt_platform::allocator::fix_mmap_threshold());
}
