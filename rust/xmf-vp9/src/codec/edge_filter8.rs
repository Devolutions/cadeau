//! The loop filter of [`edge_filter`](super::edge_filter) for 8-bit samples, for 16 or 32 positions along an edge at once.

use std::ops::{Add, Sub};

use wide::u8x16;
use xmf_vp9_avx2::{Avx2, U8x32, Work};

use super::edge_filter::Limits;
use super::loopfilter::{Edges, PlaneView, Units, COLUMNS, ROWS};
use crate::bytes::Bytes;
use crate::view::{rows_mut, start_of, View};

/// Samples across an edge. Each lane is a position along it. The edge is in the middle.
type Lines<V> = [V; 16];

/// Filters the edges of a superblock, whose first sample is at `origin`.
pub fn filter_units(view: &mut PlaneView<'_, u8>, origin: usize, units: &Units, limits: &[Limits; 64]) {
    let work = FilterUnits {
        view,
        origin,
        units,
        limits,
    };
    if let Some(avx2) = Avx2::detect() {
        avx2.run(work);
    } else {
        work.filter::<u8x16>(());
    }
}

struct FilterUnits<'a, 'b> {
    view: &'a mut PlaneView<'b, u8>,
    origin: usize,
    units: &'a Units,
    limits: &'a [Limits; 64],
}

impl Work for FilterUnits<'_, '_> {
    type Output = ();

    #[inline(always)]
    fn run(self, avx2: Avx2) {
        self.filter::<U8x32>(avx2);
    }
}

impl FilterUnits<'_, '_> {
    #[inline(always)]
    fn filter<V: Bytes>(self, source: V::Source) {
        self.units
            .filter_columns::<V>(source, self.view, self.origin, self.limits);
        self.units.filter_rows::<V>(source, self.view, self.origin, self.limits);
    }
}

impl Units {
    /// Filters across the edges between columns. The units above each other are filtered together.
    #[inline(always)]
    fn filter_columns<V: Bytes>(
        &self,
        source: V::Source,
        view: &mut PlaneView<'_, u8>,
        origin: usize,
        limits: &[Limits; 64],
    ) {
        let edges = &self.edges[COLUMNS];
        for row in (0..8).step_by(V::LANES / 8) {
            // The units of the first row of units, and of those that are filtered with it.
            let any = |units: u64| {
                let units = units >> (8 * row);
                let units = if V::LANES == 32 { units | units >> 16 } else { units };
                (units | units >> 8) & 0xFF
            };
            let [starts, middles] = [any(edges.starts()), any(edges.middle)];
            let mut columns = starts | middles;
            while columns != 0 {
                let column = columns.trailing_zeros() as usize;
                columns &= columns - 1;
                let levels = std::array::from_fn(|i| (self.levels[(row + i) & 7] >> (8 * column)) as u8);
                let lanes = |units: u64| (units >> (8 * row + column)) as u32 & 0x0101_0101;
                let at = origin + 8 * row * view.stride + 8 * column;
                for (used, offset) in [(starts, 0), (middles, 4)] {
                    if used >> column & 1 != 0 {
                        let edge = Edge::new(edges, offset, lanes, levels);
                        edge.filter_columns_of::<V>(source, view, at + offset, limits);
                    }
                }
            }
        }
    }

    /// Filters across the edges between rows. The units next to each other are filtered together.
    #[inline(always)]
    fn filter_rows<V: Bytes>(
        &self,
        source: V::Source,
        view: &mut PlaneView<'_, u8>,
        origin: usize,
        limits: &[Limits; 64],
    ) {
        let edges = &self.edges[ROWS];
        let (starts, middles) = (edges.starts(), edges.middle);
        let mut rows = starts | middles;
        while rows != 0 {
            let row = rows.trailing_zeros() as usize / 8;
            rows &= !(0xFF << (8 * row));
            for (used, offset) in [(starts, 0), (middles, 4)] {
                for column in (0..8).step_by(V::LANES / 8) {
                    let first = 8 * row + column;
                    if used >> first & ((1 << (V::LANES / 8)) - 1) == 0 {
                        continue;
                    }
                    let levels = ((self.levels[row & 7] >> (8 * column)) as u32).to_le_bytes();
                    // From a bit for each unit to a byte.
                    let lanes = |units: u64| ((units >> first) as u32 & 0xF).wrapping_mul(0x0020_4081) & 0x0101_0101;
                    let at = origin + (8 * row + offset) * view.stride + 8 * column;
                    let edge = Edge::new(edges, offset, lanes, levels);
                    edge.filter_rows_of::<V>(source, view, at, limits);
                }
            }
        }
    }
}

