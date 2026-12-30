//! The loop filter of [`edge_filter`](super::edge_filter) for 8-bit samples, for 16 positions along an edge at once.

use std::ops::{Add, Sub};

use bytemuck::cast;
use wide::{i16x8, i8x16, u16x8, u8x16};

use super::edge_filter::Limits;
use super::tables::{TX_16X16, TX_4X4};
use crate::lanes::is_empty;
use crate::view::{rows_mut, start_of, View};

/// Samples across an edge. Each lane is a position along it. The edge is in the middle.
type Lines = [u8x16; 16];

/// Filters across a vertical edge, like [`Sample::filter_vertical`](super::sample::Sample::filter_vertical).
pub fn filter_vertical(data: &mut [u8], at: usize, stride: usize, size: u8, limits: &[&Limits]) {
    // No filter changes samples that are all equal. This is common in screen recordings.
    if size == TX_16X16 {
        filter_wide_columns(&mut data[at - 8..], stride, limits);
    } else {
        filter_columns(&mut data[at - 4..], stride, size, limits);
    }
}

fn filter_wide_columns(data: &mut [u8], stride: usize, limits: &[&Limits]) {
    let height = 8 * limits.len();
    if are_even::<16>(data, stride, height) {
        return;
    }
    let mut lines = [u8x16::ZERO; 16];
    for (line, row) in lines.iter_mut().zip(View::new(data, stride).rows::<16>(height)) {
        *line = u8x16::new(*row);
    }
    let mut lines = interleave(interleave(interleave(interleave(lines))));
    let changed = filter(&mut lines, TX_16X16, limits);
    if changed > 4 {
        let rows = interleave(interleave(interleave(interleave(lines))));
        for (out, row) in rows_mut(data, stride, height).zip(rows) {
            out[..16].copy_from_slice(row.as_array_ref());
        }
    } else if changed > 0 {
        store_columns(&lines, &mut data[4..], stride, height);
    }
}

fn filter_columns(data: &mut [u8], stride: usize, size: u8, limits: &[&Limits]) {
    let height = 8 * limits.len();
    if are_even::<8>(data, stride, height) {
        return;
    }
    let mut rows = [u8x16::ZERO; 16];
    for (out, row) in rows.iter_mut().zip(View::new(data, stride).rows::<8>(height)) {
        *out = cast([u64::from_le_bytes(*row), 0]);
    }
    // Two rows in each vector. To load them this way would take more time, since the compiler does it through memory.
    let pairs = std::array::from_fn(|i| u8x16::unpack_low(rows[i], rows[i + 8]));
    let columns: [u8x16; 8] = interleave(interleave(interleave(pairs)));
    let mut lines = [u8x16::ZERO; 16];
    lines[4..12].copy_from_slice(&columns);
    if filter(&mut lines, size, limits) > 0 {
        store_columns(&lines, data, stride, height);
    }
}

/// Stores the eight columns in the middle.
#[inline(always)]
fn store_columns(lines: &Lines, data: &mut [u8], stride: usize, height: usize) {
    let columns: [u8x16; 8] = lines[4..12].try_into().expect("the slice has this length");
    let rows: [[u8; 8]; 16] = cast(interleave(interleave(interleave(columns))));
    for (out, row) in rows_mut(data, stride, height).zip(&rows) {
        out[..8].copy_from_slice(row);
    }
}

/// Filters across a horizontal edge, like [`Sample::filter_horizontal`](super::sample::Sample::filter_horizontal).
pub fn filter_horizontal(data: &mut [u8], at: usize, stride: usize, size: u8, limits: &[&Limits]) {
    match (size == TX_16X16, limits.len()) {
        (false, 1) => filter_rows::<8, 4>(data, at, stride, size, limits),
        (false, _) => filter_rows::<16, 4>(data, at, stride, size, limits),
        (true, 1) => filter_rows::<8, 8>(data, at, stride, size, limits),
        (true, _) => filter_rows::<16, 8>(data, at, stride, size, limits),
    }
}

