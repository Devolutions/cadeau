//! Compares the conversions with the C functions exported by a reference `xmf.dll`.
//!
//! These tests pass without checking anything when there is no DLL. Set `XMF_REFERENCE_LIBRARY` to
//! its path, and `XMF_SAMPLE_FRAMES` to a folder of 32-bit BMP files to also compare real frames.

#![allow(unused_crate_dependencies)] // The library's dependencies are visible here too.
#![allow(clippy::print_stderr)] // To say why a test was skipped.

mod support;

use std::path::{Path, PathBuf};
use std::{env, fs, thread};

use support::{fill_with_noise, noise, Image, Reference, DLL_VARIABLE};
use xmf_color::{bgra_to_yuv420, yuv420_to_bgra, Plane, PlaneMut, Size};

const FRAMES_VARIABLE: &str = "XMF_SAMPLE_FRAMES";
const FILL: u8 = 0xA5;

fn reference() -> Option<Reference> {
    let reference = Reference::load();
    if reference.is_none() {
        eprintln!("skipped: no reference DLL, set {DLL_VARIABLE} to its path");
    }
    reference
}

fn sizes() -> impl Iterator<Item = Size> {
    let widths = (1..=40).chain([63, 64, 65, 130]);
    widths.flat_map(|width| [1, 2, 3, 4, 7].map(|height| Size { width, height }))
}

/// Includes the padding, so this also proves that both write to the same places.
#[test]
fn forward_matches_c() {
    let Some(reference) = reference() else { return };

    for size in sizes() {
        for padding in [0, 1, 13] {
            let stride = size.width.next_multiple_of(2) * 4 + padding;
            let bgra = noise(11, stride * size.height.next_multiple_of(2));
            let src = Plane { data: &bgra, stride };
            let mut expected = Image::new(size, padding, FILL);
            let mut actual = expected.clone();

            reference.bgra_to_yuv420(src, &mut expected, size);
            bgra_to_yuv420(src, &mut actual.as_yuv_mut(), size).expect("valid planes");
            assert_eq!(actual, expected, "{size:?}, padding {padding}");
        }
    }
}

/// At an odd height, C writes one more row than the frame has. Everything else must be equal.
#[test]
fn backward_matches_c() {
    let Some(reference) = reference() else { return };

    for size in sizes() {
        for padding in [0, 1, 13] {
            let mut image = Image::new(size, padding, 0);
            for (seed, plane) in (21..).zip(&mut image.planes) {
                fill_with_noise(seed, plane);
            }
            let stride = size.width.next_multiple_of(2) * 4 + padding;
            let mut expected = vec![FILL; stride * size.height.next_multiple_of(2)];
            let mut actual = expected.clone();

            reference.yuv420_to_bgra(
                &image,
                &mut PlaneMut {
                    data: &mut expected,
                    stride,
                },
                size,
            );
            yuv420_to_bgra(
                image.as_yuv(),
                &mut PlaneMut {
                    data: &mut actual,
                    stride,
                },
                size,
            )
            .expect("valid planes");

            let visible = stride * size.height;
            assert_eq!(actual[..visible], expected[..visible], "{size:?}, padding {padding}");
            assert!(
                actual[visible..].iter().all(|byte| *byte == FILL),
                "wrote below {size:?}"
            );
            if size.height % 2 == 1 {
                assert_ne!(
                    expected[visible..],
                    actual[visible..],
                    "C no longer writes below {size:?}"
                );
            }
        }
    }
}

/// Checks all frames in release builds, and one in 97 in debug builds, which are much slower.
#[test]
fn sample_frames_match_c() {
    let Some(reference) = reference() else { return };
    let Some(folder) = env::var_os(FRAMES_VARIABLE).map(PathBuf::from) else {
        eprintln!("skipped: set {FRAMES_VARIABLE} to a folder of BMP files");
        return;
    };

    let step = if cfg!(debug_assertions) { 97 } else { 1 };
    let mut paths: Vec<PathBuf> = fs::read_dir(&folder)
        .expect("readable sample folder")
        .map(|entry| entry.expect("readable sample folder").path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "bmp"))
        .collect();
    paths.sort();
    let paths: Vec<PathBuf> = paths.into_iter().step_by(step).collect();
    assert!(!paths.is_empty(), "no BMP files in {}", folder.display());

    thread::scope(|scope| {
        for part in paths.chunks(paths.len().div_ceil(4)) {
            let reference = &reference;
            scope.spawn(move || part.iter().for_each(|path| compare_frame(reference, path)));
        }
    });
    eprintln!("compared {} frames", paths.len());
}

fn compare_frame(reference: &Reference, path: &Path) {
    let (bgra, size) = read_bmp(path);
    let stride = size.width * 4;
    let src = Plane { data: &bgra, stride };

    let mut expected = Image::new(size, 0, 0);
    let mut actual = Image::new(size, 0, 1);
    reference.bgra_to_yuv420(src, &mut expected, size);
    bgra_to_yuv420(src, &mut actual.as_yuv_mut(), size).expect("valid planes");
    assert!(actual == expected, "{} differs in YCbCr", path.display());

    let (mut expected, mut back) = (vec![0; bgra.len()], vec![1; bgra.len()]);
    reference.yuv420_to_bgra(
        &actual,
        &mut PlaneMut {
            data: &mut expected,
            stride,
        },
        size,
    );
    yuv420_to_bgra(
        actual.as_yuv(),
        &mut PlaneMut {
            data: &mut back,
            stride,
        },
        size,
    )
    .expect("valid planes");
    assert!(back == expected, "{} differs in BGRA", path.display());
}

/// Reads an uncompressed 32-bit BMP file. Rows stay in file order, which does not matter here.
fn read_bmp(path: &Path) -> (Vec<u8>, Size) {
    let file = fs::read(path).expect("readable sample frame");
    let field = |offset: usize| i32::from_le_bytes(file[offset..offset + 4].try_into().expect("4 bytes"));
    let to_size = |value: i32| usize::try_from(value.unsigned_abs()).expect("32-bit sizes fit");

    assert!(
        file.starts_with(b"BM") && file[28] == 32,
        "{} is not a 32-bit BMP",
        path.display()
    );
    let size = Size {
        width: to_size(field(18)),
        height: to_size(field(22)),
    };
    assert_eq!(size.height % 2, 0, "C needs an even height here");
    let start = to_size(field(10));
    (file[start..start + size.width * size.height * 4].to_vec(), size)
}
