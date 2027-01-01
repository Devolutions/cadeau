//! Quantizers and their tables (`vp9_quantize.c`, `vpx_dsp/quantize.c`).

use std::sync::OnceLock;

use bytemuck::cast;
use wide::{i16x8, i32x4, u16x8, u64x2, CmpGt, CmpLt};
use xmf_vp9_avx2::Avx2;

use super::dsp::{sum_of, sums_of_pairs};
use super::quantize_avx2::Quantize;
use crate::codec::spec_tables::{AC_QLOOKUP, DC_QLOOKUP};
use crate::codec::tables::{scan, TX_32X32};
use crate::lanes::{load, store};

/// Quantizer index of each of the 64 levels that a configuration can name.
pub fn quantizer_to_qindex(quantizer: u32) -> i32 {
    match quantizer {
        0..=61 => quantizer as i32 * 4,
        62 => 249,
        _ => 255,
    }
}

/// Step size of the coefficients other than the first one.
pub fn ac_quant(qindex: i32) -> i32 {
    AC_QLOOKUP[qindex.clamp(0, 255) as usize]
}

/// Step size of the first coefficient.
pub fn dc_quant(qindex: i32) -> i32 {
    DC_QLOOKUP[qindex.clamp(0, 255) as usize]
}

/// How to quantize one kind of coefficient.
#[derive(Clone, Copy, Debug, Default)]
struct Step {
    /// Smaller coefficients become zero.
    zero_bin: i32,
    round: i32,
    /// The inverse of the step size is `(65536 + factor) / 2^(16 + log2)`.
    factor: i32,
    log2: u32,
    /// The same as `zero_bin` for the faster variant.
    fast_zero_bin: i32,
    fast_round: i32,
    fast_factor: i32,
    size: i32,
}

impl Step {
    fn new(qindex: i32, is_dc: bool) -> Self {
        let size = if is_dc { dc_quant(qindex) } else { ac_quant(qindex) };
        let zero_bin_factor = match qindex {
            0 => 64,
            _ if dc_quant(qindex) < 148 => 84,
            _ => 80,
        };
        let round_factor = if qindex == 0 { 64 } else { 48 };
        let fast_round_factor = match (qindex, is_dc) {
            (0, _) => 64,
            (_, true) => 48,
            (_, false) => 42,
        };
        let log2 = size.ilog2();
        let fast_round = (fast_round_factor * size) >> 7;
        let fast_factor = (1 << 16) / size;
        Step {
            zero_bin: (zero_bin_factor * size + 64) >> 7,
            round: (round_factor * size) >> 7,
            factor: 1 + (1 << (16 + log2)) / size - (1 << 16),
            log2,
            // The product with the factor must have more than 16 bits.
            fast_zero_bin: ((1 << 16) + fast_factor - 1) / fast_factor - fast_round,
            fast_round,
            fast_factor,
            size,
        }
    }
}

/// The steps of eight coefficients. All the values have 16 bits, because a step is at least 4.
#[derive(Clone, Copy, Debug)]
pub struct Steps {
    pub zero_bin: i16x8,
    pub round: i16x8,
    pub factor: i16x8,
    /// `2^(16 - log2)`
    pub scale: i16x8,
    pub fast_zero_bin: i16x8,
    pub fast_round: i16x8,
    pub fast_factor: i16x8,
    pub size: i16x8,
}

impl Steps {
    /// The first coefficient of a transform block is at the positions `firsts`.
    fn new(first: &Step, others: &Step, firsts: &[usize]) -> Self {
        let lanes = |value: fn(&Step) -> i32| {
            let mut lanes = [value(others) as i16; 8];
            for &position in firsts {
                lanes[position] = value(first) as i16;
            }
            i16x8::new(lanes)
        };
        Steps {
            zero_bin: lanes(|step| step.zero_bin),
            round: lanes(|step| step.round),
            factor: lanes(|step| step.factor),
            scale: lanes(|step| 1 << (16 - step.log2)),
            fast_zero_bin: lanes(|step| step.fast_zero_bin),
            fast_round: lanes(|step| step.fast_round),
            fast_factor: lanes(|step| step.fast_factor),
            size: lanes(|step| step.size),
        }
    }

