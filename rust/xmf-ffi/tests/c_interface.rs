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
    assert_eq!(convert([other_y.as_mut_ptr(), u_start, v_start], [4, 7, 7]), -1);
}

/// Forgetting a function in the list would remove it from the native library.
#[test]
fn exports_are_listed() {
    let listed: BTreeSet<&str> = include_str!("../../../libxmf/exports-rust.txt").lines().collect();
    let sources = [
        include_str!("../src/buffer.rs"),
        include_str!("../src/color.rs"),
        include_str!("../src/image.rs"),
        include_str!("../src/webm.rs"),
    ];
    let is_internal = |name: &str| name == "XmfBipBuffer_Share" || name.starts_with("XmfWebMWriter_");
    let defined: BTreeSet<&str> = sources
        .iter()
        .flat_map(|source| source.split("extern \"C\" fn ").skip(1))
        .filter_map(|text| text.split('(').next())
        .filter(|name| !is_internal(name))
        .collect();
    assert_eq!(listed, defined);
}

#[test]
fn images_are_saved_and_loaded() {
    let directory = TempDir::new("images");
    let pixels = opaque_pixels(5 * 4 * 3);
    for name in ["a.png", "a.bmp", "é 漢.PNG"] {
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

    let (_, unknown) = directory.file("a.jpg");
    assert!(!unsafe { XmfImage_SaveFile(unknown.as_ptr(), pixels.as_ptr(), 5, 3, 20) });
    assert!(!unsafe { XmfImage_SaveFile(png.as_ptr(), pixels.as_ptr(), 5, 3, 19) });
    assert!(!unsafe { XmfImage_SaveFile(png.as_ptr(), pixels.as_ptr(), u32::MAX, u32::MAX, u32::MAX) });
    assert!(load(&directory.file("missing.png").1).is_none());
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
        assert!(XmfBipBuffer_Share(null).is_null());
        assert_eq!(XmfBipBuffer_Read(null, ptr::null_mut(), 1), -1);
        assert_eq!(XmfBipBuffer_Write(null, ptr::null(), 1), -1);
        assert_eq!(XmfBipBuffer_UsedSize(null), 0);
        assert!(XmfBipBuffer_WriteReserve(null, 1).is_null());

        assert_eq!(XmfWebMMuxer_Remux(XmfWebMMuxer_New(), ptr::null(), path), -1001);
        assert!(XmfWebMWriter_New(16, 16, ptr::null(), ptr::null()).is_null());
        assert!(!XmfWebMWriter_WriteFrame(ptr::null_mut(), [0].as_ptr(), 1, 0, true));
        assert!(!XmfWebMWriter_Close(ptr::null_mut(), true));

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

        // The C code gave a shorter block than requested when it had to grow.
        let block = XmfBipBuffer_WriteReserve(buffer, 5000);
        block.write_bytes(2, 5000);
        XmfBipBuffer_WriteCommit(buffer, usize::MAX);
        assert_eq!(XmfBipBuffer_UsedSize(buffer), 5003);
        assert!(XmfBipBuffer_BufferSize(buffer) >= 5003);
        assert!(XmfBipBuffer_GetSignaledState(buffer));

        let block = XmfBipBuffer_ReadReserve(buffer, 4);
        assert_eq!(slice::from_raw_parts(block, 4), [1, 1, 1, 2]);
        XmfBipBuffer_ReadCommit(buffer, 4);
        let block = XmfBipBuffer_ReadTryReserve(buffer, 0, &mut reserved);
        assert_eq!(slice::from_raw_parts(block, reserved), vec![2; 4999]);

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
fn buffer_is_shared_between_threads_and_handles() {
    const LEN: usize = 1 << 20;
    let writer = XmfBipBuffer_New(4096);
    let reader = unsafe { XmfBipBuffer_Share(writer) } as usize;
    let sent: Vec<u8> = (0..=250).cycle().take(LEN).collect();

    let thread = thread::spawn(move || {
        let reader = reader as *mut XmfBipBuffer;
        let mut received = Vec::with_capacity(LEN);
        let mut block = [0; 777];
        while received.len() < LEN {
            let read = unsafe { XmfBipBuffer_Read(reader, block.as_mut_ptr(), block.len()) };
            received.extend_from_slice(&block[..usize::try_from(read).unwrap()]);
        }
        unsafe { XmfBipBuffer_Free(reader) };
        received
    });
    let mut left = &sent[..];
    while !left.is_empty() {
        let written = unsafe { XmfBipBuffer_Write(writer, left.as_ptr(), left.len().min(1000)) };
        // It is -1 while the buffer is full.
        left = &left[usize::try_from(written).unwrap_or(0)..];
    }
    // The other handle keeps the content.
    unsafe { XmfBipBuffer_Free(writer) };
    assert!(thread.join().unwrap() == sent);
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
        assert_eq!(convert(11, [3, 2, 2]), -1);
        assert_eq!(convert(12, [3, 1, 2]), -1);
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

fn write_recording(writer: *mut XmfWebMWriter) {
    assert!(!writer.is_null());
    for (i, is_keyframe) in [(1, true), (2, false), (3, false)] {
        let data = [i; 50];
        assert!(unsafe {
            XmfWebMWriter_WriteFrame(writer, data.as_ptr(), data.len(), u64::from(i) * 1_000_000, is_keyframe)
        });
    }
}

fn remux(input: &CStr, output: &CStr) -> i32 {
    unsafe { XmfWebMMuxer_Remux(XmfWebMMuxer_New(), input.as_ptr(), output.as_ptr()) }
}

#[test]
fn recordings_are_written_to_files() {
    let directory = TempDir::new("files");
    let (path, text) = directory.file("é.webm");
    let writer = unsafe { XmfWebMWriter_New(32, 16, text.as_ptr(), ptr::null()) };
    write_recording(writer);
    assert!(unsafe { XmfWebMWriter_Close(writer, false) });
    assert!(fs::metadata(&path).unwrap().len() > 150);

    let (copy, copy_text) = directory.file("copy.webm");
    assert_eq!(remux(&text, &copy_text), 0);
    assert!(copy.exists());
    assert_eq!(remux(&directory.file("missing.webm").1, &copy_text), -1001);
    fs::write(&path, b"not a recording").unwrap();
    assert_eq!(remux(&text, &copy_text), -1002);

    // An abandoned recording leaves no file.
    let writer = unsafe { XmfWebMWriter_New(32, 16, text.as_ptr(), ptr::null()) };
    assert!(path.exists());
    assert!(unsafe { XmfWebMWriter_Close(writer, true) });
    assert!(!path.exists());
}

#[test]
fn recordings_are_written_to_a_buffer_released_by_its_owner() {
    let directory = TempDir::new("buffer");
    let buffer = XmfBipBuffer_New(4096);
    let reader = unsafe { XmfBipBuffer_Share(buffer) };
    let writer = unsafe { XmfWebMWriter_New(32, 16, ptr::null(), buffer) };
    unsafe { XmfBipBuffer_Free(buffer) };
    write_recording(writer);
    assert!(unsafe { XmfWebMWriter_Close(writer, false) });

    let mut content = vec![0; unsafe { XmfBipBuffer_UsedSize(reader) }];
    let read = unsafe { XmfBipBuffer_Read(reader, content.as_mut_ptr(), content.len()) };
    assert_eq!(usize::try_from(read).unwrap(), content.len());
    unsafe { XmfBipBuffer_Free(reader) };

    let (path, text) = directory.file("live.webm");
    fs::write(path, content).unwrap();
    assert_eq!(remux(&text, &directory.file("copy.webm").1), 0);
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
    let directory = TempDir::new("ansi");
    let (_, utf8) = directory.file("caf\u{e9}.webm");
    let writer = unsafe { XmfWebMWriter_New(32, 16, utf8.as_ptr(), ptr::null()) };
    write_recording(writer);
    assert!(unsafe { XmfWebMWriter_Close(writer, false) });

    // Only the code pages of Western Europe have this encoding for the accent.
    let to_1252 = |name: &str| {
        let folder = directory.0.to_str().filter(|folder| folder.is_ascii())?;
        let mut path = PathBuf::from(folder).join("caf").to_str()?.as_bytes().to_vec();
        path.push(0xe9);
        path.extend_from_slice(name.as_bytes());
        CString::new(path).ok()
    };
    if let (Some(input), Some(output)) = (to_1252(".webm"), to_1252("-copy.webm")) {
        if remux(&input, &output) == -1001 && !is_western() {
            return;
        }
        assert!(directory.0.join("caf\u{e9}-copy.webm").exists());

        let png = to_1252(".png").unwrap();
        assert!(unsafe { XmfPng_SaveFile(png.as_ptr(), [255; 4].as_ptr(), 1, 1, 4) });
        assert!(directory.0.join("caf\u{e9}.png").exists());
        assert!(load(&png).is_some());
    }
}

#[cfg(windows)]
fn is_western() -> bool {
    use windows_sys::Win32::Globalization::GetACP;
    unsafe { GetACP() == 1252 }
}
