//! Checks what the C functions do with special arguments, and where they differ from the C library.

#![allow(unused_crate_dependencies)] // The library's dependencies are visible here too.
#![allow(clippy::multiple_unsafe_ops_per_block)] // One comment covers all the calls of a check.

mod support;

use core::ptr;

use support::{
    call_compare, call_join, call_packed, call_split, Direction, Layout, Memory, Noise, PackedFn, Place, RUST,
};
use xpp_ffi::*;

const SPLIT_BYTES: [SplitFn<u8>; 3] = [
    Xpp_RGBToYCbCr420_8u_P3AC4R,
    Xpp_RGBToYCoCgR420_8u_P3AC4R,
    Xpp_RGBToYCbCr444_8u_P3AC4R,
];
const SPLIT_WORDS: [SplitFn<i16>; 2] = [Xpp_RGBToA710_16s_P3AC4R, Xpp_RGBToYCoCgR_16s_P3AC4R];
const JOIN_BYTES: [JoinFn<u8>; 3] = [
    Xpp_YCbCr420ToRGB_8u_P3AC4R,
    Xpp_YCoCgR420ToRGB_8u_P3AC4R,
    Xpp_YCbCr444ToRGB_8u_P3AC4R,
];
const JOIN_WORDS: [JoinFn<i16>; 2] = [Xpp_A710ToRGB_16s_P3AC4R, Xpp_YCoCgRToRGB_16s_P3AC4R];
const ALPHA: [PackedFn; 2] = [Xpp_MultiplyAlpha, Xpp_UnmultiplyAlpha];
const COMPARE: [CompareFn; 2] = [Xpp_Compare32, Xpp_Compare8];

const EMPTY: XppRect = XppRect {
    left: 0,
    top: 0,
    right: 0,
    bottom: 0,
};

/// Calls all the functions that convert images, with the same addresses, step and size for all images.
fn convert_all(address: *mut i16, step: u32, width: u32, height: u32) -> Vec<XppStatus> {
    let bytes = address.cast::<u8>();
    let (words, steps) = ([address; 3], [step; 3]);
    let words = words.as_ptr();
    let mut results = Vec::new();
    // SAFETY: The callers only give arguments that must be refused, or empty images.
    unsafe {
        results.extend(ALPHA.map(|function| function(bytes, step, bytes, step, width, height)));
        results.extend(SPLIT_BYTES.map(|function| function(bytes, step, words.cast(), steps.as_ptr(), width, height)));
        results.extend(SPLIT_WORDS.map(|function| function(bytes, step, words, steps.as_ptr(), width, height)));
        results.extend(JOIN_BYTES.map(|function| function(words.cast(), steps.as_ptr(), bytes, step, width, height)));
        results.extend(JOIN_WORDS.map(|function| function(words.cast(), steps.as_ptr(), bytes, step, width, height)));
    }
    results
}

#[test]
fn null_images_are_refused() {
    assert_eq!(convert_all(ptr::null_mut(), 64, 2, 2), [XPP_FAILURE; 12]);
}

#[test]
fn null_arrays_are_refused() {
    let mut memory = Memory::noise(&mut Noise::new(1), 64);
    let bytes = memory.at(0);
    let (planes, steps) = ([bytes; 3], [8; 3]);
    // SAFETY: The null pointers must be refused before anything is used.
    unsafe {
        for function in SPLIT_BYTES {
            assert_eq!(function(bytes, 8, ptr::null(), steps.as_ptr(), 2, 2), XPP_FAILURE);
            assert_eq!(function(bytes, 8, planes.as_ptr(), ptr::null(), 2, 2), XPP_FAILURE);
        }
        for function in JOIN_WORDS {
            assert_eq!(function(ptr::null(), steps.as_ptr(), bytes, 8, 2, 2), XPP_FAILURE);
            let planes = planes.as_ptr().cast();
            assert_eq!(function(planes, ptr::null(), bytes, 8, 2, 2), XPP_FAILURE);
        }
    }
}

