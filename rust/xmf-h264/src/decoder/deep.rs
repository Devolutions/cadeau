//! Predictions, transforms and filters for samples of any size. These are simple versions, which are not for a single
//! instruction set: the samples of 8 bits only use those of 4:2:2, and the tests compare the others with the fast ones.

#[cfg(any(test, feature = "deep-color"))]
use super::intra::Available;
use super::samples::{Sample, Target};
use crate::common::intra::IntraChroma;
#[cfg(any(test, feature = "deep-color"))]
pub use any_size::*;

/// `(a + 2 b + c + 2) / 4`
#[cfg(any(test, feature = "deep-color"))]
#[inline(always)]
fn smooth(a: i32, b: i32, c: i32) -> i32 {
    (a + 2 * b + c + 2) >> 2
}

/// Writes a block by rows.
#[inline(always)]
fn write<P: Sample, const W: usize>(target: Target<'_, P>, height: usize, sample: impl Fn(usize, usize) -> i32) {
    let rows = target.samples[target.at..].chunks_mut(target.stride);
    for (y, row) in rows.take(height).enumerate() {
        for (x, out) in row[..W].iter_mut().enumerate() {
            *out = P::clip(sample(x, y), target.depth);
        }
    }
}

/// The samples above a block and on its left, and the one in the corner.
fn around<P: Sample, const W: usize, const H: usize>(target: &Target<'_, P>) -> ([i32; W], [i32; H], i32) {
    let samples = &target.samples[target.at - target.stride - 1..];
    (
        core::array::from_fn(|x| samples[1 + x].into()),
        core::array::from_fn(|y| samples[(y + 1) * target.stride].into()),
        samples[0].into(),
    )
}

/// The slope of the samples in one direction, for the plane predictions.
fn slope(samples: &[i32], corner: i32) -> i32 {
    let half = samples.len() / 2;
    let sum: i32 = (1..=half)
        .map(|i| {
            let before = if i == half { corner } else { samples[half - 1 - i] };
            i as i32 * (samples[half - 1 + i] - before)
        })
        .sum();
    if half == 8 {
        (5 * sum + 32) >> 6
    } else {
        (34 * sum + 32) >> 6
    }
}

fn predict_plane<P: Sample, const W: usize, const H: usize>(target: Target<'_, P>) {
    let (above, left, corner) = around::<P, W, H>(&target);
    let (across, down) = (slope(&above, corner), slope(&left, corner));
    let middle = 16 * (above[W - 1] + left[H - 1]) + 16;
    let [x0, y0] = [W as i32 / 2 - 1, H as i32 / 2 - 1];
    write::<P, W>(target, H, |x, y| {
        (middle + across * (x as i32 - x0) + down * (y as i32 - y0)) >> 5
    });
}

/// Predicts the chroma of a macroblock in 4:2:0 or 4:2:2, with a height of `H`.
pub fn intra_chroma<P: Sample, const H: usize>(target: Target<'_, P>, mode: IntraChroma) {
    let (above, left, _) = around::<P, 8, H>(&target);
    match mode {
        IntraChroma::Vertical => write::<P, 8>(target, H, |x, _| above[x]),
        IntraChroma::Horizontal => write::<P, 8>(target, H, |_, y| left[y]),
        IntraChroma::Plane => predict_plane::<P, 8, H>(target),
        _ => {
            let above = [0, 1].map(|x| above[4 * x..][..4].iter().sum::<i32>());
            let left = |y: usize| left[4 * y..][..4].iter().sum::<i32>();
            let unknown = 1 << (target.depth - 1);
            let average = |x: usize, y: usize| match mode {
                IntraChroma::DcMiddle => unknown,
                IntraChroma::DcLeft => (left(y) + 2) >> 2,
                IntraChroma::DcAbove => (above[x] + 2) >> 2,
                // On the right of the first row, and on the left of the others, the samples of one side are nearer.
                _ if x > 0 && y == 0 => (above[x] + 2) >> 2,
                _ if x == 0 && y > 0 => (left(y) + 2) >> 2,
                _ => (above[x] + left(y) + 4) >> 3,
            };
            let averages: [[i32; 2]; 4] = core::array::from_fn(|y| {
                if y < H / 4 {
                    [average(0, y), average(1, y)]
                } else {
                    [0; 2]
                }
            });
            write::<P, 8>(target, H, |x, y| averages[y / 4][x / 4]);
        }
    }
}