/// How to filter an edge. Each value has a byte for each unit along it, and the masks have 255 or 0.
#[derive(Clone, Copy)]
struct Edge {
    /// The units that have the edge.
    is_used: u32,
    /// Those where three samples on each side can change.
    is_long: u32,
    /// Those where seven samples on each side can change.
    is_longest: u32,
    levels: [u8; 4],
}

impl Edge {
    /// The edge of some units at an offset of 0 or 4. `lanes` gives 1 in the byte of each of these units, from all of them.
    #[inline(always)]
    fn new(edges: &Edges, offset: usize, lanes: impl Fn(u64) -> u32, levels: [u8; 4]) -> Self {
        let [is_used, is_long, is_longest] = if offset == 0 {
            [edges.starts(), edges.size_16 | edges.size_8, edges.size_16]
        } else {
            [edges.middle, 0, 0]
        };
        Edge {
            is_used: lanes(is_used) * 0xFF,
            is_long: lanes(is_long) * 0xFF,
            is_longest: lanes(is_longest) * 0xFF,
            levels,
        }
    }

    /// If only two of four units have the edge, moves them to the start, and gives how many units there are before them.
    #[inline(always)]
    fn half(self) -> Option<(Self, usize)> {
        if self.is_used >> 16 == 0 {
            return Some((self, 0));
        }
        let [.., a, b] = self.levels;
        (self.is_used & 0xFFFF == 0).then_some((
            Edge {
                is_used: self.is_used >> 16,
                is_long: self.is_long >> 16,
                is_longest: self.is_longest >> 16,
                levels: [a, b, 0, 0],
            },
            2,
        ))
    }

    #[inline(always)]
    fn filter_columns_of<V: Bytes>(
        self,
        source: V::Source,
        view: &mut PlaneView<'_, u8>,
        at: usize,
        limits: &[Limits; 64],
    ) {
        if V::LANES == 32 {
            if let Some((edge, before)) = self.half() {
                filter_columns::<u8x16>((), view, at + 8 * before * view.stride, edge, limits);
                return;
            }
        }
        filter_columns::<V>(source, view, at, self, limits);
    }

    #[inline(always)]
    fn filter_rows_of<V: Bytes>(
        self,
        source: V::Source,
        view: &mut PlaneView<'_, u8>,
        at: usize,
        limits: &[Limits; 64],
    ) {
        if V::LANES == 32 {
            if let Some((edge, before)) = self.half() {
                filter_rows::<u8x16>((), view, at + 8 * before, edge, limits);
                return;
            }
        }
        filter_rows::<V>(source, view, at, self, limits);
    }
}

/// Filters across the vertical edge on the left of the sample `at`.
#[inline(always)]
fn filter_columns<V: Bytes>(
    source: V::Source,
    view: &mut PlaneView<'_, u8>,
    at: usize,
    edge: Edge,
    limits: &[Limits; 64],
) {
    let stride = view.stride;
    let mut lines = [V::splat(source, 0); 16];
    if edge.is_longest == 0 {
        let data = &mut view.data[at - 4..][..(V::LANES - 1) * stride + 8];
        // No filter changes samples that are all equal. This is common in screen recordings.
        if are_even::<8>(data, stride, V::LANES) {
            return;
        }
        let mut columns = [lines[0]; 8];
        for (i, columns) in columns.iter_mut().enumerate() {
            let row = |row: usize| start_of(&data[(i + row) * stride..]);
            *columns = V::load_eights(source, row);
        }
        let columns = interleave(interleave(interleave(columns)));
        lines[4..12].copy_from_slice(&columns);
        if filter(source, &mut lines, edge, limits) > 0 {
            store_columns(&lines, data, stride);
        }
        return;
    }
    let data = &mut view.data[at - 8..][..(V::LANES - 1) * stride + 16];
    if are_even::<16>(data, stride, V::LANES) {
        return;
    }
    for (i, line) in lines.iter_mut().enumerate() {
        *line = V::load_halves(source, |half| start_of(&data[(i + 16 * half) * stride..]));
    }
    let mut lines = interleave(interleave(interleave(interleave(lines))));
    let changed = filter(source, &mut lines, edge, limits);
    if changed > 4 {
        let rows = interleave(interleave(interleave(interleave(lines))));
        for (i, rows) in rows.iter().enumerate() {
            for (half, row) in rows.halves()[..V::LANES / 16].iter().enumerate() {
                data[(i + 16 * half) * stride..][..16].copy_from_slice(row);
            }
        }
    } else if changed > 0 {
        store_columns(&lines, &mut data[4..], stride);
    }
}

