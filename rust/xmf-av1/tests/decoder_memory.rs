//! Tests of the decoder when there is not enough memory.
//!
//! They are in their own program, because it replaces the allocator.

#![allow(unused_crate_dependencies)]

#[path = "decoding/media.rs"]
#[allow(dead_code)] // The other tests use more of it.
mod media;

use std::alloc::{GlobalAlloc, Layout, System};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::{env, fs};

use xmf_av1::{DecodeError, Decoder};

use media::{decoder, fixture, frame_md5, read_packets, FIXTURES};

/// Smallest size of the allocations that can fail. The smaller ones do not depend on the size of the frame.
///
/// It is low, because the test streams have small frames.
const MIN_SIZE: usize = 2 << 10;

/// Distance between the allocations that are checked. Builds without optimization would need minutes for all of them.
const STEP: usize = if cfg!(debug_assertions) { 7 } else { 1 };

/// Number of an allocation that never happens.
const NEVER: usize = usize::MAX;

/// Number of large allocations before the one that fails. The threads of the decoder also use it.
static REMAINING: AtomicUsize = AtomicUsize::new(NEVER);

/// Only one test at a time can use [`REMAINING`].
static LOCK: Mutex<()> = Mutex::new(());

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

/// Decodes packets until an error. The large allocation number `failure` fails. Also returns whether there was one.
fn decode(decoder: &mut Decoder, packets: &[Vec<u8>], failure: usize) -> (Result<(), DecodeError>, bool) {
    REMAINING.store(failure, Ordering::SeqCst);
    let result = packets.iter().try_for_each(|packet| decoder.decode(packet));
    (result, REMAINING.swap(NEVER, Ordering::SeqCst) == NEVER)
}

/// MD5 of the frames of some packets.
fn frames(decoder: &mut Decoder, packets: &[Vec<u8>]) -> Vec<Option<String>> {
    let frame = |packet: &Vec<u8>| {
        decoder.decode(packet).expect("there is enough memory");
        decoder.next_frame().map(frame_md5)
    };
    packets.iter().map(frame).collect()
}

/// Checks the large allocations for the first packets of a stream, and returns about how many there are. After the
/// error, the decoder must work again at the key frame.
fn check(name: &str, packets: &[Vec<u8>], threads: usize) -> usize {
    let _lock = LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    // Later frames use the memory of the first ones.
    let packets = &packets[..packets.len().min(4)];
    let expected = frames(&mut decoder(threads), &packets[..1]);
    for index in (0..).step_by(STEP) {
        let mut decoder = decoder(threads);
        let (result, has_failed) = decode(&mut decoder, packets, index);
        if !has_failed {
            assert_eq!(result, Ok(()), "{name}");
            return index;
        }
        assert_eq!(result, Err(DecodeError::OutOfMemory), "{name}, allocation {index}");
        assert!(decoder.next_frame().is_none(), "{name}, allocation {index}");
        assert_eq!(
            frames(&mut decoder, &packets[..1]),
            expected,
            "{name}, allocation {index}"
        );
    }
    unreachable!()
}

#[test]
fn missing_memory_is_an_error() {
    for name in FIXTURES {
        let count = check(name, &fixture(name), 1);
        assert!(count >= 25, "{name}: {count} allocations");
    }
}

#[test]
fn missing_memory_of_threads_is_an_error() {
    // With one tile, the filters have their own thread. With several, the tiles have theirs.
    for name in ["screen", "tiles", "i420-10bit-grain"] {
        let count = check(name, &fixture(name), 3);
        assert!(count >= 25, "{name}: {count} allocations");
    }
}

#[test]
#[ignore = "needs XMF_AV1_VECTORS"]
fn missing_memory_is_an_error_for_the_test_vectors() {
    let folder = PathBuf::from(env::var_os("XMF_AV1_VECTORS").expect("XMF_AV1_VECTORS is set"));
    let files = fs::read_dir(folder).expect("the folder exists");
    for path in files.map(|file| file.expect("the folder can be read").path()) {
        if path.extension().is_some_and(|extension| extension == "ivf") {
            let packets = read_packets(&path);
            for threads in [1, 3] {
                check(&path.display().to_string(), &packets, threads);
            }
        }
    }
}
