use wide::{i16x8, i32x8};

use crate::error::{PlaneError, PlaneName};
use crate::pixels::{join_checked_row, join_planes, split_checked_row, split_planes};
use crate::plane::{Plane, PlaneMut};
use crate::Size;

const NAMES: [PlaneName; 3] = [PlaneName::Y, PlaneName::U, PlaneName::V];

/// Converts BGRA to lossless A710. The planes are Y, U and V.
///
/// Y is from -128 to 127. U and V are from -255 to 255. The alpha is ignored.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold an image of this size.
pub fn bgra_to_a710(src: Plane<'_, u8>, dst: &mut [PlaneMut<'_, i16>; 3], size: Size) -> Result<(), PlaneError> {
    split_planes(src, dst, NAMES, size, from_bgr)
}

/// Does the same as [`bgra_to_a710`](crate::bgra_to_a710) for one row. The length of the first plane is the width.
///
/// # Errors
///
/// Fails without writing anything when a row is too short.
pub fn bgra_to_a710_row(bgra: &[u8], planes: [&mut [i16]; 3]) -> Result<(), PlaneError> {
    split_checked_row(bgra, planes, NAMES, from_bgr)
}

/// Converts A710 planes, in the order Y, U and V, to BGRA with an alpha of 255.
///
/// Any value is accepted: colors that are out of range are clamped.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold an image of this size.
pub fn a710_to_bgra(src: [Plane<'_, i16>; 3], dst: &mut PlaneMut<'_, u8>, size: Size) -> Result<(), PlaneError> {
    join_planes(src, NAMES, dst, size, to_bgr)
}

/// Does the same as [`a710_to_bgra`](crate::a710_to_bgra) for one row. The length of the first plane is the width.
///
/// # Errors
///
/// Fails without writing anything when a row is too short.
pub fn a710_to_bgra_row(planes: [&[i16]; 3], bgra: &mut [u8]) -> Result<(), PlaneError> {
    join_checked_row(planes, NAMES, bgra, to_bgr)
}

#[inline]
fn from_bgr([b, g, r]: [i16x8; 3]) -> [i16x8; 3] {
    let t = b - g;
    let v = r - g;
    let quarter: i16x8 = (v + t) >> 2;
    let half_v: i16x8 = v >> 1;
    [g + quarter - i16x8::splat(128), t - half_v, v]
}

/// Returns B, G and R minus 128.
#[inline]
fn to_bgr(planes: [i16x8; 3]) -> [i16x8; 3] {
    // Out of range inputs would overflow 16 bits.
    let [y, u, v] = planes.map(i32x8::from_i16x8);
    let half_v: i32x8 = v >> 1;
    let t = u + half_v;
    let quarter: i32x8 = (v + t) >> 2;
    let g = y - quarter;
    [t + g, g, v + g].map(i16x8::from_i32x8_saturate)
}
