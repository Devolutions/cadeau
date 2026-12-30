//! The loop filter of [`edge_filter`](super::edge_filter) for 8-bit samples, for 16 or 32 positions along an edge at once.

use std::ops::{Add, Sub};

use wide::u8x16;
use xmf_vp9_avx2::{Avx2, U8x32, Work};

use super::edge_filter::Limits;
use super::loopfilter::{Edges, PlaneView, Units, COLUMNS, ROWS};
use crate::bytes::Bytes;
use crate::view::{rows_mut, View};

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
            let units = |units: u64| units >> (8 * row);
            let starts = Kinds::starts(edges).map(units);
            let middles = Kinds::middles(edges).map(units);
            // The columns of the units of the first row, and of those that are filtered with it.
            let any = |units: u64| {
                let units = if V::LANES == 32 { units | units >> 16 } else { units };
                (units | units >> 8) & 0xFF
            };
            let [used_starts, used_middles] = [any(starts.used), any(middles.used)];
            let mut columns = used_starts | used_middles;
            while columns != 0 {
                let column = columns.trailing_zeros() as usize;
                columns &= columns - 1;
                let limits = [0, 1, 2, 3].map(|i| limits[usize::from(self.levels[(row + i) & 7][column]) & 63]);
                let lanes = |units: u64| (units >> column) as u32 & 0x0101_0101;
                let at = origin + 8 * row * view.stride + 8 * column;
                if used_starts >> column & 1 != 0 {
                    Edge::new(starts.map(lanes), limits).filter_columns_of::<V>(source, view, at);
                }
                if used_middles >> column & 1 != 0 {
                    Edge::new(middles.map(lanes), limits).filter_columns_of::<V>(source, view, at + 4);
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
        let mut rows = edges.starts() | edges.middle;
        while rows != 0 {
            let row = rows.trailing_zeros() as usize / 8;
            rows &= !(0xFF << (8 * row));
            for (kinds, offset) in [(Kinds::starts(edges), 0), (Kinds::middles(edges), 4)] {
                for column in (0..8).step_by(V::LANES / 8) {
                    let units = kinds.map(|units| units >> (8 * row + column));
                    if units.used & ((1 << (V::LANES / 8)) - 1) == 0 {
                        continue;
                    }
                    let limits = [0, 1, 2, 3].map(|i| limits[usize::from(self.levels[row & 7][(column + i) & 7]) & 63]);
                    // From a bit for each unit to a byte.
                    let lanes = |units: u64| (units as u32 & 0xF).wrapping_mul(0x0020_4081) & 0x0101_0101;
                    let at = origin + (8 * row + offset) * view.stride + 8 * column;
                    Edge::new(units.map(lanes), limits).filter_rows_of::<V>(source, view, at);
                }
            }
        }
    }
}

/// The units that have an edge, those where three samples on each side of it can change, and those where seven can.
#[derive(Clone, Copy)]
struct Kinds<T> {
    used: T,
    long: T,
    longest: T,
}

impl Kinds<u64> {
    /// For the edges at the start of the units.
    #[inline(always)]
    fn starts(edges: &Edges) -> Self {
        Kinds {
            used: edges.starts(),
            long: edges.size_16 | edges.size_8,
            longest: edges.size_16,
        }
    }

    /// For the edges in the middle of the units.
    #[inline(always)]
    fn middles(edges: &Edges) -> Self {
        Kinds {
            used: edges.middle,
            long: 0,
            longest: 0,
        }
    }
}

impl<T> Kinds<T> {
    #[inline(always)]
    fn map<U>(self, change: impl Fn(T) -> U) -> Kinds<U> {
        Kinds {
            used: change(self.used),
            long: change(self.long),
            longest: change(self.longest),
        }
    }
}

/// How to filter an edge along four units.
#[derive(Clone, Copy)]
struct Edge {
    /// A byte for each unit, 255 or 0.
    kinds: Kinds<u32>,
    /// The bytes of the limits of each unit: `limit`, `edge_limit` and `threshold`.
    limits: [[u8; 4]; 4],
}

impl Edge {
    /// `units` has a byte for each unit, 1 or 0.
    #[inline(always)]
    fn new(units: Kinds<u32>, limits: [Limits; 4]) -> Self {
        Edge {
            kinds: units.map(|units| units * 0xFF),
            limits: limits.map(|limits| [limits.limit, limits.edge_limit, limits.threshold, limits.level]),
        }
    }

