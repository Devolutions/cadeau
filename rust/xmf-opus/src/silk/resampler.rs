//! Conversion between sampling rates.

use super::fixed::{rshift_round, sat16, smlawb, smulwb, smulww, Factor4};
use super::tables::{
    RESAMPLER_1_2_COEFS, RESAMPLER_1_3_COEFS, RESAMPLER_1_4_COEFS, RESAMPLER_1_6_COEFS, RESAMPLER_2_3_COEFS,
    RESAMPLER_2_3_COEFS_LQ, RESAMPLER_3_4_COEFS, RESAMPLER_FRAC_FIR_12,
};
use super::SilkError;
use wide::{i16x8, i32x4};

const MAX_BATCH_MS: usize = 10;
const MAX_BATCH: usize = MAX_BATCH_MS * 48;
const ORDER_FIR_0: usize = 18;
const ORDER_FIR_1: usize = 24;
const ORDER_FIR_2: usize = 36;
const ORDER_FIR_12: usize = 8;

/// The filters of [`RESAMPLER_FRAC_FIR_12`], which has only one half of each: the other one is in its mirror image.
static INTERPOLATION: [i16x8; 12] = {
    let mut filters = [i16x8::ZERO; 12];
    let mut i = 0;
    while i < filters.len() {
        let (rise, fall) = (&RESAMPLER_FRAC_FIR_12[i], &RESAMPLER_FRAC_FIR_12[11 - i]);
        filters[i] = i16x8::new([rise[0], rise[1], rise[2], rise[3], fall[3], fall[2], fall[1], fall[0]]);
        i += 1;
    }
    filters
};

/// Delays, in input samples, that make all the conversions of the encoder equally late. By input and output rate.
const ENCODER_DELAYS: [[u8; 3]; 5] = [[6, 0, 3], [0, 7, 3], [0, 1, 10], [0, 2, 6], [18, 10, 12]];
/// The same for the decoder.
const DECODER_DELAYS: [[u8; 5]; 3] = [[4, 0, 2, 0, 0], [0, 9, 4, 7, 4], [0, 3, 12, 7, 7]];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Direction {
    /// From the rate of the caller to an internal one.
    Encode,
    /// From an internal rate to the one of the caller.
    Decode,
}

#[derive(Clone, Copy, Debug)]
enum Method {
    Copy,
    /// Doubles the rate.
    Up2,
    /// Doubles the rate, then interpolates.
    UpInterpolate,
    /// Low-pass filter, then interpolation.
    Down {
        order: usize,
        fractions: i32,
        coefficients: &'static [i16],
    },
}

#[derive(Clone, Debug)]
pub(super) struct Resampler {
    method: Method,
    iir: [i32; 6],
    fir_up: [i16; ORDER_FIR_12],
    fir_down: [i32; ORDER_FIR_2],
    delayed: [i16; 48],
    delay: usize,
    in_khz: usize,
    out_khz: usize,
    /// Input samples per output sample.
    ratio_q16: i32,
    /// The coefficients of a symmetric filter, without those that do not fill a vector.
    symmetric: [Factor4; ORDER_FIR_2 / 2 / 4],
}

fn rate_index(rate: i32) -> Result<usize, SilkError> {
    match rate {
        8000 => Ok(0),
        12000 => Ok(1),
        16000 => Ok(2),
        24000 => Ok(3),
        48000 => Ok(4),
        _ => Err(SilkError::SampleRate),
    }
}

