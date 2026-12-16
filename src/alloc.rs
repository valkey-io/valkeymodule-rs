use std::alloc::{GlobalAlloc, Layout};

use crate::raw;

/// Panics with a message without using an allocator.
/// Useful when using the allocator should be avoided or it is
/// inaccessible. The default [std::panic] performs allocations and so
/// will cause a double panic without a meaningful message if the
/// allocator can't be used. This function makes sure we can panic with
/// a reasonable message even without the allocator working.
fn allocation_free_panic(message: &'static str) -> ! {
    use std::os::unix::io::AsRawFd;

    let _ = nix::unistd::write(std::io::stderr().as_raw_fd(), message.as_bytes());

    std::process::abort();
}

const VALKEY_ALLOCATOR_NOT_AVAILABLE_MESSAGE: &str =
    "Critical error: the Valkey Allocator isn't available.\n";

/// The alignment every block from the server's allocator is assumed to have:
/// 16 bytes on 64-bit targets and 8 on 32-bit ones. jemalloc, tcmalloc, glibc
/// and the macOS libc all provide it for sizes that are a multiple of it.
const SERVER_ALIGN: usize = 2 * std::mem::size_of::<usize>();

/// Rounds the size of `layout` up to its alignment. Allocators only promise
/// [`SERVER_ALIGN`] for blocks that are at least that large.
const fn padded_size(layout: Layout) -> usize {
    (layout.size() + layout.align() - 1) & !(layout.align() - 1)
}

/// Allocates a block for `layout` with `server_alloc`, which takes a size and
/// returns a block aligned to [`SERVER_ALIGN`], or null.
///
/// The module API has no aligned allocation, so for a larger alignment this
/// asks for `align` extra bytes, returns the first aligned address past the
/// start of the block, and stores the start of the block in the word before
/// that address, where [`server_block`] finds it.
unsafe fn alloc_aligned(layout: Layout, server_alloc: impl FnOnce(usize) -> *mut u8) -> *mut u8 {
    let size = padded_size(layout);
    if layout.align() <= SERVER_ALIGN {
        return server_alloc(size);
    }

    // Cannot overflow: a `Layout`'s padded size is at most `isize::MAX`.
    let block = server_alloc(size + layout.align());
    if block.is_null() {
        return block;
    }
    // Between one word and `align` bytes, because `block` is word-aligned.
    let offset = layout.align() - (block as usize & (layout.align() - 1));
    let ptr = block.add(offset);
    ptr.cast::<*mut u8>().sub(1).write(block);
    ptr
}

/// Returns the block that the server allocated for `ptr`, which must come from
/// [`alloc_aligned`] with the same `layout`.
unsafe fn server_block(ptr: *mut u8, layout: Layout) -> *mut u8 {
    if layout.align() <= SERVER_ALIGN {
        ptr
    } else {
        ptr.cast::<*mut u8>().sub(1).read()
    }
}

/// Defines the Valkey allocator. This allocator delegates the allocation
/// and deallocation tasks to the Valkey server when available, otherwise
/// it panics.
///
/// A block whose layout asks for more than 16-byte alignment (8 on 32-bit
/// targets) does not start where the server's own block starts. Release it only
/// through this allocator, and never pass it to a module API function that
/// expects the start of a block: `RedisModule_Free`, `RedisModule_Realloc`,
/// `RedisModule_DefragAlloc`, `RedisModule_MallocSize` or
/// `RedisModule_MallocUsableSize`.
#[derive(Copy, Clone)]
pub struct ValkeyAlloc;

unsafe impl GlobalAlloc for ValkeyAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if cfg!(feature = "enable-system-alloc") {
            return std::alloc::System.alloc(layout);
        }

        match raw::RedisModule_Alloc {
            Some(alloc) => alloc_aligned(layout, |size| alloc(size).cast()),
            None => allocation_free_panic(VALKEY_ALLOCATOR_NOT_AVAILABLE_MESSAGE),
        }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if cfg!(feature = "enable-system-alloc") {
            return std::alloc::System.alloc_zeroed(layout);
        }

        match raw::RedisModule_Calloc {
            Some(calloc) => alloc_aligned(layout, |size| calloc(1, size).cast()),
            None => allocation_free_panic(VALKEY_ALLOCATOR_NOT_AVAILABLE_MESSAGE),
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if cfg!(feature = "enable-system-alloc") {
            return std::alloc::System.dealloc(ptr, layout);
        }
        match raw::RedisModule_Free {
            Some(f) => f(server_block(ptr, layout).cast()),
            None => allocation_free_panic(VALKEY_ALLOCATOR_NOT_AVAILABLE_MESSAGE),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::alloc::System;

    /// A server allocator that keeps only the minimum promise: each block is
    /// aligned to `SERVER_ALIGN` and to nothing larger, as a libc malloc may do.
    struct MinimallyAligned {
        arena: *mut u8,
        arena_layout: Layout,
        requested: usize,
    }

    impl MinimallyAligned {
        fn new() -> Self {
            let arena_layout = Layout::from_size_align(64 * 1024, 8192).unwrap();
            let arena = unsafe { System.alloc_zeroed(arena_layout) };
            assert!(!arena.is_null());
            Self {
                arena,
                arena_layout,
                requested: 0,
            }
        }

        fn block(&self) -> *mut u8 {
            unsafe { self.arena.add(SERVER_ALIGN) }
        }

        fn alloc(&mut self, size: usize) -> *mut u8 {
            assert!(SERVER_ALIGN + size <= self.arena_layout.size());
            self.requested = size;
            self.block()
        }
    }

    impl Drop for MinimallyAligned {
        fn drop(&mut self) {
            unsafe { System.dealloc(self.arena, self.arena_layout) };
        }
    }

    #[test]
    fn large_alignments_are_honoured_on_a_minimally_aligned_block() {
        for align in [32, 64, 128, 4096] {
            for size in [1, align - 1, align, 3 * align + 5] {
                let layout = Layout::from_size_align(size, align).unwrap();
                let mut server = MinimallyAligned::new();
                let ptr = unsafe { alloc_aligned(layout, |size| server.alloc(size)) };

                assert_eq!(ptr as usize % align, 0, "{layout:?}");
                let end = server.block() as usize + server.requested;
                assert!(ptr as usize + size <= end, "{layout:?}");
                // The bytes handed out are untouched, so a zeroed block stays zeroed.
                let bytes = unsafe { std::slice::from_raw_parts(ptr, size) };
                assert!(bytes.iter().all(|byte| *byte == 0), "{layout:?}");

                unsafe { ptr.write_bytes(0xff, size) };
                assert_eq!(unsafe { server_block(ptr, layout) }, server.block());
            }
        }
    }

    #[test]
    fn small_alignments_use_the_server_block_as_is() {
        for align in [1, 2, 4, 8, SERVER_ALIGN] {
            let layout = Layout::from_size_align(3 * align + 1, align).unwrap();
            let mut server = MinimallyAligned::new();
            let ptr = unsafe { alloc_aligned(layout, |size| server.alloc(size)) };

            assert_eq!(ptr, server.block());
            assert_eq!(server.requested, 4 * align);
            assert_eq!(unsafe { server_block(ptr, layout) }, ptr);
        }
    }

    #[test]
    fn a_failed_allocation_returns_null() {
        for align in [8, 64] {
            let layout = Layout::from_size_align(64, align).unwrap();
            let ptr = unsafe { alloc_aligned(layout, |_| std::ptr::null_mut()) };
            assert!(ptr.is_null());
        }
    }
}
