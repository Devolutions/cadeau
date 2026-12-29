//! The two ways to keep samples in memory: bytes for 8-bit frames, and 16-bit words for the others.

use bytemuck::cast;
use wide::{i16x8, u16x8, u8x16};

use super::frame::{Frame, Planes, Pool, Pools, Samples};
use super::transform::{self, Residual};
use super::transform8;
use crate::lanes::{load_samples, store_samples};

/// A sample of a plane.
pub trait Sample: Copy + Default + PartialEq + Into<i32> + Send + Sync + 'static {
    /// Limits a value to `0..=max`, where `max` is the largest sample of the frame.
    fn clip(value: i32, max: i32) -> Self;

    /// The average of two samples, rounded up.
    fn average(a: Self, b: Self) -> Self;

    /// `(a + 2 * b + c) / 4`, rounded.
    fn average3(a: Self, b: Self, c: Self) -> Self;

    /// Bits that the samples have beyond 8.
    fn extra_bits(bit_depth: u8) -> i32;

    /// The first eight samples.
    fn load(samples: &[Self]) -> i16x8;

    /// Stores eight values, which must be samples.
    fn store(values: i16x8, out: &mut [Self]);

    /// Adds the products of eight rows of samples with the taps, and stores them, rounded.
    fn filter_line<const W: usize>(rows: [&[Self; W]; 8], taps: &[i16x8; 8], max: i32, out: &mut [Self]);

    /// Inverse transforms the coefficients of a block and adds the result to its samples.
    fn add_residual(residual: &Residual<'_>, bit_depth: u8, out: &mut [Self], stride: usize);

    /// The planes of a frame, if it has samples of this type.
    fn planes(frame: &Frame) -> Option<&Planes<Self>>;

    fn wrap(planes: Planes<Self>) -> Samples;

    fn pool(pools: &Pools) -> &Pool<Self>;
}

/// The filter sums are modulo 2^16 and have an offset, so that they are in order when they are signed: no positive sum of
/// a filter reaches 0xc000, and the negative ones are all above it.
const OFFSET: i16 = 0x4000;

impl Sample for u8 {
    #[inline(always)]
    fn clip(value: i32, _max: i32) -> Self {
        value.clamp(0, 255) as u8
    }

    #[inline(always)]
    fn average(a: Self, b: Self) -> Self {
        ((u16::from(a) + u16::from(b) + 1) >> 1) as u8
    }

    #[inline(always)]
    fn average3(a: Self, b: Self, c: Self) -> Self {
        ((u16::from(a) + 2 * u16::from(b) + u16::from(c) + 2) >> 2) as u8
    }

    #[inline(always)]
    fn extra_bits(_bit_depth: u8) -> i32 {
        0
    }

    #[inline(always)]
    fn load(samples: &[Self]) -> i16x8 {
        load_samples::<8>(samples)
    }

    #[inline(always)]
    fn store(values: i16x8, out: &mut [Self]) {
        store_samples(values, out);
    }

    #[inline(always)]
    fn filter_line<const W: usize>(rows: [&[Self; W]; 8], taps: &[i16x8; 8], _max: i32, out: &mut [Self]) {
        let filter = |x: usize| {
            let mut sums = i16x8::splat(64 - OFFSET);
            for (row, &tap) in rows.iter().zip(taps) {
                sums += tap
                    * if W < 8 {
                        load_samples::<4>(&row[..])
                    } else {
                        load_samples::<8>(&row[x..])
                    };
            }
            // Negative sums become zero.
            let sums: u16x8 = cast(sums.max(i16x8::splat(-OFFSET)) + i16x8::splat(OFFSET));
            cast::<u16x8, i16x8>(sums >> 7)
        };
        let out = &mut out[..W];
        if W < 16 {
            let samples = filter(0);
            out.copy_from_slice(&u8x16::narrow_i16x8(samples, samples).as_array_ref()[..W]);
        } else {
            for (i, out) in out.chunks_exact_mut(16).enumerate() {
                let samples = u8x16::narrow_i16x8(filter(16 * i), filter(16 * i + 8));
                out.copy_from_slice(samples.as_array_ref());
            }
        }
    }

    #[inline(always)]
    fn add_residual(residual: &Residual<'_>, _bit_depth: u8, out: &mut [Self], stride: usize) {
        transform8::add_residual(residual, out, stride);
    }

    fn planes(frame: &Frame) -> Option<&Planes<Self>> {
        match &frame.samples {
            Samples::Bytes(planes) => Some(planes),
            Samples::Words(_) => None,
        }
    }

    fn wrap(planes: Planes<Self>) -> Samples {
        Samples::Bytes(planes)
    }

    fn pool(pools: &Pools) -> &Pool<Self> {
        &pools.bytes
    }
}

impl Sample for u16 {
    #[inline(always)]
    fn clip(value: i32, max: i32) -> Self {
        // `clamp` would check its limits.
        value.max(0).min(max) as u16
    }

    #[inline(always)]
    fn average(a: Self, b: Self) -> Self {
        (a + b + 1) >> 1
    }

    #[inline(always)]
    fn average3(a: Self, b: Self, c: Self) -> Self {
        (a + 2 * b + c + 2) >> 2
    }

    #[inline(always)]
    fn extra_bits(bit_depth: u8) -> i32 {
        i32::from(bit_depth) - 8
    }

    #[inline(always)]
    fn load(samples: &[Self]) -> i16x8 {
        let samples: [u16; 8] = samples[..8].try_into().expect("the slice has this length");
        cast(samples)
    }

    #[inline(always)]
    fn store(values: i16x8, out: &mut [Self]) {
        out[..8].copy_from_slice(&cast::<i16x8, [u16; 8]>(values));
    }

    #[inline(always)]
    fn filter_line<const W: usize>(rows: [&[Self; W]; 8], taps: &[i16x8; 8], max: i32, out: &mut [Self]) {
        let mut sums = [64; W];
        for (row, tap) in rows.iter().zip(taps) {
            let tap = i32::from(tap.as_array_ref()[0]);
            for (sum, &sample) in sums.iter_mut().zip(row.iter()) {
                *sum += tap * i32::from(sample);
            }
        }
        for (out, sum) in out[..W].iter_mut().zip(sums) {
            *out = Self::clip(sum >> 7, max);
        }
    }

    fn add_residual(residual: &Residual<'_>, bit_depth: u8, out: &mut [Self], stride: usize) {
        transform::add_residual(residual, bit_depth, out, stride);
    }

    fn planes(frame: &Frame) -> Option<&Planes<Self>> {
        match &frame.samples {
            Samples::Bytes(_) => None,
            Samples::Words(planes) => Some(planes),
        }
    }

    fn wrap(planes: Planes<Self>) -> Samples {
        Samples::Words(planes)
    }

    fn pool(pools: &Pools) -> &Pool<Self> {
        &pools.words
    }
}