/// One null plane among three is enough, and nothing is written.
#[test]
fn a_null_plane_is_refused() {
    let mut memory = Memory::noise(&mut Noise::new(1), 256);
    let before = memory.clone();
    for null in 0..3 {
        let mut planes = [memory.at(64), memory.at(96), memory.at(128)];
        planes[null] = ptr::null_mut();
        let (bgra, steps) = (memory.at(0), [8; 3]);
        // SAFETY: The images are inside of the memory, apart from the one that must be refused.
        unsafe {
            for function in SPLIT_BYTES {
                assert_eq!(function(bgra, 8, planes.as_ptr(), steps.as_ptr(), 2, 2), XPP_FAILURE);
            }
            for function in SPLIT_WORDS {
                let planes = planes.as_ptr().cast();
                assert_eq!(function(bgra, 8, planes, steps.as_ptr(), 2, 2), XPP_FAILURE);
            }
            for function in JOIN_BYTES {
                let planes = planes.as_ptr().cast();
                assert_eq!(function(planes, steps.as_ptr(), bgra, 8, 2, 2), XPP_FAILURE);
            }
        }
    }
    assert_eq!(memory, before);
}

/// The addresses do not matter for an empty image.
#[test]
fn empty_images_are_accepted() {
    for (width, height) in [(0, 0), (0, 5), (5, 0)] {
        assert_eq!(convert_all(ptr::null_mut(), 0, width, height), [XPP_SUCCESS; 12]);
    }
    let null = ptr::null_mut::<u8>();
    for (width, height) in [(0, 0), (0, 5), (5, 0), (-1, 5), (5, -1), (i32::MIN, i32::MIN)] {
        // SAFETY: Nothing is copied for these sizes.
        unsafe {
            assert_eq!(Xpp_Copy(null, 0, 0, 0, width, height, null, 0, 0, 0), XPP_SUCCESS);
            assert_eq!(Xpp_Move(null, 0, 0, 0, width, height, 0, 0), XPP_SUCCESS);
        }
        for function in COMPARE {
            let mut rect = XppRect { left: 1, ..EMPTY };
            // SAFETY: The rectangle is writable, and nothing is read for these sizes.
            let status = unsafe { function(null, 0, null, 0, width, height, &mut rect) };
            assert_eq!((status, rect), (0, EMPTY));
        }
    }
    // SAFETY: There is no value.
    unsafe {
        assert_eq!(Xpp_MulC_16s_I(3, ptr::null_mut(), 0), XPP_SUCCESS);
        assert_eq!(Xpp_DivC_16s_I(0, ptr::null_mut(), 0), XPP_SUCCESS);
    }
}

/// The largest images need more than the whole address space, so no address can be right.
#[test]
#[cfg(target_pointer_width = "64")]
fn impossible_sizes_are_refused() {
    let mut memory = Memory::noise(&mut Noise::new(1), 64);
    let address = memory.at(0).cast();
    // The largest step is 2^31, and there are less than 2^32 rows.
    for step in [0x8000_0000, 0x7FFF_FFFE] {
        assert_eq!(convert_all(address, step, u32::MAX, u32::MAX), [XPP_FAILURE; 12]);
    }
}

#[test]
fn odd_places_of_16_bit_planes_are_refused() {
    let mut memory = Memory::noise(&mut Noise::new(1), 256);
    let before = memory.clone();
    let bgra = Place { start: 0, step: 8 };
    let good = Place { start: 64, step: 4 };
    for bad in [Place { start: 65, step: 4 }, Place { start: 64, step: 5 }] {
        for planes in [[bad, good, good], [good, bad, good], [good, good, bad]] {
            for function in SPLIT_WORDS {
                let status = call_split(function, &mut memory, bgra, planes, (2, 2));
                assert_eq!(status, XPP_FAILURE, "{planes:?}");
            }
            for function in JOIN_WORDS {
                let status = call_join(function, &mut memory, planes, bgra, (2, 2));
                assert_eq!(status, XPP_FAILURE, "{planes:?}");
            }
        }
    }
    assert_eq!(memory, before);
}

