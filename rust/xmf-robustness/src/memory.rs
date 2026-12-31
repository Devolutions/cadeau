//! Counts the memory in use.

use core::cell::Cell;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

static USED: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// Size of the largest allocation of this thread since the last call of `take_largest`.
    static LARGEST: Cell<usize> = const { Cell::new(0) };
}

/// Memory of the whole program, in bytes.
pub(crate) fn used() -> usize {
    USED.load(Ordering::Relaxed)
}

/// Size of the largest allocation of this thread since the last call, in bytes.
pub(crate) fn take_largest() -> usize {
    LARGEST.replace(0)
}

fn add(size: usize) {
    USED.fetch_add(size, Ordering::Relaxed);
    LARGEST.set(LARGEST.get().max(size));
}

pub(crate) struct CountingAllocator;

// SAFETY: The functions are those of the system. Counting does not allocate: the variable of the thread has a constant
// initial value, and nothing to drop.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        add(layout.size());
        // SAFETY: The caller respects the conditions of this function.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        add(layout.size());
        // SAFETY: The caller respects the conditions of this function.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        add(new_size);
        USED.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: The memory comes from `System`, and the caller respects the conditions of this function.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        USED.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: The memory comes from `System`, with the same layout.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;
