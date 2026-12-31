//! Tests that do not need another library.

use core::mem::{align_of, size_of};
use core::ptr;
use std::thread;
use std::time::{Duration, Instant};

use xmf_ffi::*;

use crate::functions::Functions;
use crate::session::{
    encoder_config, flat_key_frame, for_each_generated_image, quantizer_range, read_packets, DecodedImage, Decoder,
    EncodedFrame, Encoder, VP8, VP9,
};

const UNSET: i32 = i32::MIN;
/// `VPX_CODEC_*`.
const UNSUP_BITSTREAM: i32 = 5;
const CORRUPT_FRAME: i32 = 7;
const INVALID_PARAM: i32 = 8;

/// `VPX_EFLAG_*` and `VP8_EFLAG_*`.
mod encode_flag {
    pub(super) const FORCE_KEY_FRAME: u32 = 1;
    pub(super) const NO_REF_LAST: u32 = 1 << 16;
    pub(super) const NO_REF_GOLDEN: u32 = 1 << 17;
    pub(super) const NO_UPDATE_LAST: u32 = 1 << 18;
    pub(super) const FORCE_GOLDEN: u32 = 1 << 19;
    pub(super) const NO_UPDATE_ENTROPY: u32 = 1 << 20;
    pub(super) const NO_REF_ALT_REF: u32 = 1 << 21;
    pub(super) const NO_UPDATE_GOLDEN: u32 = 1 << 22;
    pub(super) const NO_UPDATE_ALT_REF: u32 = 1 << 23;
    pub(super) const FORCE_ALT_REF: u32 = 1 << 24;
}

fn encoder_error(code: i32, vpx_error_code: i32) -> XmfVpxEncoderError {
    XmfVpxEncoderError { code, vpx_error_code }
}

/// Calls `body` with each picture of a stream.
fn for_each_image(functions: &Functions, codec: i32, name: &str, mut body: impl FnMut(i64, &DecodedImage<'_>)) {
    let mut decoder = Decoder::new(functions, codec, 1);
    let mut index = 0;
    for packet in read_packets(codec, name) {
        assert_eq!(decoder.decode(&packet), 0);
        while let Some(image) = decoder.next_image() {
            body(index, &image);
            index += 1;
        }
    }
    assert!(index > 0);
}

/// The first picture of a stream. The decoder owns its samples.
fn first_image<'a>(functions: &'a Functions, codec: i32, name: &str) -> (Decoder<'a>, DecodedImage<'a>) {
    let mut decoder = Decoder::new(functions, codec, 1);
    assert_eq!(decoder.decode(&read_packets(codec, name)[0]), 0);
    let image = decoder.next_image().unwrap();
    (decoder, image)
}

#[test]
fn structures_have_the_layout_of_the_headers() {
    assert_eq!(size_of::<XmfVpxDecoderConfig>(), 16);
    assert_eq!(size_of::<XmfVpxDecoderError>(), 8);
    assert_eq!(size_of::<XmfVpxEncoderConfig>(), 32);
    assert_eq!(size_of::<XmfVpxEncoderQuantizerRange>(), 24);
    assert_eq!(size_of::<XmfVpxEncoderError>(), 8);
    assert_eq!(align_of::<XmfVpxEncoderConfig>(), 4);
}

