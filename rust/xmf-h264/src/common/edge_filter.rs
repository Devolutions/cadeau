//! The deblocking filter on one edge of a macroblock, clause 8.7.2 of the specification.
//!
//! The edge is before the sample at `at`. "Rows" filter the horizontal edge between two rows, and "columns" the vertical
//! edge between two columns. The luma has 16 samples along the edge, and each chroma plane has 8.
//!
//! `alpha` and `beta` come from [`ALPHA`](super::tables::ALPHA) and [`BETA`](super::tables::BETA). `tc0` has a value for
//! each quarter of the edge, from [`TC0`](super::tables::TC0). For the chroma, add 1 to these values: then 0 or less means
//! that this quarter is not filtered.

use bytemuck::cast;
use wide::{i16x8, u8x16};

use super::lanes::{average_down, average_up, interleave, is_empty, is_near, narrow, widen_first, widen_last};

/// The limits for the samples of an edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub alpha: u8,
    pub beta: u8,
}

impl Limits {
    /// Whether no sample can be filtered.
    #[inline(always)]
    fn is_zero(self) -> bool {
        self.alpha == 0 || self.beta == 0
    }

    /// 255 where the edge does not look like one of the picture.
    #[inline(always)]
    fn select(self, [p1, p0, q0, q1]: [u8x16; 4]) -> u8x16 {
        is_near(p0, q0, self.alpha) & is_near(p1, p0, self.beta) & is_near(q1, q0, self.beta)
    }
}

/// Filters a horizontal edge of the luma with strengths of 1 to 3. `tc0` is -1 for a strength of 0.
pub fn filter_luma_rows(plane: &mut [u8], at: usize, stride: usize, limits: Limits, tc0: [i8; 4]) {
    if limits.is_zero() {
        return;
    }
    let samples = &mut plane[at - 3 * stride..][..5 * stride + 16];
    let mut lines = [0, 1, 2, 3, 4, 5].map(|i| row_at(samples, i * stride));
    if filter_luma(&mut lines, limits, tc0) {
        for (i, line) in lines[1..5].iter().enumerate() {
            samples[(i + 1) * stride..][..16].copy_from_slice(line.as_array_ref());
        }
    }
}

/// Filters a vertical edge of the luma with strengths of 1 to 3. `tc0` is -1 for a strength of 0.
pub fn filter_luma_columns(plane: &mut [u8], at: usize, stride: usize, limits: Limits, tc0: [i8; 4]) {
    if limits.is_zero() {
        return;
    }
    let samples = &mut plane[at - 4..][..15 * stride + 8];
    let [_, p2, p1, p0, q0, q1, q2, _] = columns(samples, stride);
    let mut lines = [p2, p1, p0, q0, q1, q2];
    if filter_luma(&mut lines, limits, tc0) {
        let [_, p1, p0, q0, q1, _] = lines;
        let rows: [[u8; 4]; 16] = cast(interleave(interleave([p1, p0, q0, q1])));
        for (i, row) in rows.iter().enumerate() {
            samples[i * stride + 2..][..4].copy_from_slice(row);
        }
    }
}

/// Filters a horizontal edge of the luma with a strength of 4.
pub fn filter_luma_rows_strong(plane: &mut [u8], at: usize, stride: usize, limits: Limits) {
    if limits.is_zero() {
        return;
    }
    let samples = &mut plane[at - 4 * stride..][..7 * stride + 16];
    let mut lines = [0, 1, 2, 3, 4, 5, 6, 7].map(|i| row_at(samples, i * stride));
    if filter_luma_strong(&mut lines, limits) {
        for (i, line) in lines[1..7].iter().enumerate() {
            samples[(i + 1) * stride..][..16].copy_from_slice(line.as_array_ref());
        }
    }
}

