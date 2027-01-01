//! Checks the conversions of rectangles against those of whole images.

#![allow(unused_crate_dependencies)] // The library's dependencies are visible here too.

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use support::{noise, read_yuv444, write_yuv444, Image};
use xmf_color::{
    bgra_to_yuv420, bgra_to_yuv420_rects, bgra_to_yuv444, bgra_to_yuv444_rects, nv12_to_bgra_rects, yuv420_to_bgra,
    yuv420_to_bgra_rects, yuv444_to_bgra, yuv444_to_bgra_rects, ConvertError, Nv12, Plane, PlaneMut, Rect, Size,
    Threads,
};

const FILL: u8 = 0xA5;

/// The results of the conversions, for bytes that say nothing about the format.
#[derive(PartialEq, Eq)]
struct Results {
    bgra_from_yuv420: Vec<u8>,
    /// The same picture with U and V in one plane.
    bgra_from_nv12: Vec<u8>,
    bgra_from_yuv444: Vec<u8>,
    yuv420: Image,
    yuv444: [Vec<u8>; 3],
}

const PADDING: usize = 3;

/// Converts these rectangles, or everything with the functions for whole images.
fn convert(size: Size, rects: Option<&[Rect]>, threads: Threads<'_>) -> Results {
    let stride = size.width * 4 + PADDING;
    let mut results = Results {
        bgra_from_yuv420: vec![FILL; stride * size.height],
        bgra_from_nv12: vec![FILL; stride * size.height],
        bgra_from_yuv444: vec![FILL; stride * size.height],
        yuv420: Image::new(size, PADDING, FILL),
        yuv444: [(); 3].map(|()| vec![FILL; stride * size.height]),
    };
    let mut image = results.yuv420.clone();
    for (seed, plane) in (1..).zip(&mut image.planes) {
        support::fill_with_noise(seed, plane);
    }
    let planes = [4, 5, 6].map(|seed| noise(seed, stride * size.height));
    let bgra = noise(7, stride * size.height);
    let src = Plane { data: &bgra, stride };

    let mut from_yuv420 = PlaneMut {
        data: &mut results.bgra_from_yuv420,
        stride,
    };
    let mut from_yuv444 = PlaneMut {
        data: &mut results.bgra_from_yuv444,
        stride,
    };
    let mut yuv420 = results.yuv420.as_yuv_mut();
    let mut yuv444 = write_yuv444(&mut results.yuv444, stride);
    let done = if let Some(rects) = rects {
        [
            yuv420_to_bgra_rects(image.as_yuv(), &mut from_yuv420, size, rects, threads),
            yuv444_to_bgra_rects(read_yuv444(&planes, stride), &mut from_yuv444, size, rects, threads),
            bgra_to_yuv420_rects(src, &mut yuv420, size, rects, threads),
            bgra_to_yuv444_rects(src, &mut yuv444, size, rects, threads),
        ]
    } else {
        [
            yuv420_to_bgra(image.as_yuv(), &mut from_yuv420, size),
            yuv444_to_bgra(read_yuv444(&planes, stride), &mut from_yuv444, size),
            bgra_to_yuv420(src, &mut yuv420, size),
            bgra_to_yuv444(src, &mut yuv444, size),
        ]
    };
    assert_eq!(done, [Ok(()); 4]);

    let interleaved = image.interleave_chroma(1);
    let nv12 = Nv12 {
        y: image.as_yuv().y,
        uv: Plane {
            data: &interleaved,
            stride: image.strides[1] * 2 + 1,
        },
    };
    let mut from_nv12 = PlaneMut {
        data: &mut results.bgra_from_nv12,
        stride,
    };
    let whole = [Rect::whole(size)];
    nv12_to_bgra_rects(nv12, &mut from_nv12, size, rects.unwrap_or(&whole), threads).expect("valid planes");
    assert!(
        results.bgra_from_nv12 == results.bgra_from_yuv420,
        "{size:?}, {rects:?}"
    );
    results
}