#[test]
fn null_arguments_are_refused() {
    let f = Functions::tested();
    let null_image = ptr::null_mut();
    unsafe {
        let decoder = ptr::null_mut();
        assert_eq!((f.decode)(decoder, [0].as_ptr(), 1), -1);
        assert!((f.next_frame)(decoder).is_null());
        let error = (f.decoder_error)(decoder);
        assert_eq!((error.code, error.vpx_error_code), (1, 0));
        (f.decoder_destroy)(decoder);

        assert_eq!((f.image_width)(null_image), 0);
        assert_eq!((f.image_height)(null_image), 0);
        assert_eq!((f.image_format)(null_image), 0);
        assert!((f.image_plane)(null_image, 0).is_null());
        assert_eq!((f.image_stride)(null_image, 0), 0);
        assert_eq!((f.image_color_space)(null_image), 0);
        assert_eq!((f.image_color_range)(null_image), -1);
        (f.image_destroy)(null_image);

        let encoder = ptr::null_mut();
        assert_eq!((f.encode)(encoder, null_image, 0, 1, 0), -1);
        let (mut data, mut len) = (ptr::null_mut(), 0);
        assert_eq!((f.encoded_frame)(encoder, &mut data, &mut len), -1);
        assert!((f.packet)(encoder, &mut ptr::null()).is_null());
        assert_eq!((f.flush)(encoder), -1);
        assert_eq!((f.encoder_error)(encoder), encoder_error(3, 0));
        assert_eq!((f.encoder_destroy)(encoder), 0);
        (f.free_encoded_frame)(ptr::null_mut());

        assert_eq!((f.packet_kind)(ptr::null()), -1);
        assert!((f.packet_is_empty)(ptr::null()));
        assert!((f.packet_frame)(ptr::null()).is_null());
        (f.packet_destroy)(ptr::null_mut());

        let (mut data, mut len) = (ptr::null(), 0);
        assert_eq!((f.frame_buffer)(ptr::null(), &mut data, &mut len), -1);
        assert_eq!((f.frame_size)(ptr::null()), 0);
        assert_eq!((f.frame_pts)(ptr::null()), 0);
        assert_eq!((f.frame_duration)(ptr::null()), 0);
        assert_eq!((f.frame_flags)(ptr::null()), 0);
        assert_eq!((f.frame_partition)(ptr::null()), -1);
        assert_eq!((f.frame_width)(ptr::null(), 0), 0);
        assert_eq!((f.frame_height)(ptr::null(), 0), 0);
        assert_eq!((f.frame_layer)(ptr::null(), 0), 0);
        (f.frame_destroy)(ptr::null_mut());
    }
}

#[test]
fn null_arguments_do_not_change_the_last_error() {
    let f = Functions::tested();
    let mut decoder = Decoder::new(&f, VP8, 1);
    unsafe {
        assert_eq!((f.decode)(decoder.raw, ptr::null(), 1), -1);
        assert_eq!((f.decode)(decoder.raw, [0].as_ptr(), 0), -1);
    }
    assert_eq!(decoder.error().code, 0);
    assert!(decoder.next_image().is_none());
    assert_eq!(decoder.error().code, 4);

    let encoder = Encoder::new(&f, encoder_config(VP8, (16, 16)), None).unwrap();
    unsafe {
        assert_eq!((f.encode)(encoder.raw, ptr::null(), 0, 1, 0), -1);
        let (mut data, mut len) = (ptr::null_mut(), 0);
        assert_eq!((f.encoded_frame)(encoder.raw, ptr::null_mut(), &mut len), -1);
        assert_eq!((f.encoded_frame)(encoder.raw, &mut data, ptr::null_mut()), -1);
        assert!((f.packet)(encoder.raw, ptr::null_mut()).is_null());
    }
    assert_eq!(encoder.error(), encoder_error(0, 0));
}

#[test]
fn decoder_gives_each_image_once() {
    let f = Functions::tested();
    for codec in [VP8, VP9] {
        let (mut decoder, image) = first_image(&f, codec, "cadeau");
        assert_eq!(decoder.error().code, 0);
        assert_eq!(image.format(), 0x102);
        assert!(decoder.next_image().is_none());
        assert_eq!(decoder.error().code, 4);

        assert_eq!(decoder.decode(&[0xff; 16]), -1);
        assert_eq!(decoder.error().code, 5);
        assert_ne!(decoder.error().vpx_error_code, 0);
        // The size of an image is still known when its samples are not.
        assert_ne!(image.size().0, 0);
    }
}

#[test]
fn unknown_codecs_decode_vp9() {
    let f = Functions::tested();
    drop(first_image(&f, 7, "cadeau"));
}

#[test]
fn vp8_decoder_needs_a_key_frame() {
    let f = Functions::tested();
    let packets = read_packets(VP8, "cadeau");
    let mut decoder = Decoder::new(&f, VP8, 1);
    assert_eq!(decoder.decode(&packets[1]), -1);
    let error = decoder.error();
    assert_eq!((error.code, error.vpx_error_code), (5, UNSUP_BITSTREAM));
    assert_eq!(decoder.decode(&packets[0]), 0);
}

/// 8192x4352 is the default limit of the codecs, but there are larger recordings.
#[test]
fn large_pictures_are_decoded() {
    let f = Functions::tested();
    for (codec, size) in [(VP8, (8193, 4352)), (VP9, (8193, 4352))] {
        let mut decoder = Decoder::new(&f, codec, 4);
        assert_eq!(decoder.decode(&flat_key_frame(codec, size, 1_200_000)), 0, "{codec}");
        let image = decoder.next_image().unwrap();
        assert_eq!(image.size(), (size.0.into(), size.1.into()));
        let samples = image.samples();
        assert!(samples.iter().all(|sample| (127..=129).contains(sample)), "{codec}");
    }
}