/// Filters `WIDTH` columns, which depend on `REACH` samples on each side of the edge.
fn filter_rows<const WIDTH: usize, const REACH: usize>(
    data: &mut [u8],
    at: usize,
    stride: usize,
    size: u8,
    limits: &[&Limits],
) {
    let samples = &data[at - REACH * stride..];
    let mut lines = [u8x16::ZERO; 16];
    let rows = View::new(samples, stride).rows::<WIDTH>(2 * REACH);
    for (line, row) in lines[8 - REACH..].iter_mut().zip(rows) {
        let mut lanes = [0; 16];
        lanes[..WIDTH].copy_from_slice(row);
        *line = u8x16::new(lanes);
    }
    let used = &lines[8 - REACH..8 + REACH];
    let difference = used.iter().fold(u8x16::ZERO, |all, &line| all | (line ^ used[0]));
    if is_empty(!difference.cmp_eq(u8x16::ZERO)) {
        return;
    }
    let changed = filter(&mut lines, size, limits);
    let rows = rows_mut(&mut data[at - changed * stride..], stride, 2 * changed);
    for (row, line) in rows.zip(&lines[8 - changed..8 + changed]) {
        row[..WIDTH].copy_from_slice(start_of::<WIDTH, _>(line.as_array_ref()));
    }
}

/// Whether the samples of each row are equal. `N` is 8 or 16.
#[inline(always)]
fn are_even<const N: usize>(data: &[u8], stride: usize, height: usize) -> bool {
    let difference = |row: &[u8; N]| {
        let first = u64::from_le_bytes(*start_of(row));
        let last = u64::from_le_bytes(*start_of(&row[N - 8..]));
        (first ^ first.rotate_left(8)) | (first ^ last)
    };
    let mut rows = View::new(data, stride).rows::<N>(height);
    // The first row is often enough to know. After it, a test for each row would take more time than it saves.
    rows.next().map_or(true, |row| difference(row) == 0) && rows.fold(0, |all, row| all | difference(row)) == 0
}

#[inline(always)]
fn every_byte(value: u8) -> u64 {
    u64::from(value) * 0x0101_0101_0101_0101
}

/// Interleaves the lanes of the first half of the vectors with those of the second half.
///
/// This turns the bits of the position of each sample by one: four times swaps the rows and the columns of 16x16 samples.
#[inline(always)]
fn interleave<const N: usize>(x: [u8x16; N]) -> [u8x16; N] {
    let mut out = x;
    for (i, out) in out.chunks_exact_mut(2).enumerate() {
        out[0] = u8x16::unpack_low(x[i], x[i + N / 2]);
        out[1] = u8x16::unpack_high(x[i], x[i + N / 2]);
    }
    out
}

/// The absolute value of the difference.
#[inline(always)]
fn distance(a: u8x16, b: u8x16) -> u8x16 {
    a.max(b) - a.min(b)
}

/// Where the values are not above the limits.
#[inline(always)]
fn is_within(values: u8x16, limits: u8x16) -> u8x16 {
    values.saturating_sub(limits).cmp_eq(u8x16::ZERO)
}

/// Takes the lanes of `a` where the mask is set, and those of `b` elsewhere.
#[inline(always)]
fn select(mask: u8x16, a: u8x16, b: u8x16) -> u8x16 {
    b ^ ((a ^ b) & mask)
}

/// Changes between samples and signed values around the middle.
#[inline(always)]
fn center(samples: u8x16) -> u8x16 {
    samples ^ u8x16::splat(0x80)
}

/// Halves the values `SHIFT` times. Processors have no shift for bytes.
#[inline(always)]
fn shift_right<const SHIFT: i32>(values: u8x16) -> u8x16 {
    let shifted: u16x8 = cast::<u8x16, u16x8>(values) >> SHIFT;
    cast::<u16x8, u8x16>(shifted) & u8x16::splat(0xFF >> SHIFT)
}

