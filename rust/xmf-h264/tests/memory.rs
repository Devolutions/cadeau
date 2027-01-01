//! Tests of the encoder and the decoder when there is not enough memory.
//!
//! They are in their own program, because it replaces the allocator.

use core::cell::Cell;
use std::alloc::{GlobalAlloc, Layout, System};

use xmf_h264::{
    Complexity, ConfigError, Content, DecodeError, Decoder, DecoderConfig, EncodeError, Encoder, EncoderConfig,
    EntropyCoding, FrameFlags, Image, ImagePlane,
};

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use safe_arch as _;
use {bytemuck as _, libloading as _, md5 as _, wide as _, xmf_mp4 as _, xmf_threads as _, xmf_vp9_avx2 as _}; // Used by the library and by other tests.

/// Smallest size of the allocations that can fail. The smaller ones do not depend on the picture, or little.
const MIN_SIZE: usize = 4 << 10;

/// Number of an allocation that never happens.
const NEVER: usize = usize::MAX;

/// Number of pictures of a sequence.
const COUNT: usize = 3;

thread_local! {
    /// Number of large allocations before the one that fails.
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
            return core::ptr::null_mut();
        }
        // SAFETY: The caller respects the conditions of this function.
        unsafe { System.alloc(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if Self::fails(new_size) {
            return core::ptr::null_mut();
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

type Encoded = Result<Option<Vec<u8>>, EncodeError>;

/// Settings, with pictures of noise where a window moves far away.
struct Sequence {
    config: EncoderConfig,
    pictures: Vec<[Vec<u8>; 3]>,
}

impl Sequence {
    fn new(content: Content, entropy_coding: EntropyCoding) -> Self {
        let (width, height) = (320, 192);
        let mut config = EncoderConfig::new(320, 192);
        config.content = content;
        config.entropy_coding = entropy_coding;
        config.complexity = Complexity::High;
        config.bitrate = 20_000_000;
        config.skip_frames = false;
        config.slices = 2;

        let mut state = 1u32;
        let mut noise = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        };
        let window: Vec<u8> = (0..64 * 64).map(|_| noise()).collect();
        let pictures = (0..COUNT)
            .map(|time| {
                let mut luma: Vec<u8> = (0..width * height).map(|_| noise() >> 2).collect();
                for (y, row) in window.chunks(64).enumerate() {
                    luma[(y + 21 * time + 9) * width + 77 * time + 11..][..64].copy_from_slice(row);
                }
                let chroma = vec![128; width * height / 4];
                [luma, chroma.clone(), chroma]
            })
            .collect();
        Self { config, pictures }
    }

    fn new_encoder(&self) -> Encoder {
        Encoder::new(self.config.clone()).expect("valid settings")
    }

    /// Encodes a picture. The large allocation number `failure` of the encoder fails. Also returns whether there was one.
    fn encode(&self, encoder: &mut Encoder, index: usize, is_key: bool, failure: usize) -> (Encoded, bool) {
        let width = self.config.width as usize;
        let [luma, cb, cr] = &self.pictures[index];
        let plane = |data, stride| ImagePlane { data, stride };
        let planes = [plane(&luma[..], width), plane(cb, width / 2), plane(cr, width / 2)];
        let image = Image::new(self.config.width, self.config.height, planes).expect("valid picture");
        let time = 33 * i64::try_from(index).expect("small number");
        let mut flags = FrameFlags::default();
        flags.force_key_frame = is_key;
        let (result, has_failed) = with_failure(failure, || encoder.encode(&image, time, flags));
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
    /// After the error, the encoder must write a key frame, and all the next packets must be valid.
    fn check_picture(&self, time: usize) -> usize {
        for index in 0.. {
            let mut encoder = self.new_encoder();
            for time in 0..time {
                let (packet, _) = self.encode(&mut encoder, time, false, NEVER);
                assert!(matches!(packet, Ok(Some(_))));
            }
            let (result, has_failed) = self.encode(&mut encoder, time, false, index);
            if !has_failed {
                assert!(matches!(result, Ok(Some(_))));
                return index;
            }
            assert!(result == Err(EncodeError::OutOfMemory), "allocation {index}");
            let mut decoder = Decoder::new(DecoderConfig::default());
            for time in time..COUNT {
                let (packet, _) = self.encode(&mut encoder, time, false, NEVER);
                let packet = packet.expect("enough memory").expect("no skipped frame");
                assert_eq!(decoder.decode(&packet), Ok(()), "allocation {index}, picture {time}");
            }
        }
        unreachable!()
    }
}

#[test]
fn encoder_reports_missing_memory() {
    for content in [Content::Screen, Content::Camera] {
        for entropy_coding in [EntropyCoding::Cavlc, EntropyCoding::Cabac] {
            let sequence = Sequence::new(content, entropy_coding);
            let created = sequence.check_creation();
            let counts: Vec<_> = (0..COUNT).map(|time| sequence.check_picture(time)).collect();
            assert!(created >= 15, "{created} allocations");
            assert!(counts.iter().sum::<usize>() >= 6, "{counts:?} allocations");
        }
    }
}

#[test]
fn decoder_reports_missing_memory() {
    let sequence = Sequence::new(Content::Camera, EntropyCoding::Cabac);
    let mut encoder = sequence.new_encoder();
    let packets: Vec<_> = (0..COUNT)
        .map(|time| {
            let (packet, _) = sequence.encode(&mut encoder, time, true, NEVER);
            packet.expect("enough memory").expect("no skipped frame")
        })
        .collect();
    for index in 0.. {
        let mut decoder = Decoder::new(DecoderConfig::default());
        let (result, has_failed) = with_failure(index, || decoder.decode(&packets[0]));
        if !has_failed {
            assert_eq!(result, Ok(()));
            assert!(index >= 5, "{index} allocations");
            return;
        }
        assert_eq!(result, Err(DecodeError::OutOfMemory), "allocation {index}");
        for packet in &packets[1..] {
            assert_eq!(decoder.decode(packet), Ok(()), "allocation {index}");
        }
    }
}
