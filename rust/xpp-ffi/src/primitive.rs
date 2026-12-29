use core::cell::UnsafeCell;

use crate::{
    XppRect, XppStatus, Xpp_Compare32, Xpp_Compare8, Xpp_Copy, Xpp_Move, Xpp_RGBToYCoCgR420_8u_P3AC4R,
    Xpp_RGBToYCoCgR_16s_P3AC4R, Xpp_SimdInit, Xpp_YCoCgR420ToRGB_8u_P3AC4R, Xpp_YCoCgRToRGB_16s_P3AC4R,
};

/// `XPP_PRIMITIVES_GENERIC` in C.
pub const XPP_PRIMITIVES_GENERIC: u32 = 1;

/// `XPP_PRIMITIVES_SIMD` in C.
pub const XPP_PRIMITIVES_SIMD: u32 = 2;

/// `XPP_PRIMITIVES_HALIDE` in C.
pub const XPP_PRIMITIVES_HALIDE: u32 = 4;

/// `XPP_PRIMITIVES_ALL` in C.
pub const XPP_PRIMITIVES_ALL: u32 = 7;

/// `fnXpp_Compare32` and `fnXpp_Compare8` in C.
pub type CompareFn = unsafe extern "C" fn(*const u8, i32, *const u8, i32, i32, i32, *mut XppRect) -> XppStatus;

/// `fnXpp_Copy` in C.
pub type CopyFn = unsafe extern "C" fn(*mut u8, i32, i32, i32, i32, i32, *const u8, i32, i32, i32) -> XppStatus;

/// `fnXpp_Move` in C.
pub type MoveFn = unsafe extern "C" fn(*mut u8, i32, i32, i32, i32, i32, i32, i32) -> XppStatus;

/// The functions of C that convert three planes to BGRA.
pub type JoinFn<T> = unsafe extern "C" fn(*const *const T, *const u32, *mut u8, u32, u32, u32) -> XppStatus;

/// The functions of C that convert BGRA to three planes.
pub type SplitFn<T> = unsafe extern "C" fn(*const u8, u32, *const *mut T, *const u32, u32, u32) -> XppStatus;

/// `XppPrimitives` in C.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
#[allow(non_snake_case)] // The names of the C header.
#[allow(missing_docs)]
pub struct XppPrimitives {
    pub Compare32: Option<CompareFn>,
    pub Compare8: Option<CompareFn>,
    pub Copy: Option<CopyFn>,
    pub Move: Option<MoveFn>,
    pub YCoCgRToRGB_16s_P3AC4R: Option<JoinFn<i16>>,
    pub RGBToYCoCgR_16s_P3AC4R: Option<SplitFn<i16>>,
    pub YCoCgR420ToRGB_8u_P3AC4R: Option<JoinFn<u8>>,
    pub RGBToYCoCgR420_8u_P3AC4R: Option<SplitFn<u8>>,
}

const ALL: XppPrimitives = XppPrimitives {
    Compare32: Some(Xpp_Compare32),
    Compare8: Some(Xpp_Compare8),
    Copy: Some(Xpp_Copy),
    Move: Some(Xpp_Move),
    YCoCgRToRGB_16s_P3AC4R: Some(Xpp_YCoCgRToRGB_16s_P3AC4R),
    RGBToYCoCgR_16s_P3AC4R: Some(Xpp_RGBToYCoCgR_16s_P3AC4R),
    YCoCgR420ToRGB_8u_P3AC4R: Some(Xpp_YCoCgR420ToRGB_8u_P3AC4R),
    RGBToYCoCgR420_8u_P3AC4R: Some(Xpp_RGBToYCoCgR420_8u_P3AC4R),
};

/// The table that [`XppPrimitives_Get`] shows. C code gets a pointer that allows writing, so it is not a plain `static`.
struct SharedTable(UnsafeCell<XppPrimitives>);

// SAFETY: Rust code never reads nor writes the table after its creation. C code that writes to it must synchronize itself.
unsafe impl Sync for SharedTable {}

static TABLE: SharedTable = SharedTable(UnsafeCell::new(ALL));

/// Fills a table with the functions of some versions of the library. Returns whether there is one for these flags.
///
/// There is only one version now, so the flags select the functions that the C code had for them. The others are null: both
/// 16-bit YCoCg functions with `XPP_PRIMITIVES_SIMD`, and `Compare32`, `Compare8` and `Move` with `XPP_PRIMITIVES_HALIDE`.
///
/// # Safety
///
/// `primitives` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XppPrimitives_Init(primitives: *mut XppPrimitives, flags: u32) -> bool {
    if primitives.is_null() {
        return false;
    }
    Xpp_SimdInit();

    let has = |versions: u32| flags & versions != 0;
    let (compare, planes) = (
        has(XPP_PRIMITIVES_GENERIC | XPP_PRIMITIVES_SIMD),
        has(XPP_PRIMITIVES_GENERIC | XPP_PRIMITIVES_HALIDE),
    );
    let any = has(XPP_PRIMITIVES_ALL);
    let table = XppPrimitives {
        Compare32: ALL.Compare32.filter(|_| compare),
        Compare8: ALL.Compare8.filter(|_| compare),
        Copy: ALL.Copy.filter(|_| any),
        Move: ALL.Move.filter(|_| compare),
        YCoCgRToRGB_16s_P3AC4R: ALL.YCoCgRToRGB_16s_P3AC4R.filter(|_| planes),
        RGBToYCoCgR_16s_P3AC4R: ALL.RGBToYCoCgR_16s_P3AC4R.filter(|_| planes),
        YCoCgR420ToRGB_8u_P3AC4R: ALL.YCoCgR420ToRGB_8u_P3AC4R.filter(|_| any),
        RGBToYCoCgR420_8u_P3AC4R: ALL.RGBToYCoCgR420_8u_P3AC4R.filter(|_| any),
    };
    // SAFETY: It is not null, and the caller guarantees that it is writable.
    unsafe { primitives.write(table) };
    any
}

/// Returns a table with all the functions, which stays valid until the end of the process.
#[no_mangle]
pub extern "C" fn XppPrimitives_Get() -> *mut XppPrimitives {
    Xpp_SimdInit();
    TABLE.0.get()
}
