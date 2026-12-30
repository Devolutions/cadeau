//! Prediction from another frame, at fractions of a pixel.

use bytemuck::cast;
use wide::{i16x8, u16x8, u8x16};

use crate::common::rows::{load_row, read_row, widen, widen_first, write_row, Row};
use crate::common::transform::interleave;

/// Filters that libvpx calls "six-tap", by position in 1/8 of a pixel. The sum of each one is 128.
const SIX_TAP: [[i16; 6]; 8] = [
    [0, 0, 128, 0, 0, 0],
    [0, -6, 123, 12, -1, 0],
    [2, -11, 108, 36, -8, 1],
    [0, -9, 93, 50, -6, 0],
    [3, -16, 77, 77, -16, 3],
    [0, -6, 50, 93, -9, 0],
    [1, -8, 36, 108, -11, 2],
    [0, -1, 12, 123, -6, 0],
];

/// How to compute the samples between pixels. Depends on the profile of the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Interpolation {
    #[default]
    SixTap,
    Bilinear,
}

/// Largest number of rows of a block, with those that the six-tap filter needs around it.
const MAX_ROWS: usize = 16 + 5;

/// Position in a plane, to 1/8 of a pixel.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SubPixel {
    /// Index of the sample at the top left of the block.
    pub(crate) position: usize,
    /// Horizontal fraction, 0 to 7.
    pub(crate) x: usize,
    /// Vertical fraction, 0 to 7.
    pub(crate) y: usize,
}

impl SubPixel {
    /// Moves from `position` along the vector `row`, `col`.
    #[inline]
    pub(crate) fn new(position: usize, stride: usize, row: i16, col: i16) -> Self {
        let offset = isize::from(row >> 3) * stride as isize + isize::from(col >> 3);
        Self {
            position: position.wrapping_add_signed(offset),
            x: (col & 7) as usize,
            y: (row & 7) as usize,
        }
    }
}

impl Interpolation {
    /// Predicts a block of `W` x `H` samples at the start of `dst`.
    pub(crate) fn predict<const W: usize, const H: usize>(
        self,
        src: &[u8],
        src_stride: usize,
        at: SubPixel,
        dst: &mut [u8],
        dst_stride: usize,
    ) {
        if (at.x | at.y) == 0 {
            copy::<W, H>(&src[at.position..], src_stride, dst, dst_stride);
            return;
        }
        match self {
            Self::SixTap => six_tap::<W, H>(src, src_stride, at, dst, dst_stride),
            Self::Bilinear => bilinear::<W, H>(src, src_stride, at, dst, dst_stride),
        }
    }
}

/// Copies a block of `W` x `H` samples.
#[inline]
pub(crate) fn copy<const W: usize, const H: usize>(src: &[u8], src_stride: usize, dst: &mut [u8], dst_stride: usize) {
    for y in 0..H {
        write_row::<W>(dst, y * dst_stride, &read_row(src, y * src_stride));
    }
}

fn six_tap<const W: usize, const H: usize>(
    src: &[u8],
    src_stride: usize,
    at: SubPixel,
    dst: &mut [u8],
    dst_stride: usize,
) {
    // Horizontal pass. The filter for whole pixels leaves the samples unchanged.
    let mut rows = [Row::default(); MAX_ROWS];
    let (first_row, row_count) = if at.y == 0 { (2, H) } else { (0, H + 5) };
    let src = &src[at.position + first_row * src_stride - 2 * src_stride - 2..];
    let output = &mut rows[first_row..][..row_count];
    let filter = SixTap::new(at.x);
    match at.x {
        0 => {
            for (y, row) in output.iter_mut().enumerate() {
                *row = widen(load_row::<W>(src, y * src_stride + 2));
            }
        }
        4 => filter_columns::<W>(src, src_stride, output, |samples| filter.apply_symmetric(samples)),
        2 | 6 => filter_columns::<W>(src, src_stride, output, |samples| filter.apply(samples)),
        _ => filter_columns::<W>(src, src_stride, output, |samples| filter.apply_inner(samples)),
    }

    let filter = SixTap::new(at.y);
    match at.y {
        0 => filter_rows::<W, H>(&rows, dst, dst_stride, |samples| samples[2]),
        4 => filter_rows::<W, H>(&rows, dst, dst_stride, |samples| filter.apply_symmetric(samples)),
        2 | 6 => filter_rows::<W, H>(&rows, dst, dst_stride, |samples| filter.apply(samples)),
        _ => filter_rows::<W, H>(&rows, dst, dst_stride, |samples| filter.apply_inner(samples)),
    }
}

