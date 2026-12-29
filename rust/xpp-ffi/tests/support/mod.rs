//! Calls the C functions of this crate or of another library, on images inside a block of memory.

#![allow(dead_code)] // Each user needs only a part of this.

use core::mem::ManuallyDrop;
use core::ops::Range;
use std::env;
use std::path::PathBuf;

use libloading::Library;
use xpp_ffi::*;

/// Path of a DLL that exports the C functions of `libxpp`. `PORTING.md` of `xmf-xpp` tells how to build it.
pub(crate) const REFERENCE_VARIABLE: &str = "XPP_REFERENCE_LIBRARY";

pub(crate) type PackedFn = unsafe extern "C" fn(*const u8, u32, *mut u8, u32, u32, u32) -> XppStatus;
pub(crate) type MathFn = unsafe extern "C" fn(i16, *mut i16, i32) -> XppStatus;

/// All the functions of the headers that work on images or values.
#[derive(Clone, Copy)]
pub(crate) struct Functions {
    pub(crate) compare32: CompareFn,
    pub(crate) compare8: CompareFn,
    pub(crate) copy: CopyFn,
    pub(crate) move_rect: MoveFn,
    pub(crate) multiply_alpha: PackedFn,
    pub(crate) unmultiply_alpha: PackedFn,
    pub(crate) bgra_to_a710: SplitFn<i16>,
    pub(crate) a710_to_bgra: JoinFn<i16>,
    pub(crate) bgra_to_ycocg: SplitFn<i16>,
    pub(crate) ycocg_to_bgra: JoinFn<i16>,
    pub(crate) bgra_to_ycocg420: SplitFn<u8>,
    pub(crate) ycocg420_to_bgra: JoinFn<u8>,
    pub(crate) bgra_to_ycbcr420: SplitFn<u8>,
    pub(crate) ycbcr420_to_bgra: JoinFn<u8>,
    pub(crate) mul_c: MathFn,
    pub(crate) div_c: MathFn,
}

/// The functions of this crate.
pub(crate) const RUST: Functions = Functions {
    compare32: Xpp_Compare32,
    compare8: Xpp_Compare8,
    copy: Xpp_Copy,
    move_rect: Xpp_Move,
    multiply_alpha: Xpp_MultiplyAlpha,
    unmultiply_alpha: Xpp_UnmultiplyAlpha,
    bgra_to_a710: Xpp_RGBToA710_16s_P3AC4R,
    a710_to_bgra: Xpp_A710ToRGB_16s_P3AC4R,
    bgra_to_ycocg: Xpp_RGBToYCoCgR_16s_P3AC4R,
    ycocg_to_bgra: Xpp_YCoCgRToRGB_16s_P3AC4R,
    bgra_to_ycocg420: Xpp_RGBToYCoCgR420_8u_P3AC4R,
    ycocg420_to_bgra: Xpp_YCoCgR420ToRGB_8u_P3AC4R,
    bgra_to_ycbcr420: Xpp_RGBToYCbCr420_8u_P3AC4R,
    ycbcr420_to_bgra: Xpp_YCbCr420ToRGB_8u_P3AC4R,
    mul_c: Xpp_MulC_16s_I,
    div_c: Xpp_DivC_16s_I,
};

/// Loads the C functions of the reference library. Panics if it cannot be used.
pub(crate) fn reference() -> Functions {
    let path = env::var_os(REFERENCE_VARIABLE).unwrap_or_else(|| panic!("{REFERENCE_VARIABLE} is not set"));
    let path = PathBuf::from(path);
    // SAFETY: The library is a build of this repository, and loading it has no preconditions.
    let library = unsafe { Library::new(&path) }.unwrap_or_else(|error| panic!("load {}: {error}", path.display()));
    // Unloading the library while Halide has threads never returns.
    let library = ManuallyDrop::new(library);

    macro_rules! function {
        ($name:literal) => {
            // SAFETY: The type of the field is the one of the C declaration.
            *unsafe { library.get(concat!($name, "\0").as_bytes()) }.unwrap_or_else(|error| panic!("{error}"))
        };
    }
    Functions {
        compare32: function!("Xpp_Compare32"),
        compare8: function!("Xpp_Compare8"),
        copy: function!("Xpp_Copy"),
        move_rect: function!("Xpp_Move"),
        multiply_alpha: function!("Xpp_MultiplyAlpha"),
        unmultiply_alpha: function!("Xpp_UnmultiplyAlpha"),
        bgra_to_a710: function!("Xpp_RGBToA710_16s_P3AC4R"),
        a710_to_bgra: function!("Xpp_A710ToRGB_16s_P3AC4R"),
        bgra_to_ycocg: function!("Xpp_RGBToYCoCgR_16s_P3AC4R"),
        ycocg_to_bgra: function!("Xpp_YCoCgRToRGB_16s_P3AC4R"),
        bgra_to_ycocg420: function!("Xpp_RGBToYCoCgR420_8u_P3AC4R"),
        ycocg420_to_bgra: function!("Xpp_YCoCgR420ToRGB_8u_P3AC4R"),
        bgra_to_ycbcr420: function!("Xpp_RGBToYCbCr420_8u_P3AC4R"),
        ycbcr420_to_bgra: function!("Xpp_YCbCr420ToRGB_8u_P3AC4R"),
        mul_c: function!("Xpp_MulC_16s_I"),
        div_c: function!("Xpp_DivC_16s_I"),
    }
}

/// A repeatable source of noise (xorshift).
pub(crate) struct Noise(u32);