    /// Levels of the coefficients with these magnitudes.
    #[inline(always)]
    fn quantize(&self, magnitudes: i16x8) -> i16x8 {
        let rounded = magnitudes.saturating_add(self.round);
        let scaled = i16x8::mul_keep_high(rounded, self.factor) + rounded;
        let levels = i16x8::mul_keep_high(scaled, self.scale);
        !magnitudes.cmp_lt(self.zero_bin) & levels
    }

    #[inline(always)]
    fn quantize_large(&self, magnitudes: i16x8) -> i16x8 {
        let rounded = magnitudes.saturating_add(halve_up(self.round));
        let scaled = i16x8::mul_keep_high(rounded, self.factor) + rounded;
        let levels = double_high_product(scaled, self.scale);
        !magnitudes.cmp_lt(halve_up(self.zero_bin)) & levels
    }

    #[inline(always)]
    fn quantize_fast(&self, magnitudes: i16x8) -> i16x8 {
        i16x8::mul_keep_high(magnitudes.saturating_add(self.fast_round), self.fast_factor)
    }

    #[inline(always)]
    fn quantize_fast_large(&self, magnitudes: i16x8) -> i16x8 {
        let rounded = magnitudes.saturating_add(halve_up(self.fast_round));
        let levels = double_high_product(rounded, self.fast_factor);
        !magnitudes.cmp_lt(self.size >> 2) & levels
    }
}

/// Magnitudes and signs. A negative sign is -1, and a positive one 0.
#[inline(always)]
fn split(coefficients: i16x8) -> (i16x8, i16x8) {
    let signs = coefficients >> 15;
    ((coefficients ^ signs) - signs, signs)
}

#[inline(always)]
fn halve_up(values: i16x8) -> i16x8 {
    (values + i16x8::ONE) >> 1
}

/// `(a * b) >> 15`
#[inline(always)]
fn double_high_product(a: i16x8, b: i16x8) -> i16x8 {
    let low: u16x8 = cast(a * b);
    (i16x8::mul_keep_high(a, b) << 1) | cast::<u16x8, i16x8>(low >> 15)
}

/// Where the output of a quantizer goes.
pub struct Quantized<'a> {
    pub levels: &'a mut [i16],
    pub dequantized: &'a mut [i32],
}

/// Quantizers of one quantizer index. The three planes use the same one.
#[derive(Clone, Copy, Debug)]
pub struct Quantizer {
    dc: Step,
    ac: Step,
    /// Steps of the first eight coefficients.
    first: Steps,
    /// Steps of the first four coefficients of two blocks.
    firsts: Steps,
    others: Steps,
    /// For each transform size, the residuals with less energy than this have no levels but zeros.
    empty_below: [u32; 4],
}

/// Number of coefficients of the largest transform, whose levels are half as large.
const LARGE: usize = 32 * 32;

/// Fewest coefficients for vectors of 32 bytes.
const SMALLEST_WIDE: usize = 8 * 8;

/// Most that the rounding steps of the forward transform of each size can add to a coefficient.
///
/// These are the sums of the largest errors of the steps, each times its weight in the coefficient.
const ROUNDING_ERRORS: [i32; 4] = [2, 9, 26, 23];

