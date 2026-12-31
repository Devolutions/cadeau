//! Tests for images with transparency.

use core::mem::{size_of, zeroed};
use core::{ptr, slice};

use xmf_ffi::*;

use crate::functions::Functions;
use crate::session::{encoder_config, quantizer_range, Encoder, VP8, VP9};

const UNSET: i32 = i32::MIN;
const I420: i32 = 0x102;
const I444: i32 = 0x106;

/// `XmfVpxTransparency`.
const TRANSPARENT: i32 = 1;
const FLAT: i32 = 2;

const FORCE_KEY_FRAME: u32 = 1;
/// `VPX_CODEC_INVALID_PARAM`.
const INVALID_PARAM: i32 = 8;

const FORMATS: [(i32, i32); 3] = [(VP8, I420), (VP9, I420), (VP9, I444)];

fn options(image_format: i32, transparency: i32) -> XmfVpxEncoderQuantizerRange {
    XmfVpxEncoderQuantizerRange {
        image_format,
        transparency,
        ..quantizer_range(UNSET, 30)
    }
}

fn low_byte(value: u32) -> u8 {
    value.to_le_bytes()[0]
}

/// A square that moves over a transparent background. It is opaque, with a border that is half transparent. There are colors under
/// the background too.
fn picture((width, height): (u32, u32), index: u32) -> Vec<u8> {
    let left = 4 + index * 2;
    let pixels = (0..height).flat_map(|y| (0..width).map(move |x| (x, y)));
    let pixel = |(x, y): (u32, u32)| {
        let is_inside =
            |margin: u32| (left + margin..left + 16 - margin).contains(&x) && (2 + margin..14 - margin).contains(&y);
        let alpha = if is_inside(3) {
            255
        } else if is_inside(0) {
            128
        } else {
            0
        };
        [low_byte(x * 5), low_byte(y * 7), 200, alpha]
    };
    pixels.flat_map(pixel).collect()
}

struct Output {
    data: Vec<u8>,
    alpha: Vec<u8>,
    is_key_frame: bool,
}

fn copy(
    frame: *mut XmfVpxFrame,
    function: unsafe extern "C" fn(*const XmfVpxFrame, *mut *const u8, *mut usize) -> i32,
) -> Vec<u8> {
    let (mut data, mut len) = (ptr::null(), usize::MAX);
    assert_eq!(unsafe { function(frame, &mut data, &mut len) }, 0);
    if data.is_null() {
        assert_eq!(len, 0);
        return Vec::new();
    }
    let copy = unsafe { slice::from_raw_parts(data, len) }.to_vec();
    unsafe { XmfVpxEncoder_FreeEncodedFrame(data.cast_mut()) };
    copy
}

/// Returns the frame, unless the encoder dropped it.
fn encode(encoder: &Encoder<'_>, bgra: &[u8], width: u32, pts: i64, flags: u32) -> Option<Output> {
    assert_eq!(
        unsafe { XmfVpxEncoder_EncodeBgra(encoder.raw, bgra.as_ptr(), width * 4, pts, 1, flags) },
        0
    );
    let mut position = ptr::null();
    let packet = unsafe { XmfVpxEncoder_GetPacket(encoder.raw, &mut position) };
    if packet.is_null() {
        return None;
    }
    let frame = unsafe { XmfVpxPacket_GetFrame(packet) };
    let output = Output {
        data: copy(frame, XmfVpxFrame_GetBuffer),
        alpha: copy(frame, XmfVpxFrame_GetAlpha),
        is_key_frame: unsafe { XmfVpxFrame_GetFlags(frame) } & 1 != 0,
    };
    unsafe { XmfVpxFrame_Destroy(frame) };
    unsafe { XmfVpxPacket_Destroy(packet) };
    Some(output)
}

struct Decoder {
    raw: *mut XmfVideoDecoder,
    size: (u32, u32),
}

impl Decoder {
    fn new(codec: i32, size: (u32, u32)) -> Self {
        let raw = XmfVideoDecoder_New(if codec == VP8 { 1 } else { 2 }, 1);
        assert!(!raw.is_null());
        Self { raw, size }
    }

