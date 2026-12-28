//! Compares all functions with the generic, SIMD and Halide versions of the C library.
//!
//! These tests are ignored by default, because they need `XPP_REFERENCE_LIBRARY`, the path of a DLL
//! that exports these functions. `PORTING.md` tells how to build it. Cases that a C version does not
//! support are left out, with the reason.

#![allow(unused_crate_dependencies)] // The library's dependencies are visible here too.

mod support;

use core::num::NonZeroI16;

use support::reference::{Reference, LIBRARY_VARIABLE};
use support::{
    cases, check_compare, check_join, check_move, check_packed, check_split, Case, Chroma, Direction, Noise,
};
use xmf_xpp::{Plane, Rect, Size};

fn reference() -> Reference {
    Reference::load().unwrap_or_else(|| panic!("{LIBRARY_VARIABLE} is not set to the path of the C library"))
}

fn is_empty(case: &Case) -> bool {
    case.size.width == 0 || case.size.height == 0
}

fn is_even(case: &Case) -> bool {
    case.size.width % 2 == 0 && case.size.height % 2 == 0
}

fn goes_down(case: &Case) -> bool {
    case.packed == Direction::Down && case.planes == Direction::Down
}

/// The generic and SIMD versions replace negative steps by the length of a row. The Halide version
/// rounds the steps down to whole pixels.
#[test]
#[ignore = "needs XPP_REFERENCE_LIBRARY"]
fn copy_matches_c() {
    let reference = reference();

    for name in ["Xpp_Copy_generic", "Xpp_Copy_simd"] {
        check_packed(
            cases().filter(goes_down),
            |_| {},
            xmf_xpp::copy_rect,
            reference.copy(name),
        );
    }
    for name in ["Xpp_Copy_halide", "Xpp_Copy"] {
        let cases = cases().filter(|case| !is_empty(case) && case.padding % 4 == 0);
        check_packed(cases, |_| {}, xmf_xpp::copy_rect, reference.copy(name));
    }
}

/// All versions replace negative steps by the length of a row.
#[test]
#[ignore = "needs XPP_REFERENCE_LIBRARY"]
fn move_matches_c() {
    let reference = reference();

    for name in ["Xpp_Move_generic", "Xpp_Move_simd", "Xpp_Move"] {
        check_move(&[Direction::Down], xmf_xpp::move_rect, reference.move_rect(name));
    }
}

/// The SIMD version ignores the last columns of some widths, see the next test.
#[test]
#[ignore = "needs XPP_REFERENCE_LIBRARY"]
fn compare_matches_c() {
    let reference = reference();

    check_compare(
        cases(),
        4,
        xmf_xpp::compare32,
        reference.compare("Xpp_Compare32_generic"),
    );
    for name in ["Xpp_Compare32_simd", "Xpp_Compare32"] {
        let cases = cases().filter(|case| case.size.width % 4 == 0 || case.size.width % 16 < 4);
        check_compare(cases, 4, xmf_xpp::compare32, reference.compare(name));
    }
    for name in ["Xpp_Compare8_generic", "Xpp_Compare8_simd", "Xpp_Compare8"] {
        check_compare(cases(), 1, xmf_xpp::compare8, reference.compare(name));
    }
}

/// Shows the bug of the SIMD version that is not kept in Rust.
#[test]
#[ignore = "needs XPP_REFERENCE_LIBRARY"]
fn compare32_sees_the_columns_that_c_ignores() {
    let reference = reference();

    let size = Size { width: 23, height: 1 };
    let first = [0; 23 * 4];
    let mut second = first;
    second[22 * 4] = 1;
    let (first, second) = (Plane::new(&first, 92), Plane::new(&second, 92));
    let changed = Rect {
        x: 16,
        y: 0,
        width: 7,
        height: 1,
    };

    assert_eq!(xmf_xpp::compare32(first, second, size), Ok(Some(changed)));
    assert_eq!(
        reference.compare("Xpp_Compare32_generic")(first, second, size),
        Ok(Some(changed))
    );
    assert_eq!(reference.compare("Xpp_Compare32")(first, second, size), Ok(None));
}

/// C divides by an alpha of 0, which stops the process.
#[test]
#[ignore = "needs XPP_REFERENCE_LIBRARY"]
fn alpha_matches_c() {
    let reference = reference();

    check_packed(
        cases(),
        |_| {},
        xmf_xpp::multiply_alpha,
        reference.packed("Xpp_MultiplyAlpha"),
    );
    let avoid_zero = |image: &mut [u8]| {
        for alpha in image.iter_mut().skip(3).step_by(4) {
            *alpha = (*alpha).max(1);
        }
    };
    // Every fourth byte is an alpha only if the padding is made of whole pixels.
    let cases = cases().filter(|case| case.padding % 4 == 0);
    check_packed(
        cases,
        avoid_zero,
        xmf_xpp::unmultiply_alpha,
        reference.packed("Xpp_UnmultiplyAlpha"),
    );
}