impl Noise {
    pub(crate) fn new(seed: u32) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9) | 1)
    }

    pub(crate) fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }

    pub(crate) fn below(&mut self, limit: usize) -> usize {
        usize::try_from(self.next()).expect("32 bits fit") % limit
    }

    pub(crate) fn pick<T: Copy>(&mut self, values: &[T]) -> T {
        values[self.below(values.len())]
    }
}

/// Memory aligned for 16-bit planes, that contains all the images of a call.
///
/// Comparing the whole of it after a call also shows what was written outside of the images.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Memory(Vec<i16>);

impl Memory {
    pub(crate) fn noise(noise: &mut Noise, len: usize) -> Self {
        let word = |bytes: [u8; 4]| i16::from_le_bytes([bytes[1], bytes[2]]);
        Self((0..len.div_ceil(2)).map(|_| word(noise.next().to_le_bytes())).collect())
    }

    pub(crate) fn len(&self) -> usize {
        self.0.len() * 2
    }

    /// The address of a byte.
    pub(crate) fn at(&mut self, offset: usize) -> *mut u8 {
        assert!(offset <= self.len(), "{offset} is outside of {}", self.len());
        self.0.as_mut_ptr().cast::<u8>().wrapping_add(offset)
    }

    pub(crate) fn byte(&self, offset: usize) -> u8 {
        self.0[offset / 2].to_le_bytes()[offset % 2]
    }

    pub(crate) fn set_byte(&mut self, offset: usize, value: u8) {
        let mut bytes = self.0[offset / 2].to_le_bytes();
        bytes[offset % 2] = value;
        self.0[offset / 2] = i16::from_le_bytes(bytes);
    }

    /// Reads some of the bytes, and their neighbours if the range is not even.
    pub(crate) fn sum(&self, range: &Range<usize>) -> i64 {
        let words = &self.0[range.start / 2..range.end.div_ceil(2)];
        words.iter().map(|word| i64::from(*word)).sum()
    }

    pub(crate) fn words(&mut self) -> &mut [i16] {
        &mut self.0
    }
}

/// Where the rows of an image are in a [`Memory`], in bytes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Place {
    /// Offset of the top row.
    pub(crate) start: usize,
    pub(crate) step: i32,
}

impl Place {
    pub(crate) fn unsigned_step(self) -> u32 {
        u32::from_ne_bytes(self.step.to_ne_bytes())
    }

    pub(crate) fn row(self, y: usize) -> usize {
        let distance = isize::try_from(self.step).expect("small step") * isize::try_from(y).expect("small image");
        self.start
            .checked_add_signed(distance)
            .expect("row inside of the memory")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
    Down,
    Up,
}

/// Gives a place to each image of a call, one after the other.
pub(crate) struct Layout {
    end: usize,
}

impl Layout {
    pub(crate) fn new() -> Self {
        Self { end: 32 }
    }

    /// Places an image. `padding` is what is between two rows, in bytes.
    pub(crate) fn place(&mut self, row_len: usize, rows: usize, padding: usize, direction: Direction) -> Place {
        let step = row_len + padding;
        let first = self.end;
        let last = first + step * rows.saturating_sub(1);
        self.end = (last + step).next_multiple_of(2) + 32;
        let step = i32::try_from(step).expect("small step");
        match direction {
            Direction::Down => Place { start: first, step },
            Direction::Up => Place {
                start: last,
                step: -step,
            },
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.end
    }
}

/// Calls a function that converts an image to another one.
pub(crate) fn call_packed(
    function: PackedFn,
    memory: &mut Memory,
    [src, dst]: [Place; 2],
    (width, height): (u32, u32),
) -> XppStatus {
    let (from, to) = (memory.at(src.start), memory.at(dst.start));
    // SAFETY: The caller places both images inside of the memory.
    unsafe { function(from, src.unsigned_step(), to, dst.unsigned_step(), width, height) }
}

/// Calls a function that converts BGRA to three planes.
pub(crate) fn call_split<T>(
    function: SplitFn<T>,
    memory: &mut Memory,
    src: Place,
    dst: [Place; 3],
    (width, height): (u32, u32),
) -> XppStatus {
    let from = memory.at(src.start);
    let to = dst.map(|place| memory.at(place.start).cast::<T>());
    let steps = dst.map(Place::unsigned_step);
    // SAFETY: The caller places the images inside of the memory.
    unsafe { function(from, src.unsigned_step(), to.as_ptr(), steps.as_ptr(), width, height) }
}

/// Calls a function that converts three planes to BGRA.
pub(crate) fn call_join<T>(
    function: JoinFn<T>,
    memory: &mut Memory,
    src: [Place; 3],
    dst: Place,
    (width, height): (u32, u32),
) -> XppStatus {
    let from = src.map(|place| memory.at(place.start).cast::<T>().cast_const());
    let steps = src.map(Place::unsigned_step);
    let to = memory.at(dst.start);
    // SAFETY: The caller places the images inside of the memory.
    unsafe { function(from.as_ptr(), steps.as_ptr(), to, dst.unsigned_step(), width, height) }
}

/// Calls a function that compares two images. Returns its status and its rectangle.
pub(crate) fn call_compare(
    function: CompareFn,
    memory: &mut Memory,
    [first, second]: [Place; 2],
    (width, height): (i32, i32),
) -> (XppStatus, XppRect) {
    let mut rect = XppRect {
        left: 1,
        top: 2,
        right: 3,
        bottom: 4,
    };
    let (data1, data2) = (memory.at(first.start), memory.at(second.start));
    // SAFETY: The caller places both images inside of the memory.
    let status = unsafe { function(data1, first.step, data2, second.step, width, height, &mut rect) };
    (status, rect)
}
