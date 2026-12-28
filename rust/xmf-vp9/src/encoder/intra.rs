//! Intra prediction (`vp9_reconintra.c`, `vpx_dsp/intrapred.c`).

use crate::codec::tables::{
    D117_PRED, D135_PRED, D153_PRED, D207_PRED, D45_PRED, D63_PRED, DC_PRED, H_PRED, TM_PRED, V_PRED,
};

/// Value of the missing samples above, and of those on the left.
const MISSING_ABOVE: u8 = 127;
const MISSING_LEFT: u8 = 129;

/// The samples around a transform block.
pub struct Edges {
    /// The corner, then the row above: twice the size of the block.
    above: [u8; 65],
    left: [u8; 32],
    has_above: bool,
    has_left: bool,
}

/// Where the samples of [`Edges`] come from.
pub struct EdgeSource<'a> {
    pub samples: &'a [u8],
    pub stride: usize,
    /// Index of the first sample of the block.
    pub origin: usize,
    pub has_above: bool,
    pub has_left: bool,
    /// Whether the samples above and on the right are in the same prediction block.
    pub has_right: bool,
    /// Columns and rows from the start of the block to the end of the plane.
    pub columns: usize,
    pub rows: usize,
}

impl Edges {
    pub fn new(source: &EdgeSource<'_>, size: usize) -> Self {
        let EdgeSource {
            samples,
            stride,
            origin,
            ..
        } = *source;
        let mut edges = Edges {
            above: [MISSING_ABOVE; 65],
            left: [MISSING_LEFT; 32],
            has_above: source.has_above,
            has_left: source.has_left,
        };
        if source.has_left {
            let available = source.rows.min(size);
            for (y, sample) in edges.left[..available].iter_mut().enumerate() {
                *sample = samples[origin + y * stride - 1];
            }
            let last = edges.left[available - 1];
            edges.left[available..size].fill(last);
        }
        if source.has_above {
            let row = origin - stride;
            // Only the smallest blocks look further than their own width.
            let wanted = if source.has_right && size == 4 { 8 } else { size };
            let available = source.columns.min(wanted);
            edges.above[1..=available].copy_from_slice(&samples[row..row + available]);
            let last = edges.above[available];
            edges.above[available + 1..=2 * size].fill(last);
            edges.above[0] = if source.has_left {
                samples[row - 1]
            } else {
                MISSING_LEFT
            };
        }
        edges
    }

    /// Predicts a block of `N` by `N` samples at the start of `out`.
    pub fn predict<const N: usize>(&self, mode: u8, out: &mut [u8], stride: usize) {
        let corner = self.above[0];
        let above = &self.above[1..];
        let left = &self.left;
        let rows = out.chunks_mut(stride).take(N);
        // The directional modes read the samples in one line, from the bottom left to the top right.
        let mut line = [0u8; 65];
        if matches!(mode, D135_PRED | D117_PRED | D153_PRED) {
            for i in 0..N {
                line[N - 1 - i] = left[i];
            }
            line[N] = corner;
            line[N + 1..=2 * N].copy_from_slice(&above[..N]);
        }
        match mode {
            V_PRED => rows.for_each(|row| row[..N].copy_from_slice(&above[..N])),
            H_PRED => rows.enumerate().for_each(|(y, row)| row[..N].fill(left[y])),
            TM_PRED => rows.enumerate().for_each(|(y, row)| {
                let base = i16::from(left[y]) - i16::from(corner);
                for (sample, &above) in row[..N].iter_mut().zip(&above[..N]) {
                    *sample = (base + i16::from(above)).clamp(0, 255) as u8;
                }
            }),
            D45_PRED => {
                let mut diagonal = [above[2 * N - 1]; 64];
                for i in 0..2 * N - 2 {
                    diagonal[i] = average3(above[i], above[i + 1], above[i + 2]);
                }
                rows.enumerate()
                    .for_each(|(y, row)| row[..N].copy_from_slice(&diagonal[y..y + N]));
            }
            D63_PRED => {
                let mut diagonals = [[above[2 * N - 1]; 64]; 2];
                for i in 0..2 * N - 2 {
                    diagonals[0][i] = average2(above[i], above[i + 1]);
                    diagonals[1][i] = average3(above[i], above[i + 1], above[i + 2]);
                }
                rows.enumerate()
                    .for_each(|(y, row)| row[..N].copy_from_slice(&diagonals[y % 2][y / 2..][..N]));
            }
            D135_PRED => {
                let mut diagonal = [0u8; 63];
                for i in 0..2 * N - 1 {
                    diagonal[i] = average3(line[i], line[i + 1], line[i + 2]);
                }
                rows.enumerate()
                    .for_each(|(y, row)| row[..N].copy_from_slice(&diagonal[N - 1 - y..][..N]));
            }
            D117_PRED => rows.enumerate().for_each(|(y, row)| {
                let start = N - y / 2;
                for (x, sample) in row[..N].iter_mut().enumerate() {
                    *sample = if x >= y / 2 {
                        if y % 2 == 0 {
                            average2(line[start + x], line[start + x + 1])
                        } else {
                            average3(line[start + x - 1], line[start + x], line[start + x + 1])
                        }
                    } else {
                        // Below the corner, one step on the left edge for each two rows.
                        let i = N + 2 * x - y;
                        average3(line[i], line[i + 1], line[i + 2])
                    };
                }
            }),
            D153_PRED => rows.enumerate().for_each(|(y, row)| {
                for (x, sample) in row[..N].iter_mut().enumerate() {
                    *sample = if x / 2 <= y {
                        let i = N - 1 - (y - x / 2);
                        if x % 2 == 0 {
                            average2(line[i], line[i + 1])
                        } else {
                            average3(line[i], line[i + 1], line[i + 2])
                        }
                    } else {
                        let i = N - 1 + x - 2 * y - 1;
                        average3(line[i], line[i + 1], line[i + 2])
                    };
                }
            }),
            D207_PRED => {
                // The line continues down with copies of its last sample.
                let mut values = [left[N - 1]; 96];
                for i in 0..N - 1 {
                    values[2 * i] = average2(left[i], left[i + 1]);
                    values[2 * i + 1] = average3(left[i], left[i + 1], left[(i + 2).min(N - 1)]);
                }
                rows.enumerate()
                    .for_each(|(y, row)| row[..N].copy_from_slice(&values[2 * y..2 * y + N]));
            }
            _ => {
                debug_assert_eq!(mode, DC_PRED);
                let sum = |samples: &[u8]| samples[..N].iter().map(|&v| u32::from(v)).sum::<u32>();
                let size = N as u32;
                let value = match (self.has_left, self.has_above) {
                    (true, true) => (sum(left) + sum(above) + size) / (2 * size),
                    (true, false) => (sum(left) + size / 2) / size,
                    (false, true) => (sum(above) + size / 2) / size,
                    (false, false) => 128,
                };
                rows.for_each(|row| row[..N].fill(value as u8));
            }
        }
    }
}