#[test]
#[ignore = "needs XPP_REFERENCE_LIBRARY"]
fn a710_matches_c() {
    let reference = reference();

    check_split(
        cases(),
        Chroma::Full,
        xmf_xpp::bgra_to_a710,
        reference.split("Xpp_RGBToA710_16s_P3AC4R"),
    );
    for edit in [keep, use_all_values] {
        check_join(
            cases(),
            Chroma::Full,
            edit,
            xmf_xpp::a710_to_bgra,
            reference.join("Xpp_A710ToRGB_16s_P3AC4R"),
        );
    }
}

/// The Halide version does not support planes whose rows go up, and wraps around in 16 bits when
/// the values are out of range.
#[test]
#[ignore = "needs XPP_REFERENCE_LIBRARY"]
fn ycocg_matches_c() {
    let reference = reference();
    let halide_cases = || cases().filter(|case| !is_empty(case) && case.planes == Direction::Down);

    check_split(
        cases(),
        Chroma::Full,
        xmf_xpp::bgra_to_ycocg,
        reference.split("Xpp_RGBToYCoCgR_16s_P3AC4R_generic"),
    );
    for edit in [keep, use_all_values] {
        check_join(
            cases(),
            Chroma::Full,
            edit,
            xmf_xpp::ycocg_to_bgra,
            reference.join("Xpp_YCoCgRToRGB_16s_P3AC4R_generic"),
        );
    }

    for suffix in ["_halide", ""] {
        check_split(
            halide_cases(),
            Chroma::Full,
            xmf_xpp::bgra_to_ycocg,
            reference.split(&format!("Xpp_RGBToYCoCgR_16s_P3AC4R{suffix}")),
        );
        check_join(
            halide_cases(),
            Chroma::Full,
            keep,
            xmf_xpp::ycocg_to_bgra,
            reference.join(&format!("Xpp_YCoCgRToRGB_16s_P3AC4R{suffix}")),
        );
    }
}

/// The generic and SIMD versions do not support rows that go up. At odd sizes, they do not write the
/// last column and row of Y, and the Halide version of the other direction stops the process.
#[test]
#[ignore = "needs XPP_REFERENCE_LIBRARY"]
fn ycocg420_matches_c() {
    let reference = reference();

    for suffix in ["_generic", "_simd"] {
        check_split(
            cases().filter(|case| goes_down(case) && is_even(case)),
            Chroma::Half,
            xmf_xpp::bgra_to_ycocg420,
            reference.split(&format!("Xpp_RGBToYCoCgR420_8u_P3AC4R{suffix}")),
        );
        check_join(
            cases().filter(goes_down),
            Chroma::Half,
            |_, _| {},
            xmf_xpp::ycocg420_to_bgra,
            reference.join(&format!("Xpp_YCoCgR420ToRGB_8u_P3AC4R{suffix}")),
        );
    }
    for suffix in ["_halide", ""] {
        check_split(
            cases().filter(|case| !is_empty(case)),
            Chroma::Half,
            xmf_xpp::bgra_to_ycocg420,
            reference.split(&format!("Xpp_RGBToYCoCgR420_8u_P3AC4R{suffix}")),
        );
        check_join(
            cases().filter(|case| !is_empty(case) && is_even(case)),
            Chroma::Half,
            |_, _| {},
            xmf_xpp::ycocg420_to_bgra,
            reference.join(&format!("Xpp_YCoCgR420ToRGB_8u_P3AC4R{suffix}")),
        );
    }
}

#[test]
#[ignore = "needs XPP_REFERENCE_LIBRARY"]
fn math_matches_c() {
    let reference = reference();

    let all: Vec<i16> = (i16::MIN..=i16::MAX).collect();
    for factor in [-32768, -256, -3, -1, 0, 1, 2, 7, 255, 32767] {
        let (mut actual, mut expected) = (all.clone(), all.clone());
        xmf_xpp::mul_c(&mut actual, factor);
        reference.math("Xpp_MulC_16s_I")(&mut expected, factor);
        assert!(actual == expected, "times {factor}");

        if let Some(divisor) = NonZeroI16::new(factor) {
            let (mut actual, mut expected) = (all.clone(), all.clone());
            xmf_xpp::div_c(&mut actual, divisor);
            reference.math("Xpp_DivC_16s_I")(&mut expected, factor);
            assert!(actual == expected, "by {factor}");
        }
    }
}

fn keep(_noise: &mut Noise, _plane: &mut [i16]) {}

fn use_all_values(noise: &mut Noise, plane: &mut [i16]) {
    plane.copy_from_slice(&noise.words(plane.len()));
}
