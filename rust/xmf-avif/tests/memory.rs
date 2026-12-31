//! Tests of the decoder when there is not enough memory.
//!
//! They are in their own program, because it replaces the allocator.

#![allow(unused_crate_dependencies)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use xmf_avif::{DecodeError, Decoder};

/// Smallest size of the allocations that can fail. The smaller ones do not depend on the size of the picture.
const MIN_SIZE: usize = 2 << 10;

/// Number of an allocation that never happens.
const NEVER: usize = usize::MAX;

/// Number of large allocations before the one that fails.
static REMAINING: AtomicUsize = AtomicUsize::new(NEVER);

struct FailingAllocator;

impl FailingAllocator {
    /// Whether an allocation of this size must fail.
    fn fails(size: usize) -> bool {
        // After 0, this goes to `NEVER`: only one allocation fails.
        let next = |remaining: usize| (remaining != NEVER).then(|| remaining.wrapping_sub(1));
        size >= MIN_SIZE && REMAINING.fetch_update(Ordering::SeqCst, Ordering::SeqCst, next) == Ok(0)
    }
}

// SAFETY: The functions are those of the system, or return null, which is allowed.
unsafe impl GlobalAlloc for FailingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if Self::fails(layout.size()) {
            return std::ptr::null_mut();
        }
        // SAFETY: The caller respects the conditions of this function.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if Self::fails(layout.size()) {
            return std::ptr::null_mut();
        }
        // SAFETY: The caller respects the conditions of this function.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if Self::fails(new_size) {
            return std::ptr::null_mut();
        }
        // SAFETY: The memory comes from `System`, and the caller respects the conditions of this function.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: The memory comes from `System`, with the same layout.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: FailingAllocator = FailingAllocator;

/// Decodes a file. The large allocation number `failure` fails. Also returns whether there was one.
fn decode(file: &[u8], pixels: &mut [u8], failure: usize) -> (Result<(), DecodeError>, bool) {
    REMAINING.store(failure, Ordering::SeqCst);
    let result = Decoder::new(file).and_then(|decoder| decoder.decode(pixels, decoder.width() as usize * 4));
    (result, REMAINING.swap(NEVER, Ordering::SeqCst) == NEVER)
}

#[test]
fn missing_memory_is_an_error() {
    let files: [&[u8]; 3] = [
        include_bytes!("data/i444-alpha.avif"),
        include_bytes!("data/i420.avif"),
        include_bytes!("data/i420-10bit.avif"),
    ];
    let mut pixels = vec![0; 83 * 61 * 4];
    for file in files {
        let mut count = 0;
        loop {
            let (result, has_failed) = decode(file, &mut pixels, count);
            if !has_failed {
                assert_eq!(result, Ok(()));
                break;
            }
            assert_eq!(result, Err(DecodeError::OutOfMemory), "allocation {count}");
            count += 1;
        }
        assert!(count >= 15, "{count} allocations");
    }
}