    /// If only two of four units have the edge, moves them to the start, and gives how many units there are before them.
    #[inline(always)]
    fn half(self) -> Option<(Self, usize)> {
        if self.kinds.used >> 16 == 0 {
            return Some((self, 0));
        }
        let [.., a, b] = self.limits;
        (self.kinds.used & 0xFFFF == 0).then_some((
            Edge {
                kinds: self.kinds.map(|units| units >> 16),
                limits: [a, b, a, b],
            },
            2,
        ))
    }

    #[inline(always)]
    fn filter_columns_of<V: Bytes>(self, source: V::Source, view: &mut PlaneView<'_, u8>, at: usize) {
        if V::LANES == 32 {
            if let Some((edge, before)) = self.half() {
                filter_columns::<u8x16>((), view, at + 8 * before * view.stride, edge);
                return;
            }
        }
        filter_columns::<V>(source, view, at, self);
    }

    #[inline(always)]
    fn filter_rows_of<V: Bytes>(self, source: V::Source, view: &mut PlaneView<'_, u8>, at: usize) {
        if V::LANES == 32 {
            if let Some((edge, before)) = self.half() {
                filter_rows::<u8x16>((), view, at + 8 * before, edge);
                return;
            }
        }
        filter_rows::<V>(source, view, at, self);
    }
}

/// Filters across the vertical edge on the left of the sample `at`.
#[inline(always)]
fn filter_columns<V: Bytes>(source: V::Source, view: &mut PlaneView<'_, u8>, at: usize, edge: Edge) {
    let stride = view.stride;
    if edge.kinds.longest == 0 {
        let data = &mut view.data[at - 4..];
        let columns = interleave(interleave(interleave(load_eights::<V>(source, data, stride))));
        if are_equal(source, &columns) {
            return;
        }
        let mut lines = [V::splat(source, 0); 16];
        lines[4..12].copy_from_slice(&columns);
        if filter(source, &mut lines, edge) > 0 {
            store_eights(&lines, data, stride);
        }
        return;
    }
    let data = &mut view.data[at - 8..];
    let mut lines = interleave(interleave(interleave(interleave(load_halves::<V>(
        source, data, stride,
    )))));
    if are_equal(source, &lines) {
        return;
    }
    let changed = filter(source, &mut lines, edge);
    if changed > 4 {
        let rows = interleave(interleave(interleave(interleave(lines))));
        for half in 0..V::LANES / 16 {
            for (row, rows) in rows_mut(&mut data[16 * half * stride..], stride, 16).zip(&rows) {
                row[..16].copy_from_slice(&rows.halves()[half]);
            }
        }
    } else if changed > 0 {
        store_eights(&lines, &mut data[4..], stride);
    }
}

/// Loads 16 samples from each of the first rows. Each vector has a row, and the one 16 rows below if it has 32 lanes.
#[inline(always)]
fn load_halves<V: Bytes>(source: V::Source, data: &[u8], stride: usize) -> Lines<V> {
    let mut first = View::new(data, stride).rows::<16>(16);
    let mut last = View::new(&data[(V::LANES - 16) * stride..], stride).rows::<16>(16);
    let mut lines = [V::splat(source, 0); 16];
    for line in &mut lines {
        let Some(first) = first.next() else { break };
        let last = if V::LANES == 32 { last.next() } else { None };
        *line = V::load_halves(source, first, last.unwrap_or(first));
    }
    lines
}

/// Loads eight samples from each of the first rows. Each vector has the rows with the same position in groups of eight,
/// where those of two groups are interleaved.
#[inline(always)]
fn load_eights<V: Bytes>(source: V::Source, data: &[u8], stride: usize) -> [V; 8] {
    let rows = |first: usize| View::new(&data[first * stride..], stride).rows::<8>(8);
    let (mut a, mut b) = (rows(0), rows(8));
    let (mut c, mut d) = (rows(V::LANES - 16), rows(V::LANES - 8));
    let mut vectors = [V::splat(source, 0); 8];
    for vector in &mut vectors {
        let (Some(a), Some(b)) = (a.next(), b.next()) else {
            break;
        };
        let (c, d) = if V::LANES == 32 {
            (c.next(), d.next())
        } else {
            (None, None)
        };
        *vector = V::load_eights(source, [a, b, c.unwrap_or(a), d.unwrap_or(b)]);
    }
    vectors
}

