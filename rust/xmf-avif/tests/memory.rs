//! Tests of the decoder and of the encoder when there is not enough memory.
//!
//! They are in their own program, because it replaces the allocator.

#![allow(unused_crate_dependencies)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::fmt::Debug;
use std::sync::atomic::{AtomicUsize, Ordering};

use xmf_avif::{encode, DecodeError, Decoder, EncodeError, Quality};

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

/// Runs an action many times. Each time, another large allocation fails. Returns how many there are.
fn fail_everywhere<T: PartialEq + Debug, E: PartialEq + Debug>(action: impl Fn() -> Result<T, E>, error: E) -> usize {
    let expected = action();
    assert!(expected.is_ok());
    for count in 0.. {
        REMAINING.store(count, Ordering::SeqCst);
        let result = action();
        if REMAINING.swap(NEVER, Ordering::SeqCst) != NEVER {
            assert_eq!(result, expected);
            return count;
        }
        assert_eq!(result.as_ref(), Err(&error), "allocation {count}");
    }
    unreachable!()
}

/// All is in one test, because the others would also use the allocator.
#[test]
fn missing_memory_is_an_error() {
    let files: [&[u8]; 3] = [
        include_bytes!("data/i444-alpha.avif"),
        include_bytes!("data/i420.avif"),
        include_bytes!("data/i420-10bit.avif"),
    ];
    let decode = |file| {
        let mut pixels = Vec::new();
        let len = 83 * 61 * 4;
        pixels.try_reserve(len).map_err(|_| DecodeError::OutOfMemory)?;
        pixels.resize(len, 0);
        Decoder::new(file)?.decode(&mut pixels, 83 * 4)?;
        Ok(pixels)
    };
    for file in files {
        let count = fail_everywhere(|| decode(file), DecodeError::OutOfMemory);
        assert!(count >= 15, "{count} allocations");
    }

    let transparent = decode(files[0]).expect("a good file");
    let opaque = decode(files[1]).expect("a good file");
    for (pixels, least) in [(transparent, 20), (opaque, 10)] {
        let action = || encode(&pixels, 83 * 4, 83, 61, Quality::default());
        let count = fail_everywhere(action, EncodeError::OutOfMemory);
        assert!(count >= least, "{count} allocations");
    }
}