/// Inverse transform of the DC coefficients of a chroma plane in 4:2:2, in place: four rows of two.
pub fn hadamard_2x4(dc: &mut [i32; 8]) {
    for x in 0..2 {
        let [a, b, c, d] = [dc[x], dc[2 + x], dc[4 + x], dc[6 + x]];
        let (sums, differences) = (
            [a.wrapping_add(b), c.wrapping_add(d)],
            [a.wrapping_sub(b), c.wrapping_sub(d)],
        );
        dc[x] = sums[0].wrapping_add(sums[1]);
        dc[2 + x] = sums[0].wrapping_sub(sums[1]);
        dc[4 + x] = differences[0].wrapping_sub(differences[1]);
        dc[6 + x] = differences[0].wrapping_add(differences[1]);
    }
    for row in dc.chunks_exact_mut(2) {
        (row[0], row[1]) = (row[0].wrapping_add(row[1]), row[0].wrapping_sub(row[1]));
    }
}

/// In which direction the residual of a lossless block is a difference with the sample before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Differences {
    None,
    Across,
    Down,
}

/// Adds a residual without a transform to the prediction of a block of `W` by `H` samples.
pub fn add_lossless<P: Sample, const W: usize, const H: usize>(
    target: Target<'_, P>,
    differences: Differences,
    residual: impl Fn(usize, usize) -> i32,
) {
    let mut above = [0i32; W];
    let rows = target.samples[target.at..].chunks_mut(target.stride);
    for (y, row) in rows.take(H).enumerate() {
        let mut left = 0i32;
        for (x, (out, above)) in row[..W].iter_mut().zip(&mut above).enumerate() {
            let mut value = residual(x, y);
            match differences {
                Differences::None => {}
                Differences::Across => value = value.wrapping_add(left),
                Differences::Down => value = value.wrapping_add(*above),
            }
            (left, *above) = (value, value);
            *out = P::clip(value.wrapping_add((*out).into()), target.depth);
        }
    }
}

#[cfg(any(test, feature = "deep-color"))]
mod any_size {
    use super::super::samples::Edge;
    use super::*;
    use crate::common::edge_filter::Limits;
    use crate::common::intra::{Intra16x16, Intra4x4};

    /// The filter of the half samples, without its scale of 32.
    #[inline(always)]
    fn six(a: i32, b: i32, c: i32, d: i32, e: i32, f: i32) -> i32 {
        a - 5 * (b + e) + 20 * (c + d) + f
    }

    /// Predicts a luma block of up to 16 columns and rows, like
    /// [`interpolate::predict_luma`](crate::common::interpolate::predict_luma).
    pub fn predict_luma<P: Sample>(
        (src, at, stride): (&[P], usize, usize),
        (dst, dst_stride): (&mut [P], usize),
        fraction: [u8; 2],
        [width, height]: [usize; 2],
        depth: u32,
    ) {
        type Block = [[i32; 16]; 16];
        let clip = |value: i32| value.clamp(0, (1 << depth) - 1);
        // The block that starts `right` columns and `down` rows after the first one, in whole samples or between them.
        let whole = |right: usize, down: usize| -> Block {
            let mut out = [[0; 16]; 16];
            for (y, out) in out[..height].iter_mut().enumerate() {
                let row = &src[at + (y + down) * stride + right..][..width];
                out.iter_mut().zip(row).for_each(|(out, &sample)| *out = sample.into());
            }
            out
        };
        let across = |down: usize| -> Block {
            let mut out = [[0; 16]; 16];
            for (y, out) in out[..height].iter_mut().enumerate() {
                let row = &src[at + (y + down) * stride - 2..][..width + 5];
                for (out, s) in out.iter_mut().zip(row.windows(6)) {
                    let sum = six(
                        s[0].into(),
                        s[1].into(),
                        s[2].into(),
                        s[3].into(),
                        s[4].into(),
                        s[5].into(),
                    );
                    *out = clip((sum + 16) >> 5);
                }
            }
            out
        };
        let along = |right: usize| -> Block {
            let mut out = [[0; 16]; 16];
            for (y, out) in out[..height].iter_mut().enumerate() {
                let first = at + right + y * stride - 2 * stride;
                let rows: [&[P]; 6] = core::array::from_fn(|i| &src[first + i * stride..][..width]);
                for (x, out) in out[..width].iter_mut().enumerate() {
                    let s: [i32; 6] = core::array::from_fn(|i| rows[i][x].into());
                    *out = clip((six(s[0], s[1], s[2], s[3], s[4], s[5]) + 16) >> 5);
                }
            }
            out
        };
        let center = || -> Block {
            let mut sums = [[0; 16]; 21];
            for (y, sums) in sums[..height + 5].iter_mut().enumerate() {
                let row = &src[at + y * stride - 2 * stride - 2..][..width + 5];
                for (sum, s) in sums.iter_mut().zip(row.windows(6)) {
                    *sum = six(
                        s[0].into(),
                        s[1].into(),
                        s[2].into(),
                        s[3].into(),
                        s[4].into(),
                        s[5].into(),
                    );
                }
            }
            let mut out = [[0; 16]; 16];
            for (out, s) in out[..height].iter_mut().zip(sums.windows(6)) {
                for (x, out) in out[..width].iter_mut().enumerate() {
                    *out = clip((six(s[0][x], s[1][x], s[2][x], s[3][x], s[4][x], s[5][x]) + 512) >> 10);
                }
            }
            out
        };
        let [x, y] = fraction;
        let (right, down) = (usize::from(x == 3), usize::from(y == 3));
        let (first, second) = match (x, y) {
            (0, 0) => (whole(0, 0), None),
            (2, 0) => (across(0), None),
            (0, 2) => (along(0), None),
            (2, 2) => (center(), None),
            (_, 0) => (across(0), Some(whole(right, 0))),
            (0, _) => (along(0), Some(whole(0, down))),
            (2, _) => (center(), Some(across(down))),
            (_, 2) => (center(), Some(along(right))),
            _ => (across(down), Some(along(right))),
        };
        for (y, out) in dst.chunks_mut(dst_stride).take(height).enumerate() {
            for (x, out) in out[..width].iter_mut().enumerate() {
                let value = match &second {
                    Some(second) => (first[y][x] + second[y][x] + 1) >> 1,
                    None => first[y][x],
                };
                *out = P::clip(value, depth);
            }
        }
    }