/// Such a packet must not make the decoder allocate the picture, which would take more than one gigabyte.
#[test]
fn short_packets_of_large_pictures_are_refused_at_once() {
    let f = Functions::tested();
    for codec in [VP8, VP9] {
        let packet = flat_key_frame(codec, (16383, 16383), 1000);
        let packet = if codec == VP8 { &packet[..] } else { &packet[..200] };
        let mut decoder = Decoder::new(&f, codec, 1);
        for valid in [None, Some(&read_packets(codec, "cadeau")[0])] {
            if let Some(valid) = valid {
                assert_eq!(decoder.decode(valid), 0);
            }
            let start = Instant::now();
            for _ in 0..20 {
                assert_eq!(decoder.decode(packet), -1);
                assert_eq!(decoder.error().vpx_error_code, CORRUPT_FRAME);
            }
            // Filling the picture once takes longer than this.
            assert!(start.elapsed() < Duration::from_millis(250), "{:?}", start.elapsed());
        }
    }
}

#[test]
fn images_have_the_colors_of_the_stream() {
    let f = Functions::tested();
    let mut packet = flat_key_frame(VP9, (8193, 8), 8000);
    for (bits, expected) in [(0, (0, 0)), (0x10, (0, 1)), (0x40, (2, 0)), (0x50, (2, 1))] {
        packet[4] = packet[4] & 0x0f | bits;
        let mut decoder = Decoder::new(&f, VP9, 1);
        assert_eq!(decoder.decode(&packet), 0);
        let image = decoder.next_image().unwrap();
        let colors = unsafe { ((f.image_color_space)(image.raw), (f.image_color_range)(image.raw)) };
        assert_eq!(colors, expected);
    }
}

#[test]
fn encoder_refuses_invalid_settings() {
    let f = Functions::tested();
    let create = |config, range| Encoder::new(&f, config, range).err();
    for codec in [VP8, VP9] {
        let config = encoder_config(codec, (16, 16));
        let invalid = Some(encoder_error(3, 0));
        for (min, max) in [
            (-1, 63),
            (64, UNSET),
            (0, 64),
            (UNSET, -1),
            (40, 39),
            (i32::MAX, i32::MAX),
        ] {
            assert_eq!(
                create(config, Some(quantizer_range(min, max))),
                invalid,
                "{min} to {max}"
            );
        }
        for struct_size in [0, 4, 11] {
            let range = XmfVpxEncoderQuantizerRange {
                struct_size,
                ..quantizer_range(0, 63)
            };
            assert_eq!(create(config, Some(range)), invalid);
        }
        for (min, max) in [(0, 0), (63, 63), (UNSET, 10), (63, UNSET), (UNSET, UNSET)] {
            assert_eq!(create(config, Some(quantizer_range(min, max))), None, "{min} to {max}");
        }
        assert_eq!(create(XmfVpxEncoderConfig { codec: 2, ..config }, None), invalid);

        let refused = Some(encoder_error(2, INVALID_PARAM));
        assert_eq!(create(XmfVpxEncoderConfig { width: 0, ..config }, None), refused);
        assert_eq!(create(XmfVpxEncoderConfig { height: 0, ..config }, None), refused);
        for timebase in [0, -1] {
            let numerator = XmfVpxEncoderConfig {
                timebase_num: timebase,
                ..config
            };
            assert_eq!(create(numerator, None), refused);
            let denominator = XmfVpxEncoderConfig {
                timebase_den: timebase,
                ..config
            };
            assert_eq!(create(denominator, None), refused);
        }
        // These have a meaning, although they are not in the header.
        for threads in [0, 9, u32::MAX] {
            assert_eq!(create(XmfVpxEncoderConfig { threads, ..config }, None), None);
        }
        for preset in [-1, 3] {
            assert_eq!(create(XmfVpxEncoderConfig { preset, ..config }, None), None);
        }
    }
}

/// `VPX_IMG_FMT_*`.
const I420: i32 = 0x102;
const I444: i32 = 0x106;

fn with_image_format(image_format: i32) -> XmfVpxEncoderQuantizerRange {
    XmfVpxEncoderQuantizerRange {
        image_format,
        ..quantizer_range(UNSET, 20)
    }
}

