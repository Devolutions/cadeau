use wide::i16x8;

use crate::error::{PlaneError, PlaneName};
use crate::pixels::{join_checked_row, join_planes, split_checked_row, split_planes};
use crate::plane::{Plane, PlaneMut};
use crate::Size;

const NAMES: [PlaneName; 3] = [PlaneName::Y, PlaneName::Co, PlaneName::Cg];

/// Converts BGRA to lossless YCoCg-R. The planes are Y, Co and Cg.
///
/// Y is from -128 to 127. Co and Cg are from -255 to 255. The alpha is ignored.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold an image of this size.
pub fn bgra_to_ycocg(src: Plane<'_, u8>, dst: &mut [PlaneMut<'_, i16>; 3], size: Size) -> Result<(), PlaneError> {
    split_planes(src, dst, NAMES, size, from_bgr_centered, pixel_from_bgr)
}

/// Does the same as [`bgra_to_ycocg`](crate::bgra_to_ycocg) for one row. The length of the first plane is the width.
///
/// # Errors
///
/// Fails without writing anything when a row is too short.
pub fn bgra_to_ycocg_row(bgra: &[u8], planes: [&mut [i16]; 3]) -> Result<(), PlaneError> {
    split_checked_row(bgra, planes, NAMES, from_bgr_centered, pixel_from_bgr)
}

/// Converts YCoCg-R planes, in the order Y, Co and Cg, to BGRA with an alpha of 255.
///
/// Any value is accepted: colors that are out of range are clamped.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold an image of this size.
pub fn ycocg_to_bgra(src: [Plane<'_, i16>; 3], dst: &mut PlaneMut<'_, u8>, size: Size) -> Result<(), PlaneError> {
    join_planes(src, NAMES, dst, size, to_bgr, pixel_to_bgr)
}

/// Does the same as [`ycocg_to_bgra`](crate::ycocg_to_bgra) for one row. The length of the first plane is the width.
///
/// # Errors
///
/// Fails without writing anything when a row is too short.
pub fn ycocg_to_bgra_row(planes: [&[i16]; 3], bgra: &mut [u8]) -> Result<(), PlaneError> {
    join_checked_row(planes, NAMES, bgra, to_bgr, pixel_to_bgr)
}

/// Returns Y minus 128, then Co and Cg.
#[inline]
fn from_bgr_centered(bgr: [i16x8; 3]) -> [i16x8; 3] {
    let [luma, co, cg] = from_bgr(bgr);
    [luma - i16x8::splat(128), co, cg]
}

/// Does the same for a single pixel.
#[inline]
fn pixel_from_bgr([b, g, r]: [i16; 3]) -> [i16; 3] {
    let co = r - b;
    let t = b + (co >> 1);
    let cg = g - t;
    [t + (cg >> 1) - 128, co, cg]
}

/// Returns Y, from 0 to 255, then Co and Cg.
#[inline]
pub(crate) fn from_bgr([b, g, r]: [i16x8; 3]) -> [i16x8; 3] {
    let co = r - b;
    let t = b + floor_half(co);
    let cg = g - t;
    [t + floor_half(cg), co, cg]
}

/// Returns B, G and R minus 128. The formulas are:
///
/// ```text
/// t = Y - (Cg >> 1)
/// G = Cg + t
/// B = t - (Co >> 1)
/// R = B + Co
/// ```
///
/// They are rearranged as Y plus or minus one value, which always fits in 16 bits. So only one
/// operation can go out of range, and because it saturates, the result clamped to a byte is exact
/// for all inputs.
#[inline]
fn to_bgr([luma, co, cg]: [i16x8; 3]) -> [i16x8; 3] {
    [
        luma.saturating_sub(floor_half(cg) + floor_half(co)),
        luma.saturating_add(ceil_half(cg)),
        luma.saturating_sub(floor_half(cg) - ceil_half(co)),
    ]
}

/// Returns B, G and R minus 128, with the formulas above.
#[inline]
fn pixel_to_bgr([luma, co, cg]: [i32; 3]) -> [i32; 3] {
    let t = luma - (cg >> 1);
    let b = t - (co >> 1);
    [b, cg + t, b + co]
}

#[inline]
fn floor_half(values: i16x8) -> i16x8 {
    values >> 1
}

#[inline]
fn ceil_half(values: i16x8) -> i16x8 {
    values - floor_half(values)
}
