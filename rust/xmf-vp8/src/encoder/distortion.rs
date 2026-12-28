//! Differences between blocks of samples.

use bytemuck::cast;
use wide::{i16x8, i32x4, u8x16};

use crate::common::modes::Mv;

/// Sum of the squared differences, and variance of the differences.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Distortion {
    pub(crate) sse: u32,
    pub(crate) variance: u32,
}

/// Sum of the absolute differences between a macroblock and a prediction.
#[inline]
pub(crate) fn sad(src: &[u8; 256], prediction: &[u8], stride: usize) -> u32 {
    let mut sum = 0;
    for (src, prediction) in src.chunks_exact(16).zip(prediction.chunks(stride)) {
        // With 32 bits, the compiler finds the instruction for sums of absolute differences.
        sum += src
            .iter()
            .zip(&prediction[..16])
            .map(|(&a, &b)| (i32::from(a) - i32::from(b)).unsigned_abs())
            .sum::<u32>();
    }
    sum
}

/// Adds up the differences of the rows of a block.
struct Accumulator {
    sse: i32x4,
    sum: i16x8,
}

impl Accumulator {
    #[inline]
    fn new() -> Self {
        Self {
            sse: i32x4::ZERO,
            sum: i16x8::ZERO,
        }
    }

    /// Adds eight samples. The sum has enough bits for a macroblock.
    #[inline]
    fn add(&mut self, a: i16x8, b: i16x8) {
        let difference = a - b;
        self.sse += difference.dot(difference);
        self.sum += difference;
    }

    #[inline]
    fn add_row(&mut self, a: u8x16, b: u8x16) {
        self.add(i16x8::from_u8x16_low(a), i16x8::from_u8x16_low(b));
        self.add(i16x8::from_u8x16_high(a), i16x8::from_u8x16_high(b));
    }

    /// Differences of a macroblock.
    #[inline]
    fn distortion(&self) -> Distortion {
        let sse = self.sse.reduce_add() as u32;
        // Less than 2^16.
        let sum = i64::from(self.sum.dot(i16x8::splat(1)).reduce_add());
        Distortion {
            sse,
            variance: sse - ((sum * sum) >> 8) as u32,
        }
    }
}

/// Reads the first `N` samples in a vector.
#[inline]
fn load<const N: usize>(samples: &[u8]) -> u8x16 {
    let mut array = [0; 16];
    array[..N].copy_from_slice(&samples[..N]);
    u8x16::new(array)
}

/// Differences between a macroblock and a prediction.
#[inline]
pub(crate) fn distortion(src: &[u8; 256], prediction: &[u8], stride: usize) -> Distortion {
    let mut differences = Accumulator::new();
    for (src, prediction) in src.chunks_exact(16).zip(prediction.chunks(stride)) {
        differences.add_row(load::<16>(src), load::<16>(prediction));
    }
    differences.distortion()
}

/// Sum of the squared differences between two square blocks of at most 16x16 samples.
#[inline]
pub(crate) fn sse<const SIZE: usize>(src: &[u8], src_stride: usize, other: &[u8], stride: usize) -> u32 {
    let mut differences = Accumulator::new();
    for (src, other) in src.chunks(src_stride).zip(other.chunks(stride)).take(SIZE) {
        differences.add_row(load::<SIZE>(src), load::<SIZE>(other));
    }
    differences.sse.reduce_add() as u32
}

/// Sum of the squared differences between two 4x4 blocks.
#[inline]
pub(crate) fn block_sse(src: &[[u8; 4]; 4], other: &[[u8; 4]; 4]) -> u32 {
    let mut differences = Accumulator::new();
    differences.add_row(cast(*src), cast(*other));
    differences.sse.reduce_add() as u32
}

/// A plane of a reference frame, seen from a macroblock.
#[derive(Clone, Copy)]
pub(crate) struct Reference<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) stride: usize,
    /// Position of the macroblock.
    pub(crate) position: usize,
}

impl<'a> Reference<'a> {
    /// Samples from a distance in pixels.
    #[inline]
    pub(crate) fn at(&self, row: i32, col: i32) -> &'a [u8] {
        let offset = row as isize * self.stride as isize + col as isize;
        &self.data[self.position.wrapping_add_signed(offset)..]
    }

    /// Compares a square block with its prediction by a bilinear filter. The vector is in eighths of a sample.
    #[inline]
    fn compare_interpolated<const SIZE: usize>(&self, src: &[u8], row: i32, col: i32) -> Accumulator {
        let reference = self.at(row >> 3, col >> 3);
        let (horizontal, vertical) = (Bilinear::new(col), Bilinear::new(row));
        let read_row = |y: usize| {
            let row = &reference[y * self.stride..][..=SIZE];
            let samples = load::<SIZE>(row);
            if horizontal.is_identity {
                samples
            } else {
                horizontal.apply::<SIZE>(samples, load::<SIZE>(&row[1..]))
            }
        };
        let mut differences = Accumulator::new();
        let mut above = read_row(0);
        for (y, src) in src.chunks_exact(SIZE).enumerate() {
            let below = read_row(y + 1);
            let prediction = if vertical.is_identity {
                above
            } else {
                vertical.apply::<SIZE>(above, below)
            };
            differences.add_row(load::<SIZE>(src), prediction);
            above = below;
        }
        differences
    }

    /// Differences between a macroblock and its prediction with a vector.
    #[inline]
    pub(crate) fn distortion(&self, src: &[u8; 256], mv: Mv) -> Distortion {
        let (row, col) = (i32::from(mv.row), i32::from(mv.col));
        if (row | col) & 7 == 0 {
            distortion(src, self.at(row >> 3, col >> 3), self.stride)
        } else {
            self.compare_interpolated::<16>(src, row, col).distortion()
        }
    }

    /// Squared differences between the chroma of a macroblock and its prediction with a vector.
    pub(crate) fn chroma_sse(&self, src: &[u8; 64], mv: Mv) -> u32 {
        // Half of the vector, rounded away from zero.
        let halve = |value: i16| (i32::from(value) + if value < 0 { -1 } else { 1 }) / 2;
        let (row, col) = (halve(mv.row), halve(mv.col));
        if (row | col) & 7 == 0 {
            sse::<8>(src, 8, self.at(row >> 3, col >> 3), self.stride)
        } else {
            self.compare_interpolated::<8>(src, row, col).sse.reduce_add() as u32
        }
    }
}

/// Average of two samples, weighted by the fraction of a vector.
struct Bilinear {
    first: i16x8,
    second: i16x8,
    is_identity: bool,
}

impl Bilinear {
    #[inline]
    fn new(position: i32) -> Self {
        let second = (position & 7) as i16 * 16;
        Self {
            first: i16x8::splat(128 - second),
            second: i16x8::splat(second),
            is_identity: second == 0,
        }
    }

    #[inline]
    fn apply<const SIZE: usize>(&self, a: u8x16, b: u8x16) -> u8x16 {
        let average = |a: i16x8, b: i16x8| (a * self.first + b * self.second + i16x8::splat(64)) >> 7;
        let low = average(i16x8::from_u8x16_low(a), i16x8::from_u8x16_low(b));
        let high = if SIZE > 8 {
            average(i16x8::from_u8x16_high(a), i16x8::from_u8x16_high(b))
        } else {
            i16x8::ZERO
        };
        u8x16::narrow_i16x8(low, high)
    }
}