    /// Predicts a chroma block, like [`interpolate::predict_chroma`](crate::common::interpolate::predict_chroma).
    pub fn predict_chroma<P: Sample>(
        (src, at, stride): (&[P], usize, usize),
        (dst, dst_stride): (&mut [P], usize),
        fraction: [u8; 2],
        [width, height]: [usize; 2],
    ) {
        let [right, below] = fraction.map(i32::from);
        for (y, out) in dst.chunks_mut(dst_stride).take(height).enumerate() {
            let rows = [
                &src[at + y * stride..][..=width],
                &src[at + (y + 1) * stride..][..=width],
            ];
            for (x, out) in out[..width].iter_mut().enumerate() {
                let [first, last] = rows.map(|row| (8 - right) * row[x].into() + right * row[x + 1].into());
                // A mean of samples always fits.
                *out = P::clip(((8 - below) * first + below * last + 32) >> 6, 16);
            }
        }
    }

    pub fn average_with<P: Sample>(
        (to, stride): (&mut [P], usize),
        (other, other_stride): (&[P], usize),
        [width, height]: [usize; 2],
    ) {
        let rows = to.chunks_mut(stride).zip(other.chunks(other_stride));
        for (row, other) in rows.take(height) {
            for (out, &other) in row[..width].iter_mut().zip(other) {
                let sum: i32 = (*out).into() + other.into();
                *out = P::clip((sum + 1) >> 1, 16);
            }
        }
    }

