//! Tests of the encoder when there is not enough memory.
//!
//! They are in their own program, because it replaces the allocator.

use core::cell::Cell;
use std::alloc::{GlobalAlloc, Layout, System};

use xmf_vp9::{
    ConfigError, Decoder, DecoderConfig, EncodeError, Encoder, EncoderConfig, FrameFlags, Image, ImagePlane, Speed,
};

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use safe_arch as _;
use {bytemuck as _, libloading as _, md5 as _, wide as _, xmf_threads as _, xmf_vp9_avx2 as _}; // Used by the library and by other tests.

/// Smallest size of the allocations that can fail. As anywhere else in Rust, the program stops if a smaller one does.
const MIN_SIZE: usize = 64 << 10;

/// Wide enough for two tile columns.
const WIDTH: u32 = 512;
const HEIGHT: u32 = 128;

thread_local! {
    /// Number of large allocations before the one that fails.
    static REMAINING: Cell<Option<usize>> = const { Cell::new(None) };
}

struct FailingAllocator;

// SAFETY: The functions are those of the system, or return null, which is allowed.
unsafe impl GlobalAlloc for FailingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.size() >= MIN_SIZE {
            let remaining = REMAINING.get();
            REMAINING.set(remaining.and_then(|remaining| remaining.checked_sub(1)));
            if remaining == Some(0) {
                return core::ptr::null_mut();
            }
        }
        // SAFETY: The caller respects the conditions of this function.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: The memory comes from `System.alloc`, with the same layout.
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

fn config(speed: Speed) -> EncoderConfig {
    let mut config = EncoderConfig::new(WIDTH, HEIGHT);
    config.bitrate = 100_000;
    // Good enough for packets that are large too, and to notice a wrong reference.
    config.max_quantizer = 10;
    config.speed = speed;
    config
}

/// The luma samples of a picture: gray at first, then all noise, which takes a lot of memory.
fn samples(time: u8) -> Vec<u8> {
    if time == 0 {
        return vec![128; (WIDTH * HEIGHT) as usize];
    }
    let mut state = u32::from(time);
    let sample = || {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 24) as u8
    };
    core::iter::repeat_with(sample)
        .take((WIDTH * HEIGHT) as usize)
        .collect()
}

/// Encodes the picture at `time`. The large allocation number `failure` of the encoder fails, if there is one.
///
/// Returns the packet and whether it is a key frame, then whether an allocation failed.
fn encode_with_failure(
    encoder: &mut Encoder,
    time: u8,
    failure: usize,
) -> (Result<(Vec<u8>, bool), EncodeError>, bool) {
    let (luma, chroma) = (samples(time), vec![128; (WIDTH * HEIGHT / 4) as usize]);
    let plane = |data, width: u32| ImagePlane {
        data,
        stride: width as usize,
    };
    let planes = [
        plane(&luma[..], WIDTH),
        plane(&chroma[..], WIDTH / 2),
        plane(&chroma[..], WIDTH / 2),
    ];
    let image = Image::new(WIDTH, HEIGHT, planes).expect("valid picture");
    let (result, has_failed) = with_failure(failure, || {
        encoder.encode(&image, time.into(), 1, FrameFlags::default())
    });
    let result = result.map(|packet| {
        let packet = packet.expect("no frame is dropped");
        (packet.data.to_vec(), packet.is_key_frame)
    });
    (result, has_failed)
}

fn encode(encoder: &mut Encoder, time: u8) -> (Vec<u8>, bool) {
    let (result, _) = encode_with_failure(encoder, time, usize::MAX);
    result.expect("there is enough memory")
}

/// Average difference between the frame of a packet and the picture at `time`.
fn error_after(decoder: &mut Decoder, packet: &[u8], time: u8) -> u64 {
    decoder.decode(packet).expect("valid packet");
    let [luma, ..] = decoder.next_frame().expect("the frame is shown").planes();
    let decoded_samples = luma.rows().flatten();
    let differences = decoded_samples
        .zip(samples(time))
        .map(|(a, b)| u64::from(a.abs_diff(b)));
    differences.sum::<u64>() / u64::from(WIDTH * HEIGHT)
}

#[test]
fn creation_without_enough_memory_is_an_error() {
    for index in 0.. {
        let (result, has_failed) = with_failure(index, || Encoder::new(config(Speed::Four)));
        if !has_failed {
            assert!(result.is_ok());
            assert!(index >= 12, "{index} allocations");
            return;
        }
        assert_eq!(result.err(), Some(ConfigError::OutOfMemory), "allocation {index}");
    }
}

/// Checks each allocation for the first picture that is all noise. A video can start with it, or with the gray one.
fn check_noise(speed: Speed, starts_with_noise: bool) {
    for index in 0.. {
        let mut encoder = Encoder::new(config(speed)).expect("valid settings");
        let mut decoder = Decoder::new(DecoderConfig::default());
        if !starts_with_noise {
            let (packet, _) = encode(&mut encoder, 0);
            decoder.decode(&packet).expect("valid packet");
        }
        let (result, has_failed) = encode_with_failure(&mut encoder, 1, index);
        if !has_failed {
            assert!(result.is_ok());
            assert!(index >= 4, "{index} allocations");
            return;
        }
        assert_eq!(result, Err(EncodeError::OutOfMemory), "allocation {index}");

        // The next frames do not depend on the one that failed.
        for time in 2..=3 {
            let (packet, is_key) = encode(&mut encoder, time);
            assert_eq!(
                is_key,
                starts_with_noise && time == 2,
                "allocation {index}, picture {time}"
            );
            let error = error_after(&mut decoder, &packet, time);
            assert!(error < 2, "allocation {index}, picture {time}: {error}");
        }
    }
}

#[test]
fn key_frame_without_enough_memory_is_an_error() {
    check_noise(Speed::Nine, true);
}

#[test]
fn inter_frame_without_enough_memory_is_an_error() {
    check_noise(Speed::Nine, false);
}
