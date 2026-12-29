//! Quantization of the coefficients.

use bytemuck::cast;
use wide::{i16x8, CmpEq};

use crate::common::quant::{Dequantizer, QuantDeltas, Steps};
use crate::encoder::transform::Coeffs;

/// When each coefficient is coded. This is the inverse of [`ZIGZAG`](crate::common::tables::ZIGZAG).
const CODING_ORDER: [u8; 16] = [0, 1, 5, 6, 2, 4, 7, 12, 3, 8, 11, 13, 9, 10, 14, 15];

/// Number of coefficients in coding order, without the zeros at the end, for each half of the coefficients.
///
/// The index has a bit for each coefficient of the half that is not zero. A loop on these bits would be hard to predict.
static LENGTHS: [[u8; 256]; 2] = {
    let mut lengths = [[0; 256]; 2];
    let mut i = 0;
    while i < 16 {
        let mut mask = 0;
        while mask < 256 {
            if mask >> (i % 8) & 1 == 1 && CODING_ORDER[i] >= lengths[i / 8][mask] {
                lengths[i / 8][mask] = CODING_ORDER[i] + 1;
            }
            mask += 1;
        }
        i += 1;
    }
    lengths
};

/// Quantizer of a kind of block. The values are for each half of the coefficients.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct BlockQuantizer {
    /// Added before the division.
    rounding: [i16x8; 2],
    /// Inverse of the step, in 1/65536. The steps are at least 4.
    inverse: [i16x8; 2],
    step: [i16x8; 2],
    /// See [`max_empty_sad`]. For the coefficients except the first one, then for all.
    pub(crate) max_empty_sads: [i32; 2],
}

/// Largest sum of the absolute differences of a 4x4 block for which all coefficients are zero after quantization.
/// Negative if there is none.
///
/// The largest factor of the DCT is `(5352 * 8 / 2^12) * (5352 / 2^16)`, which is less than 0.854, and its roundings
/// add less than 2.4. A coefficient becomes zero if its magnitude is at most `step - rounding - 1`.
fn max_empty_sad(step: i32) -> i32 {
    (step - rounding(step) - 4) * 8 / 7
}

/// What is added to a magnitude before the division by the step.
fn rounding(step: i32) -> i32 {
    (48 * step) >> 7
}

impl BlockQuantizer {
    fn new(steps: Steps) -> Self {
        let by_coeff = |f: fn(i32) -> i32| {
            let [dc, ac] = [steps.dc, steps.ac].map(|step| f(step.into()) as i16);
            [i16x8::new([dc, ac, ac, ac, ac, ac, ac, ac]), i16x8::splat(ac)]
        };
        Self {
            rounding: by_coeff(rounding),
            inverse: by_coeff(|step| (1 << 16) / step),
            step: by_coeff(|step| step),
            max_empty_sads: {
                let [dc, ac] = [steps.dc, steps.ac].map(|step| max_empty_sad(step.into()));
                [ac, ac.min(dc)]
            },
        }
    }

    #[inline]
    pub(crate) fn quantize(&self, coeffs: Coeffs) -> QuantizedBlock {
        let levels: [i16x8; 2] = [0, 1].map(|half| {
            let coeffs = coeffs[half];
            let magnitude = i16x8::mul_keep_high(coeffs.abs() + self.rounding[half], self.inverse[half]);
            let sign = coeffs >> 15;
            (magnitude ^ sign) - sign
        });
        let len = |half: usize| {
            let zeros = levels[half].cmp_eq(i16x8::ZERO).move_mask() as u8;
            LENGTHS[half][usize::from(!zeros)]
        };
        QuantizedBlock {
            levels: cast(levels),
            coeffs: [levels[0] * self.step[0], levels[1] * self.step[1]],
            len: len(0).max(len(1)),
        }
    }

    /// Step of all coefficients except the first one.
    fn ac_step(&self) -> i16 {
        self.step[1].as_array_ref()[0]
    }
}

/// Coefficients of a block after quantization.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct QuantizedBlock {
    /// What the stream has.
    pub(crate) levels: [i16; 16],
    /// What the decoder computes from the levels.
    pub(crate) coeffs: Coeffs,
    /// Number of coefficients in coding order, without the zeros at the end.
    pub(crate) len: u8,
}

impl QuantizedBlock {
    #[inline]
    pub(crate) fn first_coeff(&self) -> i16 {
        self.coeffs[0].as_array_ref()[0]
    }

    /// Changes the first coefficient, but not its level.
    #[inline]
    pub(crate) fn set_first_coeff(&mut self, value: i16) {
        // See `Coeffs`.
        let others: i16x8 = cast([!0xffff, !0u64]);
        self.coeffs[0] = (self.coeffs[0] & others) | cast::<[u64; 2], i16x8>([u64::from(value as u16), 0]);
    }
}

/// Quantizers of a macroblock.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Quantizer {
    pub(crate) y1: BlockQuantizer,
    pub(crate) y2: BlockQuantizer,
    pub(crate) uv: BlockQuantizer,
}

impl Quantizer {
    pub(crate) fn new(q_index: i32, deltas: &QuantDeltas) -> Self {
        let steps = Dequantizer::new(q_index, deltas);
        Self {
            y1: BlockQuantizer::new(steps.y1),
            y2: BlockQuantizer::new(steps.y2),
            uv: BlockQuantizer::new(steps.uv),
        }
    }

    /// Quantizer step of the luma, except for the first coefficient of the blocks.
    pub(crate) fn y1_ac_step(&self) -> u32 {
        self.y1.ac_step() as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoder::transform::dct;

    /// The differences that give the largest coefficients have the signs of the DCT, at a few positions.
    #[test]
    fn small_differences_have_no_coefficient() {
        /// Signs of the functions of the DCT, and the positions where they are the largest.
        const FUNCTIONS: [([i16; 4], [usize; 2]); 4] = [
            ([1, 1, 1, 1], [0, 1]),
            ([1, 1, -1, -1], [0, 3]),
            ([1, -1, -1, 1], [0, 1]),
            ([1, -1, 1, -1], [1, 2]),
        ];
        let mut state = 1u32;
        let mut random = |end: u32| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) % end
        };
        let mut nonzero_above = 0;
        for step in 4..=157 {
            let quantizer = BlockQuantizer::new(Steps {
                dc: (step + 5) as i16,
                ac: step as i16,
            });
            for case in 0..400 {
                let ((y_signs, y_largest), (x_signs, x_largest)) = (FUNCTIONS[case / 4 % 4], FUNCTIONS[case % 4]);
                let invert = if random(2) == 0 { 1 } else { -1 };
                let any_position = random(3) == 0;
                let mut check = |sad: i32| {
                    let mut residual = [0i16; 16];
                    for _ in 0..sad {
                        let (y, x) = if any_position {
                            (random(4) as usize, random(4) as usize)
                        } else {
                            (y_largest[random(2) as usize], x_largest[random(2) as usize])
                        };
                        residual[4 * y + x] += invert * y_signs[y] * x_signs[x];
                    }
                    quantizer.quantize(dct(cast(residual))).levels
                };
                let [max_ac, max_all] = quantizer.max_empty_sads;
                if max_ac >= 0 {
                    assert_eq!(check(max_ac)[1..], [0; 15], "step {step} case {case}");
                    // The limit is not much lower than it could be.
                    nonzero_above += i32::from(check(max_ac * 5 / 4 + 4)[1..] != [0; 15]);
                }
                if max_all >= 0 {
                    assert_eq!(check(max_all), [0; 16], "step {step} case {case}");
                }
            }
        }
        assert!(nonzero_above > 1000, "{nonzero_above}");
    }
}