/// The step is never used then.
#[test]
fn step_does_not_matter_for_a_single_row() {
    let before = Memory::noise(&mut Noise::new(1), 256);
    let bgra = Place { start: 0, step: 8 };
    let places = |step: i32| [64, 96, 128].map(|start| Place { start, step });
    for step in [5, -5, 0, i32::MIN, i32::MAX] {
        for function in SPLIT_WORDS {
            let (mut actual, mut expected) = (before.clone(), before.clone());
            let size = (2, 1);
            assert_eq!(call_split(function, &mut actual, bgra, places(step), size), XPP_SUCCESS);
            assert_eq!(call_split(function, &mut expected, bgra, places(4), size), XPP_SUCCESS);
            assert_eq!(actual, expected, "{step}");
        }
        for function in JOIN_WORDS {
            let (mut actual, mut expected) = (before.clone(), before.clone());
            let size = (2, 1);
            assert_eq!(call_join(function, &mut actual, places(step), bgra, size), XPP_SUCCESS);
            assert_eq!(call_join(function, &mut expected, places(4), bgra, size), XPP_SUCCESS);
            assert_eq!(actual, expected, "{step}");
        }
    }
}

#[test]
fn bad_values_are_refused() {
    let mut values = [100, -100, 7];
    let address = values.as_mut_ptr();
    // SAFETY: The arguments are the values, or must be refused.
    unsafe {
        for function in [RUST.mul_c, RUST.div_c] {
            assert_eq!(function(2, ptr::null_mut(), 3), XPP_FAILURE);
            assert_eq!(function(2, address, -1), XPP_FAILURE);
            assert_eq!(function(2, address.cast::<u8>().wrapping_add(1).cast(), 2), XPP_FAILURE);
        }
        assert_eq!(Xpp_DivC_16s_I(0, address, 3), XPP_FAILURE);
    }
    assert_eq!(values, [100, -100, 7]);
}

#[test]
fn bad_images_are_not_compared() {
    let mut memory = Memory::noise(&mut Noise::new(1), 64);
    let data = memory.at(0);
    for function in COMPARE {
        let mut rect = XppRect { left: 1, ..EMPTY };
        // SAFETY: The null pointers must be refused before anything is used.
        unsafe {
            assert_eq!(function(ptr::null(), 8, data, 8, 2, 2, &mut rect), XPP_FAILURE);
            assert_eq!(rect, EMPTY);
            assert_eq!(function(data, 8, ptr::null(), 8, 2, 2, &mut rect), XPP_FAILURE);
            assert_eq!(function(data, 8, data, 8, 2, 2, ptr::null_mut()), XPP_FAILURE);
        }
    }
}

/// Coordinates that are too large for an [`XppRect`] lose their highest bits, as in the C library.
#[test]
fn large_rectangles_are_cut() {
    let (width, rows) = (70_000, 1);
    let mut layout = Layout::new();
    let images = [(); 2].map(|()| layout.place(width, rows, 0, Direction::Down));
    let mut memory = Memory::noise(&mut Noise::new(1), layout.len());
    for x in 0..width {
        let value = memory.byte(images[0].start + x);
        memory.set_byte(images[1].start + x, value);
    }
    let last = images[1].start + 65_536 + 8;
    memory.set_byte(last, memory.byte(last) ^ 1);

    let (status, rect) = call_compare(Xpp_Compare8, &mut memory, images, (70_000, 1));
    let expected = XppRect {
        left: 8,
        top: 0,
        right: 12,
        bottom: 4,
    };
    assert_eq!((status, rect), (1, expected));
}

