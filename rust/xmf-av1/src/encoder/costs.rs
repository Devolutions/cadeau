//! What the choices of the encoder cost, before anything is coded.
//!
//! The unit is 1/16 of a bit. The errors of the samples count as the bits that would remove as much error elsewhere.

use super::rate::{class_middle, logarithmic_class, square_cost};
use crate::tables::quantizer::ac_step;

/// Cost of one bit.
pub const BIT: u32 = 16;

/// Costs with one quantizer.
#[derive(Debug, Clone)]
pub struct Costs {
    /// Cost of a square of 8x8 for each class of its sum of transformed differences, see [`logarithmic_class`].
    squares: [u32; Self::CLASSES],
    /// Cost of a squared error of 1, in 1/65536.
    error: u32,
}

impl Costs {
    /// Logarithm of the number of classes for each power of 2.
    const FINE_LOG2: u32 = 3;
    const CLASSES: usize = 16 << Self::FINE_LOG2;

    pub fn new(quantizer: u8) -> Self {
        /// Squared error that is worth one bit, in squared steps.
        const LAMBDA: f64 = 0.16;

        // The coefficients are 8 times larger than the samples.
        let coef_step = f64::from(ac_step(quantizer.into(), 8));
        let step = coef_step / 8.0;
        let lambda = LAMBDA * step * step;
        let squares = std::array::from_fn(|class| {
            let sum = class_middle(class, Self::FINE_LOG2);
            let (bits, error) = square_cost(sum / coef_step);
            ((bits + error * step * step / lambda) * f64::from(BIT)) as u32
        });
        Self {
            squares,
            error: ((f64::from(BIT) * 65536.0 / lambda) as u32).max(1),
        }
    }

    /// Cost of a residual, from the sum of its transformed differences and its number of squares of 8x8.
    pub fn residual(&self, sum: u32, squares: usize) -> u32 {
        let class = logarithmic_class(sum / squares as u32, Self::FINE_LOG2);
        self.squares[class.min(Self::CLASSES - 1)] * squares as u32
    }

    /// Cost of an error that stays.
    pub fn error(&self, squared: u32) -> u32 {
        ((u64::from(squared) * u64::from(self.error)) >> 16).min(1 << 28) as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worse_predictions_cost_more() {
        for quantizer in [1, 40, 100, 200, 255] {
            let costs = Costs::new(quantizer);
            let sums = [0, 1, 2, 5, 9, 17, 40, 100, 1000, 5000, 16000, 17000, 100_000];
            let residuals = sums.map(|sum| costs.residual(sum * 4, 4));
            assert!(residuals.is_sorted(), "{residuals:?}");
            assert!(sums.map(|sum| costs.error(sum)).is_sorted());
        }
    }
}