/// Filters a vertical edge of the luma with a strength of 4.
pub fn filter_luma_columns_strong(plane: &mut [u8], at: usize, stride: usize, limits: Limits) {
    if limits.is_zero() {
        return;
    }
    let samples = &mut plane[at - 4..][..15 * stride + 8];
    let mut lines = columns(samples, stride);
    if filter_luma_strong(&mut lines, limits) {
        let rows: [[u8; 8]; 16] = cast(interleave(interleave(interleave(lines))));
        for (i, row) in rows.iter().enumerate() {
            samples[i * stride..][..8].copy_from_slice(row);
        }
    }
}

/// Filters a horizontal edge of both chroma planes. `tc` is one more than for the luma.
pub fn filter_chroma_rows(planes: [&mut [u8]; 2], at: usize, stride: usize, limits: Limits, tc: [i8; 4]) {
    filter_chroma_rows_with(planes, at, stride, limits, |lines| filter_chroma(lines, limits, tc));
}

/// Filters a horizontal edge of both chroma planes with a strength of 4.
pub fn filter_chroma_rows_strong(planes: [&mut [u8]; 2], at: usize, stride: usize, limits: Limits) {
    filter_chroma_rows_with(planes, at, stride, limits, |lines| filter_chroma_strong(lines, limits));
}

/// Filters a vertical edge of both chroma planes. `tc` is one more than for the luma.
pub fn filter_chroma_columns(planes: [&mut [u8]; 2], at: usize, stride: usize, limits: Limits, tc: [i8; 4]) {
    filter_chroma_columns_with(planes, at, stride, limits, |lines| filter_chroma(lines, limits, tc));
}

/// Filters a vertical edge of both chroma planes with a strength of 4.
pub fn filter_chroma_columns_strong(planes: [&mut [u8]; 2], at: usize, stride: usize, limits: Limits) {
    filter_chroma_columns_with(planes, at, stride, limits, |lines| filter_chroma_strong(lines, limits));
}

#[inline(always)]
fn filter_chroma_rows_with(
    [cb, cr]: [&mut [u8]; 2],
    at: usize,
    stride: usize,
    limits: Limits,
    filter: impl FnOnce([u8x16; 4]) -> Option<[u8x16; 2]>,
) {
    if limits.is_zero() {
        return;
    }
    let len = 3 * stride + 8;
    let (cb, cr) = (&mut cb[at - 2 * stride..][..len], &mut cr[at - 2 * stride..][..len]);
    let lines = [0, 1, 2, 3].map(|i| cast([eight_at(cb, i * stride), eight_at(cr, i * stride)]));
    if let Some(filtered) = filter(lines) {
        for (i, line) in filtered.into_iter().enumerate() {
            let [first, last]: [[u8; 8]; 2] = cast(line);
            cb[(i + 1) * stride..][..8].copy_from_slice(&first);
            cr[(i + 1) * stride..][..8].copy_from_slice(&last);
        }
    }
}

#[inline(always)]
fn filter_chroma_columns_with(
    [cb, cr]: [&mut [u8]; 2],
    at: usize,
    stride: usize,
    limits: Limits,
    filter: impl FnOnce([u8x16; 4]) -> Option<[u8x16; 2]>,
) {
    if limits.is_zero() {
        return;
    }
    let len = 7 * stride + 4;
    let (cb, cr) = (&mut cb[at - 2..][..len], &mut cr[at - 2..][..len]);
    let four_rows = |plane: &[u8], start: usize| {
        let row = |i: usize| -> [u8; 4] {
            let row = &plane[(start + i) * stride..][..4];
            row.try_into().expect("the slice has this length")
        };
        cast::<_, u8x16>([row(0), row(1), row(2), row(3)])
    };
    let rows = [four_rows(cb, 0), four_rows(cb, 4), four_rows(cr, 0), four_rows(cr, 4)];
    let lines = interleave(interleave(interleave(interleave(rows))));
    if let Some(filtered) = filter(lines) {
        let rows: [[u8; 2]; 16] = cast(interleave(filtered));
        for (i, row) in rows.iter().enumerate() {
            let plane = if i < 8 { &mut *cb } else { &mut *cr };
            plane[i % 8 * stride + 1..][..2].copy_from_slice(row);
        }
    }
}