/// The SIMD version of the C library ignores the last columns of this width.
#[test]
fn all_columns_are_compared() {
    let images = [Place { start: 0, step: 92 }, Place { start: 92, step: 92 }];
    let mut memory = Memory::noise(&mut Noise::new(1), 184);
    memory.words().fill(0);
    memory.set_byte(92 + 22 * 4, 1);
    let expected = XppRect {
        left: 16,
        top: 0,
        right: 23,
        bottom: 1,
    };
    let result = call_compare(Xpp_Compare32, &mut memory, images, (23, 1));
    assert_eq!(result, (1, expected));
}

/// All lengths of short rows, and some around the length from which another function copies them, with all kinds of overlap.
#[test]
fn moves_of_all_widths() {
    const STEP: usize = 600 * 4;
    let mut memory = Memory::noise(&mut Noise::new(1), STEP * 8);
    let int = |value: usize| i32::try_from(value).expect("small image");
    for width in (1..=70).chain([127, 128, 129, 200, 500, 511, 512, 513]) {
        for (from, to) in [
            (0, 1),
            (1, 0),
            (0, 5),
            (5, 0),
            (3, 40),
            (40, 3),
            (0, 80),
            (80, 0),
            (9, 9),
        ] {
            for (from_y, to_y) in [(0, 2), (2, 0), (1, 1)] {
                let mut expected = memory.clone();
                for y in 0..5 {
                    for x in 0..width * 4 {
                        let value = memory.byte((from_y + y) * STEP + from * 4 + x);
                        expected.set_byte((to_y + y) * STEP + to * 4 + x, value);
                    }
                }
                let [step, from_x, from_y, to_x, to_y] = [STEP, from, from_y, to, to_y].map(int);
                // SAFETY: Both rectangles are inside of the memory.
                let status = unsafe { Xpp_Move(memory.at(0), step, to_x, to_y, int(width), 5, from_x, from_y) };
                assert_eq!(status, XPP_SUCCESS);
                assert!(
                    memory == expected,
                    "width {width} from {from}, {from_y} to {to}, {to_y}"
                );
            }
        }
    }
}

/// Moves as wide as the image, whose rows follow each other in memory, and moves that overlap in each row. There is another way to
/// copy them for each range of sizes.
#[test]
fn moves_of_many_bytes() {
    for (width, height) in [(16, 40), (100, 37), (640, 480), (900, 700), (1300, 1000), (3000, 2800)] {
        for extra in [0, 3] {
            let step = (width + extra) * 4;
            let source: Vec<u8> = (0..step * (height + 3) + 100)
                .map(|index: usize| (index * 7 % 251).to_le_bytes()[0])
                .collect();
            let int = |value: usize| i32::try_from(value).expect("small image");
            for (from, to) in [((0, 0), (0, 2)), ((0, 2), (0, 0)), ((0, 1), (3, 1)), ((3, 1), (0, 1))] {
                let offset = |(x, y): (usize, usize)| y * step + x * 4;
                let mut expected = source.clone();
                for y in 0..height {
                    let row = offset(from) + y * step;
                    expected[offset(to) + y * step..][..width * 4].copy_from_slice(&source[row..row + width * 4]);
                }
                let mut memory = source.clone();
                let [to_x, to_y, from_x, from_y] = [to.0, to.1, from.0, from.1].map(int);
                // SAFETY: Both rectangles are inside of the memory.
                let status = unsafe {
                    let data = memory.as_mut_ptr();
                    Xpp_Move(data, int(step), to_x, to_y, int(width), int(height), from_x, from_y)
                };
                assert_eq!(status, XPP_SUCCESS);
                assert!(memory == expected, "{width}x{height} + {extra} from {from:?} to {to:?}");
            }
        }
    }
}