impl Resampler {
    /// Prepares a conversion between two rates, in Hz.
    pub(super) fn new(rate_in: i32, rate_out: i32, direction: Direction) -> Result<Self, SilkError> {
        let (index_in, index_out) = (rate_index(rate_in)?, rate_index(rate_out)?);
        let delay = match direction {
            Direction::Encode => ENCODER_DELAYS[index_in].get(index_out),
            Direction::Decode => DECODER_DELAYS.get(index_in).map(|delays| &delays[index_out]),
        };
        let &delay = delay.ok_or(SilkError::SampleRate)?;

        let down = |order, fractions, coefficients| Method::Down {
            order,
            fractions,
            coefficients,
        };
        let method = if rate_out == rate_in {
            Method::Copy
        } else if rate_out == 2 * rate_in {
            Method::Up2
        } else if rate_out > rate_in {
            Method::UpInterpolate
        } else if rate_out * 4 == rate_in * 3 {
            down(ORDER_FIR_0, 3, &RESAMPLER_3_4_COEFS)
        } else if rate_out * 3 == rate_in * 2 {
            down(ORDER_FIR_0, 2, &RESAMPLER_2_3_COEFS)
        } else if rate_out * 2 == rate_in {
            down(ORDER_FIR_1, 1, &RESAMPLER_1_2_COEFS)
        } else if rate_out * 3 == rate_in {
            down(ORDER_FIR_2, 1, &RESAMPLER_1_3_COEFS)
        } else if rate_out * 4 == rate_in {
            down(ORDER_FIR_2, 1, &RESAMPLER_1_4_COEFS)
        } else {
            down(ORDER_FIR_2, 1, &RESAMPLER_1_6_COEFS)
        };

        let up2 = u32::from(matches!(method, Method::UpInterpolate));
        let mut ratio_q16 = ((rate_in << (14 + up2)) / rate_out) << 2;
        while smulww(ratio_q16, rate_out) < rate_in << up2 {
            ratio_q16 += 1;
        }
        let mut symmetric = [Factor4::new(0); ORDER_FIR_2 / 2 / 4];
        if let Method::Down {
            fractions: 1,
            coefficients,
            ..
        } = method
        {
            for (factor, c) in symmetric.iter_mut().zip(coefficients[2..].chunks_exact(4)) {
                *factor = Factor4::from_array([c[0], c[1], c[2], c[3]]);
            }
        }
        Ok(Self {
            symmetric,
            method,
            iir: [0; 6],
            fir_up: [0; ORDER_FIR_12],
            fir_down: [0; ORDER_FIR_2],
            delayed: [0; 48],
            delay: usize::from(delay),
            in_khz: rate_in as usize / 1000,
            out_khz: rate_out as usize / 1000,
            ratio_q16,
        })
    }

    /// Converts a whole number of milliseconds.
    pub(super) fn process(&mut self, out: &mut [i16], input: &[i16]) {
        debug_assert!(input.len() >= self.in_khz && input.len() % self.in_khz == 0);
        debug_assert_eq!(out.len() / self.out_khz, input.len() / self.in_khz);

        // The first millisecond is made of the delayed samples and of new ones.
        let new = self.in_khz - self.delay;
        let mut first = [0; 48];
        let first = &mut first[..self.in_khz];
        first[..self.delay].copy_from_slice(&self.delayed[..self.delay]);
        first[self.delay..].copy_from_slice(&input[..new]);
        let (out_first, out_rest) = out.split_at_mut(self.out_khz);
        let (rest, delayed) = input[new..].split_at(input.len() - self.in_khz);
        self.convert(out_first, first);
        self.convert(out_rest, rest);
        self.delayed[..self.delay].copy_from_slice(delayed);
    }

    fn convert(&mut self, out: &mut [i16], input: &[i16]) {
        if input.is_empty() {
            return;
        }
        match self.method {
            Method::Copy => out.copy_from_slice(input),
            Method::Up2 => up2(&mut self.iir, out, input),
            Method::UpInterpolate => self.up_interpolate(out, input),
            Method::Down {
                order: ORDER_FIR_0,
                fractions,
                coefficients,
            } => self.down::<ORDER_FIR_0>(out, input, coefficients, |samples, coefficients, position| {
                down_fractional(samples, coefficients, position, fractions)
            }),
            Method::Down {
                order: ORDER_FIR_1,
                coefficients,
                ..
            } => {
                let factors = self.symmetric;
                self.down::<ORDER_FIR_1>(out, input, coefficients, |samples, coefficients, _| {
                    down_symmetric(samples, coefficients, &factors)
                });
            }
            Method::Down { coefficients, .. } => {
                let factors = self.symmetric;
                self.down::<ORDER_FIR_2>(out, input, coefficients, |samples, coefficients, _| {
                    down_symmetric(samples, coefficients, &factors)
                });
            }
        }
    }

    fn up_interpolate(&mut self, out: &mut [i16], input: &[i16]) {
        let mut buffer = [0; 2 * MAX_BATCH_MS * 16 + ORDER_FIR_12];
        buffer[..ORDER_FIR_12].copy_from_slice(&self.fir_up);
        let mut out = out.iter_mut();
        for input in input.chunks(self.in_khz * MAX_BATCH_MS) {
            let doubled = 2 * input.len();
            up2(&mut self.iir, &mut buffer[ORDER_FIR_12..][..doubled], input);
            let positions = (0..(doubled as i32) << 16).step_by(self.ratio_q16 as usize);
            for (position, out) in positions.zip(&mut out) {
                let table = smulwb(position & 0xFFFF, 12) as usize;
                let samples = &buffer[(position >> 16) as usize..][..ORDER_FIR_12];
                let sums_q15 = i16x8::from_slice_unaligned(samples).dot(INTERPOLATION[table]);
                *out = sat16(rshift_round(sums_q15.reduce_add(), 15));
            }
            buffer.copy_within(doubled..doubled + ORDER_FIR_12, 0);
        }
        self.fir_up.copy_from_slice(&buffer[..ORDER_FIR_12]);
    }