#[inline(always)]
fn row_at(samples: &[u8], start: usize) -> u8x16 {
    u8x16::new(samples[start..][..16].try_into().expect("the slice has this length"))
}

#[inline(always)]
fn eight_at(samples: &[u8], start: usize) -> [u8; 8] {
    samples[start..][..8].try_into().expect("the slice has this length")
}

/// The 8 columns of 16 rows.
#[inline(always)]
fn columns(samples: &[u8], stride: usize) -> [u8x16; 8] {
    let mut rows = [u8x16::ZERO; 8];
    for (i, rows) in rows.iter_mut().enumerate() {
        *rows = cast([
            eight_at(samples, 2 * i * stride),
            eight_at(samples, (2 * i + 1) * stride),
        ]);
    }
    interleave(interleave(interleave(interleave(rows))))
}

/// Filters the samples `p2, p1, p0, q0, q1, q2` across the edge. Returns whether some can have changed.
#[inline(always)]
fn filter_luma(lines: &mut [u8x16; 6], limits: Limits, tc0: [i8; 4]) -> bool {
    let [p2, p1, p0, q0, q1, q2] = *lines;
    // Each value in four lanes. Those that are not filtered have 255 here.
    let tc0: u8x16 = cast(tc0.map(|tc0| [tc0; 4]));
    let is_unused = tc0.cmp_eq(u8x16::splat(255));
    let selected = limits.select([p1, p0, q0, q1]);
    if is_empty(selected & (is_unused ^ u8x16::splat(255))) {
        return false;
    }
    let selected = selected & (is_unused ^ u8x16::splat(255));
    let tc0 = tc0 & selected;
    let p_is_flat = is_near(p2, p0, limits.beta) & selected;
    let q_is_flat = is_near(q2, q0, limits.beta) & selected;
    let middle = average_up(p0, q0);
    let next = |outer: u8x16, sample: u8x16, is_flat: u8x16| {
        let limit = tc0 & is_flat;
        average_down(outer, middle)
            .max(sample.saturating_sub(limit))
            .min(sample.saturating_add(limit))
    };
    // A mask is -1 where it is set.
    let tc = tc0 - p_is_flat - q_is_flat;
    let [new_p0, new_q0] = filter_nearest([p1, p0, q0, q1], tc);
    *lines = [p2, next(p2, p1, p_is_flat), new_p0, new_q0, next(q2, q1, q_is_flat), q2];
    true
}

/// Adds `((q0 - p0) * 4 + p1 - q1 + 4) >> 3` to `p0` and removes it from `q0`, within the limit `tc`.
#[inline(always)]
fn filter_nearest([p1, p0, q0, q1]: [u8x16; 4], tc: u8x16) -> [u8x16; 2] {
    // The averages hold sums of differences without more than 8 bits. The offset of their total is 128 + 33.
    let (all, one, three) = (u8x16::splat(255), u8x16::splat(1), u8x16::splat(3));
    let far = average_up(average_up(p1, q1 ^ all), three);
    let near = average_up(q0, p0 ^ all);
    let sum = average_up(far, (p0 ^ q0) & one).saturating_add(near);
    let offset = u8x16::splat(128 + 33);
    let (less, more) = (offset.saturating_sub(sum).min(tc), sum.saturating_sub(offset).min(tc));
    [
        p0.saturating_sub(less).saturating_add(more),
        q0.saturating_sub(more).saturating_add(less),
    ]
}

