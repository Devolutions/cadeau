//! The C library, as functions with the same arguments as the Rust ones.

#![allow(clippy::too_many_arguments)] // The C signatures have that many.

use core::mem::{size_of, ManuallyDrop};
use std::env;
use std::path::PathBuf;

use libloading::Library;
use xmf_xpp::{Plane, PlaneMut, Rect, Size};

use super::{muts, refs, Checked};

/// Path of a DLL that exports the functions of `libxpp`, including the generic, SIMD and Halide ones.
pub(crate) const LIBRARY_VARIABLE: &str = "XPP_REFERENCE_LIBRARY";

type CompareFn = unsafe extern "C" fn(*const u8, i32, *const u8, i32, i32, i32, *mut [i16; 4]) -> i32;
type CopyFn = unsafe extern "C" fn(*mut u8, i32, i32, i32, i32, i32, *const u8, i32, i32, i32) -> i32;
type MoveFn = unsafe extern "C" fn(*mut u8, i32, i32, i32, i32, i32, i32, i32) -> i32;
type PackedFn = unsafe extern "C" fn(*const u8, u32, *mut u8, u32, u32, u32) -> i32;
type SplitFn<T> = unsafe extern "C" fn(*const u8, u32, *const *mut T, *const u32, u32, u32) -> i32;
type JoinFn<T> = unsafe extern "C" fn(*const *const T, *const u32, *mut u8, u32, u32, u32) -> i32;
type MathFn = unsafe extern "C" fn(i16, *mut i16, i32) -> i32;

/// The C library. Its functions get valid arguments only, as the tests also pass them to Rust, which checks them.
///
/// It stays loaded until the process ends: unloading the DLL while Halide has threads never returns.
pub(crate) struct Reference(ManuallyDrop<Library>);

impl Reference {
    /// Loads the DLL, or returns `None` when the variable is not set.
    ///
    /// Panics if the variable names a DLL that cannot be used, so that a typo does not skip tests.
    pub(crate) fn load() -> Option<Self> {
        let path = PathBuf::from(env::var_os(LIBRARY_VARIABLE)?);
        // SAFETY: The DLL is a build of this repository, and loading it has no preconditions.
        let library = unsafe { Library::new(&path) }.unwrap_or_else(|error| panic!("load {}: {error}", path.display()));
        Some(Self(ManuallyDrop::new(library)))
    }

    /// # Safety
    ///
    /// `F` must be the type of the function with this name.
    unsafe fn function<F: Copy>(&self, name: &str) -> F {
        // SAFETY: Same contract.
        *unsafe { self.0.get::<F>(name.as_bytes()) }.unwrap_or_else(|error| panic!("{name}: {error}"))
    }

