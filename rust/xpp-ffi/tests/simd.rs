//! Checks the SIMD level, which belongs to the whole process. So this file has a single test.

#![allow(unused_crate_dependencies)] // The library's dependencies are visible here too.

use core::ptr;

use xpp_ffi::*;

#[test]
fn level() {
    let detected = if cfg!(any(target_arch = "x86", target_arch = "x86_64")) {
        XPP_SIMD_SSE2
    } else {
        XPP_SIMD_NEON
    };
    assert_eq!(Xpp_SimdGet(), u32::MAX, "nothing was called yet");
    // SAFETY: The image is empty.
    unsafe { Xpp_MultiplyAlpha(ptr::null(), 0, ptr::null_mut(), 0, 0, 0) };
    assert_eq!(Xpp_SimdGet(), u32::MAX, "this function has a single version in C");
    // SAFETY: The rectangle is empty.
    unsafe { Xpp_Copy(ptr::null_mut(), 0, 0, 0, 0, 0, ptr::null(), 0, 0, 0) };
    assert_eq!(Xpp_SimdGet(), detected);

    assert_eq!(Xpp_SimdSet(7), 7);
    assert_eq!((Xpp_SimdGet(), Xpp_SimdInit()), (7, 7));
    assert_eq!(Xpp_SimdAuto(), detected);

    std::env::set_var("SIMD_FORCENONE", "1");
    assert_eq!(Xpp_SimdInit(), detected);
    assert_eq!(Xpp_SimdAuto(), XPP_SIMD_NONE);
    std::env::set_var("SIMD_FORCENONE", "0");
    assert_eq!(Xpp_SimdAuto(), detected);
}