impl Quantizer {
    pub fn new(qindex: i32) -> Self {
        let (dc, ac) = (Step::new(qindex, true), Step::new(qindex, false));
        // Both quantizers give zeros for smaller magnitudes.
        let limits = [dc, ac].map(|step| step.zero_bin.min(step.size - step.fast_round));
        let limit = limits[0].min(limits[1]);
        let empty_below = std::array::from_fn(|tx_size| {
            // Without the rounding, the energy of the coefficients is 64 times the one of the residual, or 16 times for
            // the largest size. No coefficient has more than all of it.
            let (limit, scale) = if tx_size == usize::from(TX_32X32) {
                ((limit - 1) / 2, 16)
            } else {
                (limit, 64)
            };
            let largest = (limit - ROUNDING_ERRORS[tx_size]).max(0);
            // A residual without any energy only gives zeros.
            ((largest * largest) as u32).div_ceil(scale).max(1)
        });
        Quantizer {
            empty_below,
            dc,
            ac,
            first: Steps::new(&dc, &ac, &[0]),
            firsts: Steps::new(&dc, &ac, &[0, 4]),
            others: Steps::new(&ac, &ac, &[]),
        }
    }

    /// Step sizes of the first coefficient and of the others.
    pub fn steps(&self) -> [i32; 2] {
        [self.dc.size, self.ac.size]
    }

    /// Squares of the limits under which coefficients become zero.
    pub fn thresholds(&self) -> [u32; 2] {
        [self.dc.zero_bin, self.ac.zero_bin].map(|v| (v * v) as u32)
    }

    /// Whether all the levels of a residual are certainly zeros. This takes less time than to find them.
    #[inline]
    pub fn gives_only_zeros(&self, energy: u32, tx_size: u8) -> bool {
        energy < self.empty_below[usize::from(tx_size)]
    }

    /// Quantizes a transform block, and returns the position after the last level that is not zero.
    pub fn quantize(&self, coefficients: &[i16], out: Quantized<'_>, tx_size: u8, tx_type: u8) -> u16 {
        self.dispatch::<false>(coefficients, out, scan_positions(tx_size, tx_type))
    }

    /// The faster and less precise variant. It always takes the order of the DCT.
    pub fn quantize_fast(&self, coefficients: &[i16], out: Quantized<'_>, tx_size: u8) -> u16 {
        self.dispatch::<true>(coefficients, out, scan_positions(tx_size, 0))
    }

    #[inline(always)]
    fn dispatch<const IS_FAST: bool>(&self, coefficients: &[i16], out: Quantized<'_>, positions: &[i16]) -> u16 {
        if positions.len() >= SMALLEST_WIDE {
            if let Some(avx2) = Avx2::detect() {
                let steps = [&self.first, &self.others];
                return if positions.len() == LARGE {
                    avx2.run(Quantize::<true, IS_FAST> {
                        steps,
                        coefficients,
                        positions,
                        out,
                    })
                } else {
                    avx2.run(Quantize::<false, IS_FAST> {
                        steps,
                        coefficients,
                        positions,
                        out,
                    })
                };
            }
        }
        self.quantize_narrow::<IS_FAST>(coefficients, out, positions)
    }

    /// With vectors of 16 bytes.
    #[inline(always)]
    fn quantize_narrow<const IS_FAST: bool>(&self, coefficients: &[i16], out: Quantized<'_>, positions: &[i16]) -> u16 {
        match (positions.len() == LARGE, IS_FAST) {
            (false, false) => self.run::<false>(coefficients, out, positions, |steps| steps.zero_bin, Steps::quantize),
            (true, false) => self.run::<true>(
                coefficients,
                out,
                positions,
                |steps| halve_up(steps.zero_bin),
                Steps::quantize_large,
            ),
            (false, true) => self.run::<false>(
                coefficients,
                out,
                positions,
                |steps| steps.fast_zero_bin,
                Steps::quantize_fast,
            ),
            (true, true) => self.run::<true>(
                coefficients,
                out,
                positions,
                |steps| steps.size >> 2,
                Steps::quantize_fast_large,
            ),
        }
    }