    /// Predicts a block of `N` by `N` samples from those around it: `2 * N` above, and `N` on the left.
    fn directional<P: Sample, const N: usize>(
        target: Target<'_, P>,
        mode: Intra4x4,
        above: [i32; 16],
        left: [i32; N],
        corner: i32,
    ) {
        let middle = |a: i32, b: i32| (a + b + 1) >> 1;
        let above_at = |i: usize| above[i.min(2 * N - 1)];
        let left_at = |i: usize| left[i.min(N - 1)];
        // The samples in one line: the left ones from the bottom, the corner, then those above.
        let line = |i: usize| match i.cmp(&N) {
            core::cmp::Ordering::Less => left[N - 1 - i],
            core::cmp::Ordering::Equal => corner,
            core::cmp::Ordering::Greater => above[i - N - 1],
        };
        let smooth_at = |i: usize| smooth(line(i - 1), line(i), line(i + 1));
        let middle_at = |i: usize| middle(line(i), line(i + 1));
        let sums = [above[..N].iter().sum::<i32>(), left.iter().sum::<i32>()];
        let n = N as i32;
        let average = match mode {
            Intra4x4::Dc => (sums[0] + sums[1] + n) / (2 * n),
            Intra4x4::DcLeft => (sums[1] + n / 2) / n,
            Intra4x4::DcAbove => (sums[0] + n / 2) / n,
            _ => 1 << (target.depth - 1),
        };
        write::<P, N>(target, N, |x, y| match mode {
            Intra4x4::Vertical => above[x],
            Intra4x4::Horizontal => left[y],
            Intra4x4::Dc | Intra4x4::DcLeft | Intra4x4::DcAbove | Intra4x4::DcMiddle => average,
            Intra4x4::DiagonalDownLeft => smooth(above_at(x + y), above_at(x + y + 1), above_at(x + y + 2)),
            Intra4x4::DiagonalDownRight => smooth_at(N + x - y),
            Intra4x4::VerticalRight if 2 * x + 1 < y => smooth_at(N + 1 + 2 * x - y),
            Intra4x4::VerticalRight if y % 2 == 0 => middle_at(N + x - y / 2),
            Intra4x4::VerticalRight => smooth_at(N + x - y / 2),
            Intra4x4::HorizontalDown if 2 * y + 1 < x => smooth_at(N - 1 + x - 2 * y),
            Intra4x4::HorizontalDown if x % 2 == 0 => middle_at(N + x / 2 - y - 1),
            Intra4x4::HorizontalDown => smooth_at(N + x / 2 - y),
            Intra4x4::VerticalLeft if y % 2 == 0 => middle(above_at(x + y / 2), above_at(x + y / 2 + 1)),
            Intra4x4::VerticalLeft => smooth(above_at(x + y / 2), above_at(x + y / 2 + 1), above_at(x + y / 2 + 2)),
            Intra4x4::HorizontalUp if x % 2 == 0 => middle(left_at(y + x / 2), left_at(y + x / 2 + 1)),
            Intra4x4::HorizontalUp => smooth(left_at(y + x / 2), left_at(y + x / 2 + 1), left_at(y + x / 2 + 2)),
        });
    }

    pub fn intra_4x4<P: Sample>(target: Target<'_, P>, mode: Intra4x4, has_right: bool) {
        let (mut above, left, corner) = around::<P, 16, 4>(&target);
        if !has_right {
            above = core::array::from_fn(|x| above[x.min(3)]);
        }
        directional::<P, 4>(target, mode, above, left, corner);
    }

    pub fn intra_8x8<P: Sample>(target: Target<'_, P>, mode: Intra4x4, available: Available, has_right: bool) {
        let (mut above, left, corner) = around::<P, 16, 8>(&target);
        if !has_right {
            above = core::array::from_fn(|x| above[x.min(7)]);
        }
        // At each end, the last sample replaces the missing one.
        let filtered = |samples: &[i32], i: usize| {
            let previous = match i.checked_sub(1) {
                Some(i) => samples[i],
                None if available.corner => corner,
                None => samples[0],
            };
            smooth(previous, samples[i], samples[(i + 1).min(samples.len() - 1)])
        };
        let corner = match (available.left, available.above) {
            (true, true) => smooth(left[0], corner, above[0]),
            (true, false) => smooth(left[0], corner, corner),
            (false, true) => smooth(corner, corner, above[0]),
            (false, false) => corner,
        };
        let above = core::array::from_fn(|i| filtered(&above, i));
        let left = core::array::from_fn(|i| filtered(&left, i));
        directional::<P, 8>(target, mode, above, left, corner);
    }

    pub fn intra_16x16<P: Sample>(target: Target<'_, P>, mode: Intra16x16) {
        let (above, left, _) = around::<P, 16, 16>(&target);
        let sums = [above, left].map(|samples| samples.iter().sum::<i32>());
        let value = match mode {
            Intra16x16::Vertical => return write::<P, 16>(target, 16, |x, _| above[x]),
            Intra16x16::Horizontal => return write::<P, 16>(target, 16, |_, y| left[y]),
            Intra16x16::Plane => return predict_plane::<P, 16, 16>(target),
            Intra16x16::Dc => (sums[0] + sums[1] + 16) >> 5,
            Intra16x16::DcLeft => (sums[1] + 8) >> 4,
            Intra16x16::DcAbove => (sums[0] + 8) >> 4,
            Intra16x16::DcMiddle => 1 << (target.depth - 1),
        };
        write::<P, 16>(target, 16, |_, _| value);
    }

