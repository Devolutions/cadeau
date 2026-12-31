//! Tests of the encoder when there is not enough memory.
//!
//! They are in their own program, because it replaces the allocator.

#![allow(unused_crate_dependencies, clippy::unwrap_used, clippy::cast_possible_truncation)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::time::Duration;

use xmf_av1::{
    encode_picture, ConfigError, Decoder, EncodeError, Encoder, EncoderConfig, Image, ImagePlane, Packet, PictureConfig,
};

/// Smallest size of the allocations that can fail. The smaller ones do not depend on the picture, or little.
const MIN_SIZE: usize = 4 << 10;

/// Distance between the allocations of a frame that are checked. Builds without optimization would need minutes for all
/// of them.
const STEP: usize = if cfg!(debug_assertions) { 7 } else { 1 };

/// Number of an allocation that never happens.
const NEVER: usize = usize::MAX;

const WIDTH: usize = 512;
const HEIGHT: usize = 320;

thread_local! {
    /// Number of large allocations of this thread before the one that fails.
    static REMAINING: Cell<Option<usize>> = const { Cell::new(None) };
}

struct FailingAllocator;

impl FailingAllocator {
    /// Whether an allocation of this size must fail.
    fn fails(size: usize) -> bool {
        if size < MIN_SIZE {
            return false;
        }
        let remaining = REMAINING.get();
        REMAINING.set(remaining.and_then(|remaining| remaining.checked_sub(1)));
        remaining == Some(0)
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

/// Runs a function whose large allocation number `index` fails. Also returns whether there was one.
fn with_failure<R>(index: usize, run: impl FnOnce() -> R) -> (R, bool) {
    REMAINING.set(Some(index));
    let result = run();
    (result, REMAINING.take().is_none())
}

fn config(threads: usize) -> EncoderConfig {
    let mut config = EncoderConfig::new(WIDTH as u32, HEIGHT as u32);
    config.threads = threads;
    config
}

/// Pictures with lines that move, then with noise, which is like a film.
fn picture(time: usize) -> Vec<u8> {
    let mut state = 1 + time as u32 / 3;
    let mut noise = || {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 24) as u8
    };
    let mut luma: Vec<u8> = (0..HEIGHT)
        .flat_map(|y| {
            let line = (y + 10 * time) % 40;
            (0..WIDTH).map(move |x| if (x * line / 7) % 5 == 1 { 20 } else { 240 })
        })
        .collect();
    if time >= 3 {
        luma[WIDTH * 64..WIDTH * 192]
            .iter_mut()
            .for_each(|sample| *sample = noise());
    }
    luma
}

/// Encodes the picture of a time. The large allocation number `failure` fails. Also returns whether there was one.
fn encode(encoder: &mut Encoder, time: usize, failure: usize) -> (Result<Packet, EncodeError>, bool) {
    let luma = picture(time);
    let chroma = vec![128; WIDTH * HEIGHT / 4];
    let plane = |data, stride| ImagePlane { data, stride };
    let planes = [
        plane(&luma[..], WIDTH),
        plane(&chroma, WIDTH / 2),
        plane(&chroma, WIDTH / 2),
    ];
    let image = Image::new(WIDTH as u32, HEIGHT as u32, planes).unwrap();
    let time = Duration::from_millis(100 * time as u64);
    with_failure(failure, || encoder.encode(&image, time, false))
}

#[test]
fn encoder_is_not_created_without_memory() {
    for index in 0.. {
        let (result, has_failed) = with_failure(index, || Encoder::new(config(1)));
        if !has_failed {
            assert!(result.is_ok() && index > 0);
            return;
        }
        assert_eq!(result.err(), Some(ConfigError::OutOfMemory), "allocation {index}");
    }
}

/// Checks the large allocations for the picture of a time. After the error, the encoder must write a key frame, and the
/// next packets must be valid.
fn check_picture(time: usize, threads: usize) {
    for index in (0..).step_by(STEP) {
        let mut encoder = Encoder::new(config(threads)).unwrap();
        for time in 0..time {
            encode(&mut encoder, time, NEVER).0.unwrap();
        }
        let (result, has_failed) = encode(&mut encoder, time, index);
        if !has_failed {
            assert!(result.is_ok() && index > 0);
            return;
        }
        assert_eq!(result, Err(EncodeError::OutOfMemory), "allocation {index}");
        let mut decoder = Decoder::default();
        for next in time..time + 3 {
            let packet = encode(&mut encoder, next, NEVER).0.unwrap();
            assert_eq!(packet.is_key, next == time, "allocation {index}");
            assert_eq!(decoder.decode(&packet.data), Ok(()), "allocation {index}");
        }
    }
}

#[test]
fn frames_are_errors_without_memory() {
    for time in [0, 1, 4] {
        check_picture(time, 1);
    }
}

#[test]
fn frames_with_threads_are_errors_without_memory() {
    check_picture(0, 3);
}

#[test]
fn single_pictures_are_errors_without_memory() {
    let luma = picture(4);
    let plane = ImagePlane {
        data: &luma[..],
        stride: WIDTH,
    };
    let image = Image::gray(WIDTH as u32, HEIGHT as u32, plane).unwrap();
    for threads in [1, 3] {
        let mut config = PictureConfig::new(75);
        config.threads = threads;
        for index in (0..).step_by(STEP) {
            let (result, has_failed) = with_failure(index, || encode_picture(&image, &config));
            if !has_failed {
                assert!(result.is_ok() && index > 0);
                break;
            }
            assert_eq!(result, Err(EncodeError::OutOfMemory), "allocation {index}");
        }
    }
}
