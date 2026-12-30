//! Intra prediction (8.5.1, `vp9_reconintra.c`, `vpx_dsp/intrapred.c`).

use super::sample::Sample;
use super::tables::{D117_PRED, D135_PRED, D153_PRED, D207_PRED, D45_PRED, D63_PRED, DC_PRED, H_PRED, TM_PRED, V_PRED};
use crate::view::{rows_mut, View};

/// The samples around a transform block.
pub struct Edges<S> {
    /// The corner, then the row above: twice the size of the block.
    above: [S; 65],
    left: [S; 32],
    /// The largest sample.
    max: i32,
    has_above: bool,
    has_left: bool,
}

/// Where the samples of [`Edges`] come from.
pub struct EdgeSource<'a, S> {
    pub samples: &'a [S],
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

impl<S: Sample> Edges<S> {
    /// The values of the edges that a block does not have. `max` is the largest sample.
    #[inline(always)]
    pub fn missing(max: i32) -> Self {
        Edges {
            above: [S::clip(max >> 1, max); 65],
            left: [S::clip((max >> 1) + 2, max); 32],
            max,
            has_above: false,
            has_left: false,
        }
    }

    /// Loads the edges that a mode depends on. `size` is the one of a side of the block.
    ///
    /// This changes the edges in place, because to return them would copy samples that were just stored one by one. The
    /// processor waits for that.
    pub fn load(&mut self, source: &EdgeSource<'_, S>, size: usize, mode: u8) {
        match size {
            4 => self.load_around::<4>(source, mode),
            8 => self.load_around::<8>(source, mode),
            16 => self.load_around::<16>(source, mode),
            _ => self.load_around::<32>(source, mode),
        }
    }

    /// Loads the samples around a block of `N` by `N` samples. The lengths of the copies are constants, unless the block
    /// goes beyond the end of the plane.
    #[inline(always)]
    fn load_around<const N: usize>(&mut self, source: &EdgeSource<'_, S>, mode: u8) {
        let EdgeSource {
            samples,
            stride,
            origin,
            has_above,
            has_left,
            has_right,
            columns,
            rows,
        } = *source;
        (self.has_above, self.has_left) = (has_above, has_left);
        if has_left && !matches!(mode, V_PRED | D45_PRED | D63_PRED) {
            let available = rows.min(N);
            let column = View::new(&samples[origin - 1..], stride).rows::<1>(available);
            for (sample, row) in self.left.iter_mut().zip(column) {
                *sample = row[0];
            }
            if available < N {
                let last = self.left[available - 1];
                self.left[available..N].fill(last);
            }
        }
        if has_above && !matches!(mode, H_PRED | D207_PRED) {
            let above = &samples[origin - stride..];
            let goes_right = matches!(mode, D45_PRED | D63_PRED);
            // Only the smallest blocks look further than their own width.
            let wanted = if has_right && N == 4 { 8 } else { N };
            let available = columns.min(wanted);
            if available == N {
                self.above[1..=N].copy_from_slice(&above[..N]);
            } else {
                self.above[1..=available].copy_from_slice(&above[..available]);
            }
            if goes_right || available < N {
                self.above[available + 1..=2 * N].fill(above[available - 1]);
            }
            self.above[0] = if has_left {
                samples[origin - stride - 1]
            } else {
                S::clip((self.max >> 1) + 2, self.max)
            };
        }
    }

