//! Calls the color functions as C code does, and compares them with those of the library in `XMF_REFERENCE_LIBRARY`.
//!
//! The functions are those of the crate, or of the library in `XMF_LIBRARY`.

#![allow(unused_crate_dependencies)] // The library's dependencies are visible here too.

use core::ffi::c_int;
use core::mem::ManuallyDrop;
use std::env;
use std::ffi::OsString;

use libloading::Library;
use xmf_ffi::{Xpp_RGBToYCbCr420_8u_P3AC4R, Xpp_YCbCr420ToRGB_8u_P3AC4R};

type ToPlanes = unsafe extern "C" fn(*const u8, u32, *const *mut u8, *const u32, u32, u32) -> c_int;
type ToBgra = unsafe extern "C" fn(*const *const u8, *const u32, *mut u8, u32, u32, u32) -> c_int;

#[derive(Clone, Copy)]
struct Functions {
    to_planes: ToPlanes,
    to_bgra: ToBgra,
}

impl Functions {
    fn load(path: OsString) -> Self {
        // SAFETY: The library is a build of this repository, and loading it has no preconditions.
        let library = unsafe { Library::new(path) }.expect("load the library");
        // Its functions are used until the end of the process.
        let library = ManuallyDrop::new(library);
        // SAFETY: The type is the one of the C declaration.
        let to_planes = *unsafe { library.get(b"Xpp_RGBToYCbCr420_8u_P3AC4R\0") }.expect("find the function");
        // SAFETY: Same as above.
        let to_bgra = *unsafe { library.get(b"Xpp_YCbCr420ToRGB_8u_P3AC4R\0") }.expect("find the function");
        Self { to_planes, to_bgra }
    }

    fn tested() -> Self {
        let linked = Self {
            to_planes: Xpp_RGBToYCbCr420_8u_P3AC4R,
            to_bgra: Xpp_YCbCr420ToRGB_8u_P3AC4R,
        };
        env::var_os("XMF_LIBRARY").map_or(linked, Self::load)
    }

    fn reference() -> Self {
        Self::load(env::var_os("XMF_REFERENCE_LIBRARY").expect("XMF_REFERENCE_LIBRARY is not set"))
    }
}

/// An image in memory of its own, with unused bytes after each row.
#[derive(Debug, Clone, PartialEq)]
struct Image {
    data: Vec<u8>,
    step: usize,
    rows: usize,
    /// Whether the first row is the last one in memory.
    is_flipped: bool,
}

impl Image {
    fn noise(seed: usize, row_len: usize, rows: usize, padding: usize, is_flipped: bool) -> Self {
        let step = row_len + padding;
        let mut state = u32::try_from(seed).expect("small seed").wrapping_mul(0x9E37_79B9) | 1;
        let data = (0..step * rows)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state.to_le_bytes()[1]
            })
            .collect();
        Self {
            data,
            step,
            rows,
            is_flipped,
        }
    }

    /// Address of the first row, and step.
    fn arguments(&mut self) -> (*mut u8, u32) {
        let step = u32::try_from(self.step).expect("small image");
        if self.is_flipped {
            let last = self.step * (self.rows - 1);
            (self.data[last..].as_mut_ptr(), step.wrapping_neg())
        } else {
            (self.data.as_mut_ptr(), step)
        }
    }

    /// The same image with its first row at the start of the memory.
    fn unflipped(&self) -> Self {
        let data = if self.is_flipped {
            self.data.chunks(self.step).rev().flatten().copied().collect()
        } else {
            self.data.clone()
        };
        Self {
            data,
            is_flipped: false,
            ..*self
        }
    }
}

fn planes(seed: usize, (width, height): (usize, usize), padding: usize, are_flipped: [bool; 3]) -> [Image; 3] {
    let chroma = (width.div_ceil(2), height.div_ceil(2));
    let [y, u, v] = are_flipped;
    [
        Image::noise(seed, width, height, padding, y),
        Image::noise(seed + 1, chroma.0, chroma.1, padding, u),
        Image::noise(seed + 2, chroma.0, chroma.1, padding + 1, v),
    ]
}

fn sizes((width, height): (usize, usize)) -> (u32, u32) {
    let small = |value: usize| u32::try_from(value).expect("small image");
    (small(width), small(height))
}

/// Addresses and steps of three planes.
fn plane_arguments([y, u, v]: &mut [Image; 3]) -> ([*mut u8; 3], [u32; 3]) {
    let arguments = [y.arguments(), u.arguments(), v.arguments()];
    (arguments.map(|(data, _)| data), arguments.map(|(_, step)| step))
}