#[test]
fn image_formats_are_checked() {
    let f = Functions::tested();
    let create = |codec, range| Encoder::new(&f, encoder_config(codec, (16, 16)), Some(range)).err();
    let invalid = Some(encoder_error(3, 0));
    for codec in [VP8, VP9] {
        for format in [UNSET, I420] {
            assert_eq!(create(codec, with_image_format(format)), None);
        }
        // Among them, 4:2:2, 4:4:0 and 4:4:4 with 10 bits.
        for format in [-1, 0, 0x105, 0x107, 0x906, i32::MAX] {
            assert_eq!(create(codec, with_image_format(format)), invalid, "{format:#x}");
        }
        // The callers of older versions do not have this field. Nothing reads a part of it either.
        for struct_size in [12, 15] {
            let range = XmfVpxEncoderQuantizerRange {
                struct_size,
                ..with_image_format(1)
            };
            assert_eq!(create(codec, range), None);
        }
    }
    assert_eq!(create(VP8, with_image_format(I444)), invalid);
    assert_eq!(create(VP9, with_image_format(I444)), None);
}

/// The structure of older versions can be at the end of the readable memory.
#[test]
fn short_options_are_not_read_past_their_end() {
    let f = Functions::tested();
    let range = quantizer_range(1, 2);
    let old: Box<[i32; 3]> = Box::new([12, range.min_quantizer, range.max_quantizer]);
    let encoder = unsafe { (f.encoder_create_ex)(encoder_config(VP9, (16, 16)), old.as_ptr().cast()) };
    assert!(!encoder.is_null());
    assert_eq!(unsafe { (f.encoder_destroy)(encoder) }, 0);
}

#[test]
fn vp9_encodes_images_in_444() {
    let f = Functions::tested();
    for preset in 0..3 {
        for threads in [1, 4] {
            let mut encoder = None;
            let mut decoder = Decoder::new(&f, VP9, threads);
            for_each_image(&f, VP9, "i444", |index, image| {
                assert_eq!(image.format(), I444);
                let encoder = encoder.get_or_insert_with(|| {
                    let config = XmfVpxEncoderConfig {
                        preset,
                        threads,
                        bitrate: 20_000,
                        ..encoder_config(VP9, image.size())
                    };
                    Encoder::new(&f, config, Some(with_image_format(I444))).unwrap()
                });
                assert_eq!(encoder.encode(image, index * 100, 100, 0), 0);
                let data = encoder.next_packet(&mut ptr::null()).unwrap().frame().data();
                assert_eq!(decoder.decode(&data), 0);
                let result = decoder.next_image().unwrap();
                assert_eq!((result.format(), result.size()), (I444, image.size()));
                let quality = quality(&result.samples(), &image.samples());
                assert!(
                    quality > 35.0,
                    "preset {preset}, {threads} threads, picture {index}: {quality} dB"
                );
            });
        }
    }
}

#[test]
fn encoders_refuse_images_of_the_other_format() {
    let f = Functions::tested();
    let refused = encoder_error(2, INVALID_PARAM);
    for (name, wrong_format, format) in [("i444", I420, I444), ("cadeau", I444, I420)] {
        let (_decoder, image) = first_image(&f, VP9, name);
        let config = encoder_config(VP9, image.size());
        let mut encoder = Encoder::new(&f, config, Some(with_image_format(wrong_format))).unwrap();
        assert_eq!(encoder.encode(&image, 0, 1, 0), -1);
        assert_eq!(encoder.error(), refused);
        assert!(encoder.next_packet(&mut ptr::null()).is_none());
        assert_eq!(encoder.flush(), 0);

        let mut encoder = Encoder::new(&f, config, Some(with_image_format(format))).unwrap();
        assert_eq!(encoder.flush(), 0);
        assert_eq!(encoder.encode(&image, 0, 1, 0), 0);
        assert!(encoder.next_packet(&mut ptr::null()).is_some());
    }
}

/// Colored rectangles, with bytes between the rows. The alpha must be ignored.
fn bgra_image((width, height): (u32, u32), stride: usize, index: u32) -> Vec<u8> {
    let mut data = vec![0xa5; stride * (height as usize - 1) + width as usize * 4];
    for (y, row) in (0..height).zip(data.chunks_mut(stride)) {
        for (x, pixel) in (0..width).zip(row[..width as usize * 4].chunks_exact_mut(4)) {
            let block = (x / 6 + index) * 3 + y / 6 * 5;
            pixel.copy_from_slice(&[block * 37, block * 91, block * 53, x].map(|value| (value & 0xff) as u8));
        }
    }
    data
}

