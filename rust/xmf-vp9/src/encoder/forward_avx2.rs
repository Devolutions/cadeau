//! The larger cosine transforms with vectors of 32 bytes.

use xmf_vp9_avx2::{Avx2, I16x16, Work};

use super::forward::{forward16_with, forward32_with, Scale};

impl Scale for I16x16 {
    #[inline(always)]
    fn times_four(self) -> Self {
        self.shift_left::<2>()
    }

    #[inline(always)]
    fn opposite(self) -> Self {
        self.zeros() - self
    }

    #[inline(always)]
    fn quarter(self) -> Self {
        (self + one(self)).shift_right::<2>()
    }

    #[inline(always)]
    fn quarter_up_if_negative(self) -> Self {
        (self + one(self) - self.shift_right::<15>()).shift_right::<2>()
    }

    #[inline(always)]
    fn quarter_up_if_positive(self) -> Self {
        (self + one(self) - self.greater(self.zeros())).shift_right::<2>()
    }
}

/// 1 in all the lanes.
#[inline(always)]
fn one(values: I16x16) -> I16x16 {
    values.equals(values).absolute()
}

/// The 16x16 DCT.
pub struct Forward16<'a> {
    pub residual: &'a [i16],
    pub out: &'a mut [i16],
}

impl Work for Forward16<'_> {
    type Output = ();

    #[inline(always)]
    fn run(self, avx2: Avx2) {
        forward16_with::<I16x16, 1>(avx2, self.residual, self.out);
    }
}

/// The 32x32 DCT.
pub struct Forward32<'a> {
    pub residual: &'a [i16],
    pub out: &'a mut [i16],
}

impl Work for Forward32<'_> {
    type Output = ();

    #[inline(always)]
    fn run(self, avx2: Avx2) {
        forward32_with::<I16x16, 2>(avx2, self.residual, self.out);
    }
}
