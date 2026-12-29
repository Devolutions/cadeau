//! Compares the functions of this crate with those of the C library, called with the same memory.
//!
//! These tests are ignored by default, because they need `XPP_REFERENCE_LIBRARY`. The cases where the C library stops the
//! process or gives something else on purpose are left out, with the reason. `PORTING.md` has the list.

#![allow(unused_crate_dependencies)] // The library's dependencies are visible here too.

mod support;

use core::mem::size_of;

use support::{
    call_compare, call_join, call_packed, call_split, reference, Direction, Functions, Layout, Memory, Noise, Place,
    RUST,
};
use xpp_ffi::{JoinFn, SplitFn, XppRect, XppStatus, XPP_SUCCESS};

const ROUNDS: usize = 3000;
const BOTH: [Direction; 2] = [Direction::Down, Direction::Up];

fn size(noise: &mut Noise) -> (usize, usize) {
    let width = if noise.below(4) == 0 {
        noise.below(700)
    } else {
        noise.below(70)
    };
    (width + 1, noise.below(20) + 1)
}

fn sizes((width, height): (usize, usize)) -> (u32, u32) {
    let small = |value: usize| u32::try_from(value).expect("small image");
    (small(width), small(height))
}

/// Runs both versions on copies of the memory, and compares all of it.
fn check(memory: &Memory, case: &str, call: impl Fn(&Functions, &mut Memory) -> (XppStatus, XppRect), c: &Functions) {
    let (mut actual, mut expected) = (memory.clone(), memory.clone());
    let actual_result = call(&RUST, &mut actual);
    let expected_result = call(c, &mut expected);
    assert_eq!(actual_result, expected_result, "{case}");
    assert!(actual == expected, "different bytes: {case}");
}

fn no_rect(status: XppStatus) -> (XppStatus, XppRect) {
    assert_eq!(status, XPP_SUCCESS);
    (status, XppRect::default())
}

/// The rectangles are separate, but can be side by side in the same image.
#[test]
#[ignore = "needs XPP_REFERENCE_LIBRARY"]
fn copy() {
    let c = reference();
    let noise = &mut Noise::new(1);
    for _ in 0..ROUNDS {
        let (width, height) = size(noise);
        let (src_x, src_y, dst_y) = (noise.below(9), noise.below(5), noise.below(5));
        // In an image that has room for both, one next to the other.
        let dst_x = src_x + width + noise.below(9);
        let mut layout = Layout::new();
        let row_len = (dst_x + width) * 4;
        // The Halide version rounds steps down to whole pixels.
        let image = layout.place(row_len, height + 5, noise.below(4) * 4, noise.pick(&BOTH));
        let other = layout.place(row_len, height + 5, noise.below(4) * 4, noise.pick(&BOTH));
        let dst = noise.pick(&[image, other]);
        let memory = Memory::noise(noise, layout.len());
        let int = |value: usize| i32::try_from(value).expect("small image");
        check(
            &memory,
            &format!("{width}x{height} from {src_x},{src_y} of {image:?} to {dst_x},{dst_y} of {dst:?}"),
            |functions, memory| {
                let (from, to) = (memory.at(image.start), memory.at(dst.start));
                let (width, height) = (int(width), int(height));
                // SAFETY: Both rectangles are inside of their images, which are inside of the memory.
                no_rect(unsafe {
                    (functions.copy)(
                        to,
                        dst.step,
                        int(dst_x),
                        int(dst_y),
                        width,
                        height,
                        from,
                        image.step,
                        int(src_x),
                        int(src_y),
                    )
                })
            },
            &c,
        );
    }
}

