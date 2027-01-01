//! Tests of the encoders and of the AV1 decoder when there is not enough memory.
//!
//! They are in their own program, because it replaces the allocator.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::undocumented_unsafe_blocks)] // The pointers all come from live variables of the same test.
#![allow(clippy::multiple_unsafe_ops_per_block)]

use core::cell::Cell;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use std::alloc::{GlobalAlloc, Layout, System};
use std::time::Duration;

use xmf_ffi::*;
use xmf_vp8::{Encoder, EncoderConfig, FrameFlags, Image, ImagePlane};

/// Smallest size of the allocations that can fail. As anywhere else in Rust, the program stops if a smaller one does.
const MIN_SIZE: usize = 64 << 10;

const WIDTH: u32 = 512;
const HEIGHT: u32 = 128;

/// `VPX_CODEC_MEM_ERROR`, and the error of the encoder that it is the reason of.
const MEM_ERROR: XmfVpxEncoderError = XmfVpxEncoderError {
    code: 2,
    vpx_error_code: 2,
};

thread_local! {
    /// Number of large allocations before the one that fails.
    static REMAINING: Cell<Option<usize>> = const { Cell::new(None) };
}

struct FailingAllocator;

unsafe impl GlobalAlloc for FailingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.size() >= MIN_SIZE {
            let remaining = REMAINING.get();
            REMAINING.set(remaining.and_then(|remaining| remaining.checked_sub(1)));
            if remaining == Some(0) {
                return ptr::null_mut();
            }
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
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

/// A key frame of noise, which takes a lot of memory once it is encoded again.
fn noise_packet() -> Vec<u8> {
    let mut state = 1u32;
    let sample = || {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        state.to_be_bytes()[0]
    };
    let luma: Vec<u8> = core::iter::repeat_with(sample)
        .take((WIDTH * HEIGHT) as usize)
        .collect();
    let chroma = vec![128; luma.len() / 4];
    let plane = |data, width: u32| ImagePlane {
        data,
        stride: width as usize,
    };
    let planes = [
        plane(&luma[..], WIDTH),
        plane(&chroma[..], WIDTH / 2),
        plane(&chroma[..], WIDTH / 2),
    ];
    let mut config = EncoderConfig::new(WIDTH, HEIGHT);
    config.bitrate = 100_000;
    config.max_quantizer = 10;
    let image = Image::new(WIDTH, HEIGHT, planes).unwrap();
    let mut encoder = Encoder::new(config).unwrap();
    let packet = encoder.encode(&image, 0, 1, FrameFlags::default()).unwrap().unwrap();
    packet.data.to_vec()
}

/// Checks each large allocation of an encoder, for its creation and its first frame.
fn check(codec: c_int, is_transparent: bool) {
    let packet = noise_packet();
    let config = XmfVpxEncoderConfig {
        codec,
        width: WIDTH,
        height: HEIGHT,
        bitrate: 100_000,
        timebase_num: 1,
        timebase_den: 30,
        threads: 1,
        preset: 0,
    };
    let range = XmfVpxEncoderQuantizerRange {
        struct_size: size_of::<XmfVpxEncoderQuantizerRange>().try_into().unwrap(),
        min_quantizer: 0,
        max_quantizer: 10,
        image_format: i32::MIN,
        transparency: is_transparent.into(),
        alpha_quantizer: 0,
    };
    let bgra: Vec<u8> = (0..WIDTH * HEIGHT * 4)
        .map(|index| (index.wrapping_mul(0x9e37_79b9) >> 13).to_le_bytes()[0])
        .collect();
    unsafe {
        let decoder = XmfVpxDecoder_Create(XmfVpxDecoderConfig {
            codec: 0,
            w: WIDTH,
            h: HEIGHT,
            threads: 1,
        });
        assert_eq!(
            XmfVpxDecoder_Decode(decoder, packet.as_ptr(), packet.len().try_into().unwrap()),
            0
        );
        let image = XmfVpxDecoder_GetNextFrame(decoder);
        assert!(!image.is_null());
        let encode = |encoder, pts| {
            if is_transparent {
                XmfVpxEncoder_EncodeBgra(encoder, bgra.as_ptr(), WIDTH * 4, pts, 1, 0)
            } else {
                XmfVpxEncoder_EncodeFrame(encoder, image, pts, 1, 0)
            }
        };

        for index in 0.. {
            let (encoder, has_failed) = with_failure(index, || XmfVpxEncoder_CreateEx(config, &range));
            assert_eq!(encoder.is_null(), has_failed, "codec {codec}, allocation {index}");
            XmfVpxEncoder_Destroy(encoder);
            if !has_failed {
                assert!(index > 0);
                break;
            }
        }

        for index in 0.. {
            let encoder = XmfVpxEncoder_CreateEx(config, &range);
            let (result, has_failed) = with_failure(index, || encode(encoder, 0));
            assert_eq!(
                result,
                if has_failed { -1 } else { 0 },
                "codec {codec}, allocation {index}"
            );
            if has_failed {
                assert_eq!(
                    XmfVpxEncoder_GetLastError(encoder),
                    MEM_ERROR,
                    "codec {codec}, allocation {index}"
                );
                // The encoder can still be used, and starts again with a key frame.
                assert_eq!(encode(encoder, 1), 0);
                let packet = XmfVpxEncoder_GetPacket(encoder, &mut ptr::null());
                let frame = XmfVpxPacket_GetFrame(packet);
                assert_eq!(XmfVpxFrame_GetFlags(frame) & 1, 1, "codec {codec}, allocation {index}");
                XmfVpxFrame_Destroy(frame);
                XmfVpxPacket_Destroy(packet);
            }
            XmfVpxEncoder_Destroy(encoder);
            if !has_failed {
                assert!(index > 0);
                break;
            }
        }

        XmfVpxImage_Destroy(image);
        XmfVpxDecoder_Destroy(decoder);
    }
}

#[test]
fn vp8_encoder_without_enough_memory_gives_an_error() {
    check(0, false);
    check(0, true);
}

#[test]
fn vp9_encoder_without_enough_memory_gives_an_error() {
    check(1, false);
    check(1, true);
}

#[test]
#[cfg_attr(not(feature = "av1"), ignore = "needs AV1")]
fn av1_decoder_without_enough_memory_gives_an_error() {
    /// `XMF_VIDEO_CODEC_AV1`
    const AV1: u32 = 3;
    /// `XMF_DECODE_ERROR_NO_MEMORY`
    const ERROR_NO_MEMORY: c_int = -1106;

    let luma: Vec<u8> = (0..WIDTH * HEIGHT)
        .map(|index| (index * index / 77).to_le_bytes()[0])
        .collect();
    let chroma = vec![128; luma.len() / 4];
    let plane = |data, width: u32| xmf_av1::ImagePlane {
        data,
        stride: width as usize,
    };
    let planes = [
        plane(&luma[..], WIDTH),
        plane(&chroma[..], WIDTH / 2),
        plane(&chroma[..], WIDTH / 2),
    ];
    let image = xmf_av1::Image::new(WIDTH, HEIGHT, planes).unwrap();
    let mut encoder = xmf_av1::Encoder::new(xmf_av1::EncoderConfig::new(WIDTH, HEIGHT)).unwrap();
    let packet = encoder.encode(&image, Duration::ZERO, true).unwrap().data;

    for index in 0.. {
        let decoder = XmfVideoDecoder_New(AV1, 1);
        let decode = || unsafe { XmfVideoDecoder_Decode(decoder, packet.as_ptr(), packet.len(), 0) };
        let (result, has_failed) = with_failure(index, decode);
        assert_eq!(
            result,
            if has_failed { ERROR_NO_MEMORY } else { 0 },
            "allocation {index}"
        );
        // The decoder can still be used.
        assert_eq!(decode(), 0, "allocation {index}");
        unsafe { XmfVideoDecoder_Free(decoder) };
        if !has_failed {
            assert!(index > 0);
            break;
        }
    }
}