/// The C library divides by zero, which stops the process.
#[test]
fn transparent_pixels_become_black() {
    let mut memory = Memory::noise(&mut Noise::new(1), 16);
    for (offset, value) in [10, 20, 30, 0, 10, 20, 30, 51].into_iter().enumerate() {
        memory.set_byte(offset, value);
    }
    let places = [Place { start: 0, step: 8 }, Place { start: 8, step: 8 }];
    assert_eq!(
        call_packed(Xpp_UnmultiplyAlpha, &mut memory, places, (2, 1)),
        XPP_SUCCESS
    );
    let result: Vec<u8> = (8..16).map(|offset| memory.byte(offset)).collect();
    assert_eq!(result, [0, 0, 0, 0, 50, 100, 150, 51]);
}

/// An image can be moved by a few pixels by the functions about alpha, one row after the other.
#[test]
fn alpha_of_overlapping_rows() {
    let mut memory = Memory::noise(&mut Noise::new(1), 64);
    for offset in 0..64 {
        let color = u8::try_from(offset).expect("small");
        memory.set_byte(offset, if offset % 4 == 3 { 255 } else { color });
    }
    for (from, to) in [(0, 4), (8, 4)] {
        let mut moved = memory.clone();
        let places = [Place { start: from, step: 0 }, Place { start: to, step: 0 }];
        assert_eq!(call_packed(Xpp_MultiplyAlpha, &mut moved, places, (6, 1)), XPP_SUCCESS);
        for offset in 0..24 {
            assert_eq!(moved.byte(to + offset), memory.byte(from + offset));
        }
    }
}

/// The same row can be copied to all the rows of an image, and a caller that only needs one plane can give the same memory
/// for the others.
#[test]
fn rows_can_be_shared() {
    let noise = &mut Noise::new(1);
    let mut memory = Memory::noise(noise, 256);
    let before = memory.clone();
    let (from, to) = (memory.at(0), memory.at(64));
    // SAFETY: Both rectangles are inside of the memory.
    let status = unsafe { Xpp_Copy(to, 16, 0, 0, 4, 3, from, 0, 0, 0) };
    assert_eq!(status, XPP_SUCCESS);
    for offset in 0..48 {
        assert_eq!(memory.byte(64 + offset), before.byte(offset % 16));
    }

    let image = Place { start: 0, step: 16 };
    let [luma, first, second] = [(64, 8), (128, 8), (192, 8)].map(|(start, step)| Place { start, step });
    for function in SPLIT_WORDS {
        let (mut shared, mut separate) = (before.clone(), before.clone());
        call_split(function, &mut shared, image, [luma, first, first], (4, 4));
        call_split(function, &mut separate, image, [luma, first, second], (4, 4));
        for offset in 0..32 {
            assert_eq!(shared.byte(64 + offset), separate.byte(64 + offset), "luma");
            assert_eq!(shared.byte(128 + offset), separate.byte(192 + offset), "last plane");
        }
    }
}

/// These sizes and directions are not compared with the C library.
#[test]
fn odd_sizes_and_all_directions() {
    let noise = &mut Noise::new(1);
    for (width, height) in [(1, 1), (5, 3), (33, 7), (34, 4)] {
        for direction in [Direction::Down, Direction::Up] {
            for (index, function) in JOIN_BYTES.into_iter().enumerate() {
                // YCoCg does not write the last column and row.
                let rounds_up = index != 1;
                let chroma = |size: usize| match index {
                    0 => size.div_ceil(2),
                    1 => size / 2,
                    _ => size,
                };
                let mut layout = Layout::new();
                let image = layout.place(width * 4, height, 3, direction);
                let planes = [
                    layout.place(width, height, 1, direction),
                    layout.place(chroma(width), chroma(height), 1, direction),
                    layout.place(chroma(width), chroma(height), 2, direction),
                ];
                let mut memory = Memory::noise(noise, layout.len());
                let before = memory.clone();
                let size = (
                    u32::try_from(width).expect("small"),
                    u32::try_from(height).expect("small"),
                );
                assert_eq!(call_join(function, &mut memory, planes, image, size), XPP_SUCCESS);

                let written = |size: usize| if rounds_up { size } else { size & !1 };
                let mut changes = vec![false; memory.len()];
                for y in 0..written(height) {
                    let row = image.row(y);
                    changes[row..row + written(width) * 4].fill(true);
                    for x in 0..written(width) {
                        assert_eq!(memory.byte(row + x * 4 + 3), 255);
                    }
                }
                for (offset, may_change) in changes.into_iter().enumerate() {
                    assert!(may_change || memory.byte(offset) == before.byte(offset), "{offset}");
                }
            }
        }
    }
}