/// Y, U and V without bytes between the rows, from the functions of `libxpp`. The last column and row are repeated for 4:2:0, since
/// these functions give them pale colors when the size is odd.
fn to_planes(bgra: &[u8], stride: usize, size: (u32, u32), is_444: bool) -> Vec<u8> {
    let (width, height) = if is_444 {
        size
    } else {
        (size.0.next_multiple_of(2), size.1.next_multiple_of(2))
    };
    let pixel = |x: u32, y: u32| {
        let start = y.min(size.1 - 1) as usize * stride + x.min(size.0 - 1) as usize * 4;
        &bgra[start..start + 4]
    };
    let whole = (0..height).flat_map(|y| (0..width).map(move |x| (x, y)));
    let bgra: Vec<u8> = whole.flat_map(|(x, y)| pixel(x, y)).copied().collect();
    let (chroma_width, chroma_height) = if is_444 {
        (width, height)
    } else {
        (width.div_ceil(2), height.div_ceil(2))
    };
    let (luma, chroma) = ((width * height) as usize, (chroma_width * chroma_height) as usize);
    let mut samples = vec![0; luma + 2 * chroma];
    let planes = [0, luma, luma + chroma].map(|start| samples[start..].as_mut_ptr());
    let steps = [width, chroma_width, chroma_width];
    let convert = if is_444 {
        Xpp_RGBToYCbCr444_8u_P3AC4R
    } else {
        Xpp_RGBToYCbCr420_8u_P3AC4R
    };
    let status = unsafe { convert(bgra.as_ptr(), width * 4, planes.as_ptr(), steps.as_ptr(), width, height) };
    assert_eq!(status, 0);

    let chroma = samples.split_off(luma);
    let rows = samples.chunks(width as usize).take(size.1 as usize);
    let mut cropped = rows.map(|row| &row[..size.0 as usize]).collect::<Vec<_>>().concat();
    cropped.extend(chroma);
    cropped
}

#[test]
fn bgra_images_are_converted_and_encoded() {
    let f = Functions::tested();
    for (codec, format) in [(VP8, I420), (VP9, I420), (VP9, I444)] {
        for size in [(1, 1), (33, 19), (64, 48)] {
            for padding in [0, 12] {
                let stride = size.0 as usize * 4 + padding;
                let config = XmfVpxEncoderConfig {
                    bitrate: 20_000,
                    ..encoder_config(codec, size)
                };
                let mut encoder = Encoder::new(&f, config, Some(with_image_format(format))).unwrap();
                let mut decoder = Decoder::new(&f, codec, 1);
                for index in 0..3 {
                    let bgra = bgra_image(size, stride, index);
                    let result = unsafe {
                        let step = u32::try_from(stride).unwrap();
                        XmfVpxEncoder_EncodeBgra(encoder.raw, bgra.as_ptr(), step, i64::from(index), 1, 0)
                    };
                    assert_eq!(result, 0);
                    let packet = encoder.encoded_frame().unwrap().unwrap();
                    assert_eq!(decoder.decode(&packet), 0);
                    let image = decoder.next_image().unwrap();
                    assert_eq!((image.format(), image.size()), (format, size));
                    let quality = quality(&image.samples(), &to_planes(&bgra, stride, size, format == I444));
                    assert!(
                        quality > 30.0,
                        "codec {codec}, {format:#x}, {size:?}, {index}: {quality} dB"
                    );
                }
            }
        }
    }
}

/// The conversion does not change the output: an image that is already in the format of the encoder gives the same packets.
#[test]
fn both_ways_to_encode_give_the_same_packets() {
    let f = Functions::tested();
    let size = (48, 32);
    // A single color survives the way through a stream without a change.
    let bgra: Vec<u8> = [0, 0, 0, 255].repeat(48 * 32);
    for (codec, format) in [(VP8, I420), (VP9, I420), (VP9, I444)] {
        let encoder = || Encoder::new(&f, encoder_config(codec, size), Some(with_image_format(format))).unwrap();
        let (mut first, mut second) = (encoder(), encoder());
        let encode = |encoder: &mut Encoder<'_>, pts| {
            let result = unsafe { XmfVpxEncoder_EncodeBgra(encoder.raw, bgra.as_ptr(), 48 * 4, pts, 1, 0) };
            assert_eq!(result, 0);
            encoder.encoded_frame().unwrap().unwrap()
        };
        let packet = encode(&mut first, 0);
        let mut decoder = Decoder::new(&f, codec, 1);
        assert_eq!(decoder.decode(&packet), 0);
        let image = decoder.next_image().unwrap();
        assert_eq!(image.samples(), to_planes(&bgra, 48 * 4, size, format == I444));
        assert_eq!(second.encode(&image, 0, 1, 0), 0);
        assert!(second.encoded_frame().unwrap().unwrap() == packet);
    }
}

