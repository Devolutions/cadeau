//! The Hadamard transforms of `distortion` with vectors of 32 bytes.

use xmf_vp9_avx2::{Avx2, I16x16, U8x32, Work};

use crate::common::lanes::MAX_STRIDE;
use crate::common::lanes_avx2::{eight, sixteen};

/// Rows of samples from the start of a slice, with their stride.
pub(super) type Rows<'a> = (&'a [u8], usize);

/// The samples to compare with a block.
pub(super) trait Other: Copy {
    /// The vector for the row at `y`. See [`load`].
    fn load<const W: usize>(self, avx2: Avx2, y: usize) -> U8x32;

    /// See [`group`].
    fn group<const W: usize>(self, y: usize) -> Self;
}

/// The rows from `y` that a step of [`Satd`] uses: 4 rows of 16 columns, or 8 rows of 8. This checks the bounds once, and
/// the compiler sees that the rows are inside.
#[inline(always)]
fn group<const W: usize>((samples, stride): Rows<'_>, y: usize) -> Rows<'_> {
    assert!((W..=MAX_STRIDE).contains(&stride), "invalid stride");
    (&samples[y * stride..][..(64 / W - 1) * stride + W], stride)
}

impl Other for Rows<'_> {
    #[inline(always)]
    fn load<const W: usize>(self, avx2: Avx2, y: usize) -> U8x32 {
        load::<W>(avx2, self, y)
    }

    #[inline(always)]
    fn group<const W: usize>(self, y: usize) -> Self {
        group::<W>(self, y)
    }
}

/// The average of two blocks, rounded up.
impl Other for [Rows<'_>; 2] {
    #[inline(always)]
    fn load<const W: usize>(self, avx2: Avx2, y: usize) -> U8x32 {
        load::<W>(avx2, self[0], y).average(load::<W>(avx2, self[1], y))
    }

    #[inline(always)]
    fn group<const W: usize>(self, y: usize) -> Self {
        [group::<W>(self[0], y), group::<W>(self[1], y)]
    }
}

/// The samples of the row at `y`, once in each half. With 8 columns, each half has a row twice: this one, and the one four
/// rows further.
#[inline(always)]
fn load<const W: usize>(avx2: Avx2, (samples, stride): Rows<'_>, y: usize) -> U8x32 {
    if W == 16 {
        avx2.load_16(sixteen(samples, y * stride)).twice()
    } else {
        let (first, last) = (eight(samples, y * stride), eight(samples, (y + 4) * stride));
        avx2.from_u64([first, first, last, last])
    }
}

/// `satd` for blocks of `W` columns, 16 or 8, and `H` rows, 16 or 8.
pub(super) struct Satd<'a, O, const W: usize, const H: usize>(pub(super) Rows<'a>, pub(super) O);

impl<O: Other, const W: usize, const H: usize> Work for Satd<'_, O, W, H> {
    type Output = i32;

    #[inline(always)]
    fn run(self, avx2: Avx2) -> i32 {
        let Satd(block, other) = self;
        // The first step of the transform, across: the sums of two neighbors, and their differences.
        let (add, subtract) = (
            u64::from_le_bytes([1; 8]),
            u64::from_le_bytes([1, 255, 1, 255, 1, 255, 1, 255]),
        );
        let signs = avx2.from_u64(if W == 16 {
            [add, add, subtract, subtract]
        } else {
            [add, subtract, add, subtract]
        });
        // At most 16 values of 8 x 255.
        let mut sums = avx2.splat_i16(0);
        let mut y = 0;
        while y < H {
            let (block, other) = (group::<W>(block, y), other.group::<W>(y));
            // With a loop, the compiler would check the bounds of each row.
            let a = load::<W>(avx2, block, 0).dot(signs) - other.load::<W>(avx2, 0).dot(signs);
            let b = load::<W>(avx2, block, 1).dot(signs) - other.load::<W>(avx2, 1).dot(signs);
            let c = load::<W>(avx2, block, 2).dot(signs) - other.load::<W>(avx2, 2).dot(signs);
            let d = load::<W>(avx2, block, 3).dot(signs) - other.load::<W>(avx2, 3).dot(signs);
            let [a, b, c, d] = [a + b, a - b, c + d, c - d];
            sums = sums + largest_of_neighbors(a + c, a - c) + largest_of_neighbors(b + d, b - d);
            y += if W == 16 { 4 } else { 8 };
        }
        sums.dot(avx2.splat_i16(1)).total()
    }
}

/// The largest absolute value of each pair of neighbors.
///
/// The last step of the transform gives `a + b` and `a - b`. The sum of their absolute values is twice the largest of
/// `|a|` and `|b|`, and only half of it counts.
#[inline(always)]
fn largest_of_neighbors(a: I16x16, b: I16x16) -> I16x16 {
    let (a, b) = (a.absolute(), b.absolute());
    a.alternate(b.even_to_odd()).max(a.odd_to_even().alternate(b))
}