    /// Sum of the levels of [`quantize_fast`](Self::quantize_fast), and error of the coefficients, for transforms of up to
    /// 16x16 samples. Only the first coefficient needs to be at its place.
    #[inline(always)]
    pub fn estimate(&self, coefficients: &[i16x8]) -> (i32, i64) {
        let (sum, errors) = self.estimate_with(&self.first, coefficients);
        (sum, sum_of(errors))
    }

    /// Like [`estimate`](Self::estimate), for two blocks of 4x4 samples. The first one is in the first half of each vector.
    /// Gives the error of each block.
    #[inline(always)]
    pub fn estimate_pair(&self, coefficients: &[i16x8; 4]) -> (i32, [i64; 2]) {
        let (sum, errors) = self.estimate_with(&self.firsts, coefficients);
        (sum, cast(errors))
    }

    #[inline(always)]
    fn estimate_with(&self, first: &Steps, coefficients: &[i16x8]) -> (i32, u64x2) {
        let mut steps = first;
        // An error is at most twice the size of a step, which is less than 2048. The sums of the squares fit in 32 bits
        // for 256 coefficients.
        let (mut sum, mut errors) = (i32x4::ZERO, i32x4::ZERO);
        for &coefficients in coefficients {
            let (magnitudes, signs) = split(coefficients);
            let levels = steps.quantize_fast(magnitudes);
            sum += levels.dot(i16x8::ONE);
            // The dequantized values have 16 bits with their sign.
            let largest: u16x8 = cast(i16x8::splat(i16::MAX) - signs);
            let products: u16x8 = cast(levels * steps.size);
            // The smallest of the two.
            let dequantized = products - products.saturating_sub(largest);
            let error = magnitudes - cast::<u16x8, i16x8>(dequantized);
            errors += error.dot(error);
            steps = &self.others;
        }
        (sum.reduce_add(), sums_of_pairs(errors))
    }

    /// `zero_bin` gives magnitudes under which the levels are zeros. The dequantized coefficients of large transforms are
    /// half as large.
    #[inline(always)]
    fn run<const IS_LARGE: bool>(
        &self,
        coefficients: &[i16],
        out: Quantized<'_>,
        positions: &[i16],
        zero_bin: impl Fn(&Steps) -> i16x8,
        quantize: impl Fn(&Steps, i16x8) -> i16x8,
    ) -> u16 {
        let len = positions.len();
        let outputs = out.levels[..len]
            .chunks_exact_mut(8)
            .zip(out.dequantized[..len].chunks_exact_mut(8));
        let inputs = coefficients[..len].chunks_exact(8).zip(positions.chunks_exact(8));
        let mut steps = &self.first;
        let mut end = i16x8::ZERO;
        for ((coefficients, positions), (levels, dequantized)) in inputs.zip(outputs) {
            let (magnitudes, signs) = split(load(coefficients));
            // Most of the coefficients of a transform are small.
            if magnitudes.cmp_lt(zero_bin(steps)).move_mask() == 0xFF {
                levels.fill(0);
                dequantized.fill(0);
            } else {
                let magnitudes = quantize(steps, magnitudes);
                let values = (magnitudes ^ signs) - signs;
                store(values, levels);
                let mut products = values.mul_widen(steps.size);
                if IS_LARGE {
                    // Toward zero.
                    products = (products - (products >> 31)) >> 1;
                }
                dequantized.copy_from_slice(products.as_array_ref());
                end = end.max(magnitudes.cmp_gt(i16x8::ZERO) & load(positions));
            }
            steps = &self.others;
        }
        end.to_array().into_iter().fold(0, i16::max) as u16
    }
}

/// For each coefficient, its position in the scan order plus one.
fn scan_positions(tx_size: u8, tx_type: u8) -> &'static [i16] {
    static POSITIONS: OnceLock<Vec<Vec<i16>>> = OnceLock::new();
    let all = POSITIONS.get_or_init(|| {
        (0..16)
            .map(|i| {
                let order = scan(i / 4, i % 4);
                let mut positions = vec![0; order.len()];
                for (position, &coefficient) in order.iter().enumerate() {
                    positions[usize::from(coefficient)] = position as i16 + 1;
                }
                positions
            })
            .collect()
    });
    &all[usize::from(tx_size * 4 + tx_type)]
}