/// The same for signed values.
#[inline(always)]
fn shift_right_signed<const SHIFT: i32>(values: i8x16) -> i8x16 {
    let shifted = shift_right::<SHIFT>(center(cast(values)));
    cast(shifted - u8x16::splat(0x80 >> SHIFT))
}

/// Filters the lanes, eight for each of the limits. Gives how many samples on each side of the edge can have changed.
#[inline(always)]
fn filter(v: &mut Lines, size: u8, limits: &[&Limits]) -> usize {
    let (first, last) = (limits[0], limits[limits.len() - 1]);
    let has_two = limits.len() > 1;
    let lanes =
        |value: fn(&Limits) -> i16| -> u8x16 { cast([value(first), value(last)].map(|limit| every_byte(limit as u8))) };
    let is_used: u8x16 = cast([u64::MAX, if has_two { u64::MAX } else { 0 }]);

    let (p3, p2, p1, p0) = (v[4], v[5], v[6], v[7]);
    let (q0, q1, q2, q3) = (v[8], v[9], v[10], v[11]);
    let near = distance(p1, p0).max(distance(q1, q0));
    let far = distance(p3, p2)
        .max(distance(p2, p1))
        .max(distance(q2, q1))
        .max(distance(q3, q2));
    let middle = distance(p0, q0);
    let across = middle
        .saturating_add(middle)
        .saturating_add(shift_right::<1>(distance(p1, q1)));
    let mask = is_used
        & is_within(near.max(far), lanes(|limits| limits.limit))
        & is_within(across, lanes(|limits| limits.edge_limit));
    if is_empty(mask) {
        return 0;
    }
    let is_flat = if size == TX_4X4 {
        u8x16::ZERO
    } else {
        let spread = distance(p2, p0)
            .max(distance(q2, q0))
            .max(distance(p3, p0))
            .max(distance(q3, q0));
        mask & is_within(near.max(spread), u8x16::splat(1))
    };
    let is_very_flat = if size == TX_16X16 {
        let mut spread = u8x16::ZERO;
        for k in 0..4 {
            spread = spread.max(distance(v[k], p0)).max(distance(v[12 + k], q0));
        }
        is_flat & is_within(spread, u8x16::splat(1))
    } else {
        u8x16::ZERO
    };

    let original = *v;
    let others = mask ^ is_flat;
    if !is_empty(others) {
        let is_smooth = is_within(near, lanes(|limits| limits.threshold));
        let [a1, a0, b0, b1]: [i8x16; 4] = [p1, p0, q0, q1].map(|samples| cast(center(samples)));
        let difference = b0.saturating_sub(a0);
        let outside: u8x16 = cast(a1.saturating_sub(b1));
        let step = cast::<u8x16, i8x16>(outside ^ (outside & is_smooth))
            .saturating_add(difference)
            .saturating_add(difference)
            .saturating_add(difference);
        let step: i8x16 = cast(cast::<i8x16, u8x16>(step) & others);
        let after = shift_right_signed::<3>(step.saturating_add(i8x16::splat(4)));
        let before = shift_right_signed::<3>(step.saturating_add(i8x16::splat(3)));
        let outer: u8x16 = cast(shift_right_signed::<1>(after + i8x16::splat(1)));
        let outer: i8x16 = cast(outer & is_smooth);
        v[8] = center(cast(b0.saturating_sub(after)));
        v[7] = center(cast(a0.saturating_add(before)));
        v[9] = center(cast(b1.saturating_sub(outer)));
        v[6] = center(cast(a1.saturating_add(outer)));
    }
    if is_empty(is_flat) {
        return 2;
    }
    if is_flat != is_very_flat {
        average::<3>(&original, is_flat, middle, v);
    }
    if is_empty(is_very_flat) {
        return 3;
    }
    average::<4>(&original, is_very_flat, middle, v);
    7
}