/// Filters rows of `W` samples, which start 2 samples before the first result.
#[inline]
fn filter_columns<const W: usize>(src: &[u8], stride: usize, rows: &mut [Row], filter: impl Fn([i16x8; 6]) -> i16x8) {
    // The filters return negative values where the result is zero.
    let filter = |samples| filter(samples).max(i16x8::ZERO);
    for (y, row) in rows.iter_mut().enumerate() {
        let src = &src[y * stride..][..W + 5];
        *row = if W == 16 {
            // The samples at even and at odd positions, which takes fewer instructions than 6 times 16 samples.
            let split = |position: usize| -> [i16x8; 2] {
                let samples: u16x8 = cast(load_row::<16>(src, position));
                [cast(samples & u16x8::splat(0xff)), cast::<u16x8, _>(samples >> 8)]
            };
            let ([s0, s1], [s2, s3], [s4, s5], [_, s6]) = (split(0), split(2), split(4), split(5));
            interleave(filter([s0, s1, s2, s3, s4, s5]), filter([s1, s2, s3, s4, s5, s6]))
        } else {
            let samples = core::array::from_fn(|tap| widen_first(load_row::<W>(src, tap)));
            [filter(samples), i16x8::ZERO]
        };
    }
}

/// Filters columns of `H` samples. `rows` starts 2 rows before the first result.
#[inline]
fn filter_rows<const W: usize, const H: usize>(
    rows: &[Row; MAX_ROWS],
    dst: &mut [u8],
    stride: usize,
    filter: impl Fn([i16x8; 6]) -> i16x8,
) {
    for y in 0..H {
        let samples = |half: usize| core::array::from_fn(|tap| rows[y + tap][half]);
        let low = filter(samples(0));
        let high = if W > 8 { filter(samples(1)) } else { low };
        // This also replaces negative values by zero.
        let row = u8x16::narrow_i16x8(low, high);
        dst[y * stride..][..W].copy_from_slice(&row.as_array_ref()[..W]);
    }
}

/// One of the [`SIX_TAP`] filters, ready to be applied.
///
/// The results are at most 255, and can be negative where they should be zero.
struct SixTap([i16x8; 6]);

impl SixTap {
    #[inline]
    fn new(fraction: usize) -> Self {
        Self(SIX_TAP[fraction].map(i16x8::splat))
    }

    /// Filters 8 positions. `samples` has the samples for each tap.
    #[inline]
    fn apply(&self, [s0, s1, s2, s3, s4, s5]: [i16x8; 6]) -> i16x8 {
        let [t0, t1, t2, t3, t4, t5] = self.0;
        Self::finish(s0 * t0 + s5 * t5 + s1 * t1 + s4 * t4 + s2 * t2, s3 * t3)
    }

    /// Same as [`apply`](Self::apply) when the first and last taps are zero.
    #[inline]
    fn apply_inner(&self, [_, s1, s2, s3, s4, _]: [i16x8; 6]) -> i16x8 {
        let [_, t1, t2, t3, t4, _] = self.0;
        Self::finish(s1 * t1 + s4 * t4 + s2 * t2, s3 * t3)
    }