#[test]
fn tables_have_the_functions_of_their_flags() {
    let names = |table: &XppPrimitives| {
        [
            table.Compare32.is_some(),
            table.Compare8.is_some(),
            table.Copy.is_some(),
            table.Move.is_some(),
            table.YCoCgRToRGB_16s_P3AC4R.is_some(),
            table.RGBToYCoCgR_16s_P3AC4R.is_some(),
            table.YCoCgR420ToRGB_8u_P3AC4R.is_some(),
            table.RGBToYCoCgR420_8u_P3AC4R.is_some(),
        ]
    };
    let (yes, no) = (true, false);
    let simd = [yes, yes, yes, yes, no, no, yes, yes];
    let halide = [no, no, yes, no, yes, yes, yes, yes];
    for (flags, expected) in [
        (0, None),
        (8, None),
        (XPP_PRIMITIVES_GENERIC, Some([yes; 8])),
        (XPP_PRIMITIVES_SIMD, Some(simd)),
        (XPP_PRIMITIVES_HALIDE, Some(halide)),
        (XPP_PRIMITIVES_SIMD | XPP_PRIMITIVES_HALIDE, Some([yes; 8])),
        (XPP_PRIMITIVES_ALL, Some([yes; 8])),
        (u32::MAX, Some([yes; 8])),
    ] {
        // Tables are cleared even if there is nothing to put in them.
        // SAFETY: The table is never read by Rust, and this test does not write to it.
        let mut table = unsafe { *XppPrimitives_Get() };
        // SAFETY: The table is writable.
        let result = unsafe { XppPrimitives_Init(&mut table, flags) };
        assert_eq!(result, expected.is_some(), "{flags}");
        assert_eq!(names(&table), expected.unwrap_or([no; 8]), "{flags}");
    }
    // SAFETY: Null pointers must be refused.
    assert!(!unsafe { XppPrimitives_Init(ptr::null_mut(), XPP_PRIMITIVES_ALL) });
    assert_eq!(XppPrimitives_Get(), XppPrimitives_Get());
}

/// The functions of the table are the exported ones, in the right fields.
#[test]
#[allow(clippy::fn_to_numeric_cast_any)] // `fn_addr_eq` needs Rust 1.85.
fn the_table_works() {
    // SAFETY: The table is valid, and nothing writes to it.
    let table = unsafe { &*XppPrimitives_Get() };
    let compare = table.Compare8.expect("a function");
    let copy = table.Copy.expect("a function");
    let mut memory = Memory::noise(&mut Noise::new(1), 64);
    let places = [Place { start: 0, step: 16 }, Place { start: 32, step: 16 }];
    assert_eq!(call_compare(compare, &mut memory, places, (16, 2)).0, 1);
    let (from, to) = (memory.at(0), memory.at(32));
    // SAFETY: Both images are inside of the memory.
    assert_eq!(unsafe { copy(to, 16, 0, 0, 4, 2, from, 16, 0, 0) }, XPP_SUCCESS);
    assert_eq!(call_compare(compare, &mut memory, places, (16, 2)), (0, EMPTY));
    assert!(table.Compare32.map(|function| function as *const ()) != Some(compare as *const ()));
    assert!(table
        .YCoCgRToRGB_16s_P3AC4R
        .is_some_and(|function| function as *const () == JOIN_WORDS[1] as *const ()));
    assert!(table
        .RGBToYCoCgR420_8u_P3AC4R
        .is_some_and(|function| function as *const () == SPLIT_BYTES[1] as *const ()));
}
