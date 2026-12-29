//! Large images, which several threads convert and which are not written through the caches.
//!
//! The expected result comes from the same functions, called for two rows at a time, which is always the simple way.

#![allow(unused_crate_dependencies)] // The library's dependencies are visible here too.

mod support;

use support::{call_compare, call_join, call_split, Direction, Layout, Memory, Noise, Place, RUST};
use xpp_ffi::{XppRect, XPP_SUCCESS};

/// More pixels than any limit, with sizes that are not multiples of anything.
const WIDTH: usize = 3851;
const HEIGHT: usize = 2163;

/// Places where the images overlap, or not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Case {
    Separate,
    /// The rows go up in memory, with something between them.
    Up,
    /// The rows of the second and third planes alternate.
    Alternate,
    /// The second and third planes are the same.
    Same,
    /// The rows of the destination are longer than its step.
    Short,
}

const CASES: [Case; 5] = [Case::Separate, Case::Up, Case::Alternate, Case::Same, Case::Short];

fn image(layout: &mut Layout, row_len: usize, height: usize, case: Case) -> Place {
    match case {
        Case::Up => layout.place(row_len, height, 6, Direction::Up),
        _ => layout.place(row_len, height, 0, Direction::Down),
    }
}

/// Places three planes, whose samples have a size in bytes. The last two are divided by `divisor`.
fn planes(layout: &mut Layout, sample: usize, divisor: usize, case: Case) -> [Place; 3] {
    let row_len = WIDTH / divisor * sample;
    let height = HEIGHT / divisor;
    let first = image(layout, WIDTH * sample, HEIGHT, case);
    let second = match case {
        Case::Alternate => layout.place(row_len, height, row_len, Direction::Down),
        _ => image(layout, row_len, height, case),
    };
    let third = match case {
        Case::Alternate => Place {
            start: second.start + row_len,
            ..second
        },
        Case::Same => second,
        _ => image(layout, row_len, height, case),
    };
    [first, second, third]
}

fn shorten(place: &mut Place, case: Case) {
    if case == Case::Short {
        place.step -= 10;
    }
}

/// Moves an image down by some rows.
fn from_row(place: Place, y: usize) -> Place {
    Place {
        start: place.row(y),
        ..place
    }
}

/// Runs `call` with the first row and the height, once for the whole image, then for each pair of rows.
fn check(name: &str, case: Case, layout: &Layout, call: impl Fn(&mut Memory, usize, usize)) {
    let memory = Memory::noise(&mut Noise::new(1), layout.len());
    let (mut actual, mut expected) = (memory.clone(), memory);
    call(&mut actual, 0, HEIGHT);
    for y in (0..HEIGHT).step_by(2) {
        call(&mut expected, y, 2.min(HEIGHT - y));
    }
    assert!(actual == expected, "{name}, {case:?}");
}

fn size(height: usize) -> (u32, u32) {
    let small = |value: usize| u32::try_from(value).expect("small image");
    (small(WIDTH), small(height))
}

#[test]
fn copy() {
    for case in CASES {
        let mut layout = Layout::new();
        let src = image(&mut layout, WIDTH * 4, HEIGHT, case);
        let mut dst = image(&mut layout, WIDTH * 4, HEIGHT, case);
        shorten(&mut dst, case);
        if case == Case::Same {
            // Rows that are read after they were written, because the copy goes down.
            dst = from_row(src, 5);
        }
        check("copy", case, &layout, |memory, y, height| {
            let (from, to) = (memory.at(src.row(y)), memory.at(dst.row(y)));
            let int = |value: usize| i32::try_from(value).expect("small image");
            // SAFETY: Both images are inside of the memory.
            let status = unsafe { (RUST.copy)(to, dst.step, 0, 0, int(WIDTH), int(height), from, src.step, 0, 0) };
            assert_eq!(status, XPP_SUCCESS);
        });
    }
}

#[test]
fn bgra_to_ycocg() {
    for case in CASES {
        let mut layout = Layout::new();
        let src = image(&mut layout, WIDTH * 4, HEIGHT, case);
        let mut dst = planes(&mut layout, 2, 1, case);
        shorten(&mut dst[1], case);
        check("BGRA to YCoCg", case, &layout, |memory, y, height| {
            let dst = dst.map(|plane| from_row(plane, y));
            let status = call_split(RUST.bgra_to_ycocg, memory, from_row(src, y), dst, size(height));
            assert_eq!(status, XPP_SUCCESS);
        });
    }
}