/// Stores the eight columns in the middle.
#[inline(always)]
fn store_columns<V: Bytes>(lines: &Lines<V>, data: &mut [u8], stride: usize) {
    let mut columns = [lines[0]; 8];
    columns.copy_from_slice(&lines[4..12]);
    let rows = interleave(interleave(interleave(columns)));
    for (i, rows) in rows.iter().enumerate() {
        for (half, rows) in rows.halves()[..V::LANES / 16].iter().enumerate() {
            let at = (2 * i + 16 * half) * stride;
            data[at..][..8].copy_from_slice(&rows[..8]);
            data[at + stride..][..8].copy_from_slice(&rows[8..]);
        }
    }
}

/// Filters across the horizontal edge above the sample `at`.
#[inline(always)]
fn filter_rows<V: Bytes>(
    source: V::Source,
    view: &mut PlaneView<'_, u8>,
    at: usize,
    edge: Edge,
    limits: &[Limits; 64],
) {
    let stride = view.stride;
    let mut lines = [V::splat(source, 0); 16];
    // The number of samples on each side that the filter depends on.
    let reach = if edge.is_longest == 0 { 4 } else { 8 };
    let first = at - reach * stride;
    let data = &view.data[first..][..(2 * reach - 1) * stride + V::LANES];
    for (i, line) in lines[8 - reach..8 + reach].iter_mut().enumerate() {
        *line = V::load(source, &data[i * stride..]);
    }
    let start = lines[8 - reach];
    let mut difference = V::splat(source, 0);
    for &line in &lines[8 - reach..8 + reach] {
        difference = difference | (line ^ start);
    }
    // No filter changes samples that are all equal. This is common in screen recordings.
    if difference.is_zero() {
        return;
    }
    let changed = filter(source, &mut lines, edge, limits);
    let rows = rows_mut(&mut view.data[at - changed * stride..], stride, 2 * changed);
    for (row, line) in rows.zip(&lines[8 - changed..8 + changed]) {
        line.store(row);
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

/// Interleaves the lanes of the first half of the vectors with those of the second half, separately for each 16 lanes.
///
/// This turns the bits of the position of each sample by one: four times swaps the rows and the columns of 16x16 samples.
#[inline(always)]
fn interleave<V: Bytes, const N: usize>(x: [V; N]) -> [V; N] {
    let mut out = x;
    for (i, out) in out.chunks_exact_mut(2).enumerate() {
        out[0] = x[i].unpack_low(x[i + N / 2]);
        out[1] = x[i].unpack_high(x[i + N / 2]);
    }
    out
}

/// The absolute value of the difference.
#[inline(always)]
fn distance<V: Bytes>(a: V, b: V) -> V {
    a.max(b) - a.min(b)
}

/// Where the values are not above the limits.
#[inline(always)]
fn is_within<V: Bytes>(values: V, limits: V) -> V {
    values.min(limits).equals(values)
}

/// Takes the lanes of `a` where the mask is set, and those of `b` elsewhere.
#[inline(always)]
fn select<V: Bytes>(mask: V, a: V, b: V) -> V {
    b ^ ((a ^ b) & mask)
}

/// Halves the values `SHIFT` times. Processors have no shift for bytes.
#[inline(always)]
fn shift_right<V: Bytes, const SHIFT: i32>(source: V::Source, values: V) -> V {
    values.shift_pairs_right::<SHIFT>() & V::splat(source, 0xFF >> SHIFT)
}

/// The same for signed values.
#[inline(always)]
fn shift_right_signed<V: Bytes, const SHIFT: i32>(source: V::Source, values: V) -> V {
    let shifted = shift_right::<V, SHIFT>(source, values ^ V::splat(source, 0x80));
    shifted - V::splat(source, 0x80 >> SHIFT)
}

/// Filters the lanes, eight for each unit. Gives how many samples on each side of the edge can have changed.
#[inline(always)]
fn filter<V: Bytes>(source: V::Source, v: &mut Lines<V>, edge: Edge, limits: &[Limits; 64]) -> usize {
    let limits = edge.levels.map(|level| limits[usize::from(level) & 63]);
    let units = |bytes: [u8; 4]| V::spread(source, bytes);
    let splat = |byte: u8| V::splat(source, byte);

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
        .saturating_add(shift_right::<V, 1>(source, distance(p1, q1)));
    let mask = units(edge.is_used.to_le_bytes())
        & is_within(near.max(far), units(limits.map(|limits| limits.limit as u8)))
        & is_within(across, units(limits.map(|limits| limits.edge_limit as u8)));
    if mask.is_zero() {
        return 0;
    }
    let is_flat = if edge.is_long == 0 {
        splat(0)
    } else {
        let spread = distance(p2, p0)
            .max(distance(q2, q0))
            .max(distance(p3, p0))
            .max(distance(q3, q0));
        mask & units(edge.is_long.to_le_bytes()) & is_within(near.max(spread), splat(1))
    };
    let is_very_flat = if edge.is_longest == 0 {
        splat(0)
    } else {
        let mut spread = splat(0);
        for k in 0..4 {
            spread = spread.max(distance(v[k], p0)).max(distance(v[12 + k], q0));
        }
        is_flat & units(edge.is_longest.to_le_bytes()) & is_within(spread, splat(1))
    };

    // Each lane is changed by one of the filters below, or by none.
    let others = mask ^ is_flat;
    if !others.is_zero() {
        let is_smooth = is_within(near, units(limits.map(|limits| limits.threshold as u8)));
        // Signed values around the middle.
        let middle = splat(0x80);
        let (a1, a0, b0, b1) = (p1 ^ middle, p0 ^ middle, q0 ^ middle, q1 ^ middle);
        let difference = b0.saturating_sub_signed(a0);
        let outside = a1.saturating_sub_signed(b1);
        let step = (outside ^ (outside & is_smooth))
            .saturating_add_signed(difference)
            .saturating_add_signed(difference)
            .saturating_add_signed(difference);
        let step = step & others;
        let after = shift_right_signed::<V, 3>(source, step.saturating_add_signed(splat(4)));
        let before = shift_right_signed::<V, 3>(source, step.saturating_add_signed(splat(3)));
        let outer = shift_right_signed::<V, 1>(source, after + splat(1)) & is_smooth;
        v[8] = b0.saturating_sub_signed(after) ^ middle;
        v[7] = a0.saturating_add_signed(before) ^ middle;
        v[9] = b1.saturating_sub_signed(outer) ^ middle;
        v[6] = a1.saturating_add_signed(outer) ^ middle;
    }
    if is_flat.is_zero() {
        return 2;
    }
    let is_only_flat = is_flat ^ is_very_flat;
    if !is_only_flat.is_zero() {
        average::<V, 3>(source, v, is_only_flat, middle);
    }
    if is_very_flat.is_zero() {
        return 3;
    }
    average::<V, 4>(source, v, is_very_flat, middle);
    7
}

/// Averages `1 << LOG2` samples around each one that the filter of that length can change. Only changes the lanes where
/// the mask is set. There, the samples on each side of the edge are within 1 of the one next to it, and `middle` is the
/// difference across the edge.
#[inline(always)]
fn average<V: Bytes, const LOG2: i32>(source: V::Source, v: &mut Lines<V>, mask: V, middle: V) {
    let round = 1u8 << (LOG2 - 1);
    let n = usize::from(round) - 1;
    // The sums of the differences from the smallest sample are at most `2 * round * (middle + 2) + round`. They fit in
    // bytes, unless the edge is high.
    let is_low = is_within(middle, V::splat(source, 128 / round - 3));
    if (mask & (mask ^ is_low)).is_zero() {
        let base = v[7].min(v[8]).saturating_sub(V::splat(source, 1));
        let mut differences = [base; 16];
        for i in 7 - n..9 + n {
            differences[i] = v[i] - base;
        }
        let sums = averages::<LOG2, _>(&differences, V::splat(source, round));
        for i in 8 - n..8 + n {
            v[i] = select(mask, shift_right::<V, LOG2>(source, sums[i]) + base, v[i]);
        }
    } else {
        let round = Halves([V::splat_word(source, i16::from(round)); 2]);
        let mut halves = [round; 16];
        for i in 7 - n..9 + n {
            halves[i] = Halves(v[i].widen());
        }
        let sums = averages::<LOG2, _>(&halves, round);
        for i in 8 - n..8 + n {
            v[i] = select(mask, V::narrow::<LOG2>(sums[i].0), v[i]);
        }
    }
}

/// The values of all the lanes in two vectors.
#[derive(Clone, Copy)]
struct Halves<W>([W; 2]);

impl<W: Copy + Add<Output = W>> Add for Halves<W> {
    type Output = Self;

    #[inline(always)]
    fn add(self, other: Self) -> Self {
        Halves([self.0[0] + other.0[0], self.0[1] + other.0[1]])
    }
}

impl<W: Copy + Sub<Output = W>> Sub for Halves<W> {
    type Output = Self;

    #[inline(always)]
    fn sub(self, other: Self) -> Self {
        Halves([self.0[0] - other.0[0], self.0[1] - other.0[1]])
    }
}

/// The sums for the averages, which start with `round`.
#[inline(always)]
fn averages<const LOG2: i32, V: Copy + Add<Output = V> + Sub<Output = V>>(v: &[V; 16], round: V) -> [V; 16] {
    let n = (1isize << (LOG2 - 1)) - 1;
    let line = |k: isize| v[(k.clamp(-(n + 1), n) + 8) as usize];
    let mut sums = [round; 16];
    let mut sum = round;
    for k in -2 * n..=0 {
        sum = sum + line(k);
    }
    for k in -n..n {
        sums[(k + 8) as usize] = sum + line(k);
        sum = sum + line(k + 1 + n) - line(k - n);
    }
    sums
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::edge_filter;

    /// A superblock with eight samples around it.
    const SIZE: usize = 80;
    const ORIGIN: usize = 8 * SIZE + 8;

    fn random(state: &mut u32) -> u32 {
        *state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *state >> 16
    }

    /// Squares of eight samples with some noise around one value, for the filters to have something to change.
    fn samples(state: &mut u32) -> Vec<u8> {
        let (base, step, noise) = (
            random(state) % 200,
            [0, 4, 20, 60, 255][random(state) as usize % 5],
            1 << (random(state) % 6),
        );
        let steps: Vec<u32> = (0..100).map(|_| random(state) % (step + 1)).collect();
        (0..SIZE * SIZE)
            .map(|i| base + steps[i / SIZE / 8 * 10 + i % SIZE / 8] + random(state) % noise)
            .map(|sample| sample.min(255) as u8)
            .collect()
    }

    /// Edges of all the kinds. `density` is how many of 16 units have one of them.
    fn units(state: &mut u32, density: u32) -> Units {
        let mut units = Units {
            edges: [Edges::default(); 2],
            levels: [0; 8],
        };
        for edges in &mut units.edges {
            for unit in 0..64 {
                let mut bit = || u64::from(random(state) % 16 < density) << unit;
                edges.middle |= bit();
                let start = bit();
                *[&mut edges.size_16, &mut edges.size_8, &mut edges.size_4][random(state) as usize % 3] |= start;
            }
        }
        for levels in &mut units.levels {
            *levels = u64::from_le_bytes(std::array::from_fn(|_| (random(state) % 64) as u8));
        }
        units
    }

    /// The vectors of each size give the same samples as the filter for more bits, which works on one sample at a time.
    #[test]
    fn bytes_are_filtered_like_words() {
        let mut state = 1;
        for round in 0..600 {
            let original = samples(&mut state);
            let units = units(&mut state, [1, 4, 8, 16][round % 4]);
            let limits = std::array::from_fn(|level| Limits::new(level as i32, round as i32 / 4 % 8));

            let mut words: Vec<u16> = original.iter().map(|&sample| u16::from(sample)).collect();
            edge_filter::filter_units(&mut view(&mut words), ORIGIN, &units, &limits, 8);
            let expected: Vec<u8> = words.iter().map(|&sample| sample as u8).collect();

            let filtered = |filter: &dyn Fn(FilterUnits<'_, '_>)| {
                let mut bytes = original.clone();
                filter(FilterUnits {
                    view: &mut view(&mut bytes),
                    origin: ORIGIN,
                    units: &units,
                    limits: &limits,
                });
                bytes
            };
            assert!(filtered(&|work| work.filter::<u8x16>(())) == expected, "round {round}");
            if let Some(avx2) = Avx2::detect() {
                assert!(filtered(&|work| avx2.run(work)) == expected, "round {round} with AVX2");
            }
        }
    }

    fn view<S>(data: &mut [S]) -> PlaneView<'_, S> {
        PlaneView {
            data,
            stride: SIZE,
            oy: 0,
        }
    }
}