#[cfg(test)]
mod tests {
    use super::super::dsp::{block_error, energy};
    use super::super::forward::{forward_transform, in_rows};
    use super::*;

    /// The definition of libvpx, for one coefficient.
    fn quantize_one(step: &Step, coefficient: i32, is_large: bool) -> i32 {
        let halve = |value: i32| if is_large { (value + 1) >> 1 } else { value };
        let magnitude = coefficient.abs();
        if magnitude < halve(step.zero_bin) {
            return 0;
        }
        let rounded = (magnitude + halve(step.round)).min(i32::from(i16::MAX));
        let scaled = ((rounded * step.factor) >> 16) + rounded;
        let level = (scaled * (1 << (16 - step.log2))) >> if is_large { 15 } else { 16 };
        level * coefficient.signum()
    }

    #[test]
    fn the_width_of_the_vectors_does_not_change_the_result() {
        fn check<const IS_FAST: bool>(quantizer: &Quantizer, coefficients: &[i16], positions: &[i16]) {
            let len = positions.len();
            let run = |is_narrow| {
                let (mut levels, mut dequantized) = (vec![1; len], vec![1; len]);
                let out = Quantized {
                    levels: &mut levels,
                    dequantized: &mut dequantized,
                };
                let end = if is_narrow {
                    quantizer.quantize_narrow::<IS_FAST>(coefficients, out, positions)
                } else {
                    quantizer.dispatch::<IS_FAST>(coefficients, out, positions)
                };
                (end, levels, dequantized)
            };
            assert!(run(false) == run(true), "{len} coefficients, IS_FAST = {IS_FAST}");
        }

        for qindex in 0..=255 {
            let quantizer = Quantizer::new(qindex);
            for i in 0..16 {
                let positions = scan_positions(i / 4, i % 4);
                // From coefficients that are nearly all small to large ones.
                for limit in [ac_quant(qindex) / 2, 3 * ac_quant(qindex), 32_767] {
                    let coefficients: Vec<i16> = (0..positions.len() as i32)
                        .map(|i| ((i * 7919 + (i / 40) * 31 + qindex * 104_729) % (2 * limit + 1) - limit) as i16)
                        .collect();
                    check::<false>(&quantizer, &coefficients, positions);
                    check::<true>(&quantizer, &coefficients, positions);
                }
            }
        }
    }

    #[test]
    fn all_coefficients_are_quantized_like_libvpx() {
        let (mut levels, mut dequantized) = ([0; 1024], [0; 1024]);
        for qindex in 0..=255 {
            let quantizer = Quantizer::new(qindex);
            for tx_size in [0, 3] {
                let len = 16 << (2 * tx_size);
                let coefficients: Vec<i16> = (0..len)
                    .map(|i| ((i * 7919 + qindex * 104_729) % 65_535 - 32_767) as i16)
                    .collect();
                let out = Quantized {
                    levels: &mut levels,
                    dequantized: &mut dequantized,
                };
                let end = quantizer.quantize(&coefficients, out, tx_size, 0);
                for (i, &coefficient) in coefficients.iter().enumerate() {
                    let step = if i == 0 { &quantizer.dc } else { &quantizer.ac };
                    let level = quantize_one(step, coefficient.into(), tx_size == TX_32X32);
                    let divisor = if tx_size == TX_32X32 { 2 } else { 1 };
                    assert_eq!(i32::from(levels[i]), level, "{coefficient} with {qindex}");
                    assert_eq!(
                        dequantized[i],
                        level * step.size / divisor,
                        "{coefficient} with {qindex}"
                    );
                }
                let last = scan(tx_size, 0).iter().rposition(|&i| levels[usize::from(i)] != 0);
                assert_eq!(usize::from(end), last.map_or(0, |last| last + 1));
            }
        }
    }

