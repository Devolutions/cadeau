use wide::{i16x8, i32x8};

use crate::error::{PlaneError, PlaneName};
use crate::pixels::{join_planes, split_planes};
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
    split_planes(src, dst, NAMES, size, |[b, g, r]| {
        let t = b - g;
        let v = r - g;
        let quarter: i16x8 = (v + t) >> 2;
        let half_v: i16x8 = v >> 1;
        [g + quarter - i16x8::splat(128), t - half_v, v]
    })
}

/// Converts A710 planes, in the order Y, U and V, to BGRA with an alpha of 255.
///
/// Any value is accepted: colors that are out of range are clamped.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold an image of this size.
pub fn a710_to_bgra(src: [Plane<'_, i16>; 3], dst: &mut PlaneMut<'_, u8>, size: Size) -> Result<(), PlaneError> {
    join_planes(src, NAMES, dst, size, |planes| {
        // Out of range inputs would overflow 16 bits.
        let [y, u, v] = planes.map(i32x8::from_i16x8);
        let half_v: i32x8 = v >> 1;
        let t = u + half_v;
        let quarter: i32x8 = (v + t) >> 2;
        let g = y - quarter;
        [t + g, g, v + g].map(i16x8::from_i32x8_saturate)
    })
}