/// A negative step is replaced by the length of a row in both libraries, which then stay inside of the memory.
#[test]
#[ignore = "needs XPP_REFERENCE_LIBRARY"]
fn move_rect() {
    let c = reference();
    let noise = &mut Noise::new(2);
    for _ in 0..ROUNDS {
        let (width, height) = size(noise);
        let mut layout = Layout::new();
        // Without a margin, all the rows follow each other. There is always enough memory for the largest places below.
        let margin = noise.pick(&[0, 9]);
        let mut image = layout.place((width + margin) * 4, height + 13, noise.below(9), Direction::Down);
        if noise.below(4) == 0 {
            image.step = -image.step;
        }
        let places = [noise.below(9), noise.below(5), noise.below(9), noise.below(5)];
        let memory = Memory::noise(noise, layout.len());
        let int = |value: usize| i32::try_from(value).expect("small image");
        let [src_x, src_y, dst_x, dst_y] = places.map(int);
        check(
            &memory,
            &format!("{width}x{height} from {src_x},{src_y} to {dst_x},{dst_y} of {image:?}"),
            |functions, memory| {
                let data = memory.at(image.start);
                let (width, height) = (int(width), int(height));
                // SAFETY: Both rectangles are inside of the image, which is inside of the memory.
                no_rect(unsafe { (functions.move_rect)(data, image.step, dst_x, dst_y, width, height, src_x, src_y) })
            },
            &c,
        );
    }
}

/// The SIMD version of `Xpp_Compare32` ignores the last columns of some widths, which are left out.
#[test]
#[ignore = "needs XPP_REFERENCE_LIBRARY"]
fn compare() {
    let c = reference();
    let noise = &mut Noise::new(3);
    for round in 0..ROUNDS {
        let (mut width, height) = size(noise);
        let bytes_per_pixel = noise.pick(&[1, 4]);
        if bytes_per_pixel == 4 && width % 16 > 4 {
            width = width.next_multiple_of(4);
        }
        let row_len = width * bytes_per_pixel;
        let mut layout = Layout::new();
        let images = [(); 2].map(|()| layout.place(row_len, height, noise.below(9), noise.pick(&BOTH)));
        let mut memory = Memory::noise(noise, layout.len());
        for y in 0..height {
            for x in 0..row_len {
                let value = memory.byte(images[0].row(y) + x);
                memory.set_byte(images[1].row(y) + x, value);
            }
        }
        for _ in 0..round % 4 {
            let place = images[1].row(noise.below(height)) + noise.below(row_len);
            memory.set_byte(place, memory.byte(place) ^ 1);
        }
        let int = |value: usize| i32::try_from(value).expect("small image");
        check(
            &memory,
            &format!("{width}x{height}, {bytes_per_pixel} bytes per pixel, {images:?}"),
            |functions, memory| {
                let function = if bytes_per_pixel == 4 {
                    functions.compare32
                } else {
                    functions.compare8
                };
                call_compare(function, memory, images, (int(width), int(height)))
            },
            &c,
        );
    }
}

/// C divides by an alpha of 0, which stops the process.
#[test]
#[ignore = "needs XPP_REFERENCE_LIBRARY"]
fn alpha() {
    let c = reference();
    let noise = &mut Noise::new(4);
    for round in 0..ROUNDS {
        let (width, height) = size(noise);
        let mut layout = Layout::new();
        let src = layout.place(width * 4, height, noise.below(9), noise.pick(&BOTH));
        let dst = layout.place(width * 4, height, noise.below(9), noise.pick(&BOTH));
        // In place, or not.
        let places = noise.pick(&[[src, dst], [src, src]]);
        let mut memory = Memory::noise(noise, layout.len());
        for y in 0..height {
            for x in 0..width {
                let alpha = src.row(y) + x * 4 + 3;
                memory.set_byte(alpha, memory.byte(alpha).max(1));
            }
        }
        check(
            &memory,
            &format!("{width}x{height} {places:?}, round {round}"),
            |functions, memory| {
                let function = if round % 2 == 0 {
                    functions.multiply_alpha
                } else {
                    functions.unmultiply_alpha
                };
                no_rect(call_packed(function, memory, places, sizes((width, height))))
            },
            &c,
        );
    }
}