    #[test]
    fn estimates_are_those_of_the_fast_quantizer() {
        let (mut levels, mut dequantized) = ([0; 256], [0; 256]);
        for qindex in 0..=255 {
            let quantizer = Quantizer::new(qindex);
            for scale in [1, 100, 251] {
                // The last ones go beyond 16 bits when they are dequantized.
                let coefficients: Vec<i16> = (0..256).map(|i| (i - 128) * scale + (i % 5 - 2) * scale / 2).collect();
                let out = Quantized {
                    levels: &mut levels,
                    dequantized: &mut dequantized,
                };
                quantizer.quantize_fast(&coefficients, out, 2);
                let sum = levels.iter().map(|&level| i32::from(level).abs()).sum();
                let (error, _) = block_error(&coefficients, &dequantized);
                let lanes: Vec<i16x8> = coefficients.chunks_exact(8).map(load).collect();
                assert_eq!(quantizer.estimate(&lanes), (sum, error));
            }
        }
    }

    /// A residual with a single frequency has almost all its energy in one coefficient.
    #[test]
    fn residuals_with_little_energy_give_only_zeros() {
        let (mut coefficients, mut levels, mut dequantized) = ([0; 1024], [0; 1024], [0; 1024]);
        let mut any_level = |quantizer: &Quantizer, residual: &[i16], tx_size: u8, tx_type: u8| {
            let len = residual.len();
            forward_transform(
                &in_rows(residual, 4 << tx_size),
                &mut coefficients[..len],
                tx_size,
                tx_type,
            );
            [false, true].into_iter().any(|is_fast| {
                let out = Quantized {
                    levels: &mut levels,
                    dequantized: &mut dequantized,
                };
                let end = if is_fast {
                    quantizer.quantize_fast(&coefficients[..len], out, tx_size)
                } else {
                    quantizer.quantize(&coefficients[..len], out, tx_size, tx_type)
                };
                end > 0
            })
        };
        for tx_size in 0..4u8 {
            let n = 4usize << tx_size;
            let wave = |frequency: usize, position: usize| {
                let angle = ((2 * position + 1) * frequency) as f64 * std::f64::consts::PI / (2 * n) as f64;
                angle.cos()
            };
            for qindex in [0, 1, 20, 60, 100, 140, 180, 220, 255] {
                let quantizer = Quantizer::new(qindex);
                let mut has_level_above = false;
                for (row, column) in (0..64).map(|i| (i / 8 % n, i % 8 * n / 8)) {
                    let residual = |amplitude: f64| -> Vec<i16> {
                        let value = |i: usize| wave(row, i / n) * wave(column, i % n) * amplitude;
                        (0..n * n).map(|i| value(i).round() as i16).collect()
                    };
                    let energy = |residual: &[i16]| energy(residual, n, n);
                    let tx_types = 0..if tx_size == TX_32X32 { 1 } else { 4 };
                    // The largest one that is certain to give zeros, and one with more energy.
                    let amplitudes = (1..=1000).map(|step| f64::from(step) / 4.0);
                    let last = amplitudes
                        .take_while(|&amplitude| quantizer.gives_only_zeros(energy(&residual(amplitude)), tx_size))
                        .last();
                    for tx_type in tx_types {
                        if let Some(last) = last {
                            assert!(
                                !any_level(&quantizer, &residual(last), tx_size, tx_type),
                                "size {tx_size}, type {tx_type}, quantizer {qindex}, frequencies {row} and {column}"
                            );
                        }
                        let more = residual(last.unwrap_or_default() * 1.2 + 6.0);
                        has_level_above |= any_level(&quantizer, &more, tx_size, tx_type);
                    }
                }
                assert!(
                    has_level_above,
                    "the limit is low for size {tx_size} and quantizer {qindex}"
                );
            }
        }
    }
}