    /// Returns the picture in BGRA.
    fn decode(&self, frame: &Output) -> Vec<u8> {
        let (data, alpha) = (&frame.data, &frame.alpha);
        let result = unsafe {
            XmfVideoDecoder_DecodeWithAlpha(self.raw, data.as_ptr(), data.len(), alpha.as_ptr(), alpha.len(), 0)
        };
        assert_eq!(result, 0);
        let mut picture: XmfVideoFrame = unsafe { zeroed() };
        picture.struct_size = u32::try_from(size_of::<XmfVideoFrame>()).unwrap();
        assert_eq!(unsafe { XmfVideoDecoder_NextFrame(self.raw, &mut picture) }, 1);
        let (width, height) = self.size;
        assert_eq!((picture.width, picture.height), self.size);
        assert_eq!(picture.alpha.is_null(), alpha.is_empty());
        let mut bgra = vec![0; (width * height * 4) as usize];
        let result = unsafe { XmfVideoDecoder_ToBgra(self.raw, bgra.as_mut_ptr(), width, height, width * 4) };
        assert_eq!(result, 0);
        bgra
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { XmfVideoDecoder_Free(self.raw) };
    }
}

/// The largest difference of the alpha.
fn largest_error(bgra: &[u8], expected: &[u8]) -> u8 {
    assert_eq!(bgra.len(), expected.len());
    let pixels = bgra.chunks(4).zip(expected.chunks(4));
    pixels
        .map(|(pixel, expected)| pixel[3].abs_diff(expected[3]))
        .max()
        .unwrap()
}

#[test]
fn transparency_comes_with_the_same_colors() {
    let f = Functions::tested();
    for (codec, format) in FORMATS {
        for (preset, size) in [(0, (33, 19)), (1, (64, 48)), (2, (64, 48))] {
            let context = (codec, format, preset);
            let config = XmfVpxEncoderConfig {
                preset,
                ..encoder_config(codec, size)
            };
            let new = |transparency| Encoder::new(&f, config, Some(options(format, transparency))).unwrap();
            let (opaque, transparent) = (new(0), new(TRANSPARENT));
            let mut decoder = Decoder::new(codec, size);
            for index in 0..6 {
                let bgra = picture(size, index);
                // The decoder starts at the key frame in the middle, as after a seek.
                let flags = if index == 3 { FORCE_KEY_FRAME } else { 0 };
                let frame = |encoder| encode(encoder, &bgra, size.0, index.into(), flags).unwrap();
                let (opaque, transparent) = (frame(&opaque), frame(&transparent));
                assert!(opaque.alpha.is_empty());
                // The next frames of VP8 depend on the time that the previous ones took.
                assert!(
                    (codec == VP8 && index > 0) || opaque.data == transparent.data,
                    "{context:?}"
                );
                assert_eq!(transparent.is_key_frame, index % 3 == 0);
                if transparent.is_key_frame {
                    decoder = Decoder::new(codec, size);
                }
                let error = largest_error(&decoder.decode(&transparent), &bgra);
                assert!(error <= 24, "{context:?}, picture {index}: {error}");
            }
        }
    }
}

#[test]
fn quantizer_of_the_transparency_changes_its_quality() {
    let f = Functions::tested();
    let size = (64, 48);
    for codec in [VP8, VP9] {
        let [best, worst] = [0, 63].map(|alpha_quantizer| {
            let range = XmfVpxEncoderQuantizerRange {
                alpha_quantizer,
                ..options(I420, TRANSPARENT)
            };
            let encoder = Encoder::new(&f, encoder_config(codec, size), Some(range)).unwrap();
            let bgra = picture(size, 0);
            let frame = encode(&encoder, &bgra, size.0, 0, 0).unwrap();
            let error = largest_error(&Decoder::new(codec, size).decode(&frame), &bgra);
            (frame.alpha.len(), error)
        });
        assert!(best.0 > worst.0 && best.1 < worst.1, "{best:?}, {worst:?}");
        // This is lossless in VP9.
        assert!(best.1 <= if codec == VP8 { 3 } else { 0 }, "{best:?}");
    }
}