#[test]
fn wrong_bgra_images_are_refused() {
    let f = Functions::tested();
    let bgra = bgra_image((16, 16), 64, 0);
    let mut encoder = Encoder::new(&f, encoder_config(VP9, (16, 16)), None).unwrap();
    for (data, stride, duration) in [
        (ptr::null(), 64, 1),
        (bgra.as_ptr(), 63, 1),
        (bgra.as_ptr(), 0, 1),
        (bgra.as_ptr(), 64, 0),
    ] {
        let result = unsafe { XmfVpxEncoder_EncodeBgra(encoder.raw, data, stride, 0, duration, 0) };
        assert_eq!(result, -1);
        assert_eq!(encoder.error(), encoder_error(2, INVALID_PARAM));
    }
    assert_eq!(
        unsafe { XmfVpxEncoder_EncodeBgra(ptr::null_mut(), bgra.as_ptr(), 64, 0, 1, 0) },
        -1
    );
    assert_eq!(
        unsafe { XmfVpxEncoder_EncodeBgra(encoder.raw, bgra.as_ptr(), 64, 0, 1, 0) },
        0
    );
    assert!(encoder.encoded_frame().unwrap().is_some());
}

#[test]
fn encoded_streams_can_be_decoded() {
    let f = Functions::tested();
    for codec in [VP8, VP9] {
        for preset in 0..3 {
            for threads in [1, 4] {
                let (_decoder, image) = first_image(&f, codec, "cadeau");
                let config = XmfVpxEncoderConfig {
                    preset,
                    threads,
                    bitrate: 5000,
                    ..encoder_config(codec, image.size())
                };
                let mut encoder = Encoder::new(&f, config, None).unwrap();
                let mut decoder = Decoder::new(&f, codec, threads);
                for_each_image(&f, codec, "cadeau", |index, image| {
                    assert_eq!(encoder.encode(image, index * 1000, 1000, 0), 0);
                    let mut position = ptr::null();
                    let Some(packet) = encoder.next_packet(&mut position) else {
                        assert_eq!(encoder.encoded_frame(), Ok(None));
                        return;
                    };
                    let frame = packet.frame();
                    assert_eq!(frame.pts(), index * 1000);
                    assert_eq!(frame.flags() & 1 != 0, index == 0);
                    assert_eq!(encoder.encoded_frame(), Ok(Some(frame.data())));
                    assert_eq!(decoder.decode(&frame.data()), 0);
                    assert_eq!(decoder.next_image().unwrap().size(), image.size());
                });
            }
        }
    }
}

/// The width of the pictures and the number of threads give the number of tile columns: here, as many as threads.
///
/// The loop filter must go through the rows of blocks in order, even when there are more of them than threads.
#[test]
fn vp9_streams_with_several_tile_columns_show_the_pictures() {
    let f = Functions::tested();
    thread::scope(|scope| {
        for (threads, preset, size) in [(2, 0, (600, 200)), (4, 2, (1100, 260)), (8, 1, (2100, 70))] {
            let f = &f;
            scope.spawn(move || {
                let config = XmfVpxEncoderConfig {
                    preset,
                    threads,
                    bitrate: 20_000,
                    ..encoder_config(VP9, size)
                };
                // The filters do more with high quantizers.
                let mut encoder = Encoder::new(f, config, Some(quantizer_range(30, 45))).unwrap();
                let mut decoders = [1, threads].map(|threads| Decoder::new(f, VP9, threads));
                for_each_generated_image(f, size, 5, |index, image| {
                    assert_eq!(encoder.encode(image, index * 100, 100, 0), 0);
                    let data = encoder.next_packet(&mut ptr::null()).unwrap().frame().data();
                    let [one, several] = decoders.each_mut().map(|decoder| {
                        assert_eq!(decoder.decode(&data), 0);
                        decoder.next_image().unwrap().samples()
                    });
                    assert!(one == several, "{threads} threads, picture {index}");
                    let quality = quality(&one, &image.samples());
                    assert!(quality > 35.0, "{threads} threads, picture {index}: {quality} dB");
                });
            });
        }
    });
}