    /// `filter` gets the samples, the coefficients and the position between the samples.
    #[inline]
    fn down<const ORDER: usize>(
        &mut self,
        out: &mut [i16],
        input: &[i16],
        coefficients: &[i16],
        filter: impl Fn(&[i32; ORDER], &[i16], i32) -> i32,
    ) {
        let (ar, fir) = coefficients.split_at(2);
        let mut buffer = [0; MAX_BATCH + ORDER_FIR_2];
        buffer[..ORDER].copy_from_slice(&self.fir_down[..ORDER]);
        let mut out = out.iter_mut();
        for input in input.chunks(self.in_khz * MAX_BATCH_MS) {
            let length = input.len();
            low_pass(&mut self.iir, &mut buffer[ORDER..][..length], input, ar);
            let positions = (0..(length as i32) << 16).step_by(self.ratio_q16 as usize);
            for (position, out) in positions.zip(&mut out) {
                let samples = buffer[(position >> 16) as usize..][..ORDER]
                    .try_into()
                    .expect("the slice has this length");
                *out = sat16(rshift_round(filter(samples, fir, position & 0xFFFF), 6));
            }
            buffer.copy_within(length..length + ORDER, 0);
        }
        self.fir_down[..ORDER].copy_from_slice(&buffer[..ORDER]);
    }
}

/// Interpolates with a filter that depends on the position between the samples.
#[inline]
fn down_fractional(samples: &[i32; ORDER_FIR_0], coefficients: &[i16], position_q16: i32, fractions: i32) -> i32 {
    const HALF: usize = ORDER_FIR_0 / 2;
    let index = smulwb(position_q16, fractions) as usize;
    let rise = &coefficients[HALF * index..][..HALF];
    let fall = &coefficients[HALF * (fractions as usize - 1 - index)..][..HALF];
    let mut sum_q6 = 0;
    for (&s, &c) in samples.iter().zip(rise) {
        sum_q6 = smlawb(sum_q6, s, i32::from(c));
    }
    for (&s, &c) in samples.iter().rev().zip(fall) {
        sum_q6 = smlawb(sum_q6, s, i32::from(c));
    }
    sum_q6
}

/// The first samples have the same coefficients as the last ones. `factors` has them too, as far as they fill vectors.
#[inline]
fn down_symmetric<const ORDER: usize>(samples: &[i32; ORDER], coefficients: &[i16], factors: &[Factor4]) -> i32 {
    let half = ORDER / 2;
    let whole = half & !3;
    let mut sums_q6 = i32x4::ZERO;
    for (i, factor) in (0..whole).step_by(4).zip(factors) {
        let (a, b) = (&samples[i..i + 4], &samples[ORDER - i - 4..ORDER - i]);
        let sums = i32x4::new([a[0], a[1], a[2], a[3]]) + i32x4::new([b[3], b[2], b[1], b[0]]);
        sums_q6 += factor.smulwb(sums);
    }
    let mut sum_q6 = sums_q6.reduce_add();
    for i in whole..half {
        let sum = samples[i].wrapping_add(samples[ORDER - 1 - i]);
        sum_q6 = smlawb(sum_q6, sum, i32::from(coefficients[i]));
    }
    sum_q6
}

/// Second order recursive filter. The output has 8 fractional bits.
fn low_pass(state: &mut [i32], out_q8: &mut [i32], input: &[i16], a_q14: &[i16]) {
    let (a0, a1) = (i32::from(a_q14[0]), i32::from(a_q14[1]));
    for (out, &x) in out_q8.iter_mut().zip(input) {
        let sum = state[0].wrapping_add(i32::from(x) << 8);
        *out = sum;
        let sum = sum << 2;
        state[0] = smlawb(state[1], sum, a0);
        state[1] = smulwb(sum, a1);
    }
}