/// Without space for the pictures, the encoder leaves some out. Their transparency must not be encoded, or the next one would not
/// match.
#[test]
fn dropped_pictures_have_no_transparency() {
    let f = Functions::tested();
    let size = (64, 48);
    for codec in [VP8, VP9] {
        let config = XmfVpxEncoderConfig {
            bitrate: 20,
            preset: 1,
            ..encoder_config(codec, size)
        };
        let encoder = Encoder::new(&f, config, Some(options(I420, TRANSPARENT))).unwrap();
        let decoder = Decoder::new(codec, size);
        let mut dropped = 0;
        for index in 0..60u32 {
            let mut bgra = picture(size, index % 20);
            for (position, pixel) in (0u32..).zip(bgra.chunks_mut(4)) {
                pixel[0] = low_byte(position.wrapping_mul(0x9e37_79b9).rotate_left(index) >> 24);
            }
            let Some(frame) = encode(&encoder, &bgra, size.0, i64::from(index) * 10, 0) else {
                dropped += 1;
                continue;
            };
            let error = largest_error(&decoder.decode(&frame), &bgra);
            assert!(error <= 24, "codec {codec}, picture {index}: {error}");
        }
        assert!((1..59).contains(&dropped), "codec {codec}: {dropped}");
    }
}

#[test]
fn flat_colors_only_change_hidden_blocks() {
    let f = Functions::tested();
    let size = (33, 19);
    for (codec, format) in FORMATS {
        let new =
            |transparency| Encoder::new(&f, encoder_config(codec, size), Some(options(format, transparency))).unwrap();
        let (flat, usual) = (new(FLAT), new(TRANSPARENT));
        for index in 0..3 {
            let bgra = picture(size, index);
            let mut expected = bgra.clone();
            let mut hidden = 0;
            for (left, top) in (0..5).flat_map(|x| (0..3).map(move |y| (x * 8, y * 8))) {
                let pixels = (top..size.1.min(top + 8)).flat_map(|y| (left..size.0.min(left + 8)).map(move |x| (x, y)));
                let block: Vec<usize> = pixels.map(|(x, y)| ((y * size.0 + x) * 4) as usize).collect();
                if block.iter().all(|&pixel| bgra[pixel + 3] == 0) {
                    block.iter().for_each(|&pixel| expected[pixel..pixel + 4].fill(0));
                    hidden += 1;
                }
            }
            assert!((1..15).contains(&hidden));
            let flat = encode(&flat, &bgra, size.0, index.into(), 0).unwrap();
            let expected = encode(&usual, &expected, size.0, index.into(), 0).unwrap();
            // The next frames of VP8 depend on the time that the previous ones took.
            if codec == VP9 || index == 0 {
                assert!(flat.data == expected.data && flat.alpha == expected.alpha);
            }
        }
    }
}

#[test]
fn options_of_the_transparency_are_checked() {
    let f = Functions::tested();
    let create = |range| Encoder::new(&f, encoder_config(VP9, (16, 16)), Some(range)).err();
    let invalid = Some(XmfVpxEncoderError {
        code: 3,
        vpx_error_code: 0,
    });
    for (transparency, alpha_quantizer, error) in [
        (UNSET, UNSET, None),
        (0, 63, None),
        (FLAT, 0, None),
        (3, UNSET, invalid),
        (-1, UNSET, invalid),
        (TRANSPARENT, 64, invalid),
        (TRANSPARENT, -1, invalid),
    ] {
        let range = XmfVpxEncoderQuantizerRange {
            transparency,
            alpha_quantizer,
            ..options(I420, 0)
        };
        assert_eq!(create(range), error, "{transparency}, {alpha_quantizer}");
    }
    // The callers of older versions do not have these fields.
    for struct_size in [16, 19] {
        let range = XmfVpxEncoderQuantizerRange {
            struct_size,
            alpha_quantizer: 64,
            ..options(I420, 3)
        };
        assert_eq!(create(range), None);
    }
}

#[test]
fn images_without_transparency_are_refused() {
    let f = Functions::tested();
    let size = (16, 16);
    let mut decoder = crate::session::Decoder::new(&f, VP9, 1);
    let opaque = Encoder::new(&f, encoder_config(VP9, size), None).unwrap();
    let bgra = picture(size, 0);
    assert_eq!(decoder.decode(&encode(&opaque, &bgra, 16, 0, 0).unwrap().data), 0);
    let image = decoder.next_image().unwrap();

    let mut encoder = Encoder::new(&f, encoder_config(VP9, size), Some(options(I420, TRANSPARENT))).unwrap();
    assert_eq!(encoder.encode(&image, 0, 1, 0), -1);
    assert_eq!(encoder.error().vpx_error_code, INVALID_PARAM);
    let frame = encode(&encoder, &bgra, 16, 1, 0).unwrap();
    assert!(frame.is_key_frame && !frame.alpha.is_empty());
}
