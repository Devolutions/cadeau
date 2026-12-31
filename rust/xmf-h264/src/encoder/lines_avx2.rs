//! The search of `lines` with vectors of 32 bytes.

use bytemuck::cast_ref;
use xmf_vp9_avx2::{Avx2, I16x16, Work};

use super::lines::Lines;

/// Positions that are compared together.
pub(super) const STEP: usize = 16;

/// `Candidates::next`, with the positions from the start of the lines.
pub(super) struct Next<'a> {
    pub(super) lines: Lines<'a>,
    pub(super) sums: [[u16; 2]; 2],
    pub(super) is_large: bool,
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) limit: u16,
}

impl Work for Next<'_> {
    type Output = Option<(usize, u32)>;

    #[inline(always)]
    fn run(self, avx2: Avx2) -> Self::Output {
        let [[a, b], [c, d]] = self.sums.map(|sums| sums.map(|sum| avx2.splat_i16(sum as i16)));
        let limit = avx2.splat_i16(self.limit as i16);
        let mut at = self.start;
        while at < self.end {
            let mut least = difference(avx2, self.lines[0], at, a);
            if self.is_large {
                // At most 65280.
                least = least
                    + difference(avx2, self.lines[1], at, b)
                    + difference(avx2, self.lines[0], at + 8, c)
                    + difference(avx2, self.lines[1], at + 8, d);
            }
            // A lane is zero when the difference is too large.
            let below = limit.saturating_sub_unsigned(least);
            if !below.to_bytes().is_zero() {
                let zeros = below.equals(avx2.splat_i16(0));
                let bits = zeros.narrow_signed(zeros).high_bits();
                return Some((at, !(bits & 0xFF | bits >> 8 & 0xFF00) & 0xFFFF));
            }
            at += STEP;
        }
        None
    }
}

/// The differences between the sums of 16 blocks and another one. The sums have less than 15 bits.
#[inline(always)]
fn difference(avx2: Avx2, line: &[u16], at: usize, sum: I16x16) -> I16x16 {
    let sums: &[u16; STEP] = line[at..][..STEP].try_into().expect("the slice has this length");
    (avx2.from_i16(*cast_ref(sums)) - sum).absolute()
}