/// Filters the samples `p3, p2, p1, p0, q0, q1, q2, q3` across the edge. Returns whether some can have changed.
#[inline(always)]
fn filter_luma_strong(lines: &mut [u8x16; 8], limits: Limits) -> bool {
    let [p3, p2, p1, p0, q0, q1, q2, q3] = *lines;
    let selected = limits.select([p1, p0, q0, q1]);
    if is_empty(selected) {
        return false;
    }
    let is_close = is_near(p0, q0, (limits.alpha >> 2) + 2) & selected;
    let p_is_flat = is_near(p2, p0, limits.beta) & is_close;
    let q_is_flat = is_near(q2, q0, limits.beta) & is_close;
    let [p_two, p_one, p_zero] = filter_side([p3, p2, p1, p0], [q0, q1]);
    let [q_two, q_one, q_zero] = filter_side([q3, q2, q1, q0], [p0, p1]);
    let [p_only, q_only] = filter_nearest_strong([p1, p0, q0, q1]);
    *lines = [
        p3,
        p_is_flat.blend(p_two, p2),
        p_is_flat.blend(p_one, p1),
        p_is_flat.blend(p_zero, selected.blend(p_only, p0)),
        q_is_flat.blend(q_zero, selected.blend(q_only, q0)),
        q_is_flat.blend(q_one, q1),
        q_is_flat.blend(q_two, q2),
        q3,
    ];
    true
}

/// New values of `p2, p1, p0`.
#[inline(always)]
fn filter_side(p: [u8x16; 4], q: [u8x16; 2]) -> [u8x16; 3] {
    let half = |widen: fn(u8x16) -> i16x8| {
        let ([p3, p2, p1, p0], [q0, q1]) = (p.map(widen), q.map(widen));
        let middle = p1 + p0 + q0;
        let four = i16x8::splat(4);
        [
            ((p3 + p2) * 2 + p2 + middle + four) >> 3,
            (p2 + middle + i16x8::splat(2)) >> 2,
            (p2 + middle * 2 + q1 + four) >> 3,
        ]
    };
    let (first, last) = (half(widen_first), half(widen_last));
    std::array::from_fn(|i| narrow(first[i], last[i]))
}

/// `(2 p1 + p0 + q1 + 2) >> 2`, and the same for the other side.
#[inline(always)]
fn filter_nearest_strong([p1, p0, q0, q1]: [u8x16; 4]) -> [u8x16; 2] {
    [
        average_up(p1, average_down(p0, q1)),
        average_up(q1, average_down(q0, p1)),
    ]
}

/// Filters the samples `p1, p0, q0, q1` across the edge, and returns `p0, q0` if some can have changed.
#[inline(always)]
fn filter_chroma(lines: [u8x16; 4], limits: Limits, tc: [i8; 4]) -> Option<[u8x16; 2]> {
    let tc = tc.map(|tc| tc.max(0) as u8);
    let [a, b, c, d] = tc.map(|tc| [tc; 2]);
    let tc: u8x16 = cast([a, b, c, d, a, b, c, d]);
    let tc = tc & limits.select(lines);
    (!is_empty(tc)).then(|| filter_nearest(lines, tc))
}

#[inline(always)]
fn filter_chroma_strong(lines: [u8x16; 4], limits: Limits) -> Option<[u8x16; 2]> {
    let selected = limits.select(lines);
    let [_, p0, q0, _] = lines;
    (!is_empty(selected)).then(|| {
        let [new_p0, new_q0] = filter_nearest_strong(lines);
        [selected.blend(new_p0, p0), selected.blend(new_q0, q0)]
    })
}

#[cfg(test)]
mod tests {
    use super::super::tables::{ALPHA, BETA, TC0};
    use super::super::test_samples;
    use super::*;

    const STRIDE: usize = 40;
    const AT: usize = 8 * STRIDE + 12;

    /// How to filter one position along an edge.
    #[derive(Clone, Copy)]
    enum Strength {
        /// Up to 3.
        Normal(i32),
        Strong,
    }