fn to_bgra(functions: Functions, planes: &mut [Image; 3], bgra: &mut Image, size: (usize, usize)) -> c_int {
    let (addresses, steps) = plane_arguments(planes);
    let addresses = addresses.map(<*mut u8>::cast_const);
    let (data, step) = bgra.arguments();
    let (width, height) = sizes(size);
    // SAFETY: The images have this size.
    unsafe { (functions.to_bgra)(addresses.as_ptr(), steps.as_ptr(), data, step, width, height) }
}

fn to_planes(functions: Functions, bgra: &mut Image, planes: &mut [Image; 3], size: (usize, usize)) -> c_int {
    let (data, step) = bgra.arguments();
    let (addresses, steps) = plane_arguments(planes);
    let (width, height) = sizes(size);
    // SAFETY: The images have this size.
    unsafe { (functions.to_planes)(data, step, addresses.as_ptr(), steps.as_ptr(), width, height) }
}

/// All the ways to flip three planes and a BGRA image.
fn flips() -> impl Iterator<Item = ([bool; 3], bool)> {
    (0..16).map(|bits| ([bits & 1 != 0, bits & 2 != 0, bits & 4 != 0], bits & 8 != 0))
}

/// The step is unsigned in the headers, but negative ones are for rows that go up in memory.
#[test]
fn rows_can_go_up_in_memory() {
    let tested = Functions::tested();
    for size in [(8, 8), (5, 3), (1, 1)] {
        for (planes_flipped, bgra_flipped) in flips() {
            let case = format!("{size:?}, {planes_flipped:?}, {bgra_flipped}");
            let mut source = planes(1, size, 3, planes_flipped);
            let mut plain_source = source.clone().map(|plane| plane.unflipped());
            let mut bgra = Image::noise(5, size.0 * 4, size.1, 3, bgra_flipped);
            let mut plain_bgra = bgra.unflipped();
            assert_eq!(to_bgra(tested, &mut source, &mut bgra, size), 0, "{case}");
            assert_eq!(to_bgra(tested, &mut plain_source, &mut plain_bgra, size), 0, "{case}");
            assert_eq!(bgra.unflipped(), plain_bgra, "{case}");

            let mut target = planes(9, size, 3, planes_flipped);
            let mut plain_target = target.clone().map(|plane| plane.unflipped());
            assert_eq!(to_planes(tested, &mut bgra, &mut target, size), 0, "{case}");
            assert_eq!(to_planes(tested, &mut plain_bgra, &mut plain_target, size), 0, "{case}");
            assert_eq!(target.map(|plane| plane.unflipped()), plain_target, "{case}");
        }
    }
}

/// All of the memory is compared, with the bytes between the rows. Only even heights are.
#[test]
#[ignore = "needs XMF_REFERENCE_LIBRARY, the path of an XMF library with the C functions"]
fn planes_to_bgra_like_c() {
    let (tested, reference) = (Functions::tested(), Functions::reference());
    for width in (1..=40).chain([63, 64, 65, 130]) {
        for height in [2, 4, 8] {
            for (planes_flipped, bgra_flipped) in flips() {
                let size = (width, height);
                let mut source = planes(width, size, 1, planes_flipped);
                let mut actual = Image::noise(5, (width + 1) * 4, height, 1, bgra_flipped);
                let mut expected = actual.clone();
                let status = to_bgra(tested, &mut source, &mut actual, size);
                assert_eq!(status, to_bgra(reference, &mut source, &mut expected, size));
                assert_eq!(status, 0);
                assert!(actual == expected, "{size:?}, {planes_flipped:?}, {bgra_flipped}");
            }
        }
    }
}

/// Only positive steps are compared in this direction.
#[test]
#[ignore = "needs XMF_REFERENCE_LIBRARY, the path of an XMF library with the C functions"]
fn bgra_to_planes_like_c() {
    let (tested, reference) = (Functions::tested(), Functions::reference());
    for width in (1..=40).chain([63, 64, 65, 130]) {
        for height in 1..=8 {
            let size = (width, height);
            let mut bgra = Image::noise(width, width * 4, height, 3, false);
            let mut actual = planes(9, size, 1, [false; 3]);
            let mut expected = actual.clone();
            let status = to_planes(tested, &mut bgra, &mut actual, size);
            assert_eq!(status, to_planes(reference, &mut bgra, &mut expected, size));
            assert_eq!(status, 0);
            assert!(actual == expected, "{size:?}");
        }
    }
}
