/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! The system allocator of macOS keeps large blocks that were freed, for example those of decoded
//! images, and has no interface to release them. This maps such blocks directly instead, so that
//! their memory returns to the system at once.

use std::alloc::{GlobalAlloc, Layout, System};
use std::ptr;
use std::sync::LazyLock;

/// Blocks of at least this size are mapped directly.
const LARGE: usize = 1024 * 1024;

/// The smallest page size on Apple platforms. Mappings are aligned to at least this.
const MINIMUM_PAGE_SIZE: usize = 4096;

/// Shows these mappings as `Memory Tag 240` in tools such as vmmap.
const TAG: i32 = 240 << 24;

pub struct Allocator;

/// This only depends on the layout, so that it is known how a block was allocated.
fn is_large(size: usize, align: usize) -> bool {
    size >= LARGE && align <= MINIMUM_PAGE_SIZE
}

fn mapped_size(size: usize) -> Option<usize> {
    // SAFETY: Reading the page size has no preconditions.
    static PAGE_SIZE: LazyLock<usize> =
        LazyLock::new(|| unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize);
    size.checked_next_multiple_of(*PAGE_SIZE)
}

fn map(size: usize) -> *mut u8 {
    let Some(size) = mapped_size(size) else {
        return ptr::null_mut();
    };
    // SAFETY: This creates a new mapping and does not affect others.
    let address = unsafe {
        libc::mmap(
            ptr::null_mut(),
            size,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANON,
            TAG,
            0,
        )
    };
    if address == libc::MAP_FAILED {
        ptr::null_mut()
    } else {
        address.cast()
    }
}

/// # Safety
///
/// The block must come from [`map`] with the same size.
unsafe fn unmap(block: *mut u8, size: usize) {
    if let Some(size) = mapped_size(size) {
        unsafe { libc::munmap(block.cast(), size) };
    }
}

// SAFETY: Mappings are aligned to pages, do not overlap, and stay valid until they are unmapped.
// Everything else is forwarded to the system allocator.
unsafe impl GlobalAlloc for Allocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if is_large(layout.size(), layout.align()) {
            map(layout.size())
        } else {
            unsafe { System.alloc(layout) }
        }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if is_large(layout.size(), layout.align()) {
            // New mappings are filled with zeros.
            map(layout.size())
        } else {
            unsafe { System.alloc_zeroed(layout) }
        }
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        if is_large(layout.size(), layout.align()) {
            unsafe { unmap(block, layout.size()) }
        } else {
            unsafe { System.dealloc(block, layout) }
        }
    }

    unsafe fn realloc(&self, block: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let was_large = is_large(layout.size(), layout.align());
        let is_large = is_large(new_size, layout.align());
        if !was_large && !is_large {
            return unsafe { System.realloc(block, layout, new_size) };
        }
        if was_large &&
            is_large &&
            let (Some(old_mapped), Some(new_mapped)) =
                (mapped_size(layout.size()), mapped_size(new_size)) &&
            new_mapped <= old_mapped
        {
            if new_mapped < old_mapped {
                unsafe { libc::munmap(block.add(new_mapped).cast(), old_mapped - new_mapped) };
            }
            return block;
        }
        // SAFETY: The caller guarantees that the new size is valid for the alignment.
        unsafe {
            let new_layout = Layout::from_size_align_unchecked(new_size, layout.align());
            let new_block = self.alloc(new_layout);
            if !new_block.is_null() {
                ptr::copy_nonoverlapping(block, new_block, layout.size().min(new_size));
                self.dealloc(block, layout);
            }
            new_block
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_blocks_keep_their_contents_when_resized() {
        let sizes = [
            10,
            LARGE - 1,
            LARGE,
            LARGE + 1,
            5 * LARGE + 123,
            5 * LARGE,
            2 * LARGE,
            LARGE - 1,
            3 * LARGE,
            7,
        ];
        for align in [1, 16, 4096, 1 << 16] {
            unsafe {
                let mut layout = Layout::from_size_align(sizes[0], align).unwrap();
                let mut block = Allocator.alloc_zeroed(layout);
                for new_size in sizes.into_iter().skip(1) {
                    let content = std::slice::from_raw_parts_mut(block, layout.size());
                    for (index, byte) in content.iter_mut().enumerate() {
                        *byte = (index % 251) as u8;
                    }
                    let kept = layout.size().min(new_size);
                    block = Allocator.realloc(block, layout, new_size);
                    assert!(!block.is_null());
                    assert_eq!(block as usize % align, 0);
                    let content = std::slice::from_raw_parts(block, kept);
                    assert!(
                        content
                            .iter()
                            .enumerate()
                            .all(|(index, byte)| *byte == (index % 251) as u8)
                    );
                    layout = Layout::from_size_align(new_size, align).unwrap();
                }
                Allocator.dealloc(block, layout);
            }
        }
    }

    #[test]
    fn test_large_zeroed_blocks() {
        let layout = Layout::from_size_align(LARGE + 5, 8).unwrap();
        unsafe {
            for _ in 0..4 {
                let block = Allocator.alloc_zeroed(layout);
                let content = std::slice::from_raw_parts_mut(block, layout.size());
                assert!(content.iter().all(|byte| *byte == 0));
                content.fill(1);
                Allocator.dealloc(block, layout);
            }
        }
    }
}