#[test]
fn ycocg_to_bgra() {
    for case in CASES {
        let mut layout = Layout::new();
        let src = planes(&mut layout, 2, 1, case);
        let mut dst = image(&mut layout, WIDTH * 4, HEIGHT, case);
        shorten(&mut dst, case);
        check("YCoCg to BGRA", case, &layout, |memory, y, height| {
            let src = src.map(|plane| from_row(plane, y));
            let status = call_join(RUST.ycocg_to_bgra, memory, src, from_row(dst, y), size(height));
            assert_eq!(status, XPP_SUCCESS);
        });
    }
}

/// Rows `y` and `y + 1` of an image share row `y / 2` of the last two planes, which the last row of an odd height does not have.
fn from_row_420([luma, co, cg]: [Place; 3], y: usize) -> [Place; 3] {
    let chroma_y = (y / 2).min(HEIGHT / 2 - 1);
    [from_row(luma, y), from_row(co, chroma_y), from_row(cg, chroma_y)]
}

#[test]
fn bgra_to_ycocg420() {
    for case in CASES {
        let mut layout = Layout::new();
        let src = image(&mut layout, WIDTH * 4, HEIGHT, case);
        let mut dst = planes(&mut layout, 1, 2, case);
        shorten(&mut dst[1], case);
        check("BGRA to YCoCg 4:2:0", case, &layout, |memory, y, height| {
            let dst = from_row_420(dst, y);
            let status = call_split(RUST.bgra_to_ycocg420, memory, from_row(src, y), dst, size(height));
            assert_eq!(status, XPP_SUCCESS);
        });
    }
}

#[test]
fn ycocg420_to_bgra() {
    for case in CASES {
        let mut layout = Layout::new();
        let src = planes(&mut layout, 1, 2, case);
        let mut dst = image(&mut layout, WIDTH * 4, HEIGHT, case);
        shorten(&mut dst, case);
        check("YCoCg 4:2:0 to BGRA", case, &layout, |memory, y, height| {
            let src = from_row_420(src, y);
            let status = call_join(RUST.ycocg420_to_bgra, memory, src, from_row(dst, y), size(height));
            assert_eq!(status, XPP_SUCCESS);
        });
    }
}

/// Several threads compare the images. The rectangle must be the one of the tiles that contain all the changes.
#[test]
fn compare() {
    let noise = &mut Noise::new(1);
    let mut layout = Layout::new();
    let images = [(); 2].map(|()| layout.place(WIDTH * 4, HEIGHT, 0, Direction::Down));
    let mut memory = Memory::noise(noise, layout.len());
    for index in 0..WIDTH * 4 * HEIGHT {
        memory.set_byte(images[1].start + index, memory.byte(images[0].start + index));
    }
    let size = (WIDTH.try_into().expect("small"), HEIGHT.try_into().expect("small"));
    let edge = |value: usize| i16::try_from(value).expect("small image");
    let mut check = |changes: &[(usize, usize)]| {
        let mut expected = XppRect::default();
        for (index, (x, y)) in changes.iter().enumerate() {
            let place = images[0].row(*y) + x * 4 + index % 4;
            memory.set_byte(images[1].row(*y) + x * 4 + index % 4, !memory.byte(place));
            let tile = XppRect {
                left: edge(x / 16 * 16),
                top: edge(y / 16 * 16),
                right: edge((x / 16 * 16 + 16).min(WIDTH)),
                bottom: edge((y / 16 * 16 + 16).min(HEIGHT)),
            };
            expected = if index == 0 {
                tile
            } else {
                XppRect {
                    left: expected.left.min(tile.left),
                    top: expected.top.min(tile.top),
                    right: expected.right.max(tile.right),
                    bottom: expected.bottom.max(tile.bottom),
                }
            };
        }
        let result = call_compare(RUST.compare32, &mut memory, images, size);
        assert_eq!(result, (i32::from(!changes.is_empty()), expected), "{changes:?}");
        for (index, (x, y)) in changes.iter().enumerate() {
            let offset = x * 4 + index % 4;
            memory.set_byte(images[1].row(*y) + offset, memory.byte(images[0].row(*y) + offset));
        }
    };
    let (right, bottom) = (WIDTH - 1, HEIGHT - 1);
    check(&[]);
    for corner in [(0, 0), (right, 0), (0, bottom), (right, bottom)] {
        check(&[corner]);
    }
    check(&[(0, 0), (right, bottom)]);
    check(&[(right, 0), (0, bottom)]);
    // The top and the bottom do not have all the columns, but the middle does.
    check(&[(100, 3), (120, bottom), (0, 1000), (right, 1100)]);
    for count in (1..4).cycle().take(40) {
        let changes: Vec<_> = (0..count).map(|_| (noise.below(WIDTH), noise.below(HEIGHT))).collect();
        check(&changes);
    }
}