    pub fn hadamard_4x4(dc: &mut [i32; 16]) {
        let butterfly = |[a, b, c, d]: [i32; 4]| {
            let sums = [a.wrapping_add(c), b.wrapping_add(d)];
            let differences = [a.wrapping_sub(c), b.wrapping_sub(d)];
            [
                sums[0].wrapping_add(sums[1]),
                differences[0].wrapping_add(differences[1]),
                differences[0].wrapping_sub(differences[1]),
                sums[0].wrapping_sub(sums[1]),
            ]
        };
        for row in dc.chunks_exact_mut(4) {
            row.copy_from_slice(&butterfly([row[0], row[1], row[2], row[3]]));
        }
        for x in 0..4 {
            let column = butterfly([dc[x], dc[4 + x], dc[8 + x], dc[12 + x]]);
            for (y, value) in column.into_iter().enumerate() {
                dc[4 * y + x] = value;
            }
        }
    }

    pub fn hadamard_2x2(dc: &mut [i32; 4]) {
        let [a, b, c, d] = *dc;
        let sums = [a.wrapping_add(c), b.wrapping_add(d)];
        let differences = [a.wrapping_sub(c), b.wrapping_sub(d)];
        *dc = [
            sums[0].wrapping_add(sums[1]),
            sums[0].wrapping_sub(sums[1]),
            differences[0].wrapping_add(differences[1]),
            differences[0].wrapping_sub(differences[1]),
        ];
    }

    fn inverse_4([a, b, c, d]: [i32; 4]) -> [i32; 4] {
        let even = [a.wrapping_add(c), a.wrapping_sub(c)];
        let odd = [b.wrapping_add(d >> 1), (b >> 1).wrapping_sub(d)];
        [
            even[0].wrapping_add(odd[0]),
            even[1].wrapping_add(odd[1]),
            even[1].wrapping_sub(odd[1]),
            even[0].wrapping_sub(odd[0]),
        ]
    }

    fn inverse_8(x: [i32; 8]) -> [i32; 8] {
        let sum = |values: &[i32]| values.iter().fold(0i32, |sum, &value| sum.wrapping_add(value));
        let less = |value: i32| value.wrapping_neg();
        // The even coefficients are like a transform of four, and the odd ones turn first.
        let even = inverse_4([x[0], x[2], x[4], x[6]]);
        let a = [
            sum(&[less(x[3]), x[5], less(x[7]), less(x[7] >> 1)]),
            sum(&[x[1], x[7], less(x[3]), less(x[3] >> 1)]),
            sum(&[less(x[1]), x[7], x[5], x[5] >> 1]),
            sum(&[x[3], x[5], x[1], x[1] >> 1]),
        ];
        let odd = [
            a[3].wrapping_sub(a[0] >> 2),
            (a[1] >> 2).wrapping_sub(a[2]),
            a[1].wrapping_add(a[2] >> 2),
            a[0].wrapping_add(a[3] >> 2),
        ];
        core::array::from_fn(|i| {
            if i < 4 {
                even[i].wrapping_add(odd[i])
            } else {
                even[7 - i].wrapping_sub(odd[7 - i])
            }
        })
    }

    /// Transforms the rows, then the columns, and adds the result to the prediction.
    fn add<P: Sample, const N: usize>(
        coefficients: &[P::Coefficient],
        target: Target<'_, P>,
        inverse: impl Fn([i32; N]) -> [i32; N],
    ) {
        let mut rows = [[0; N]; N];
        for (row, coefficients) in rows.iter_mut().zip(coefficients.chunks_exact(N)) {
            *row = inverse(core::array::from_fn(|x| coefficients[x].into()));
        }
        let columns: [[i32; N]; N] = core::array::from_fn(|x| inverse(core::array::from_fn(|y| rows[y][x])));
        let out = target.samples[target.at..].chunks_mut(target.stride);
        for (y, row) in out.take(N).enumerate() {
            for (x, out) in row[..N].iter_mut().enumerate() {
                let residual = columns[x][y].wrapping_add(32) >> 6;
                *out = P::clip(residual.saturating_add((*out).into()), target.depth);
            }
        }
    }

    pub fn add_4x4<P: Sample>(coefficients: &[P::Coefficient; 16], target: Target<'_, P>) {
        add::<P, 4>(coefficients, target, inverse_4);
    }

    pub fn add_four_4x4<P: Sample>(coefficients: &[P::Coefficient; 64], target: Target<'_, P>) {
        let mut target = target;
        for (i, coefficients) in coefficients.chunks_exact(16).enumerate() {
            add::<P, 4>(coefficients, target.part(i % 2 * 4, i / 2 * 4), inverse_4);
        }
    }

