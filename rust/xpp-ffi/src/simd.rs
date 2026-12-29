use core::sync::atomic::{AtomicU32, Ordering};
use std::env;

/// `XPP_SIMD_NONE` in C.
pub const XPP_SIMD_NONE: u32 = 0;

/// `XPP_SIMD_SSE2` in C.
pub const XPP_SIMD_SSE2: u32 = 1;

/// `XPP_SIMD_NEON` in C.
pub const XPP_SIMD_NEON: u32 = 2;

/// What the processor has when nobody asked yet.
const UNKNOWN: u32 = u32::MAX;

/// Only remembered for the caller: it selects nothing, as in the C code.
static LEVEL: AtomicU32 = AtomicU32::new(UNKNOWN);

/// Detects the instructions of the processor, unless this was done before or [`Xpp_SimdSet`] was called.
#[no_mangle]
pub extern "C" fn Xpp_SimdInit() -> u32 {
    init()
}

/// Same as [`Xpp_SimdInit`], which the compiler does not inline.
#[inline]
pub(crate) fn init() -> u32 {
    let level = LEVEL.load(Ordering::Relaxed);
    if level != UNKNOWN {
        return level;
    }
    init_from_processor()
}

/// With `extern "C"`, the compiler knows that no panic comes from here. So the functions that call it have less to do.
#[cold]
#[inline(never)]
extern "C" fn init_from_processor() -> u32 {
    let level = detect();
    LEVEL.store(level, Ordering::Relaxed);
    level
}

/// Returns the current level, which is `0xFFFFFFFF` before the first call to one of the functions of [`XppPrimitives`].
///
/// [`XppPrimitives`]: crate::XppPrimitives
#[no_mangle]
pub extern "C" fn Xpp_SimdGet() -> u32 {
    LEVEL.load(Ordering::Relaxed)
}

/// Detects the instructions of the processor again.
#[no_mangle]
pub extern "C" fn Xpp_SimdAuto() -> u32 {
    LEVEL.store(UNKNOWN, Ordering::Relaxed);
    Xpp_SimdInit()
}

/// Changes the current level, and returns it.
#[no_mangle]
pub extern "C" fn Xpp_SimdSet(simd: u32) -> u32 {
    LEVEL.store(simd, Ordering::Relaxed);
    simd
}

fn detect() -> u32 {
    if env::var_os("SIMD_FORCENONE").is_some_and(|value| value == "1") {
        XPP_SIMD_NONE
    } else if cfg!(target_feature = "sse2") {
        XPP_SIMD_SSE2
    } else if cfg!(target_feature = "neon") {
        XPP_SIMD_NEON
    } else {
        XPP_SIMD_NONE
    }
}
