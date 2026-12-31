//! Tests of the encoder when there is not enough memory.
//!
//! They are in their own program, because it replaces the allocator.

use core::cell::Cell;
use std::alloc::{GlobalAlloc, Layout, System};

use xmf_vp8::{
    encode_key_frame, ConfigError, EncodeError, Encoder, EncoderConfig, FrameFlags, Image, ImagePlane, Speed,
};

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use safe_arch as _;
use {bytemuck as _, libloading as _, md5 as _, wide as _, xmf_threads as _}; // Used by the library and by other tests.

/// Smallest size of the allocations that can fail. It is above the sizes that do not depend on the picture.
const MIN_SIZE: usize = 8 << 10;

/// Number of an allocation that never happens.
const NEVER: usize = usize::MAX;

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

/// Pictures that are all noise, or gray.
struct Sequence {
    config: EncoderConfig,
    is_noisy: bool,
}

impl Sequence {
    /// Time of the last picture. The first one has the time 0.
    const LAST: u32 = 2;

    fn new(width: u32, height: u32, is_noisy: bool) -> Self {
        let mut config = EncoderConfig::new(width, height);
        config.bitrate = 100_000;
        config.speed = Speed::Fixed(8);
        Self { config, is_noisy }
    }

    fn new_encoder(&self) -> Encoder {
        Encoder::new(self.config.clone()).expect("valid settings")
    }

    /// Encodes a picture. The large allocation number `failure` of the encoder fails. Also returns whether there was one.
    fn encode(&self, encoder: &mut Encoder, time: u32, failure: usize) -> (Encoded, bool) {
        let (width, height) = (self.config.width as usize, self.config.height as usize);
        let mut state = time;
        let mut luma = vec![128; width * height];
        if self.is_noisy {
            for sample in &mut luma {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *sample = (state >> 24) as u8;
            }
        }
        let chroma = vec![128; width * height / 4];
        let plane = |data, stride| ImagePlane { data, stride };
        let planes = [
            plane(&luma[..], width),
            plane(&chroma[..], width / 2),
            plane(&chroma[..], width / 2),
        ];
        let image = Image::new(self.config.width, self.config.height, planes).expect("valid picture");

        let (result, has_failed) = with_failure(failure, move || {
            encoder.encode(&image, time.into(), 1, FrameFlags::default())
        });
        (
            result.map(|packet| packet.map(|packet| packet.data.to_vec())),
            has_failed,
        )
    }

    /// Checks each allocation of the creation of an encoder. Returns their number.
    fn check_creation(&self) -> usize {
        for index in 0.. {
            let (result, has_failed) = with_failure(index, || Encoder::new(self.config.clone()));
            if !has_failed {
                assert!(result.is_ok());
                return index;
            }
            assert_eq!(result.err(), Some(ConfigError::OutOfMemory), "allocation {index}");
        }
        unreachable!()
    }

    /// Checks each allocation for the picture at `time`. Returns their number.
    ///
    /// After the error, the encoder must give the same packets as if there had been none.
    fn check_picture(&self, time: u32) -> usize {
        let mut encoder = self.new_encoder();
        let expected: Vec<_> = (0..=Self::LAST)
            .map(|time| self.encode(&mut encoder, time, NEVER).0)
            .collect();
        assert!(expected.iter().all(|packet| matches!(packet, Ok(Some(_)))));

        for index in 0.. {
            let mut encoder = self.new_encoder();
            for time in 0..time {
                let _ = self.encode(&mut encoder, time, NEVER);
            }
            let (result, has_failed) = self.encode(&mut encoder, time, index);
            if !has_failed {
                assert!(result == expected[time as usize]);
                return index;
            }
            assert!(result == Err(EncodeError::OutOfMemory), "allocation {index}");
            for time in time..=Self::LAST {
                let (packet, _) = self.encode(&mut encoder, time, NEVER);
                assert!(packet == expected[time as usize], "allocation {index}, picture {time}");
            }
        }
        unreachable!()
    }
}

#[test]
fn single_pictures_that_do_not_fit_are_errors() {
    let (width, height) = (2048u32, 1040u32);
    let (row_len, rows) = (width as usize, height as usize);
    let (luma, chroma) = (vec![128; row_len * rows], vec![128; row_len * rows / 4]);
    let plane = |data, stride| ImagePlane { data, stride };
    let planes = [
        plane(&luma[..], row_len),
        plane(&chroma[..], row_len / 2),
        plane(&chroma[..], row_len / 2),
    ];
    let image = Image::new(width, height, planes).expect("valid picture");
    let failures = (0..)
        .map(|index| (index, with_failure(index, || encode_key_frame(&image, 20))))
        .find(|(index, (result, has_failed))| {
            assert_eq!(result.is_err(), *has_failed, "allocation {index}");
            assert!(
                !has_failed || *result == Err(EncodeError::OutOfMemory),
                "allocation {index}"
            );
            !has_failed
        });
    assert!(failures.is_some_and(|(count, _)| count >= 15));
}

type Encoded = Result<Option<Vec<u8>>, EncodeError>;

#[test]
fn coefficients_and_packets_that_do_not_fit_are_errors() {
    let sequence = Sequence::new(160, 160, true);
    let count: usize = (0..=Sequence::LAST).map(|time| sequence.check_picture(time)).sum();
    assert!(count >= 6, "{count} allocations");
}

#[test]
fn state_of_large_pictures_that_does_not_fit_is_an_error() {
    // There is more than one macroblock for each byte of `MIN_SIZE`.
    let sequence = Sequence::new(2048, 1040, false);
    let count = sequence.check_creation();
    assert!(count >= 22, "{count} allocations");

    let mut expected = sequence.new_encoder();
    let mut encoder = sequence.new_encoder();
    for time in 0..=1 {
        // Four vectors, two times.
        for index in 0..8 {
            let result = sequence.encode(&mut encoder, time, index);
            assert!(result == (Err(EncodeError::OutOfMemory), true), "allocation {index}");
        }
        let packet = sequence.encode(&mut encoder, time, 8);
        assert!(matches!(packet, (Ok(Some(_)), false)), "picture {time}");
        assert!(packet == sequence.encode(&mut expected, time, NEVER), "picture {time}");
    }
}

/// Only the allocations of the thread that calls the encoder can fail. Which ones these are changes from one run to the
/// next.
#[test]
fn threads_do_not_hide_missing_memory() {
    let mut sequence = Sequence::new(496, 400, true);
    sequence.config.threads = 2;
    let count = sequence.check_creation();
    assert!(count >= 30, "{count} allocations");
    for time in 0..=Sequence::LAST {
        sequence.check_picture(time);
    }
}