/// Averages `1 << LOG2` samples around each one that the filter of that length can change. Only changes the lanes where
/// the mask is set. There, the samples on each side of the edge are within 1 of the one next to it, and `middle` is the
/// difference across the edge.
#[inline(always)]
fn average<const LOG2: i32>(v: &Lines, mask: u8x16, middle: u8x16, out: &mut Lines) {
    let round = 1 << (LOG2 - 1);
    // The sums of the differences from the smallest sample are at most `2 * round * (middle + 2) + round`. They fit in
    // bytes, unless the edge is high.
    let is_low = is_within(middle, u8x16::splat((128 / round) as u8 - 3));
    let averages = if is_empty(mask & !is_low) {
        let base = v[7].min(v[8]).saturating_sub(u8x16::splat(1));
        let differences = v.map(|line| line - base);
        averages::<LOG2, _>(&differences, u8x16::splat(round as u8)).map(|sum| shift_right::<LOG2>(sum) + base)
    } else {
        let low = averages::<LOG2, _>(&v.map(i16x8::from_u8x16_low), i16x8::splat(round));
        let high = averages::<LOG2, _>(&v.map(i16x8::from_u8x16_high), i16x8::splat(round));
        std::array::from_fn(|i| u8x16::narrow_i16x8(low[i] >> LOG2, high[i] >> LOG2))
    };
    let n = usize::from(round as u8) - 1;
    for i in 8 - n..8 + n {
        out[i] = select(mask, averages[i], out[i]);
    }
}

/// The sums for the averages, which start with `round`.
#[inline(always)]
fn averages<const LOG2: i32, V: Copy + Add<Output = V> + Sub<Output = V>>(v: &[V; 16], round: V) -> [V; 16] {
    let n = (1isize << (LOG2 - 1)) - 1;
    let line = |k: isize| v[(k.clamp(-(n + 1), n) + 8) as usize];
    let mut out = *v;
    let mut sum = round;
    for k in -2 * n..=0 {
        sum = sum + line(k);
    }
    for k in -n..n {
        out[(k + 8) as usize] = sum + line(k);
        sum = sum + line(k + 1 + n) - line(k - n);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::edge_filter;
    use crate::codec::tables::TX_8X8;

    /// Most of the samples are around two values, for the filters to have something to change.
    fn samples(state: &mut u32) -> Vec<u8> {
        let mut random = || {
            *state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *state >> 16
        };
        let (base, step, noise) = (random() % 200, random() % 40, 1 << (random() % 6));
        let is_vertical = random() % 2 == 0;
        (0..32 * 32)
            .map(|i| {
                let position = if is_vertical { i % 32 } else { i / 32 };
                let side = if position < 16 { 0 } else { step };
                (base + side + random() % noise) as u8
            })
            .collect()
    }

    #[test]
    fn bytes_are_filtered_like_words() {
        let mut state = 1;
        for round in 0..6000 {
            let mut bytes = samples(&mut state);
            let mut words: Vec<u16> = bytes.iter().map(|&sample| u16::from(sample)).collect();
            let limits = [state >> 26, state >> 20 & 63].map(|level| Limits::new(level as i32, round % 8));
            let limits = &[&limits[0], &limits[1]][..=round as usize / 8 % 2];
            let size = [TX_4X4, TX_8X8, TX_16X16][round as usize % 3];
            let at = 8 * 32 + 16;
            if round / 16 % 2 == 0 {
                filter_vertical(&mut bytes, at, 32, size, limits);
                for (i, &&limits) in limits.iter().enumerate() {
                    edge_filter::filter_vertical(&mut words, at + 8 * i * 32, 32, size, limits, 8);
                }
            } else {
                let at = 16 * 32 + 8;
                filter_horizontal(&mut bytes, at, 32, size, limits);
                for (i, &&limits) in limits.iter().enumerate() {
                    edge_filter::filter_horizontal(&mut words, at + 8 * i, 32, size, limits, 8);
                }
            }
            let words: Vec<u8> = words.iter().map(|&sample| sample as u8).collect();
            assert!(bytes == words, "round {round}, size {size}, {limits:?}");
        }
    }
}