    /// The filter of clause 8.7.2.3 on samples at a distance of `step`.
    fn simple_filter(plane: &mut [u8], at: usize, step: usize, limits: Limits, strength: Strength, is_luma: bool) {
        let p: Vec<i32> = (1..=4).map(|i| plane[at - i * step].into()).collect();
        let q: Vec<i32> = (0..4).map(|i| plane[at + i * step].into()).collect();
        let (alpha, beta) = (i32::from(limits.alpha), i32::from(limits.beta));
        let is_near = |a: i32, b: i32, limit: i32| (a - b).abs() < limit;
        if !(is_near(p[0], q[0], alpha) && is_near(p[1], p[0], beta) && is_near(q[1], q[0], beta)) {
            return;
        }
        let is_flat = |side: &[i32]| is_luma && is_near(side[2], side[0], beta);
        let (p_is_flat, q_is_flat) = (is_flat(&p), is_flat(&q));
        let mut set = |i: isize, value: i32| {
            plane[at.wrapping_add_signed(i * step as isize)] = value.clamp(0, 255) as u8;
        };
        match strength {
            Strength::Normal(tc0) => {
                let extra = |is_flat: bool| i32::from(is_flat);
                let tc = tc0
                    + if is_luma {
                        extra(p_is_flat) + extra(q_is_flat)
                    } else {
                        0
                    };
                let delta = ((((q[0] - p[0]) << 2) + (p[1] - q[1]) + 4) >> 3).clamp(-tc, tc);
                set(-1, p[0] + delta);
                set(0, q[0] - delta);
                let next = |side: &[i32]| {
                    side[1] + ((side[2] + ((p[0] + q[0] + 1) >> 1) - (side[1] << 1)) >> 1).clamp(-tc0, tc0)
                };
                if p_is_flat {
                    set(-2, next(&p));
                }
                if q_is_flat {
                    set(1, next(&q));
                }
            }
            Strength::Strong => {
                let is_close = is_near(p[0], q[0], (alpha >> 2) + 2);
                let filter = |a: &[i32], b: &[i32], is_flat: bool| {
                    if is_flat && is_close {
                        [
                            (a[2] + 2 * a[1] + 2 * a[0] + 2 * b[0] + b[1] + 4) >> 3,
                            (a[2] + a[1] + a[0] + b[0] + 2) >> 2,
                            (2 * a[3] + 3 * a[2] + a[1] + a[0] + b[0] + 4) >> 3,
                        ]
                    } else {
                        [(2 * a[1] + a[0] + b[1] + 2) >> 2, a[1], a[2]]
                    }
                };
                for (i, value) in filter(&p, &q, p_is_flat).into_iter().enumerate() {
                    set(-1 - i as isize, value);
                }
                for (i, value) in filter(&q, &p, q_is_flat).into_iter().enumerate() {
                    set(i as isize, value);
                }
            }
        }
    }

    /// Samples with edges that are often filtered: noise with few levels.
    fn smooth_samples(seed: usize) -> Vec<u8> {
        let len = 24 * STRIDE;
        let [noise, _] = test_samples(len + seed);
        let base = (seed * 37 % 256) as u8;
        let range = [3, 8, 20, 60, 255][seed % 5];
        let samples = noise[seed..].iter();
        samples
            .map(|&sample| base.saturating_sub(range / 2).saturating_add(sample % range))
            .collect()
    }

    fn cases() -> impl Iterator<Item = (Vec<u8>, Limits, [i8; 4])> {
        (0..3000).map(|seed| {
            let (a, b) = (seed * 7 % 52, seed * 11 % 52);
            let limits = Limits {
                alpha: ALPHA[a],
                beta: BETA[b],
            };
            let tc0 = std::array::from_fn(|i| TC0[a][(seed >> (2 * i)) & 3]);
            (smooth_samples(seed), limits, tc0)
        })
    }