    pub fn add_8x8<P: Sample>(coefficients: &[P::Coefficient; 64], target: Target<'_, P>) {
        add::<P, 8>(coefficients, target, inverse_8);
    }

    /// The distances between the samples across an edge, and along it.
    fn steps(edge: Edge, stride: usize) -> [usize; 2] {
        match edge {
            Edge::Vertical => [1, stride],
            Edge::Horizontal => [stride, 1],
        }
    }

    /// Whether samples on both sides of an edge look like parts of the same surface.
    fn is_smooth([p1, p0, q0, q1]: [i32; 4], limits: Limits, depth: u32) -> bool {
        let scale = |limit: u8| i32::from(limit) << (depth - 8);
        (p0 - q0).abs() < scale(limits.alpha)
            && (p1 - p0).abs() < scale(limits.beta)
            && (q1 - q0).abs() < scale(limits.beta)
    }

    /// Filters 16 samples of an edge of the luma.
    pub fn filter_luma<P: Sample>(target: Target<'_, P>, edge: Edge, limits: Limits, tc0: Option<[i8; 4]>) {
        let depth = target.depth;
        let [across, along] = steps(edge, target.stride);
        let (alpha, beta) = (
            i32::from(limits.alpha) << (depth - 8),
            i32::from(limits.beta) << (depth - 8),
        );
        for i in 0..16 {
            let tc0 = tc0.map(|tc0| i32::from(tc0[i / 4]));
            if tc0.is_some_and(|tc0| tc0 < 0) {
                continue;
            }
            let at = target.at + i * along;
            let samples = &mut target.samples[at - 4 * across..=at + 3 * across];
            let s: [i32; 8] = core::array::from_fn(|i| samples[i * across].into());
            let [p3, p2, p1, p0, q0, q1, q2, q3] = s;
            if !is_smooth([p1, p0, q0, q1], limits, depth) {
                continue;
            }
            let near = [(p2 - p0).abs() < beta, (q2 - q0).abs() < beta];
            let mut out = s;
            match tc0 {
                Some(tc0) => {
                    let tc0 = tc0 << (depth - 8);
                    let tc = tc0 + i32::from(near[0]) + i32::from(near[1]);
                    let delta = ((((q0 - p0) << 2) + p1 - q1 + 4) >> 3).clamp(-tc, tc);
                    (out[3], out[4]) = (p0 + delta, q0 - delta);
                    if near[0] {
                        out[2] = p1 + ((p2 + ((p0 + q0 + 1) >> 1) - 2 * p1) >> 1).clamp(-tc0, tc0);
                    }
                    if near[1] {
                        out[5] = q1 + ((q2 + ((p0 + q0 + 1) >> 1) - 2 * q1) >> 1).clamp(-tc0, tc0);
                    }
                }
                None => {
                    let is_flat = (p0 - q0).abs() < (alpha >> 2) + 2;
                    if is_flat && near[0] {
                        out[3] = (p2 + 2 * p1 + 2 * p0 + 2 * q0 + q1 + 4) >> 3;
                        out[2] = (p2 + p1 + p0 + q0 + 2) >> 2;
                        out[1] = (2 * p3 + 3 * p2 + p1 + p0 + q0 + 4) >> 3;
                    } else {
                        out[3] = (2 * p1 + p0 + q1 + 2) >> 2;
                    }
                    if is_flat && near[1] {
                        out[4] = (p1 + 2 * p0 + 2 * q0 + 2 * q1 + q2 + 4) >> 3;
                        out[5] = (p0 + q0 + q1 + q2 + 2) >> 2;
                        out[6] = (2 * q3 + 3 * q2 + q1 + q0 + p0 + 4) >> 3;
                    } else {
                        out[4] = (2 * q1 + q0 + p1 + 2) >> 2;
                    }
                }
            }
            for i in 1..7 {
                samples[i * across] = P::clip(out[i], depth);
            }
        }
    }