    /// Same as [`apply`](Self::apply) for half a pixel, whose taps are symmetric.
    #[inline]
    fn apply_symmetric(&self, [s0, s1, s2, s3, s4, s5]: [i16x8; 6]) -> i16x8 {
        let [t0, t1, t2, ..] = self.0;
        Self::finish((s0 + s5) * t0 + (s1 + s4) * t1 + s2 * t2, s3 * t2)
    }

    /// Adds the products and divides them by 128.
    ///
    /// Only the last one can make the sum too large for 16 bits. It is then the largest value, which gives 255.
    #[inline]
    fn finish(sum: i16x8, last: i16x8) -> i16x8 {
        sum.saturating_add(last).saturating_add(i16x8::splat(64)) >> 7
    }
}

fn bilinear<const W: usize, const H: usize>(
    src: &[u8],
    src_stride: usize,
    at: SubPixel,
    dst: &mut [u8],
    dst_stride: usize,
) {
    #[inline]
    fn blend(a: u8, b: u8, eighths: usize) -> u8 {
        let weight = eighths as u16 * 16;
        ((u16::from(a) * (128 - weight) + u16::from(b) * weight + 64) >> 7) as u8
    }

    let mut rows = [[0u8; W]; 17];
    let row_count = if at.y == 0 { H } else { H + 1 };
    for (out, row) in rows[..row_count].iter_mut().zip(src[at.position..].chunks(src_stride)) {
        if at.x == 0 {
            out.copy_from_slice(&row[..W]);
        } else {
            let row = &row[..=W];
            for (x, out) in out.iter_mut().enumerate() {
                *out = blend(row[x], row[x + 1], at.x);
            }
        }
    }
    for (y, out) in dst.chunks_mut(dst_stride).take(H).enumerate() {
        for (x, out) in out[..W].iter_mut().enumerate() {
            *out = blend(rows[y][x], rows[y + 1][x], at.y);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STRIDE: usize = 24;

    /// The six-tap filter for one sample, with integers that cannot overflow.
    fn six_tap_one(src: &[u8], position: usize, at: SubPixel) -> u8 {
        let filter = |samples: [i32; 6], fraction: usize| {
            let products = samples
                .iter()
                .zip(SIX_TAP[fraction])
                .map(|(sample, tap)| sample * i32::from(tap));
            ((products.sum::<i32>() + 64) >> 7).clamp(0, 255)
        };
        let rows = core::array::from_fn(|row| {
            let start = position + row * STRIDE - 2 * STRIDE - 2;
            filter(core::array::from_fn(|tap| i32::from(src[start + tap])), at.x)
        });
        u8::try_from(filter(rows, at.y)).expect("clamped")
    }

    fn check_size<const W: usize, const H: usize>(src: &[u8]) {
        for (x, y) in (0..8).flat_map(|y| (0..8).map(move |x| (x, y))) {
            let position = 2 * STRIDE + 2;
            let at = SubPixel { position, x, y };
            let mut block = [0; 16 * 16];
            Interpolation::SixTap.predict::<W, H>(src, STRIDE, at, &mut block, 16);
            for (row, col) in (0..H).flat_map(|row| (0..W).map(move |col| (row, col))) {
                let expected = six_tap_one(src, position + row * STRIDE + col, at);
                assert_eq!(block[row * 16 + col], expected, "{W}x{H} {at:?} row {row} column {col}");
            }
        }
    }

    #[test]
    fn blocks_are_filtered_like_single_samples() {
        let mut state = 1u32;
        let mut random = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 16) as u8
        };
        for round in 0..60 {
            let src: Vec<u8> = (0..STRIDE * 21)
                .map(|_| {
                    let sample = random();
                    match round % 3 {
                        // The sums go out of the range of 16 bits only with extreme samples.
                        0 => (sample & 1) * 255,
                        1 => [0, 255, 255, 255][usize::from(sample & 3)],
                        _ => sample,
                    }
                })
                .collect();
            check_size::<16, 16>(&src);
            check_size::<8, 8>(&src);
            check_size::<8, 4>(&src);
            check_size::<4, 4>(&src);
        }
    }
}