    /// Predicts a block of `N` by `N` samples at the start of `out`.
    pub fn predict<const N: usize>(&self, mode: u8, out: &mut [S], stride: usize) {
        let corner = self.above[0];
        let above = &self.above[1..];
        let left = &self.left;
        let rows = rows_mut(out, stride, N);
        // The directional modes read the samples in one line, from the bottom left to the top right.
        let mut line = [S::default(); 65];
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
                let base = left[y].into() - corner.into();
                for (sample, &above) in row[..N].iter_mut().zip(&above[..N]) {
                    *sample = S::clip(base + above.into(), self.max);
                }
            }),
            D45_PRED => {
                let mut diagonal = [above[2 * N - 1]; 64];
                for i in 0..2 * N - 2 {
                    diagonal[i] = S::average3(above[i], above[i + 1], above[i + 2]);
                }
                rows.enumerate()
                    .for_each(|(y, row)| row[..N].copy_from_slice(&diagonal[y..y + N]));
            }
            D63_PRED => {
                let mut diagonals = [[above[2 * N - 1]; 64]; 2];
                for i in 0..2 * N - 2 {
                    diagonals[0][i] = S::average(above[i], above[i + 1]);
                    diagonals[1][i] = S::average3(above[i], above[i + 1], above[i + 2]);
                }
                rows.enumerate()
                    .for_each(|(y, row)| row[..N].copy_from_slice(&diagonals[y % 2][y / 2..][..N]));
            }
            D135_PRED => {
                let mut diagonal = [S::default(); 63];
                for i in 0..2 * N - 1 {
                    diagonal[i] = S::average3(line[i], line[i + 1], line[i + 2]);
                }
                rows.enumerate()
                    .for_each(|(y, row)| row[..N].copy_from_slice(&diagonal[N - 1 - y..][..N]));
            }
            D117_PRED => rows.enumerate().for_each(|(y, row)| {
                let start = N - y / 2;
                for (x, sample) in row[..N].iter_mut().enumerate() {
                    *sample = if x >= y / 2 {
                        if y % 2 == 0 {
                            S::average(line[start + x], line[start + x + 1])
                        } else {
                            S::average3(line[start + x - 1], line[start + x], line[start + x + 1])
                        }
                    } else {
                        // Below the corner, one step on the left edge for each two rows.
                        let i = N + 2 * x - y;
                        S::average3(line[i], line[i + 1], line[i + 2])
                    };
                }
            }),
            D153_PRED => rows.enumerate().for_each(|(y, row)| {
                for (x, sample) in row[..N].iter_mut().enumerate() {
                    *sample = if x / 2 <= y {
                        let i = N - 1 - (y - x / 2);
                        if x % 2 == 0 {
                            S::average(line[i], line[i + 1])
                        } else {
                            S::average3(line[i], line[i + 1], line[i + 2])
                        }
                    } else {
                        let i = N - 1 + x - 2 * y - 1;
                        S::average3(line[i], line[i + 1], line[i + 2])
                    };
                }
            }),
            D207_PRED => {
                // The line continues down with copies of its last sample.
                let mut values = [left[N - 1]; 96];
                for i in 0..N - 1 {
                    values[2 * i] = S::average(left[i], left[i + 1]);
                    values[2 * i + 1] = S::average3(left[i], left[i + 1], left[(i + 2).min(N - 1)]);
                }
                rows.enumerate()
                    .for_each(|(y, row)| row[..N].copy_from_slice(&values[2 * y..2 * y + N]));
            }
            _ => {
                debug_assert_eq!(mode, DC_PRED);
                let sum = |samples: &[S]| samples[..N].iter().map(|&v| v.into()).sum::<i32>();
                let size = N as i32;
                let value = match (self.has_left, self.has_above) {
                    (true, true) => (sum(left) + sum(above) + size) / (2 * size),
                    (true, false) => (sum(left) + size / 2) / size,
                    (false, true) => (sum(above) + size / 2) / size,
                    (false, false) => (self.max >> 1) + 1,
                };
                rows.for_each(|row| row[..N].fill(S::clip(value, self.max)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use md5::{Digest, Md5};

    use super::*;

    const STRIDE: usize = 160;

    /// Adds the predictions of all modes to a checksum, with samples and values that are missing or not.
    fn add_predictions<const N: usize, S: Sample>(samples: &[S], max: i32, hash: &mut Md5) {
        for (mode, bits) in (DC_PRED..=TM_PRED).flat_map(|mode| (0..8).map(move |bits| (mode, bits))) {
            for limit in [4, 8, 16, 24, 64] {
                let source = EdgeSource {
                    samples,
                    stride: STRIDE,
                    origin: 64 * STRIDE + 64,
                    has_above: bits & 1 != 0,
                    has_left: bits & 2 != 0,
                    has_right: bits & 4 != 0,
                    columns: limit,
                    rows: limit,
                };
                let mut out = vec![S::default(); N * N];
                let mut edges = Edges::missing(max);
                edges.load(&source, N, mode);
                edges.predict::<N>(mode, &mut out, N);
                for sample in out {
                    let value: i32 = sample.into();
                    hash.update(value.to_le_bytes());
                }
            }
        }
    }

    /// The checksums come from an implementation that followed the text of the specification.
    #[test]
    fn predictions_are_those_of_the_specification() {
        fn checksum<S: Sample>(max: i32) -> String {
            let mut state = 1u32;
            let samples: Vec<S> = (0..STRIDE * 160)
                .map(|_| {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    S::clip((state >> 16) as i32 & max, max)
                })
                .collect();
            let mut hash = Md5::new();
            add_predictions::<4, S>(&samples, max, &mut hash);
            add_predictions::<8, S>(&samples, max, &mut hash);
            add_predictions::<16, S>(&samples, max, &mut hash);
            add_predictions::<32, S>(&samples, max, &mut hash);
            format!("{:x}", hash.finalize())
        }
        assert_eq!(checksum::<u8>(255), "030a4936ed1605a65f091e9bbb74b497");
        assert_eq!(checksum::<u16>(1023), "205b1bf561509fc3f991b1599ef57526");
        assert_eq!(checksum::<u16>(4095), "662868f260c5025f269c0e2fdebddb5c");
    }
}