/// Peak signal-to-noise ratio, in decibels.
fn quality(samples: &[u8], expected: &[u8]) -> f64 {
    assert_eq!(samples.len(), expected.len());
    let errors = samples
        .iter()
        .zip(expected)
        .map(|(&a, &b)| u64::from(a.abs_diff(b)).pow(2));
    #[allow(clippy::cast_precision_loss)]
    let mean = errors.sum::<u64>() as f64 / samples.len() as f64;
    10.0 * (255.0 * 255.0 / mean).log10()
}

/// The flags of a frame tell the references that it updates.
#[test]
fn flags_choose_the_updated_references() {
    use encode_flag::*;

    const GOLDEN: u32 = 0x20000;
    const ALT_REF: u32 = 0x40000;
    const DROPPABLE: u32 = 2;
    let f = Functions::tested();
    for codec in [VP8, VP9] {
        for (flags, expected) in [
            (FORCE_KEY_FRAME, 0x10001 | GOLDEN | ALT_REF),
            (0, 0),
            // Any flag of a reference updates all those that no other flag protects.
            (FORCE_GOLDEN, GOLDEN | ALT_REF),
            (FORCE_ALT_REF, GOLDEN | ALT_REF),
            (NO_UPDATE_GOLDEN | NO_UPDATE_ALT_REF, 0),
            (FORCE_GOLDEN | NO_UPDATE_ALT_REF, GOLDEN),
            (FORCE_ALT_REF | NO_UPDATE_GOLDEN, ALT_REF),
            (
                NO_UPDATE_LAST | NO_UPDATE_GOLDEN | NO_UPDATE_ALT_REF | NO_UPDATE_ENTROPY,
                DROPPABLE,
            ),
            (NO_UPDATE_LAST | FORCE_GOLDEN | FORCE_ALT_REF, GOLDEN | ALT_REF),
        ] {
            let (_decoder, image) = first_image(&f, codec, "cadeau");
            let mut encoder = Encoder::new(&f, encoder_config(codec, image.size()), None).unwrap();
            assert_eq!(encoder.encode(&image, 0, 1000, 0), 0);
            assert_eq!(encoder.encode(&image, 1000, 1000, flags), 0);
            let frame = encoder.next_packet(&mut ptr::null()).unwrap().frame();
            assert_eq!(frame.flags(), expected, "codec {codec}, {flags:x}");
        }
    }
}

/// A frame can be lost if the next one does not use the only reference that it updates.
#[test]
fn flags_choose_the_used_references() {
    use encode_flag::*;

    const NO_UPDATE: u32 = NO_UPDATE_LAST | NO_UPDATE_GOLDEN | NO_UPDATE_ALT_REF | NO_UPDATE_ENTROPY;
    let f = Functions::tested();
    for codec in [VP8, VP9] {
        for (update, no_ref) in [
            (NO_UPDATE & !NO_UPDATE_LAST, NO_REF_LAST),
            (NO_UPDATE & !NO_UPDATE_GOLDEN | FORCE_GOLDEN, NO_REF_GOLDEN),
            (NO_UPDATE & !NO_UPDATE_ALT_REF | FORCE_ALT_REF, NO_REF_ALT_REF),
        ] {
            for unused in [0, no_ref] {
                let mut encoder = None;
                let mut packets = Vec::new();
                for_each_generated_image(&f, (128, 96), 2, |index, image| {
                    let encoder = encoder.get_or_insert_with(|| {
                        let config = XmfVpxEncoderConfig {
                            bitrate: 20_000,
                            ..encoder_config(codec, image.size())
                        };
                        Encoder::new(&f, config, None).unwrap()
                    });
                    // The second picture is encoded twice, so the best reference is the one that has it.
                    let flags = if index == 0 {
                        &[0][..]
                    } else {
                        &[update, NO_UPDATE | unused]
                    };
                    for &flags in flags {
                        let time = i64::try_from(packets.len()).unwrap() * 1000;
                        assert_eq!(encoder.encode(image, time, 1000, flags), 0);
                        packets.push(encoder.next_packet(&mut ptr::null()).unwrap().frame().data());
                    }
                });
                let last_picture = |packets: &[&Vec<u8>]| {
                    let mut decoder = Decoder::new(&f, codec, 1);
                    let mut samples = Vec::new();
                    for packet in packets {
                        assert_eq!(decoder.decode(packet), 0);
                        samples = decoder.next_image().unwrap().samples();
                    }
                    samples
                };
                let [key, skipped, last] = &packets[..] else {
                    panic!("{} packets", packets.len())
                };
                let is_same = last_picture(&[key, skipped, last]) == last_picture(&[key, last]);
                assert_eq!(is_same, unused != 0, "codec {codec}, {no_ref:x}");
            }
        }
    }
}