    #[test]
    fn luma_matches_the_specification() {
        for (samples, limits, tc0) in cases() {
            for (step, along) in [(STRIDE, 1), (1, STRIDE)] {
                let (mut out, mut expected) = (samples.clone(), samples.clone());
                for i in 0..16 {
                    if tc0[i / 4] >= 0 {
                        let strength = Strength::Normal(tc0[i / 4].into());
                        simple_filter(&mut expected, AT + i * along, step, limits, strength, true);
                    }
                }
                if step == 1 {
                    filter_luma_columns(&mut out, AT, STRIDE, limits, tc0);
                } else {
                    filter_luma_rows(&mut out, AT, STRIDE, limits, tc0);
                }
                assert_eq!(out, expected, "{limits:?}, {tc0:?}");

                let (mut out, mut expected) = (samples.clone(), samples.clone());
                for i in 0..16 {
                    simple_filter(&mut expected, AT + i * along, step, limits, Strength::Strong, true);
                }
                if step == 1 {
                    filter_luma_columns_strong(&mut out, AT, STRIDE, limits);
                } else {
                    filter_luma_rows_strong(&mut out, AT, STRIDE, limits);
                }
                assert_eq!(out, expected, "{limits:?}");
            }
        }
    }

    #[test]
    fn chroma_matches_the_specification() {
        for (cb, limits, tc0) in cases() {
            let cr: Vec<u8> = cb.iter().rev().copied().collect();
            let tc = tc0.map(|tc0| tc0 + 1);
            for (step, along) in [(STRIDE, 1), (1, STRIDE)] {
                for is_strong in [false, true] {
                    let (mut out, mut expected) = ([cb.clone(), cr.clone()], [cb.clone(), cr.clone()]);
                    for plane in &mut expected {
                        for i in 0..8 {
                            let strength = if is_strong {
                                Strength::Strong
                            } else {
                                Strength::Normal(tc[i / 2].into())
                            };
                            if is_strong || tc[i / 2] > 0 {
                                simple_filter(plane, AT + i * along, step, limits, strength, false);
                            }
                        }
                    }
                    let [cb, cr] = &mut out;
                    let planes = [&mut cb[..], &mut cr[..]];
                    match (step, is_strong) {
                        (1, false) => filter_chroma_columns(planes, AT, STRIDE, limits, tc),
                        (1, true) => filter_chroma_columns_strong(planes, AT, STRIDE, limits),
                        (_, false) => filter_chroma_rows(planes, AT, STRIDE, limits, tc),
                        (_, true) => filter_chroma_rows_strong(planes, AT, STRIDE, limits),
                    }
                    assert_eq!(out, expected, "{limits:?}, {tc:?}");
                }
            }
        }
    }

    /// All the values of the samples next to the edge, with the limits that matter.
    #[test]
    fn nearest_samples_match_the_formula() {
        for (p0, q0) in (0..=255).flat_map(|p0| (0..=255).map(move |q0| (p0, q0))) {
            for tc in [1, 4, 27] {
                let p1: [u8; 16] = std::array::from_fn(|i| (i * 17) as u8);
                let q1: [u8; 16] = std::array::from_fn(|i| (i * 73 + usize::from(p0)) as u8);
                let [p0s, q0s] = [p0, q0].map(u8x16::splat);
                let out = filter_nearest([u8x16::new(p1), p0s, q0s, u8x16::new(q1)], u8x16::splat(tc));
                let [new_p0, new_q0] = out.map(u8x16::to_array);
                for i in 0..16 {
                    let sum = 4 * (i32::from(q0) - i32::from(p0)) + i32::from(p1[i]) - i32::from(q1[i]) + 4;
                    let delta = (sum >> 3).clamp(-i32::from(tc), tc.into());
                    let expected = [i32::from(p0) + delta, i32::from(q0) - delta].map(|x| x.clamp(0, 255) as u8);
                    assert_eq!([new_p0[i], new_q0[i]], expected, "{p0} {q0} {} {} {tc}", p1[i], q1[i]);
                }
            }
        }
    }
}
