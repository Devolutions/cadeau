//! Vectors of 32 bytes for the larger transforms.

use xmf_vp9_avx2::{Avx2, I16x16};

use crate::lanes::Vector;

impl Vector for I16x16 {
    const LANES: usize = 16;

    type Source = Avx2;

    #[inline(always)]
    fn zeros(avx2: Avx2) -> Self {
        avx2.splat_i16(0)
    }

    #[inline(always)]
    fn load(avx2: Avx2, values: &[i16]) -> Self {
        avx2.from_i16(*values.first_chunk().expect("there are as many values as lanes"))
    }

    #[inline(always)]
    fn load_narrow(avx2: Avx2, values: &[i32]) -> Self {
        let (first, last) = values[..16].split_at(8);
        let first = avx2.from_i32(*first.first_chunk().expect("there are as many values as lanes"));
        let last = avx2.from_i32(*last.first_chunk().expect("there are as many values as lanes"));
        first.narrow(last).swap_middle()
    }

    #[inline(always)]
    fn store(self, out: &mut [i16]) {
        out[..16].copy_from_slice(&self.to_array());
    }

    #[inline(always)]
    fn weigh(a: Self, b: Self, weights: [[i32; 2]; 2]) -> [Self; 2] {
        let (low, high) = (a.unpack_low(b), a.unpack_high(b));
        [weigh(low, high, weights[0]), weigh(low, high, weights[1])]
    }

    #[inline(always)]
    fn swap(block: &mut [Self]) {
        // The halves of the rows go to the vectors where they stay. Then each half of the vectors has 8x8 values.
        let (above, below) = block.split_at_mut(8);
        for (above, below) in above.iter_mut().zip(below) {
            (*above, *below) = (above.first_halves(*below), above.last_halves(*below));
        }
        for rows in block.chunks_exact_mut(8) {
            // Each step doubles the number of values of a row that are next to each other.
            for _ in 0..3 {
                let [a, b, c, d, e, f, g, h]: [Self; 8] = (&*rows).try_into().expect("the chunks have this length");
                let interleaved = [
                    a.unpack_low(e),
                    a.unpack_high(e),
                    b.unpack_low(f),
                    b.unpack_high(f),
                    c.unpack_low(g),
                    c.unpack_high(g),
                    d.unpack_low(h),
                    d.unpack_high(h),
                ];
                rows.copy_from_slice(&interleaved);
            }
        }
    }
}

/// One of the results of [`Vector::weigh`], from the pairs of values. Narrowing them restores the order.
#[inline(always)]
fn weigh(low: I16x16, high: I16x16, [by_a, by_b]: [i32; 2]) -> I16x16 {
    let (by_a, by_b) = (by_a as i16, by_b as i16);
    let (low, high) = (low.weigh_pairs(by_a, by_b), high.weigh_pairs(by_a, by_b));
    low.round::<14>().narrow(high.round::<14>())
}