/// How the planes of a format are, and what the C functions do not support.
struct Format<T> {
    split: fn(&Functions) -> SplitFn<T>,
    join: fn(&Functions) -> JoinFn<T>,
    chroma: fn(usize) -> usize,
    /// Directions of the rows of the planes to join.
    join_from: &'static [Direction],
    /// Directions of the rows of the BGRA image to split.
    split_from: &'static [Direction],
    /// Directions of the rows of the planes that it is split to.
    split_to: &'static [Direction],
    /// Divides the sizes of the images to join.
    join_width: usize,
    join_height: usize,
    /// The largest value of the samples to join, in bits.
    bits: u32,
}

fn check_format<T>(seed: u32, format: &Format<T>) {
    let c = reference();
    let noise = &mut Noise::new(seed);
    let sample = size_of::<T>();
    for round in 0..ROUNDS {
        let joins = round % 2 == 0;
        let (mut width, mut height) = size(noise);
        if joins {
            width = width.next_multiple_of(format.join_width);
            height = height.next_multiple_of(format.join_height);
        }
        let (chroma_width, chroma_height) = ((format.chroma)(width), (format.chroma)(height));

        let mut layout = Layout::new();
        let (image_directions, plane_directions) = if joins {
            (&BOTH[..], format.join_from)
        } else {
            (format.split_from, format.split_to)
        };
        let image = layout.place(width * 4, height, noise.below(9), noise.pick(image_directions));
        let luma = layout.place(width * sample, height, noise.below(4) * 2, noise.pick(plane_directions));
        let direction = noise.pick(plane_directions);
        let row_len = chroma_width * sample;
        let (first, second) = if noise.below(2) == 0 {
            let first = layout.place(row_len, chroma_height, noise.below(4) * 2, direction);
            (
                first,
                layout.place(row_len, chroma_height, noise.below(4) * 2, direction),
            )
        } else {
            // The rows of the two planes alternate.
            let first = layout.place(row_len, chroma_height, row_len + 6, direction);
            let start = first.start + row_len + 2;
            (first, Place { start, ..first })
        };
        let planes = [luma, first, second];

        let mut memory = Memory::noise(noise, layout.len());
        if sample == 2 {
            for value in memory.words() {
                *value >>= 16 - format.bits;
            }
        }
        check(
            &memory,
            &format!("{width}x{height} {image:?} {planes:?}, joins: {joins}"),
            |functions, memory| {
                let size = sizes((width, height));
                no_rect(if joins {
                    call_join((format.join)(functions), memory, planes, image, size)
                } else {
                    call_split((format.split)(functions), memory, image, planes, size)
                })
            },
            &c,
        );
    }
}

#[test]
#[ignore = "needs XPP_REFERENCE_LIBRARY"]
fn a710() {
    check_format(
        5,
        &Format {
            split: |functions| functions.bgra_to_a710,
            join: |functions| functions.a710_to_bgra,
            chroma: |size| size,
            join_from: &BOTH,
            split_from: &BOTH,
            split_to: &BOTH,
            join_width: 1,
            join_height: 1,
            bits: 16,
        },
    );
}

/// The Halide versions stop the process for planes whose rows go up, and wrap around for values out of range.
#[test]
#[ignore = "needs XPP_REFERENCE_LIBRARY"]
fn ycocg() {
    check_format(
        6,
        &Format {
            split: |functions| functions.bgra_to_ycocg,
            join: |functions| functions.ycocg_to_bgra,
            chroma: |size| size,
            join_from: &BOTH[..1],
            split_from: &BOTH,
            split_to: &BOTH[..1],
            join_width: 1,
            join_height: 1,
            bits: 9,
        },
    );
}

/// The Halide version stops the process for odd sizes of planes to join.
#[test]
#[ignore = "needs XPP_REFERENCE_LIBRARY"]
fn ycocg420() {
    check_format(
        7,
        &Format {
            split: |functions| functions.bgra_to_ycocg420,
            join: |functions| functions.ycocg420_to_bgra,
            chroma: |size| size / 2,
            join_from: &BOTH,
            split_from: &BOTH,
            split_to: &BOTH,
            join_width: 2,
            join_height: 2,
            bits: 8,
        },
    );
}

