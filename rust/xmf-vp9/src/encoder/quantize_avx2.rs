//! The loop of [`quantize`](super::quantize) with vectors of 32 bytes.

use bytemuck::cast;
use wide::i16x8;
use xmf_vp9_avx2::{Avx2, I16x16, Work};

use super::quantize::{Quantized, Steps};

/// Quantizes a transform block, and gives the position after the last level that is not zero.
///
/// The constants tell whether the block has 32x32 coefficients, and whether this is the faster and less precise variant.
pub struct Quantize<'a, const IS_LARGE: bool, const IS_FAST: bool> {
    /// Steps of the first eight coefficients, and of the others.
    pub steps: [&'a Steps; 2],
    pub coefficients: &'a [i16],
    pub positions: &'a [i16],
    pub out: Quantized<'a>,
}

impl<const IS_LARGE: bool, const IS_FAST: bool> Work for Quantize<'_, IS_LARGE, IS_FAST> {
    type Output = u16;

    #[inline(always)]
    fn run(self, avx2: Avx2) -> u16 {
        let [first, others] = self.steps;
        let first = WideSteps::<IS_LARGE, IS_FAST>::new(avx2, [first, others]);
        let others = WideSteps::<IS_LARGE, IS_FAST>::new(avx2, [others, others]);
        let len = self.positions.len();
        let inputs = self.coefficients[..len]
            .chunks_exact(16)
            .zip(self.positions.chunks_exact(16));
        let levels = self.out.levels[..len].chunks_exact_mut(16);
        let outputs = levels.zip(self.out.dequantized[..len].chunks_exact_mut(16));
        let zeros = avx2.splat_i16(0);
        let mut steps = &first;
        let mut end = zeros;
        for ((coefficients, positions), (levels, dequantized)) in inputs.zip(outputs) {
            let coefficients = avx2.from_i16(sixteen(coefficients));
            let magnitudes = coefficients.absolute();
            let are_small = steps.zero_bin.greater(magnitudes);
            // Most of the coefficients of a transform are small.
            if are_small.to_bytes().high_bits() == u32::MAX {
                levels.fill(0);
                dequantized.fill(0);
            } else {
                let mut magnitudes = steps.quantize(magnitudes);
                if IS_LARGE || !IS_FAST {
                    magnitudes = magnitudes.unless(are_small);
                }
                let values = magnitudes.with_sign_of(coefficients);
                levels.copy_from_slice(&values.to_array());
                for (half, products) in dequantized.chunks_exact_mut(8).zip(values.multiply_wide(steps.size)) {
                    let products = if IS_LARGE {
                        // Toward zero.
                        products.minus(products.shift_right::<31>()).shift_right::<1>()
                    } else {
                        products
                    };
                    half.copy_from_slice(&products.to_array());
                }
                end = end.max(avx2.from_i16(sixteen(positions)).unless(magnitudes.equals(zeros)));
            }
            steps = &others;
        }
        end.to_array().into_iter().fold(0, i16::max) as u16
    }
}

#[inline(always)]
fn sixteen(values: &[i16]) -> [i16; 16] {
    values.try_into().expect("the chunks have this length")
}

/// The values of [`Steps`] that a variant needs, for sixteen coefficients.
struct WideSteps<const IS_LARGE: bool, const IS_FAST: bool> {
    /// The levels of smaller magnitudes are zeros.
    zero_bin: I16x16,
    round: I16x16,
    factor: I16x16,
    scale: I16x16,
    size: I16x16,
}

impl<const IS_LARGE: bool, const IS_FAST: bool> WideSteps<IS_LARGE, IS_FAST> {
    #[inline(always)]
    fn new(avx2: Avx2, halves: [&Steps; 2]) -> Self {
        let join = |values: fn(&Steps) -> i16x8| {
            avx2.from_i16(cast::<[[i16; 8]; 2], [i16; 16]>(
                halves.map(|steps| values(steps).to_array()),
            ))
        };
        let halve_up = |values: I16x16| values.plus(avx2.splat_i16(1)).shift_right::<1>();
        let halve_if_large = |values: I16x16| if IS_LARGE { halve_up(values) } else { values };
        let size = join(|steps| steps.size);
        if IS_FAST {
            WideSteps {
                zero_bin: if IS_LARGE {
                    size.shift_right::<2>()
                } else {
                    join(|steps| steps.fast_zero_bin)
                },
                round: halve_if_large(join(|steps| steps.fast_round)),
                factor: join(|steps| steps.fast_factor),
                scale: avx2.splat_i16(0), // Unused.
                size,
            }
        } else {
            WideSteps {
                zero_bin: halve_if_large(join(|steps| steps.zero_bin)),
                round: halve_if_large(join(|steps| steps.round)),
                factor: join(|steps| steps.factor),
                scale: join(|steps| steps.scale),
                size,
            }
        }
    }

    /// Levels of the coefficients with these magnitudes, when they are not small.
    #[inline(always)]
    fn quantize(&self, magnitudes: I16x16) -> I16x16 {
        let rounded = magnitudes.saturating_add(self.round);
        let (values, by) = if IS_FAST {
            (rounded, self.factor)
        } else {
            (rounded.times_high(self.factor).plus(rounded), self.scale)
        };
        let high = values.times_high(by);
        if IS_LARGE {
            // The highest bit of the lower half comes too.
            let low = values.times_low(by).shift_right_unsigned::<15>();
            high.shift_left::<1>().plus(low)
        } else {
            high
        }
    }
}