#[test]
fn frames_have_the_times_of_the_caller() {
    let f = Functions::tested();
    for codec in [VP8, VP9] {
        let (_decoder, image) = first_image(&f, codec, "cadeau");
        for (timebase_num, timebase_den) in [(1, 1000), (1, 30), (1001, 30000), (1, 90000)] {
            let config = XmfVpxEncoderConfig {
                timebase_num,
                timebase_den,
                ..encoder_config(codec, image.size())
            };
            let mut encoder = Encoder::new(&f, config, None).unwrap();
            for (pts, duration) in [(-50, 1), (0, 33), (1000, 7), (12_345_678, 1_000_000)] {
                let flags = encode_flag::FORCE_KEY_FRAME;
                assert_eq!(encoder.encode(&image, pts, duration, flags), 0);
                let frame = encoder.next_packet(&mut ptr::null()).unwrap().frame();
                assert_eq!((frame.pts(), frame.duration()), (pts, duration), "{config:?}");
            }
        }
    }
}

/// Packets and frames own their data.
#[test]
fn packets_and_frames_outlive_the_next_call() {
    let f = Functions::linked();
    for codec in [VP8, VP9] {
        let (_decoder, image) = first_image(&f, codec, "cadeau");
        let mut encoder = Encoder::new(&f, encoder_config(codec, image.size()), None).unwrap();
        assert_eq!(encoder.encode(&image, 0, 1000, 0), 0);
        let packet = encoder.next_packet(&mut ptr::null()).unwrap();
        let frame = packet.frame();
        let data = frame.data();

        assert_eq!(encoder.encode(&image, 1000, 1000, 0), 0);
        let next = encoder.next_packet(&mut ptr::null()).unwrap().frame();
        assert_ne!(next.data(), data);
        let is_first = |frame: &EncodedFrame<'_>| frame.pts() == 0 && frame.data() == data;
        assert!(is_first(&packet.frame()) && is_first(&frame));
        drop(encoder);
        assert!(is_first(&packet.frame()) && is_first(&frame));
        drop(packet);
        assert!(is_first(&frame));
        assert_eq!(next.pts(), 1000);
    }
}

#[test]
fn encoder_is_usable_after_an_error() {
    let f = Functions::tested();
    for codec in [VP8, VP9] {
        let (_decoder, image) = first_image(&f, codec, "cadeau");
        let mut encoder = Encoder::new(&f, encoder_config(codec, image.size()), None).unwrap();
        assert_eq!(encoder.encode(&image, 0, 1000, 0), 0);
        let refused = encoder_error(2, INVALID_PARAM);

        // This error comes first, and keeps the packet.
        assert_eq!(encoder.encode(&image, 1000, 0, 0), -1);
        assert_eq!(encoder.error(), refused);
        assert!(encoder.next_packet(&mut ptr::null()).is_some());

        for name in ["i420-12bit", "i422-10bit"] {
            let (_decoder, image) = first_image(&f, VP9, name);
            assert_eq!(encoder.encode(&image, 1000, 1000, 0), -1);
            assert_eq!(encoder.error(), refused);
            assert!(encoder.next_packet(&mut ptr::null()).is_some());
        }
        for name in ["i440", "i444"] {
            let (_decoder, image) = first_image(&f, VP9, name);
            assert_eq!(encoder.encode(&image, 1000, 1000, 0), -1);
            assert_eq!(encoder.error(), refused);
            assert!(encoder.next_packet(&mut ptr::null()).is_none());
        }

        // Only reading the output clears the error.
        assert_eq!(encoder.encode(&image, 1000, 1000, 0), 0);
        assert_eq!(encoder.error(), refused);
        assert!(encoder.encoded_frame().unwrap().is_some());
        assert_eq!(encoder.error(), encoder_error(0, INVALID_PARAM));

        assert_eq!(encoder.flush(), 0);
        assert!(encoder.next_packet(&mut ptr::null()).is_none());
        assert_eq!(encoder.encoded_frame(), Ok(None));
        assert_eq!(encoder.encode(&image, 2000, 1000, 1), 0);
        let frame = encoder.next_packet(&mut ptr::null()).unwrap().frame();
        assert_eq!((frame.pts(), frame.flags() & 1), (2000, 1));
        assert_eq!(frame.layers(), [image.size(), (0, 0), (0, 0), (0, 0), (0, 0)]);
    }
}
