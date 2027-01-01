//! The larger inverse cosine transforms with vectors of 32 bytes.

// Only the closures have `#[inline(always)]` when they are arguments, and the vectors need it.
#![allow(clippy::redundant_closure)]

use wide::i16x8;
use xmf_vp9_avx2::{Avx2, I16x16, Work};

use super::transform8::{dct16, dct32, transform_rows};
use crate::lanes::Vector;
use crate::view::rows_mut;

/// Coefficients to transform, and the samples that get the result. Only the first rows, up to `row_count`, have
/// coefficients.
pub struct AddDct<'a> {
    pub coefs: &'a [i32],
    pub row_count: usize,
    pub out: &'a mut [u8],
    pub stride: usize,
}

/// Blocks of 16x16 samples.
pub struct AddDct16<'a>(pub AddDct<'a>);

/// Blocks of 32x32 samples.
pub struct AddDct32<'a>(pub AddDct<'a>);

impl Work for AddDct16<'_> {
    type Output = ();

    #[inline(always)]
    fn run(self, avx2: Avx2) {
        self.0.add::<16, 1>(
            avx2,
            #[inline(always)]
            |x| dct16(x),
            #[inline(always)]
            |x| dct16(x),
        );
    }
}

impl Work for AddDct32<'_> {
    type Output = ();

    #[inline(always)]
    fn run(self, avx2: Avx2) {
        self.0.add::<32, 2>(
            avx2,
            #[inline(always)]
            |x| dct32(x),
            #[inline(always)]
            |x| dct32(x),
        );
    }
}

impl AddDct<'_> {
    /// `GROUPS` is `N / 16`.
    #[inline(always)]
    fn add<const N: usize, const GROUPS: usize>(
        self,
        avx2: Avx2,
        dct: impl Fn([I16x16; N]) -> [I16x16; N],
        narrow_dct: impl Fn([i16x8; N]) -> [i16x8; N],
    ) {
        let mut swapped = [[avx2.splat_i16(0); N]; GROUPS];
        if self.row_count <= 8 {
            // Most of the blocks. Half of the lanes of the larger vectors would do nothing.
            let mut narrow = [[i16x8::ZERO; N]];
            transform_rows((), self.coefs, &mut narrow, narrow_dct);
            let [narrow] = &narrow;
            for (lines, narrow) in swapped[0].chunks_exact_mut(16).zip(narrow.chunks_exact(16)) {
                let (first, last) = narrow.split_at(8);
                for (line, (first, last)) in lines.iter_mut().zip(first.iter().zip(last)) {
                    let mut values = [0; 16];
                    first.store(&mut values);
                    last.store(&mut values[8..]);
                    *line = avx2.from_i16(values);
                }
            }
        } else {
            transform_rows(
                avx2,
                self.coefs,
                &mut swapped[..self.row_count.div_ceil(16)],
                #[inline(always)]
                |x| dct(x),
            );
        }

        let half = avx2.splat_i16(1 << 5);
        for x in (0..N).step_by(16) {
            let mut lines = [avx2.splat_i16(0); N];
            for (block, swapped) in lines.chunks_exact_mut(16).zip(&swapped) {
                block.copy_from_slice(&swapped[x..][..16]);
            }
            for (out, residual) in rows_mut(self.out, self.stride, N).zip(dct(lines)) {
                let samples: &mut [u8; 16] = out[x..].first_chunk_mut().expect("the rows have `N` samples");
                let residual = residual.saturating_add(half).shift_right::<6>();
                *samples = (avx2.load_16(samples).widen() + residual).narrow_all().to_array();
            }
        }
    }
}
