//! Quantization of the coefficients.

use bytemuck::cast;
use wide::{i16x8, CmpEq};

use crate::common::quant::{Dequantizer, QuantDeltas, Steps};

/// When each coefficient is coded. This is the inverse of [`ZIGZAG`](crate::common::tables::ZIGZAG).
static CODING_ORDER: [u8; 16] = [0, 1, 5, 6, 2, 4, 7, 12, 3, 8, 11, 13, 9, 10, 14, 15];

/// Quantizer of a kind of block. The values are for each half of the coefficients.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct BlockQuantizer {
    /// Added before the division.
    rounding: [i16x8; 2],
    /// Inverse of the step, in 1/65536. The steps are at least 4.
    inverse: [i16x8; 2],
    step: [i16x8; 2],
}

impl BlockQuantizer {
    fn new(steps: Steps) -> Self {
        let by_coeff = |f: fn(i32) -> i32| {
            let [dc, ac] = [steps.dc, steps.ac].map(|step| f(step.into()) as i16);
            [i16x8::new([dc, ac, ac, ac, ac, ac, ac, ac]), i16x8::splat(ac)]
        };
        Self {
            rounding: by_coeff(|step| (48 * step) >> 7),
            inverse: by_coeff(|step| (1 << 16) / step),
            step: by_coeff(|step| step),
        }
    }

    #[inline]
    pub(crate) fn quantize(&self, coeffs: &[i16; 16]) -> QuantizedBlock {
        let coeffs: [i16x8; 2] = cast(*coeffs);
        let levels: [i16x8; 2] = [0, 1].map(|half| {
            let coeffs = coeffs[half];
            let magnitude = i16x8::mul_keep_high(coeffs.abs() + self.rounding[half], self.inverse[half]);
            let sign = coeffs >> 15;
            (magnitude ^ sign) - sign
        });
        let zeros = levels.map(|half| half.cmp_eq(i16x8::ZERO).move_mask() as u32);
        let mut positions = !(zeros[0] | zeros[1] << 8) & 0xFFFF;
        let mut len = 0;
        while positions != 0 {
            len = len.max(CODING_ORDER[positions.trailing_zeros() as usize] + 1);
            positions &= positions - 1;
        }
        QuantizedBlock {
            levels: cast(levels),
            coeffs: cast([levels[0] * self.step[0], levels[1] * self.step[1]]),
            len,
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
    pub(crate) coeffs: [i16; 16],
    /// Number of coefficients in coding order, without the zeros at the end.
    pub(crate) len: u8,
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
