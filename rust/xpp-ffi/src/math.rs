use core::num::NonZeroI16;
use core::slice;

use xpp_ffi_rows::{status, XppStatus};

/// Multiplies each value. Results that do not fit wrap around.
///
/// # Safety
///
/// `values` must be null or readable and writable for `len` values, and nothing else may use them meanwhile.
#[no_mangle]
pub unsafe extern "C" fn Xpp_MulC_16s_I(factor: i16, values: *mut i16, len: i32) -> XppStatus {
    status(|| {
        // SAFETY: Same contract.
        let values = unsafe { values_mut(values, len) }?;
        xmf_xpp::mul_c(values, factor);
        Some(())
    })
}

/// Divides each value, rounding toward zero. Fails if the divisor is 0.
///
/// # Safety
///
/// `values` must be null or readable and writable for `len` values, and nothing else may use them meanwhile.
#[no_mangle]
pub unsafe extern "C" fn Xpp_DivC_16s_I(divisor: i16, values: *mut i16, len: i32) -> XppStatus {
    status(|| {
        // SAFETY: Same contract.
        let values = unsafe { values_mut(values, len) }?;
        if !values.is_empty() {
            xmf_xpp::div_c(values, NonZeroI16::new(divisor)?);
        }
        Some(())
    })
}

/// # Safety
///
/// `values` must be null or readable and writable for `len` values during `'a`, and nothing else may use them meanwhile.
unsafe fn values_mut<'a>(values: *mut i16, len: i32) -> Option<&'a mut [i16]> {
    let len = usize::try_from(len).ok()?;
    if len == 0 {
        return Some(&mut []);
    }
    let is_aligned = values as usize % 2 == 0;
    let fits = isize::try_from(len.checked_mul(2)?).is_ok();
    if values.is_null() || !is_aligned || !fits {
        return None;
    }
    // SAFETY: The address and the length were checked, and the caller guarantees the rest.
    Some(unsafe { slice::from_raw_parts_mut(values, len) })
}