/// Checks that a plane has the whole image in this rectangle, and nothing else.
fn check(actual: &[u8], whole: &[u8], stride: usize, sample_len: usize, rect: Rect) {
    for (i, (actual, expected)) in actual.iter().zip(whole).enumerate() {
        let (x, y) = (i % stride / sample_len, i / stride);
        let is_inside = (rect.x..rect.x + rect.width).contains(&x) && (rect.y..rect.y + rect.height).contains(&y);
        assert_eq!(*actual, if is_inside { *expected } else { FILL }, "{rect:?}, {x}, {y}");
    }
}

#[test]
fn only_the_rectangle_changes() {
    for size in [Size { width: 53, height: 41 }, Size { width: 2, height: 3 }] {
        let stride = size.width * 4 + PADDING;
        let whole = convert(size, None, Threads::NONE);
        let edges = |end: usize| {
            let all = [0, 1, 2, 17]
                .into_iter()
                .flat_map(|x| [1, 2, 3, 9, 32, 33].map(|len| (x, len)));
            all.filter(move |(x, len)| x + len <= end).chain([(0, end)])
        };
        for (x, width) in edges(size.width) {
            for (y, height) in edges(size.height) {
                let rect = Rect { x, y, width, height };
                let part = convert(size, Some(&[rect]), Threads::NONE);
                check(&part.bgra_from_yuv420, &whole.bgra_from_yuv420, stride, 4, rect);
                check(&part.bgra_from_yuv444, &whole.bgra_from_yuv444, stride, 4, rect);
                for (part, whole) in part.yuv444.iter().zip(&whole.yuv444) {
                    check(part, whole, stride, 1, rect);
                }

                let blocks = Rect {
                    x: x / 2,
                    y: y / 2,
                    width: (x + width).div_ceil(2) - x / 2,
                    height: (y + height).div_ceil(2) - y / 2,
                };
                let grown = Rect {
                    x: blocks.x * 2,
                    y: blocks.y * 2,
                    width: (blocks.width * 2).min(size.width - blocks.x * 2),
                    height: (blocks.height * 2).min(size.height - blocks.y * 2),
                };
                let (part, whole) = (&part.yuv420, &whole.yuv420);
                for (i, rect) in [grown, blocks, blocks].into_iter().enumerate() {
                    check(&part.planes[i], &whole.planes[i], part.strides[i], 1, rect);
                }
            }
        }
    }
}

#[test]
fn many_rectangles_make_the_whole_image() {
    let size = Size {
        width: 603,
        height: 411,
    };
    let mut rects = vec![Rect::default()];
    for y in (0..size.height).step_by(19) {
        for x in (0..size.width).step_by(45) {
            // Each one also has a part of the next ones.
            rects.push(Rect {
                x,
                y,
                width: 50.min(size.width - x),
                height: 23.min(size.height - y),
            });
        }
    }
    let whole = convert(size, None, Threads::NONE);
    assert!(convert(size, Some(&rects), Threads::NONE) == whole);

    let calls = AtomicUsize::new(0);
    let run = |work: &(dyn Fn() + Sync)| {
        calls.fetch_add(1, Ordering::Relaxed);
        thread::scope(|scope| {
            scope.spawn(work);
            scope.spawn(work);
        });
    };
    assert!(convert(size, Some(&rects), Threads::new(&run)) == whole);
    assert_eq!(calls.load(Ordering::Relaxed), 5);

    // It is not worth it for a small part.
    convert(size, Some(&rects[..5]), Threads::new(&run));
    assert_eq!(calls.into_inner(), 5);
}

#[test]
fn rectangles_must_be_inside() {
    let size = Size { width: 8, height: 6 };
    let bgra = noise(1, 32 * 6);
    let src = Plane {
        data: &bgra,
        stride: 32,
    };
    let good = Rect::whole(size);
    let bad = [
        Rect { x: 1, ..good },
        Rect { y: 1, ..good },
        Rect {
            y: usize::MAX,
            height: 2,
            ..good
        },
        Rect {
            x: 9,
            y: 0,
            width: 0,
            height: 0,
        },
    ];
    for rect in bad {
        let mut image = Image::new(size, 0, FILL);
        let result = bgra_to_yuv420_rects(src, &mut image.as_yuv_mut(), size, &[good, rect], Threads::NONE);
        assert_eq!(result, Err(ConvertError::RectOutOfBounds { rect, size }));
        assert_eq!(image, Image::new(size, 0, FILL));
    }
}