    pub(crate) fn compare<'a>(
        &'a self,
        name: &str,
    ) -> impl Fn(Plane<'_, u8>, Plane<'_, u8>, Size) -> Checked<Option<Rect>> + 'a {
        // SAFETY: All comparisons have this signature.
        let function: CompareFn = unsafe { self.function(name) };
        move |first, second, size| {
            let mut rect = [0; 4];
            // SAFETY: See `Reference`.
            let status = unsafe {
                function(
                    pointer(first),
                    to_i32(first.stride),
                    pointer(second),
                    to_i32(second.stride),
                    to_i32(size.width),
                    to_i32(size.height),
                    &mut rect,
                )
            };
            let [left, top, right, bottom] = rect.map(|edge| usize::try_from(edge).expect("positive edge"));
            let rect = (status == 1).then(|| Rect {
                x: left,
                y: top,
                width: right - left,
                height: bottom - top,
            });
            Ok(rect)
        }
    }

    pub(crate) fn copy<'a>(
        &'a self,
        name: &str,
    ) -> impl Fn(Plane<'_, u8>, &mut PlaneMut<'_, u8>, Size) -> Checked + 'a {
        // SAFETY: All copies have this signature.
        let function: CopyFn = unsafe { self.function(name) };
        move |src, dst, size| {
            let (width, height) = (to_i32(size.width), to_i32(size.height));
            let (dst_step, src_step) = (to_i32(dst.stride), to_i32(src.stride));
            // SAFETY: See `Reference`.
            let status = unsafe {
                function(
                    pointer_mut(dst),
                    dst_step,
                    0,
                    0,
                    width,
                    height,
                    pointer(src),
                    src_step,
                    0,
                    0,
                )
            };
            succeed(status)
        }
    }

    pub(crate) fn move_rect<'a>(&'a self, name: &str) -> impl Fn(&mut [u8], isize, usize, usize, Size) -> Checked + 'a {
        // SAFETY: All moves have this signature.
        let function: MoveFn = unsafe { self.function(name) };
        move |data, stride, src_start, dst_start, size| {
            let step = usize::try_from(stride).expect("C ignores negative steps");
            let place = |start: usize| (to_i32(start % step / 4), to_i32(start / step));
            let ((src_x, src_y), (dst_x, dst_y)) = (place(src_start), place(dst_start));
            let (width, height) = (to_i32(size.width), to_i32(size.height));
            // SAFETY: See `Reference`.
            let status = unsafe {
                function(
                    data.as_mut_ptr(),
                    to_i32(step),
                    dst_x,
                    dst_y,
                    width,
                    height,
                    src_x,
                    src_y,
                )
            };
            succeed(status)
        }
    }

    pub(crate) fn packed<'a>(
        &'a self,
        name: &str,
    ) -> impl Fn(Plane<'_, u8>, &mut PlaneMut<'_, u8>, Size) -> Checked + 'a {
        // SAFETY: The conversions between two BGRA images have this signature.
        let function: PackedFn = unsafe { self.function(name) };
        move |src, dst, size| {
            let (width, height) = (to_u32(size.width), to_u32(size.height));
            let (src_step, dst_step) = (to_step(src.stride), to_step(dst.stride));
            // SAFETY: See `Reference`.
            let status = unsafe { function(pointer(src), src_step, pointer_mut(dst), dst_step, width, height) };
            succeed(status)
        }
    }

    pub(crate) fn split<'a, T: 'a>(
        &'a self,
        name: &str,
    ) -> impl Fn(Plane<'_, u8>, &mut [PlaneMut<'_, T>; 3], Size) -> Checked + 'a {
        // SAFETY: The conversions from BGRA to planes have this signature.
        let function: SplitFn<T> = unsafe { self.function(name) };
        move |src, dst, size| {
            let (width, height) = (to_u32(size.width), to_u32(size.height));
            let steps = refs(dst).map(|plane| to_plane_step::<T>(plane.stride));
            let pointers = muts(dst).map(pointer_mut);
            let src_step = to_step(src.stride);
            // SAFETY: See `Reference`.
            let status = unsafe { function(pointer(src), src_step, pointers.as_ptr(), steps.as_ptr(), width, height) };
            succeed(status)
        }
    }

    pub(crate) fn join<'a, T: 'a>(
        &'a self,
        name: &str,
    ) -> impl Fn([Plane<'_, T>; 3], &mut PlaneMut<'_, u8>, Size) -> Checked + 'a {
        // SAFETY: The conversions from planes to BGRA have this signature.
        let function: JoinFn<T> = unsafe { self.function(name) };
        move |src, dst, size| {
            let (width, height) = (to_u32(size.width), to_u32(size.height));
            let steps = refs(&src).map(|plane| to_plane_step::<T>(plane.stride));
            let pointers = refs(&src).map(|plane| pointer(Plane { ..*plane }));
            let dst_step = to_step(dst.stride);
            // SAFETY: See `Reference`.
            let status = unsafe {
                function(
                    pointers.as_ptr(),
                    steps.as_ptr(),
                    pointer_mut(dst),
                    dst_step,
                    width,
                    height,
                )
            };
            succeed(status)
        }
    }

    pub(crate) fn math<'a>(&'a self, name: &str) -> impl Fn(&mut [i16], i16) + 'a {
        // SAFETY: Both functions have this signature.
        let function: MathFn = unsafe { self.function(name) };
        move |values, factor| {
            // SAFETY: The length is the one of the slice.
            let status = unsafe { function(factor, values.as_mut_ptr(), to_i32(values.len())) };
            assert_eq!(status, 0);
        }
    }
}

fn succeed(status: i32) -> Checked {
    assert_eq!(status, 0, "the C function failed");
    Ok(())
}

fn pointer<T>(plane: Plane<'_, T>) -> *const T {
    plane.data.as_ptr().wrapping_add(plane.start)
}

fn pointer_mut<T>(plane: &mut PlaneMut<'_, T>) -> *mut T {
    plane.data.as_mut_ptr().wrapping_add(plane.start)
}

fn to_i32<T: TryInto<i32>>(value: T) -> i32 {
    value.try_into().ok().expect("test sizes fit in 32 bits")
}

fn to_u32(value: usize) -> u32 {
    value.try_into().expect("test sizes fit in 32 bits")
}

/// Unsigned steps hold negative ones too, as C converts them back.
fn to_step(stride: isize) -> u32 {
    u32::from_ne_bytes(to_i32(stride).to_ne_bytes())
}

fn to_plane_step<T>(stride: isize) -> u32 {
    let size = isize::try_from(size_of::<T>()).expect("small type");
    to_step(stride * size)
}