/// Halves the rate with two all-pass filters. The history before the input is silence.
pub(super) fn half_rate(out: &mut [i16], input: &[i16]) {
    const A0: i32 = 9872;
    const A1: i32 = 39809 - 65536;
    let mut state = [0i32; 2];
    for (out, input) in out.iter_mut().zip(input.chunks_exact(2)) {
        let x = i32::from(input[0]) << 10;
        let y = x.wrapping_sub(state[0]);
        let y = smlawb(y, y, A1);
        let first = state[0].wrapping_add(y);
        state[0] = x.wrapping_add(y);

        let x = i32::from(input[1]) << 10;
        let y = smulwb(x.wrapping_sub(state[1]), A0);
        let second = state[1].wrapping_add(y);
        state[1] = x.wrapping_add(y);
        *out = sat16(rshift_round(first.wrapping_add(second), 11));
    }
}

/// Converts from 12 to 8 kHz with a simple filter. The history before the input is silence.
pub(super) fn two_thirds_rate(out: &mut [i16], input: &[i16]) {
    const ORDER: usize = 4;
    const BATCH: usize = 120;
    let (ar, fir) = RESAMPLER_2_3_COEFS_LQ.split_at(2);
    let mut state = [0; 2];
    let mut buffer = [0; ORDER + BATCH];
    let interpolate = |samples: &[i32], order: [usize; ORDER]| {
        let mut sum_q6 = 0;
        for (&s, k) in samples.iter().zip(order) {
            sum_q6 = smlawb(sum_q6, s, i32::from(fir[k]));
        }
        sat16(rshift_round(sum_q6, 6))
    };
    for (out, input) in out.chunks_mut(BATCH / 3 * 2).zip(input.chunks(BATCH)) {
        let length = input.len();
        low_pass(&mut state, &mut buffer[ORDER..][..length], input, ar);
        for (out, samples) in out.chunks_exact_mut(2).zip(buffer.windows(ORDER + 1).step_by(3)) {
            out[0] = interpolate(samples, [0, 1, 3, 2]);
            out[1] = interpolate(&samples[1..], [2, 3, 1, 0]);
        }
        buffer.copy_within(length.., 0);
    }
}

/// Doubles the rate with two chains of all-pass filters.
fn up2(state: &mut [i32; 6], out: &mut [i16], input: &[i16]) {
    /// The last coefficient of a chain stands for `1 + c`.
    const CHAINS: [[i32; 3]; 2] = [[1746, 14986, 39083 - 65536], [6854, 25769, 55542 - 65536]];
    let [a0, a1, a2, b0, b1, b2] = *state;
    let mut states = [[a0, a1, a2], [b0, b1, b2]];
    for (out, &x) in out.chunks_exact_mut(2).zip(input) {
        let x = i32::from(x) << 10;
        for (out, (state, c)) in out.iter_mut().zip(states.iter_mut().zip(&CHAINS)) {
            let y = smulwb(x.wrapping_sub(state[0]), c[0]);
            let first = state[0].wrapping_add(y);
            state[0] = x.wrapping_add(y);

            let y = smulwb(first.wrapping_sub(state[1]), c[1]);
            let second = state[1].wrapping_add(y);
            state[1] = first.wrapping_add(y);

            let y = second.wrapping_sub(state[2]);
            let y = smlawb(y, y, c[2]);
            let third = state[2].wrapping_add(y);
            state[2] = second.wrapping_add(y);
            *out = sat16(rshift_round(third, 10));
        }
    }
    let [[a0, a1, a2], [b0, b1, b2]] = states;
    *state = [a0, a1, a2, b0, b1, b2];
}

const _: () = assert!(ENCODER_DELAYS.len() == 5);

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_constant_signal_stays_constant() {
        for (rate_in, rate_out, direction) in [
            (8000, 48000, Direction::Decode),
            (12000, 16000, Direction::Decode),
            (16000, 24000, Direction::Decode),
            (16000, 8000, Direction::Decode),
            (48000, 16000, Direction::Encode),
            (48000, 8000, Direction::Encode),
            (24000, 16000, Direction::Encode),
            (16000, 12000, Direction::Encode),
            (8000, 16000, Direction::Encode),
        ] {
            let mut resampler = Resampler::new(rate_in, rate_out, direction).expect("known rates");
            let input = vec![1000; rate_in as usize / 50];
            let mut out = vec![0; rate_out as usize / 50];
            resampler.process(&mut out, &input);
            resampler.process(&mut out, &input);
            assert!(
                out.iter().all(|&x| (990..1010).contains(&x)),
                "{rate_in} {rate_out} {out:?}"
            );
        }
        assert!(Resampler::new(44100, 16000, Direction::Encode).is_err());
        assert!(Resampler::new(48000, 24000, Direction::Encode).is_err());
    }
}
