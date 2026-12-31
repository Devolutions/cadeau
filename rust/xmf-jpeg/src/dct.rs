//! What the transforms of both directions share.

use wide::{i16x8, i32x4};

use crate::simd::{narrow_i32, unpack_i16, unpack_i32};

/// Number of bits after the point in the constants.
pub(crate) const CONST_BITS: i32 = 13;
/// Number of bits after the point between the two passes.
pub(crate) const PASS1_BITS: i32 = 2;

// Products of cosines and square roots.
pub(crate) const F_0_298: i16 = 2446;
pub(crate) const F_0_390: i16 = 3196;
pub(crate) const F_0_541: i16 = 4433;
pub(crate) const F_0_765: i16 = 6270;
pub(crate) const F_0_899: i16 = 7373;
pub(crate) const F_1_175: i16 = 9633;
pub(crate) const F_1_501: i16 = 12299;
pub(crate) const F_1_847: i16 = 15137;
pub(crate) const F_1_961: i16 = 16069;
pub(crate) const F_2_053: i16 = 16819;
pub(crate) const F_2_562: i16 = 20995;
pub(crate) const F_3_072: i16 = 25172;

/// Two halves of eight numbers of 32 bits.
#[derive(Clone, Copy)]
pub(crate) struct Wide(pub(crate) i32x4, pub(crate) i32x4);

impl Wide {
    /// Returns `a * x + b * y` for the pairs that [`unpack_i16`] gives.
    #[inline(always)]
    pub(crate) fn dot(pairs: (i16x8, i16x8), x: i16, y: i16) -> Self {
        let factors = i16x8::new([x, y, x, y, x, y, x, y]);
        Self(pairs.0.dot(factors), pairs.1.dot(factors))
    }

    #[inline(always)]
    pub(crate) fn from_i16(values: i16x8) -> Self {
        let (low, high) = unpack_i16(i16x8::default(), values);
        let widen = |values: i16x8| bytemuck::cast::<_, i32x4>(values) >> (16 - CONST_BITS);
        Self(widen(low), widen(high))
    }

    #[inline(always)]
    pub(crate) fn add(self, other: Self) -> Self {
        Self(self.0 + other.0, self.1 + other.1)
    }

    #[inline(always)]
    pub(crate) fn sub(self, other: Self) -> Self {
        Self(self.0 - other.0, self.1 - other.1)
    }

    #[inline(always)]
    pub(crate) fn narrow<const SHIFT: i32>(self) -> i16x8 {
        narrow_i32(self.0 >> SHIFT, self.1 >> SHIFT)
    }
}

#[inline(always)]
pub(crate) fn unpack_i64(a: i16x8, b: i16x8) -> [i16x8; 2] {
    let (a, b): ([i64; 2], [i64; 2]) = (bytemuck::cast(a), bytemuck::cast(b));
    [bytemuck::cast([a[0], b[0]]), bytemuck::cast([a[1], b[1]])]
}

/// Swaps the rows and the columns.
#[inline(always)]
pub(crate) fn transpose(x: [i16x8; 8]) -> [i16x8; 8] {
    let (a0, a1) = unpack_i16(x[0], x[1]);
    let (a2, a3) = unpack_i16(x[2], x[3]);
    let (a4, a5) = unpack_i16(x[4], x[5]);
    let (a6, a7) = unpack_i16(x[6], x[7]);
    let (b0, b1) = unpack_i32(a0, a2);
    let (b2, b3) = unpack_i32(a1, a3);
    let (b4, b5) = unpack_i32(a4, a6);
    let (b6, b7) = unpack_i32(a5, a7);
    let ([c0, c1], [c2, c3]) = (unpack_i64(b0, b4), unpack_i64(b1, b5));
    let ([c4, c5], [c6, c7]) = (unpack_i64(b2, b6), unpack_i64(b3, b7));
    [c0, c1, c2, c3, c4, c5, c6, c7]
}