#[inline(always)]
fn average2(a: u8, b: u8) -> u8 {
    ((u32::from(a) + u32::from(b) + 1) >> 1) as u8
}

#[inline(always)]
fn average3(a: u8, b: u8, c: u8) -> u8 {
    ((u32::from(a) + 2 * u32::from(b) + u32::from(c) + 2) >> 2) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::intra::{predict, IntraEdge};

    /// The decoder is checked against libvpx with whole files, so it serves as the reference here.
    #[test]
    fn agrees_with_the_decoder() {
        fn check<const N: usize>(tx_size: u8, samples: &[u8], mode: u8, bits: u32, limit: usize) {
            const STRIDE: usize = 160;
            let (x, y) = (64, 64);
            let (has_above, has_left, has_right) = (bits & 1 != 0, bits & 2 != 0, bits & 4 != 0);
            let mut expected: Vec<u16> = samples.iter().map(|&v| u16::from(v)).collect();
            let edge = IntraEdge {
                have_left: has_left,
                have_above: has_above,
                not_on_right: has_right,
                tx_size,
                max_x: x + limit - 1,
                max_y: y + limit - 1,
                bit_depth: 8,
            };
            predict(&mut expected, STRIDE, 0, x, y, mode, &edge);
            let source = EdgeSource {
                samples,
                stride: STRIDE,
                origin: y * STRIDE + x,
                has_above,
                has_left,
                has_right,
                columns: limit,
                rows: limit,
            };
            let mut out = vec![0u8; 32 * 32];
            Edges::new(&source, N).predict::<N>(mode, &mut out, 32);
            for row in 0..N {
                let start = (y + row) * STRIDE + x;
                let want: Vec<u8> = expected[start..start + N].iter().map(|&v| v as u8).collect();
                assert_eq!(
                    out[row * 32..][..N],
                    want,
                    "mode {mode} size {N} bits {bits} limit {limit} row {row}"
                );
            }
        }

        let mut state = 1u32;
        let samples: Vec<u8> = (0..160 * 160)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 24) as u8
            })
            .collect();
        for mode in DC_PRED..=TM_PRED {
            for bits in 0..8 {
                for limit in [4, 8, 16, 24, 64] {
                    check::<4>(0, &samples, mode, bits, limit);
                    check::<8>(1, &samples, mode, bits, limit);
                    check::<16>(2, &samples, mode, bits, limit);
                    check::<32>(3, &samples, mode, bits, limit);
                }
            }
        }
    }
}