    /// Filters 8 samples of an edge of a chroma plane.
    pub fn filter_chroma<P: Sample>(target: Target<'_, P>, edge: Edge, limits: Limits, tc0: Option<[i8; 4]>) {
        let depth = target.depth;
        let [across, along] = steps(edge, target.stride);
        for i in 0..8 {
            let tc0 = tc0.map(|tc0| i32::from(tc0[i / 2]));
            if tc0.is_some_and(|tc0| tc0 < 0) {
                continue;
            }
            let at = target.at + i * along;
            let samples = &mut target.samples[at - 2 * across..=at + across];
            let s: [i32; 4] = core::array::from_fn(|i| samples[i * across].into());
            let [p1, p0, q0, q1] = s;
            if !is_smooth(s, limits, depth) {
                continue;
            }
            let out = match tc0 {
                Some(tc0) => {
                    let tc = (tc0 << (depth - 8)) + 1;
                    let delta = ((((q0 - p0) << 2) + p1 - q1 + 4) >> 3).clamp(-tc, tc);
                    [p0 + delta, q0 - delta]
                }
                None => [(2 * p1 + p0 + q1 + 2) >> 2, (2 * q1 + q0 + p1 + 2) >> 2],
            };
            samples[across] = P::clip(out[0], depth);
            samples[2 * across] = P::clip(out[1], depth);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::samples::Edge;
    use super::*;
    use crate::common::edge_filter::Limits;
    use crate::common::intra::{Intra16x16, Intra4x4};
    use crate::common::test_samples;

    const STRIDE: usize = 40;
    const AT: usize = 8 * STRIDE + 8;

    /// Runs both functions on the same samples, and compares everything around the block too.
    fn compare(samples: &[u8], fast: impl Fn(Target<'_, u8>), simple: impl Fn(Target<'_, u8>), what: &str) {
        let run = |function: &dyn Fn(Target<'_, u8>)| {
            let mut samples = samples.to_vec();
            function(Target {
                samples: &mut samples,
                at: AT,
                stride: STRIDE,
                depth: 8,
            });
            samples
        };
        assert!(run(&fast) == run(&simple), "{what}");
    }

    /// Calls a function with several pictures.
    fn for_samples(check: impl Fn(&[u8])) {
        let all = test_samples(64 * 40 * STRIDE);
        all.iter().flat_map(|all| all.chunks(40 * STRIDE)).for_each(check);
    }

    /// Coefficients that do not wrap in 16 bits.
    fn coefficients<const N: usize>(samples: &[u8]) -> [i16; N] {
        core::array::from_fn(|i| {
            let value = i16::from(samples[2 * i]) - 128;
            if samples[2 * i + 1] % 3 == 0 {
                4 * value
            } else {
                0
            }
        })
    }

    #[test]
    fn predictions_are_those_of_bytes() {
        use Intra4x4::*;
        let modes = [
            Vertical,
            Horizontal,
            Dc,
            DcLeft,
            DcAbove,
            DcMiddle,
            DiagonalDownLeft,
            DiagonalDownRight,
            VerticalRight,
            HorizontalDown,
            VerticalLeft,
            HorizontalUp,
        ];
        let modes_16x16 = [
            Intra16x16::Vertical,
            Intra16x16::Horizontal,
            Intra16x16::Dc,
            Intra16x16::DcLeft,
            Intra16x16::DcAbove,
            Intra16x16::DcMiddle,
            Intra16x16::Plane,
        ];
        let chroma_modes = [
            IntraChroma::Vertical,
            IntraChroma::Horizontal,
            IntraChroma::Dc,
            IntraChroma::DcLeft,
            IntraChroma::DcAbove,
            IntraChroma::DcMiddle,
            IntraChroma::Plane,
        ];
        for_samples(|samples| {
            for (i, has_right) in [false, true].into_iter().enumerate() {
                for mode in modes {
                    compare(
                        samples,
                        |target| u8::intra_4x4(target, mode, has_right),
                        |target| intra_4x4(target, mode, has_right),
                        &format!("4x4, {mode:?}, {has_right}"),
                    );
                    let available = Available {
                        left: true,
                        above: true,
                        corner: i == usize::from(samples[0] % 2),
                    };
                    compare(
                        samples,
                        |target| u8::intra_8x8(target, mode, available, has_right),
                        |target| intra_8x8(target, mode, available, has_right),
                        &format!("8x8, {mode:?}, {has_right}"),
                    );
                }
            }
            for mode in modes_16x16 {
                compare(
                    samples,
                    |target| u8::intra_16x16(target, mode),
                    |target| intra_16x16(target, mode),
                    &format!("16x16, {mode:?}"),
                );
            }
            for mode in chroma_modes {
                compare(
                    samples,
                    |target| u8::intra_chroma(target, mode),
                    |target| intra_chroma::<u8, 8>(target, mode),
                    &format!("chroma, {mode:?}"),
                );
            }
        });
    }

    #[test]
    fn interpolation_is_that_of_bytes() {
        let sizes = [[16, 16], [16, 8], [8, 16], [8, 8], [8, 4], [4, 8], [4, 4]];
        let all = test_samples(40 * STRIDE);
        for samples in &all {
            let other = &all[0][..];
            for size in sizes {
                for fraction in (0..16).map(|i| [i % 4, i / 4]) {
                    compare(
                        &vec![0; 40 * STRIDE],
                        |to| {
                            u8::predict_luma(
                                (samples, AT, STRIDE),
                                (&mut to.samples[AT..], STRIDE),
                                fraction,
                                size,
                                8,
                            );
                        },
                        |to| {
                            predict_luma(
                                (samples, AT, STRIDE),
                                (&mut to.samples[AT..], STRIDE),
                                fraction,
                                size,
                                8,
                            )
                        },
                        &format!("luma, {size:?}, {fraction:?}"),
                    );
                }
                let size = size.map(|size| size / 2);
                for fraction in (0..64).map(|i| [i % 8, i / 8]) {
                    compare(
                        &vec![0; 40 * STRIDE],
                        |to| u8::predict_chroma((samples, AT, STRIDE), (&mut to.samples[AT..], STRIDE), fraction, size),
                        |to| predict_chroma((samples, AT, STRIDE), (&mut to.samples[AT..], STRIDE), fraction, size),
                        &format!("chroma, {size:?}, {fraction:?}"),
                    );
                }
                compare(
                    samples,
                    |to| u8::average_with((&mut to.samples[AT..], STRIDE), (other, STRIDE), size),
                    |to| average_with((&mut to.samples[AT..], STRIDE), (other, STRIDE), size),
                    &format!("average, {size:?}"),
                );
            }
        }
    }

    #[test]
    fn transforms_are_those_of_bytes() {
        for_samples(|samples| {
            let blocks = coefficients::<64>(samples);
            let block = coefficients::<16>(samples);
            compare(samples, |to| u8::add_4x4(&block, to), |to| add_4x4(&block, to), "4x4");
            compare(
                samples,
                |to| u8::add_four_4x4(&blocks, to),
                |to| add_four_4x4(&blocks, to),
                "four blocks of 4x4",
            );
            compare(samples, |to| u8::add_8x8(&blocks, to), |to| add_8x8(&blocks, to), "8x8");

            let (mut fast, mut simple) = (block, block.map(i32::from));
            u8::hadamard_4x4(&mut fast);
            hadamard_4x4(&mut simple);
            assert_eq!(fast.map(i32::from), simple);
            let mut fast: [i16; 4] = core::array::from_fn(|i| block[i]);
            let mut simple = fast.map(i32::from);
            u8::hadamard_2x2(&mut fast);
            hadamard_2x2(&mut simple);
            assert_eq!(fast.map(i32::from), simple);
        });
    }

    #[test]
    fn filters_are_those_of_bytes() {
        for_samples(|noise| {
            // Edges are only filtered where the samples are near each other.
            for spread in [4, 16, 64] {
                let samples: Vec<u8> = noise.iter().map(|sample| 120 + sample % spread).collect();
                let limits = Limits {
                    alpha: noise[0],
                    beta: noise[1] % 19,
                };
                let tc0 = [2, 3, 4, 5].map(|i| (noise[i] % 27) as i8 - 1);
                for edge in [Edge::Vertical, Edge::Horizontal] {
                    for tc0 in [None, Some(tc0)] {
                        let what = format!("{edge:?}, {limits:?}, {tc0:?}");
                        compare(
                            &samples,
                            |target| u8::filter_luma(target, edge, limits, tc0),
                            |target| filter_luma(target, edge, limits, tc0),
                            &what,
                        );
                        compare(
                            &samples,
                            |target| u8::filter_chroma(target, &mut samples.clone(), edge, limits, tc0),
                            |target| filter_chroma(target, edge, limits, tc0),
                            &what,
                        );
                    }
                }
            }
        });
    }

    /// Without differences, the residual is only added. With them, each sample also gets the residuals before it.
    #[test]
    fn lossless_blocks_add_their_residual() {
        let add = |differences| {
            let mut samples = [100u8; 16];
            let target = Target {
                samples: &mut samples,
                at: 0,
                stride: 4,
                depth: 8,
            };
            add_lossless::<u8, 4, 4>(target, differences, |x, y| (10 * y + x) as i32);
            samples
        };
        assert_eq!(add(Differences::None)[4..8], [110, 111, 112, 113]);
        assert_eq!(add(Differences::Across)[4..8], [110, 121, 133, 146]);
        assert_eq!(add(Differences::Down)[4..8], [110, 112, 114, 116]);
    }
}