/// Only even heights are compared from planes to BGRA, and negative steps only in this direction.
#[test]
#[ignore = "needs XPP_REFERENCE_LIBRARY"]
fn ycbcr420() {
    check_format(
        8,
        &Format {
            split: |functions| functions.bgra_to_ycbcr420,
            join: |functions| functions.ycbcr420_to_bgra,
            chroma: |size| size.div_ceil(2),
            join_from: &BOTH,
            split_from: &BOTH[..1],
            split_to: &BOTH[..1],
            join_width: 1,
            join_height: 2,
            bits: 8,
        },
    );
}

/// The functions that use several threads and uncached writes, at sizes below and above the limits. The addresses are not
/// multiples of 16.
#[test]
#[ignore = "needs XPP_REFERENCE_LIBRARY"]
fn large_images() {
    let c = reference();
    let noise = &mut Noise::new(9);
    for (width, height) in [(1278, 722), (1926, 1082), (2562, 1446), (3846, 2164)] {
        for padding in [0, 8] {
            let mut layout = Layout::new();
            let mut image = |row_len: usize, height: usize| layout.place(row_len, height, padding, Direction::Down);
            let bgra = [(); 2].map(|()| image(width * 4, height));
            let words = [(); 3].map(|()| image(width * 2, height));
            let bytes = [
                image(width, height),
                image(width / 2, height / 2),
                image(width / 2, height / 2),
            ];
            let size = sizes((width, height));
            let mut memory = Memory::noise(noise, layout.len());
            assert_eq!(
                call_split(RUST.bgra_to_ycocg, &mut memory, bgra[0], words, size),
                XPP_SUCCESS
            );

            let case = |name: &str| format!("{name}, {width}x{height}, padding {padding}");
            let copy = |functions: &Functions, memory: &mut Memory| {
                let (from, to) = (memory.at(bgra[0].start), memory.at(bgra[1].start));
                let int = |value: usize| i32::try_from(value).expect("small image");
                let (width, height) = (int(width), int(height));
                // SAFETY: Both images are inside of the memory.
                no_rect(unsafe { (functions.copy)(to, bgra[1].step, 0, 0, width, height, from, bgra[0].step, 0, 0) })
            };
            check(&memory, &case("copy"), copy, &c);
            let split = |functions: &Functions, memory: &mut Memory| {
                no_rect(call_split(functions.bgra_to_ycocg, memory, bgra[0], words, size))
            };
            check(&memory, &case("BGRA to YCoCg"), split, &c);
            let join = |functions: &Functions, memory: &mut Memory| {
                no_rect(call_join(functions.ycocg_to_bgra, memory, words, bgra[1], size))
            };
            check(&memory, &case("YCoCg to BGRA"), join, &c);
            let split = |functions: &Functions, memory: &mut Memory| {
                no_rect(call_split(functions.bgra_to_ycocg420, memory, bgra[0], bytes, size))
            };
            check(&memory, &case("BGRA to YCoCg 4:2:0"), split, &c);
            let join = |functions: &Functions, memory: &mut Memory| {
                no_rect(call_join(functions.ycocg420_to_bgra, memory, bytes, bgra[1], size))
            };
            check(&memory, &case("YCoCg 4:2:0 to BGRA"), join, &c);
        }
    }
}

/// All the functions about values, for all the values.
#[test]
#[ignore = "needs XPP_REFERENCE_LIBRARY"]
fn math() {
    let c = reference();
    let all: Vec<i16> = (i16::MIN..=i16::MAX).collect();
    let len = i32::try_from(all.len()).expect("small");
    for factor in [i16::MIN, -255, -2, -1, 1, 3, 100, i16::MAX] {
        for function in [|f: &Functions| f.mul_c, |f: &Functions| f.div_c] {
            let run = |functions: &Functions| {
                let mut values = all.clone();
                // SAFETY: The pointer and the length are those of the values.
                let status = unsafe { function(functions)(factor, values.as_mut_ptr(), len) };
                (status, values)
            };
            assert!(run(&RUST) == run(&c), "{factor}");
        }
    }
}
