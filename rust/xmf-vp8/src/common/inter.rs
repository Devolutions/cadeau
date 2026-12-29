//! Prediction from another frame, at fractions of a pixel.

use wide::{i16x8, u8x16};

use crate::common::rows::{load_row, read_row, widen, write_row, Row};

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
    let start = at.position + first_row * src_stride - 2 * src_stride - 2;
    let filter = SixTap::new(at.x);
    for (y, out) in rows[first_row..][..row_count].iter_mut().enumerate() {
        let position = start + y * src_stride;
        *out = if at.x == 0 {
            widen(load_row::<W>(src, position + 2))
        } else {
            filter.apply::<W>(core::array::from_fn(|tap| widen(load_row::<W>(src, position + tap))))
        };
    }

    let filter = SixTap::new(at.y);
    for y in 0..H {
        let row = if at.y == 0 {
            rows[y + 2]
        } else {
            filter.apply::<W>(core::array::from_fn(|tap| rows[y + tap]))
        };
        let row = u8x16::narrow_i16x8(row[0], row[1]);
        dst[y * dst_stride..][..W].copy_from_slice(&row.as_array_ref()[..W]);
    }
}

/// One of the [`SIX_TAP`] filters, ready to be applied.
struct SixTap {
    taps: [i16x8; 6],
    /// Whether the first and last taps are not both zero.
    has_outer_taps: bool,
}

impl SixTap {
    #[inline]
    fn new(fraction: usize) -> Self {
        Self {
            taps: SIX_TAP[fraction].map(i16x8::splat),
            has_outer_taps: SIX_TAP[fraction][0] != 0 || SIX_TAP[fraction][5] != 0,
        }
    }

    /// Filters the first `W` lanes. `samples` has the samples for each tap.
    #[inline]
    fn apply<const W: usize>(&self, samples: [Row; 6]) -> Row {
        let low = self.apply_half(samples.map(|row| row[0]));
        let high = if W > 8 {
            self.apply_half(samples.map(|row| row[1]))
        } else {
            low
        };
        [low, high]
    }

    #[inline]
    fn apply_half(&self, samples: [i16x8; 6]) -> i16x8 {
        let product = |tap: usize| samples[tap] * self.taps[tap];
        // Only the last large product can be too large for 16 bits, and the result is then 255 as it should.
        let mut sum = product(1) + product(4) + product(2);
        if self.has_outer_taps {
            sum += product(0) + product(5);
        }
        let sum: i16x8 = sum.saturating_add(product(3)).saturating_add(i16x8::splat(64)) >> 7;
        sum.max(i16x8::ZERO).min(i16x8::splat(255))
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
