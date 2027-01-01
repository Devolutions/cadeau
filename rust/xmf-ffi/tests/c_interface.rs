//! Calls the functions as C code does.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::undocumented_unsafe_blocks)] // The pointers all come from live variables of the same test.
#![allow(clippy::multiple_unsafe_ops_per_block)]

use core::ffi::CStr;
use core::{ptr, slice};
use std::collections::BTreeSet;
use std::ffi::CString;
use std::path::PathBuf;
use std::{env, fs, process, thread};

use xmf_ffi::*;

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("xmf-ffi-{name}-{}", process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn file(&self, name: &str) -> (PathBuf, CString) {
        let path = self.0.join(name);
        let text = CString::new(path.to_str().unwrap()).unwrap();
        (path, text)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Loaded {
    data: Vec<u8>,
    size: (u32, u32),
    step: u32,
}

fn load(path: &CStr) -> Option<Loaded> {
    let mut data = ptr::null_mut();
    let (mut width, mut height, mut step) = (0, 0, 0);
    let is_ok = unsafe { XmfImage_LoadFile(path.as_ptr(), &mut data, &mut width, &mut height, &mut step) };
    is_ok.then(|| {
        assert_eq!(data as usize % 16, 0);
        let len = usize::try_from(step * height).unwrap();
        let copy = unsafe { slice::from_raw_parts(data, len) }.to_vec();
        unsafe { XmfImage_FreeData(data) };
        Loaded {
            data: copy,
            size: (width, height),
            step,
        }
    })
}

fn opaque_pixels(len: usize) -> Vec<u8> {
    let bytes = (0u8..=255).cycle().take(len).enumerate();
    bytes.map(|(i, byte)| if i % 4 == 3 { 255 } else { byte }).collect()
}

/// There must not be two mutable slices for the same bytes. Only Miri would see it, but the result has to be the same.
#[test]
fn planes_can_be_interleaved() {
    const WIDTH: usize = 5;
    const HEIGHT: usize = 4;
    let bgra = opaque_pixels(WIDTH * 4 * HEIGHT);
    let convert = |planes: [*mut u8; 3], steps: [u32; 3]| unsafe {
        Xpp_RGBToYCbCr420_8u_P3AC4R(bgra.as_ptr(), 20, planes.as_ptr(), steps.as_ptr(), 5, 4)
    };

    let (mut y, mut u, mut v) = ([0; WIDTH * HEIGHT], [0; 6], [0; 6]);
    assert_eq!(convert([y.as_mut_ptr(), u.as_mut_ptr(), v.as_mut_ptr()], [5, 3, 3]), 0);

    // The rows of U and V are side by side, with one byte left after each pair.
    let (mut other_y, mut chroma) = ([0; WIDTH * HEIGHT], [9; 14]);
    let u_start = chroma.as_mut_ptr();
    let v_start = unsafe { u_start.add(3) };
    assert_eq!(convert([other_y.as_mut_ptr(), u_start, v_start], [5, 7, 7]), 0);
    assert_eq!(other_y, y);
    let expected = [&u[..3], &v[..3], &[9], &u[3..], &v[3..], &[9]].concat();
    assert_eq!(chroma.as_slice(), expected);

    assert_eq!(convert([ptr::null_mut(), u_start, v_start], [5, 7, 7]), -1);
}

#[test]
fn recordings_are_remuxed_with_options() {
    // A track of two pixels, and a frame.
    const RECORDING: &[u8] = b"\x1A\x45\xDF\xA3\x87\x42\x82\x84webm\x18\x53\x80\x67\xB8\x15\x49\xA9\x66\x80\
        \x16\x54\xAE\x6B\x9E\xAE\x9C\xD7\x81\x01\x83\x81\x01\x22\xB5\x9C\x83fre\x86\x85V_VP8\xE0\x86\xB0\x81\x02\xBA\x81\x02\
        \x1F\x43\xB6\x75\x8B\xE7\x81\x00\xA3\x86\x81\x00\x00\x80\x01\x02";
    const CUES: &[u8] = b"\x1C\x53\xBB\x6B";
    const CLUSTER: &[u8] = b"\x1F\x43\xB6\x75";

    let directory = TempDir::new("remux");
    let (input_path, input) = directory.file("input.webm");
    let (output_path, output) = directory.file("output.webm");
    fs::write(input_path, RECORDING).unwrap();
    let remux = |flags| {
        let result = unsafe { XmfWebMMuxer_RemuxEx(XmfWebMMuxer_New(), input.as_ptr(), output.as_ptr(), flags) };
        (result, fs::read(&output_path).unwrap_or_default())
    };
    // The first positions are in the seek head.
    let last_position = |file: &[u8], bytes: &[u8]| file.windows(bytes.len()).rposition(|window| window == bytes);

    assert_eq!(remux(8), (1, Vec::new()));
    for flags in 0..8 {
        let (result, file) = remux(flags);
        assert_eq!(result, 0);
        let is_cues_first = last_position(&file, CUES) < last_position(&file, CLUSTER);
        assert_eq!(is_cues_first, flags & 1 != 0, "{flags}");
        assert_eq!(last_position(&file, b"fre").is_some(), flags & 6 != 0, "{flags}");
    }
}

/// Forgetting a function in the list would remove it from the native library.
#[test]
fn exports_are_listed() {
    let listed: BTreeSet<&str> = include_str!("../../../libxmf/exports-rust.txt").lines().collect();
    let sources = [
        include_str!("../src/audio_decoder.rs"),
        include_str!("../src/buffer.rs"),
        include_str!("../src/converter.rs"),
        include_str!("../src/encryption/mod.rs"),
        include_str!("../src/h264.rs"),
        include_str!("../src/image.rs"),
        include_str!("../src/live_stream.rs"),
        include_str!("../src/mp4_edit.rs"),
        include_str!("../src/mp4_metadata.rs"),
        include_str!("../src/mp4_reader.rs"),
        include_str!("../src/mp4_remux.rs"),
        include_str!("../src/opus_decoder.rs"),
        include_str!("../src/preview.rs"),
        include_str!("../src/recorder.rs"),
        include_str!("../src/redactor.rs"),
        include_str!("../src/signature/mod.rs"),
        include_str!("../src/video_decoder.rs"),
        include_str!("../src/vpx/decoder.rs"),
        include_str!("../src/vpx/encoder.rs"),
        include_str!("../src/vpx/frame.rs"),
        include_str!("../src/vpx/image.rs"),
        include_str!("../src/vpx/packet.rs"),
        include_str!("../src/webm.rs"),
        include_str!("../src/webm_changes.rs"),
        include_str!("../src/webm_edit.rs"),
        include_str!("../src/webm_extract.rs"),
        include_str!("../src/webm_reader.rs"),
        include_str!("../src/webm_repair.rs"),
        include_str!("../src/webm_shorten.rs"),
        include_str!("../src/webm_writer.rs"),
        include_str!("../../xpp-ffi-ycbcr/src/lib.rs"),
    ];
    let functions = |source: &'static str| {
        let texts = source.split("extern \"C\" fn ").skip(1);
        texts.filter_map(|text| text.split('(').next())
    };
    let defined: BTreeSet<&str> = sources.into_iter().flat_map(functions).collect();
    assert_eq!(listed, defined);
    // Without some codecs, another file has the same functions.
    for (present, absent) in [
        (
            include_str!("../src/opus_decoder.rs"),
            include_str!("../src/opus_decoder_absent.rs"),
        ),
        (include_str!("../src/h264.rs"), include_str!("../src/h264_absent.rs")),
    ] {
        let [present, absent] = [present, absent].map(|source| functions(source).collect::<BTreeSet<_>>());
        assert_eq!(present, absent);
    }
}

#[test]
fn images_are_saved_and_loaded() {
    let directory = TempDir::new("images");
    let pixels = opaque_pixels(5 * 4 * 3);
    let webp = cfg!(feature = "webp").then_some("a.webp");
    for name in ["a.png", "a.bmp", "é 漢.PNG"].into_iter().chain(webp) {
        let (path, text) = directory.file(name);
        assert!(unsafe { XmfImage_SaveFile(text.as_ptr(), pixels.as_ptr(), 5, 3, 20) });
        assert!(path.exists(), "{name}");
        let image = load(&text).unwrap();
        assert_eq!((image.size, image.step), ((5, 3), 20));
        assert!(image.data == pixels, "{name}");
    }

    // Only PNG accepts a step of 0.
    let (_, png) = directory.file("step.png");
    let (_, bmp) = directory.file("step.bmp");
    assert!(unsafe { XmfPng_SaveFile(png.as_ptr(), pixels.as_ptr(), 5, 3, 0) });
    assert!(load(&png).unwrap().data == pixels);
    assert!(!unsafe { XmfBmp_SaveFile(bmp.as_ptr(), pixels.as_ptr(), 5, 3, 0) });

    let (_, unknown) = directory.file("a.gif");
    assert!(!unsafe { XmfImage_SaveFile(unknown.as_ptr(), pixels.as_ptr(), 5, 3, 20) });
    assert!(!unsafe { XmfImage_SaveFile(png.as_ptr(), pixels.as_ptr(), 5, 3, 19) });
    assert!(!unsafe { XmfImage_SaveFile(png.as_ptr(), pixels.as_ptr(), u32::MAX, u32::MAX, u32::MAX) });
    assert!(load(&directory.file("missing.png").1).is_none());
}

#[test]
#[cfg_attr(not(feature = "webp"), ignore = "needs WebP")]
fn webp_images_are_saved_and_loaded() {
    let directory = TempDir::new("webp");
    // 3 rows of 5 pixels, with 4 bytes of padding, and any transparency.
    let pixels: Vec<u8> = (0..68).map(|value| value * 3).collect();
    let packed = [&pixels[..20], &pixels[24..44], &pixels[48..68]].concat();
    // The extension does not matter.
    let (path, text) = directory.file("lossless.bin");
    let (width, height, step) = (5, 3, 24);
    for level in [0, 6, 9] {
        assert!(unsafe { XmfWebP_SaveLosslessFile(text.as_ptr(), pixels.as_ptr(), width, height, step, level) });
        let mut data = ptr::null_mut();
        let mut size = (0, 0);
        assert!(unsafe { XmfWebP_LoadFile(text.as_ptr(), &mut data, &mut size.0, &mut size.1, ptr::null_mut()) });
        assert_eq!(size, (width, height));
        assert!(unsafe { slice::from_raw_parts(data, 60) } == packed, "{level}");
        unsafe { XmfImage_FreeData(data) };
    }
    let lossless = fs::read(path).unwrap();

    // The lossy file is the same in memory. A better quality makes a larger file.
    let (path, text) = directory.file("lossy.webp");
    let mut last_size = 0;
    for quality in [0, 75, 100] {
        assert!(unsafe { XmfWebP_SaveFile(text.as_ptr(), pixels.as_ptr(), width, height, step, quality) });
        let image = load(&text).unwrap();
        assert_eq!(image.size, (width, height));
        assert!(image.data.chunks(4).zip(packed.chunks(4)).all(|(a, b)| a[3] == b[3]));

        let (mut file, mut size) = (ptr::null_mut(), 0);
        assert!(unsafe { XmfWebP_SaveMemory(pixels.as_ptr(), width, height, step, quality, &mut file, &mut size) });
        assert!(unsafe { slice::from_raw_parts(file, size) } == fs::read(&path).unwrap());
        unsafe { XmfImage_FreeData(file) };
        assert!(size > last_size, "{quality}");
        last_size = size;
    }
    assert!(fs::read(&path).unwrap() != lossless);
}

#[test]
#[cfg_attr(not(feature = "webp"), ignore = "needs WebP")]
fn bad_arguments_of_webp_are_errors() {
    let directory = TempDir::new("webp-errors");
    let (path, text) = directory.file("a.webp");
    let row = vec![255; 16384 * 4];
    let (name, data) = (text.as_ptr(), row.as_ptr());
    let (mut file, mut size) = (ptr::null_mut(), 1);
    unsafe {
        assert!(!XmfWebP_SaveFile(name, data, 2, 2, 8, 101));
        assert!(!XmfWebP_SaveFile(name, data, 2, 2, 8, 256 + 75));
        assert!(!XmfWebP_SaveLosslessFile(name, data, 2, 2, 8, 10));
        assert!(!XmfWebP_SaveLosslessFile(name, data, 2, 2, 8, 256));
        for (width, height, step) in [
            (0, 2, 8),
            (2, 0, 8),
            (2, 2, 0),
            (2, 2, 7),
            (2, 2, 8u32.wrapping_neg()),
            (16384, 1, 65536),
            (u32::MAX, u32::MAX, u32::MAX),
        ] {
            assert!(
                !XmfWebP_SaveFile(name, data, width, height, step, 75),
                "{width}x{height}, {step}"
            );
            assert!(
                !XmfWebP_SaveLosslessFile(name, data, width, height, step, 0),
                "{width}x{height}, {step}"
            );
            assert!(!XmfWebP_SaveMemory(data, width, height, step, 75, &mut file, &mut size));
        }
        assert!(!XmfWebP_SaveMemory(data, 2, 2, 8, 101, &mut file, &mut size));
        assert!(!XmfWebP_SaveMemory(ptr::null(), 2, 2, 8, 75, &mut file, &mut size));
        assert!(!XmfWebP_SaveMemory(data, 2, 2, 8, 75, ptr::null_mut(), &mut size));
        assert!(!XmfWebP_SaveMemory(data, 2, 2, 8, 75, &mut file, ptr::null_mut()));
        assert!(!XmfWebP_SaveFile(name, ptr::null(), 2, 2, 8, 75));
        assert!(!XmfWebP_SaveFile(ptr::null(), data, 2, 2, 8, 75));
        // The largest width.
        assert!(XmfWebP_SaveMemory(data, 16383, 1, 65536, 75, &mut file, &mut size));
        XmfImage_FreeData(file);
    }
    assert!(!path.exists());
}

#[test]
#[cfg_attr(not(feature = "jpeg"), ignore = "needs JPEG")]
fn jpeg_images_are_saved_and_loaded() {
    let directory = TempDir::new("jpeg");
    // 3 rows of 5 pixels, with 4 bytes of padding, and any transparency, which is lost.
    let pixels: Vec<u8> = (0..68).map(|value| value * 3).collect();
    let packed = [&pixels[..20], &pixels[24..44], &pixels[48..68]].concat();
    let (width, height, step) = (5, 3, 24);
    let (path, text) = directory.file("a.jpg");
    let mut last_size = 0;
    for quality in [0, 75, 90, 100] {
        assert!(unsafe { XmfJpeg_SaveFile(text.as_ptr(), pixels.as_ptr(), width, height, step, quality) });
        let image = load(&text).unwrap();
        assert_eq!(image.size, (width, height));
        assert!(image.data.chunks(4).all(|pixel| pixel[3] == 255));

        let (mut file, mut size) = (ptr::null_mut(), 0);
        assert!(unsafe { XmfJpeg_SaveMemory(pixels.as_ptr(), width, height, step, quality, &mut file, &mut size) });
        let encoded = unsafe { slice::from_raw_parts(file, size) }.to_vec();
        unsafe { XmfImage_FreeData(file) };
        assert!(encoded == fs::read(&path).unwrap());
        assert!(size > last_size, "{quality}");
        last_size = size;

        assert!(unsafe { XmfImage_SaveFile(text.as_ptr(), pixels.as_ptr(), width, height, step) });
        assert_eq!(encoded == fs::read(&path).unwrap(), quality == 90);
    }

    // The extension does not matter.
    let (_, text) = directory.file("a.bin");
    assert!(unsafe { XmfJpeg_SaveFile(text.as_ptr(), pixels.as_ptr(), width, height, step, 100) });
    let mut data = ptr::null_mut();
    let mut size = (0, 0);
    assert!(unsafe { XmfJpeg_LoadFile(text.as_ptr(), &mut data, &mut size.0, &mut size.1, ptr::null_mut()) });
    assert_eq!(size, (width, height));
    let image = unsafe { slice::from_raw_parts(data, 60) };
    for (pixel, original) in image.chunks(4).zip(packed.chunks(4)) {
        assert!(pixel[..3].iter().zip(original).all(|(a, b)| a.abs_diff(*b) < 8));
    }
    unsafe { XmfImage_FreeData(data) };
}

#[test]
#[cfg_attr(not(feature = "jpeg"), ignore = "needs JPEG")]
fn bad_arguments_of_jpeg_are_errors() {
    let directory = TempDir::new("jpeg-errors");
    let (path, text) = directory.file("a.jpg");
    let row = vec![255; 65501 * 4];
    let (name, data) = (text.as_ptr(), row.as_ptr());
    let (mut file, mut size) = (ptr::null_mut(), 1);
    unsafe {
        assert!(!XmfJpeg_SaveFile(name, data, 2, 2, 8, 101));
        assert!(!XmfJpeg_SaveFile(name, data, 2, 2, 8, 256 + 75));
        for (width, height, step) in [
            (0, 2, 8),
            (2, 0, 8),
            (2, 2, 0),
            (2, 2, 7),
            (2, 2, 8u32.wrapping_neg()),
            (65501, 1, 65501 * 4),
            (u32::MAX, u32::MAX, u32::MAX),
        ] {
            assert!(
                !XmfJpeg_SaveFile(name, data, width, height, step, 75),
                "{width}x{height}, {step}"
            );
            assert!(!XmfJpeg_SaveMemory(data, width, height, step, 75, &mut file, &mut size));
        }
        assert!(!XmfJpeg_SaveMemory(data, 2, 2, 8, 101, &mut file, &mut size));
        assert!(!XmfJpeg_SaveMemory(ptr::null(), 2, 2, 8, 75, &mut file, &mut size));
        assert!(!XmfJpeg_SaveMemory(data, 2, 2, 8, 75, ptr::null_mut(), &mut size));
        assert!(!XmfJpeg_SaveMemory(data, 2, 2, 8, 75, &mut file, ptr::null_mut()));
        assert!(!XmfJpeg_SaveFile(name, ptr::null(), 2, 2, 8, 75));
        assert!(!XmfJpeg_SaveFile(ptr::null(), data, 2, 2, 8, 75));
        // The largest width.
        assert!(XmfJpeg_SaveMemory(data, 65500, 1, 65500 * 4, 75, &mut file, &mut size));
        XmfImage_FreeData(file);
    }
    assert!(!path.exists());
}

#[test]
#[cfg_attr(not(feature = "av1"), ignore = "needs AV1")]
fn avif_images_are_loaded() {
    let file = include_bytes!("../../xmf-avif/tests/data/i444-alpha.avif");
    let directory = TempDir::new("avif");
    let (path, text) = directory.file("a.avif");
    fs::write(path, file).unwrap();
    let image = load(&text).unwrap();
    assert_eq!((image.size, image.step), ((83, 61), 83 * 4));
    assert!(image.data.chunks(4).any(|pixel| pixel[3] < 255));

    // The extension does not matter.
    let (path, text) = directory.file("a.bin");
    let load_avif = |name: *const _| {
        let (mut data, mut width, mut height) = (ptr::null_mut(), 0, 0);
        let result = unsafe { XmfAvif_LoadFile(name, &mut data, &mut width, &mut height, ptr::null_mut()) };
        result.then(|| {
            assert_eq!((width, height), (83, 61));
            let copy = unsafe { slice::from_raw_parts(data, 83 * 61 * 4) }.to_vec();
            unsafe { XmfImage_FreeData(data) };
            copy
        })
    };
    fs::write(&path, file).unwrap();
    assert!(load_avif(text.as_ptr()) == Some(image.data));
    fs::write(path, &file[..1000]).unwrap();
    assert!(load_avif(text.as_ptr()).is_none());
    assert!(load_avif(ptr::null()).is_none());
}

#[test]
#[cfg_attr(not(feature = "av1"), ignore = "needs AV1")]
fn avif_images_are_saved() {
    let directory = TempDir::new("avif-saving");
    // Gradients, with 4 bytes of padding, and a transparency that is never 0.
    let (width, height, step) = (50, 30, 204);
    let pixels: Vec<u8> = (0..step * height)
        .map(|i| u8::try_from(if i % 4 == 3 { 100 + i % step / 2 } else { i % step }).unwrap())
        .collect();
    let (path, text) = directory.file("a.avif");
    let mut last_size = 0;
    for quality in [0, 50, 90, 100] {
        assert!(unsafe { XmfAvif_SaveFile(text.as_ptr(), pixels.as_ptr(), width, height, step, quality) });
        let (mut file, mut size) = (ptr::null_mut(), 0);
        assert!(unsafe { XmfAvif_SaveMemory(pixels.as_ptr(), width, height, step, quality, &mut file, &mut size) });
        let encoded = unsafe { slice::from_raw_parts(file, size) }.to_vec();
        unsafe { XmfImage_FreeData(file) };
        assert!(encoded == fs::read(&path).unwrap());
        assert!(size > last_size, "{quality}");
        last_size = size;

        assert!(unsafe { XmfImage_SaveFile(text.as_ptr(), pixels.as_ptr(), width, height, step) });
        assert_eq!(encoded == fs::read(&path).unwrap(), quality == 90);
    }
    let image = load(&text).unwrap();
    assert_eq!(image.size, (width, height));
    let rows = pixels.chunks(step as usize).map(|row| &row[..200]);
    for (pixel, original) in image.data.chunks(4).zip(rows.flat_map(|row| row.chunks(4))) {
        assert!(
            pixel.iter().zip(original).all(|(a, b)| a.abs_diff(*b) < 12),
            "{pixel:?} for {original:?}"
        );
    }
}

#[test]
#[cfg_attr(not(feature = "av1"), ignore = "needs AV1")]
fn bad_arguments_of_avif_are_errors() {
    let directory = TempDir::new("avif-errors");
    let (path, text) = directory.file("a.avif");
    let row = vec![255; 16385 * 4];
    let (name, data) = (text.as_ptr(), row.as_ptr());
    let (mut file, mut size) = (ptr::null_mut(), 1);
    unsafe {
        assert!(!XmfAvif_SaveFile(name, data, 2, 2, 8, 101));
        assert!(!XmfAvif_SaveFile(name, data, 2, 2, 8, 256 + 75));
        for (width, height, step) in [
            (0, 2, 8),
            (2, 0, 8),
            (2, 2, 0),
            (2, 2, 7),
            (2, 2, 8u32.wrapping_neg()),
            (16385, 1, 16385 * 4),
            (u32::MAX, u32::MAX, u32::MAX),
        ] {
            assert!(
                !XmfAvif_SaveFile(name, data, width, height, step, 75),
                "{width}x{height}, {step}"
            );
            assert!(!XmfAvif_SaveMemory(data, width, height, step, 75, &mut file, &mut size));
        }
        assert!(!XmfAvif_SaveMemory(data, 2, 2, 8, 101, &mut file, &mut size));
        assert!(!XmfAvif_SaveMemory(ptr::null(), 2, 2, 8, 75, &mut file, &mut size));
        assert!(!XmfAvif_SaveMemory(data, 2, 2, 8, 75, ptr::null_mut(), &mut size));
        assert!(!XmfAvif_SaveMemory(data, 2, 2, 8, 75, &mut file, ptr::null_mut()));
        assert!(!XmfAvif_SaveFile(name, ptr::null(), 2, 2, 8, 75));
        assert!(!XmfAvif_SaveFile(ptr::null(), data, 2, 2, 8, 75));
        // The largest width.
        assert!(XmfAvif_SaveMemory(data, 16384, 1, 16384 * 4, 75, &mut file, &mut size));
        XmfImage_FreeData(file);
    }
    assert!(!path.exists());
}

#[test]
fn null_pointers_are_errors() {
    let null = ptr::null_mut();
    let path = c"a.png".as_ptr();
    unsafe {
        XmfImage_FreeData(ptr::null_mut());
        assert!(!XmfImage_SaveFile(path, ptr::null(), 1, 1, 4));
        assert!(!XmfImage_SaveFile(ptr::null(), [0; 4].as_ptr(), 1, 1, 4));
        assert!(!XmfPng_LoadFile(
            path,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut()
        ));

        XmfBipBuffer_Free(null);
        assert_eq!(XmfBipBuffer_Read(null, ptr::null_mut(), 1), -1);
        assert_eq!(XmfBipBuffer_Write(null, ptr::null(), 1), -1);
        assert_eq!(XmfBipBuffer_UsedSize(null), 0);
        assert!(XmfBipBuffer_WriteReserve(null, 1).is_null());

        assert_eq!(XmfWebMMuxer_Remux(XmfWebMMuxer_New(), ptr::null(), path), -1001);
        assert_eq!(XmfMp4_Remux(ptr::null(), path), -1001);
        assert_eq!(XmfMp4_Remux(path, ptr::null()), -1001);

        assert_eq!(
            Xpp_RGBToYCbCr420_8u_P3AC4R(ptr::null(), 4, ptr::null(), ptr::null(), 1, 1),
            -1
        );
    }
}

#[test]
fn buffer_blocks_are_reserved_and_committed() {
    let buffer = XmfBipBuffer_New(4096);
    unsafe {
        let mut reserved = 0;
        let block = XmfBipBuffer_WriteTryReserve(buffer, 10_000, &mut reserved);
        assert_eq!(reserved, 4096);
        block.write_bytes(1, reserved);
        assert_eq!(XmfBipBuffer_UsedSize(buffer), 0);
        XmfBipBuffer_WriteCommit(buffer, 3);

        // The block always has the requested size, even when the buffer had to grow.
        let block = XmfBipBuffer_WriteReserve(buffer, 5000);
        block.write_bytes(2, 5000);
        XmfBipBuffer_WriteCommit(buffer, usize::MAX);
        assert_eq!(XmfBipBuffer_UsedSize(buffer), 5003);
        assert!(XmfBipBuffer_BufferSize(buffer) >= 5003);
        assert!(XmfBipBuffer_GetSignaledState(buffer));

        // A smaller block than the previous one cannot commit more than its own size.
        let block = XmfBipBuffer_WriteReserve(buffer, 1);
        block.write(3);
        XmfBipBuffer_WriteCommit(buffer, 2);
        XmfBipBuffer_WriteCommit(buffer, 1);
        assert_eq!(XmfBipBuffer_UsedSize(buffer), 5004);

        let block = XmfBipBuffer_ReadReserve(buffer, 4);
        assert_eq!(slice::from_raw_parts(block, 4), [1, 1, 1, 2]);
        assert!(XmfBipBuffer_ReadReserve(buffer, 5005).is_null());
        XmfBipBuffer_ReadCommit(buffer, 4);
        let block = XmfBipBuffer_ReadTryReserve(buffer, 0, &mut reserved);
        assert_eq!(
            slice::from_raw_parts(block, reserved),
            [vec![2; 4999], vec![3]].concat()
        );

        let mut out = [0; 8];
        assert_eq!(XmfBipBuffer_Read(buffer, out.as_mut_ptr(), 8), 8);
        assert_eq!(out, [2; 8]);
        XmfBipBuffer_Clear(buffer);
        assert_eq!(XmfBipBuffer_Read(buffer, out.as_mut_ptr(), 8), 0);
        assert_eq!(XmfBipBuffer_Write(buffer, ptr::null(), 0), 0);
        XmfBipBuffer_Free(buffer);
    }
}

#[test]
fn buffer_is_shared_between_threads() {
    const LEN: usize = 1 << 20;
    let writer = XmfBipBuffer_New(4096);
    let reader = writer as usize;
    let sent: Vec<u8> = (0..=250).cycle().take(LEN).collect();

    let thread = thread::spawn(move || {
        let reader = reader as *mut XmfBipBuffer;
        let mut received = Vec::with_capacity(LEN);
        let mut block = [0; 777];
        while received.len() < LEN {
            let read = unsafe { XmfBipBuffer_Read(reader, block.as_mut_ptr(), block.len()) };
            received.extend_from_slice(&block[..usize::try_from(read).unwrap()]);
        }
        received
    });
    let mut left = &sent[..];
    while !left.is_empty() {
        let written = unsafe { XmfBipBuffer_Write(writer, left.as_ptr(), left.len().min(1000)) };
        // It is -1 while the buffer is full.
        left = &left[usize::try_from(written).unwrap_or(0)..];
    }
    assert!(thread.join().unwrap() == sent);
    unsafe { XmfBipBuffer_Free(writer) };
}

#[test]
fn colors_are_converted_both_ways() {
    let bgra = [200, 200, 200, 255].repeat(3 * 3);
    let (mut y, mut u, mut v) = ([0; 9], [0; 4], [0; 4]);
    let mut back = vec![0; 3 * 4 * 3];
    unsafe {
        let planes = [y.as_mut_ptr(), u.as_mut_ptr(), v.as_mut_ptr()];
        let convert = |step: u32, steps: [u32; 3]| {
            Xpp_RGBToYCbCr420_8u_P3AC4R(bgra.as_ptr(), step, planes.as_ptr(), steps.as_ptr(), 3, 3)
        };
        assert_eq!(convert(12, [3, 2, 2]), 0);

        let planes = [y.as_ptr(), u.as_ptr(), v.as_ptr()];
        let status = Xpp_YCbCr420ToRGB_8u_P3AC4R(planes.as_ptr(), [3, 2, 2].as_ptr(), back.as_mut_ptr(), 12, 3, 3);
        assert_eq!(status, 0);
    }
    assert!(y.iter().all(|y| y.abs_diff(200) <= 2), "{y:?}");
    assert!(
        back.chunks(4)
            .all(|pixel| pixel[1].abs_diff(200) <= 4 && pixel[3] == 255),
        "{back:?}"
    );
}

#[test]
fn full_colors_are_converted_both_ways() {
    // Red, green, blue and gray next to each other, where 4:2:0 would mix the colors.
    let colors = [
        [0, 0, 255, 255],
        [0, 255, 0, 255],
        [255, 0, 0, 255],
        [200, 200, 200, 255],
    ];
    let bgra = colors.repeat(3).concat();
    // Three bytes are left after each row.
    const STEP: usize = 7;
    let mut planes = [[9; 3 * STEP]; 3];
    let [y, u, v] = &mut planes;
    let addresses = [y.as_mut_ptr(), u.as_mut_ptr(), v.as_mut_ptr()];
    let steps = [u32::try_from(STEP).unwrap(); 3];
    let to_planes = |addresses: [*mut u8; 3]| unsafe {
        Xpp_RGBToYCbCr444_8u_P3AC4R(bgra.as_ptr(), 16, addresses.as_ptr(), steps.as_ptr(), 4, 3)
    };
    assert_eq!(to_planes(addresses), 0);
    assert_eq!(to_planes([ptr::null_mut(); 3]), -1);
    let expected = [
        [53, 182, 17, 199, 9, 9, 9],
        [99, 29, 255, 128, 9, 9, 9],
        [255, 12, 116, 128, 9, 9, 9],
    ];
    for (plane, expected) in planes.iter().zip(expected) {
        assert!(plane.chunks(STEP).all(|row| row == expected), "{plane:?}");
    }

    // The rows of the result go up in memory.
    let mut back = [0; 16 * 3];
    let addresses = [0, 1, 2].map(|i: usize| planes[i].as_ptr());
    let last = unsafe { back.as_mut_ptr().add(32) };
    let to_bgra = |last: *mut u8| unsafe {
        let step = 16u32.wrapping_neg();
        Xpp_YCbCr444ToRGB_8u_P3AC4R(addresses.as_ptr(), steps.as_ptr(), last, step, 4, 3)
    };
    assert_eq!(to_bgra(last), 0);
    assert_eq!(to_bgra(ptr::null_mut()), -1);
    assert!(
        back.iter().zip(&bgra).all(|(back, byte)| back.abs_diff(*byte) <= 4),
        "{back:?}"
    );
}

#[test]
fn negative_steps_flip_png_files() {
    let directory = TempDir::new("flip");
    // 2 rows of 2 pixels, with 4 bytes of padding.
    let pixels = opaque_pixels(24);
    let step = 12u32.wrapping_neg();
    let (_, png) = directory.file("a.png");
    assert!(unsafe { XmfImage_SaveFile(png.as_ptr(), pixels.as_ptr(), 2, 2, step) });
    assert!(load(&png).unwrap().data == [&pixels[12..20], &pixels[..8]].concat());

    let (_, bmp) = directory.file("a.bmp");
    assert!(!unsafe { XmfImage_SaveFile(bmp.as_ptr(), pixels.as_ptr(), 2, 2, step) });
    assert!(!unsafe { XmfImage_SaveFile(png.as_ptr(), pixels.as_ptr(), 2, 2, 7u32.wrapping_neg()) });
}

#[test]
fn step_is_optional_when_loading() {
    let directory = TempDir::new("step");
    let (_, png) = directory.file("a.png");
    let pixels = opaque_pixels(8);
    assert!(unsafe { XmfPng_SaveFile(png.as_ptr(), pixels.as_ptr(), 2, 1, 8) });
    let mut data = ptr::null_mut();
    let (mut width, mut height) = (0, 0);
    assert!(unsafe { XmfPng_LoadFile(png.as_ptr(), &mut data, &mut width, &mut height, ptr::null_mut()) });
    assert_eq!((width, height), (2, 1));
    unsafe { XmfImage_FreeData(data) };
}

/// The .NET binding gives paths in the ANSI code page.
#[cfg(windows)]
#[test]
fn paths_can_be_in_the_ansi_code_page() {
    use windows_sys::Win32::Globalization::GetACP;

    let directory = TempDir::new("ansi");
    let folder = directory.0.to_str().filter(|folder| folder.is_ascii());
    // Only the code pages of Western Europe have this encoding for the accent.
    let (Some(folder), 1252) = (folder, unsafe { GetACP() }) else {
        return;
    };
    let png = CString::new([folder.as_bytes(), b"/caf\xE9.png"].concat()).unwrap();
    assert!(unsafe { XmfPng_SaveFile(png.as_ptr(), [255; 4].as_ptr(), 1, 1, 4) });
    assert!(directory.0.join("caf\u{e9}.png").exists());
    assert!(load(&png).is_some());
}