/// Stores the eight columns in the middle.
#[inline(always)]
fn store_eights<V: Bytes>(lines: &Lines<V>, data: &mut [u8], stride: usize) {
    let mut columns = [lines[0]; 8];
    columns.copy_from_slice(&lines[4..12]);
    // Each half has two rows.
    let rows = interleave(interleave(interleave(columns)));
    for half in 0..V::LANES / 16 {
        let mut out = rows_mut(&mut data[16 * half * stride..], stride, 16);
        for rows in &rows {
            let rows = rows.halves()[half];
            if let (Some(a), Some(b)) = (out.next(), out.next()) {
                a[..8].copy_from_slice(&rows[..8]);
                b[..8].copy_from_slice(&rows[8..]);
            }
        }
    }
}

/// Filters across the horizontal edge above the sample `at`.
#[inline(always)]
fn filter_rows<V: Bytes>(source: V::Source, view: &mut PlaneView<'_, u8>, at: usize, edge: Edge) {
    let stride = view.stride;
    let mut lines = [V::splat(source, 0); 16];
    // The filter depends on four or eight samples on each side.
    if edge.kinds.longest == 0 {
        let rows: [V; 8] = load_rows(source, &view.data[at - 4 * stride..], stride);
        if are_equal(source, &rows) {
            return;
        }
        lines[4..12].copy_from_slice(&rows);
    } else {
        lines = load_rows(source, &view.data[at - 8 * stride..], stride);
        if are_equal(source, &lines) {
            return;
        }
    }
    let changed = filter(source, &mut lines, edge);
    let rows = rows_mut(&mut view.data[at - changed * stride..], stride, 2 * changed);
    for (row, line) in rows.zip(&lines[8 - changed..8 + changed]) {
        line.store(row);
    }
}

/// Loads the first samples of the first rows.
#[inline(always)]
fn load_rows<V: Bytes, const N: usize>(source: V::Source, mut data: &[u8], stride: usize) -> [V; N] {
    // With this, there is only one length to check for each row.
    assert!(stride >= V::LANES, "{} samples in rows of {stride}", V::LANES);
    let mut lines = [V::splat(source, 0); N];
    for (i, line) in lines.iter_mut().enumerate() {
        let mut row = data;
        if i + 1 < N {
            (row, data) = data.split_at(stride);
        }
        *line = V::load(source, row);
    }
    lines
}

/// Whether all the lines are equal. No filter changes such samples. This is common in screen recordings.
#[inline(always)]
fn are_equal<V: Bytes>(source: V::Source, lines: &[V]) -> bool {
    let mut difference = V::splat(source, 0);
    for &line in lines {
        difference = difference | (line ^ lines[0]);
    }
    difference.is_zero()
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
fn filter<V: Bytes>(source: V::Source, v: &mut Lines<V>, edge: Edge) -> usize {
    let [limit, edge_limit, threshold] = V::spread_units(source, edge.limits);
    let units = |units: u32| V::spread(source, units.to_le_bytes());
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
    let mask = units(edge.kinds.used) & is_within(near.max(far), limit) & is_within(across, edge_limit);
    if mask.is_zero() {
        return 0;
    }
    let is_flat = if edge.kinds.long == 0 {
        splat(0)
    } else {
        let spread = distance(p2, p0)
            .max(distance(q2, q0))
            .max(distance(p3, p0))
            .max(distance(q3, q0));
        mask & units(edge.kinds.long) & is_within(near.max(spread), splat(1))
    };
    let is_very_flat = if edge.kinds.longest == 0 {
        splat(0)
    } else {
        let mut spread = splat(0);
        for k in 0..4 {
            spread = spread.max(distance(v[k], p0)).max(distance(v[12 + k], q0));
        }
        is_flat & units(edge.kinds.longest) & is_within(spread, splat(1))
    };

    // Each lane is changed by one of the filters below, or by none.
    let others = mask ^ is_flat;
    if !others.is_zero() {
        let is_smooth = is_within(near, threshold);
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
            levels: [[0; 8]; 8],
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
            *levels = std::array::from_fn(|_| (random(state) % 64) as u8);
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
            let limits = std::array::from_fn(|level| Limits::new(level as u8, round as u8 / 4 % 8));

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
