//! The loop filter, which smooths the edges of the transforms: section 7.14 of the specification.
//!
//! It works on 8 samples along an edge, which come from two blocks of 4x4 with their own strengths.

use wide::{i16x8, CmpGt};

use super::grids::EdgeCell;
use super::rows::{LastRows, RowBuffer};
use crate::block::FrameInfo;
use crate::picture::{Grid, Plane};
use crate::sample::Sample;
use crate::vector::{clamp, difference, halves};

/// Limits for each level.
#[derive(Debug, Clone, Copy, Default)]
struct Strength {
    /// `limit`, `blimit` and `thresh`
    inside: i16,
    edge: i16,
    high_variance: i16,
}

impl Strength {
    fn new(level: u8, sharpness: u8, bit_depth: u8) -> Self {
        if level == 0 {
            // Nothing is below this limit.
            return Self {
                edge: -1,
                ..Self::default()
            };
        }
        let level = i16::from(level);
        let shift = match sharpness {
            0 => 0,
            1..=4 => 1,
            _ => 2,
        };
        let most = if sharpness > 0 {
            9 - i16::from(sharpness)
        } else {
            i16::MAX
        };
        let inside = (level >> shift).min(most).max(1);
        let scale = bit_depth - 8;
        Self {
            inside: inside << scale,
            edge: (2 * (level + 2) + inside) << scale,
            high_variance: (level >> 4) << scale,
        }
    }
}

/// Which filter an edge can have. This tells how many samples it reads on each side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
enum Length {
    #[default]
    Four,
    /// Only for chroma: 3 samples on each side.
    Six,
    /// 4 samples on each side.
    Eight,
    /// 7 samples on each side.
    Fourteen,
}

/// Filter for one side of a block of 4x4.
#[derive(Debug, Clone, Copy, Default)]
struct Edge {
    /// 0 without filter.
    level: u8,
    length: Length,
}

/// The loop filter of a frame.
#[derive(Debug)]
pub struct LoopFilter {
    strengths: [Strength; 64],
}

impl LoopFilter {
    pub fn new(frame: &FrameInfo<'_>) -> Self {
        let (params, bit_depth) = (&frame.header.loop_filter, frame.sequence.colour.bit_depth);
        Self {
            strengths: std::array::from_fn(|level| Strength::new(level as u8, params.sharpness, bit_depth)),
        }
    }

    /// Filters all edges of some rows, and those with the rows before, which are in the margin.
    pub fn filter<S: Sample>(&self, frame: &FrameInfo<'_>, rows: &mut RowBuffer<S>, last: &LastRows<S>) {
        let colour = &frame.sequence.colour;
        let size = &frame.header.size;
        let RowBuffer {
            planes,
            grids,
            first_row,
            margin,
        } = rows;
        for (index, plane) in planes.iter_mut().enumerate().take(colour.plane_count()) {
            if index > 0 && frame.header.loop_filter.levels[index + 1] == 0 {
                continue;
            }
            let (x, y) = colour.shifts(index);
            let edges = &grids.edges[usize::from(index > 0)];
            let rows_left = (size.height as usize).div_ceil(4 << y) - (*first_row >> y);
            let filter = PlaneFilter {
                edges,
                levels: &grids.levels,
                last: (&last.edges[usize::from(index > 0)], &last.levels),
                has_above: *first_row > 0,
                margin: *margin >> y,
                plane: index,
                shifts: (x as usize, y as usize),
                rows: rows_left.min(edges.rows()),
                columns: (size.width as usize).div_ceil(4 << x),
                strengths: &self.strengths,
                bit_depth: colour.bit_depth,
            };
            // An edge between rows needs the samples of its two rows of blocks after the filter of the other edges.
            for row in (0..filter.rows).step_by(2) {
                filter.filter_columns(plane, row);
                for row in row.max(1) - 1..=row {
                    filter.filter_rows(plane, row);
                }
            }
            // This one is only next to transforms with 4 rows, so it does not need the rows after these.
            if filter.rows % 2 == 0 {
                filter.filter_rows(plane, filter.rows - 1);
            }
        }
    }
}

/// What is the same for all edges of some rows of a plane.
struct PlaneFilter<'a> {
    edges: &'a Grid<EdgeCell>,
    levels: &'a Grid<[u8; 4]>,
    /// Edges and levels of the row before the first one.
    last: (&'a [EdgeCell], &'a [[u8; 4]]),
    has_above: bool,
    /// Rows of samples before the first one.
    margin: usize,
    plane: usize,
    shifts: (usize, usize),
    /// Size in blocks of 4x4.
    rows: usize,
    columns: usize,
    strengths: &'a [Strength; 64],
    bit_depth: u8,
}

impl PlaneFilter<'_> {
    /// Finds the filter from the logarithm of the side of the transforms, and the levels of the blocks.
    #[inline(always)]
    fn edge(&self, is_filtered: bool, side_log2: u8, level: u8, previous_level: u8) -> Edge {
        if !is_filtered {
            return Edge::default();
        }
        Edge {
            level: if level == 0 { previous_level } else { level },
            length: match (side_log2, self.plane) {
                (0, _) => Length::Four,
                (_, 1..) => Length::Six,
                (1, _) => Length::Eight,
                _ => Length::Fourteen,
            },
        }
    }

    /// Filters the edges between the columns, for two rows of blocks.
    fn filter_columns<S: Sample>(&self, plane: &mut Plane<S>, row: usize) {
        let (x, y) = self.shifts;
        let level_index = if self.plane == 0 { 0 } else { self.plane + 1 };
        let row_count = (self.rows - row).min(2);
        // Without a second row, the first one is used twice, and the results are ignored.
        let cells = |row: usize| &self.edges.row(row)[..self.columns];
        let levels = |row: usize| self.levels.row(row << y | y);
        let (first, second) = (row, row + row_count - 1);
        let (cells, levels) = ([cells(first), cells(second)], [levels(first), levels(second)]);
        let samples = &mut plane.samples[(self.margin + row * 4) * plane.stride..];
        EdgeCell::for_each_left(cells, |column| {
            if column == 0 {
                return;
            }
            let edge = |index: usize| {
                let (previous, cell) = (cells[index][column - 1], cells[index][column]);
                let level = |column: usize| levels[index][column << x | x][level_index];
                self.edge(
                    cell.has_left(),
                    cell.width().min(previous.width()),
                    level(column),
                    level(column - 1),
                )
            };
            let edges = [edge(0), edge(1)];
            if edges[0].level | edges[1].level > 0 {
                let line_count = 4 * row_count;
                self.filter_column(samples, column * 4, plane.stride, line_count, edges);
            }
        });
    }

    /// Filters an edge between two columns.
    #[inline(always)]
    fn filter_column<S: Sample>(
        &self,
        samples: &mut [S],
        column: usize,
        stride: usize,
        line_count: usize,
        edges: [Edge; 2],
    ) {
        // Eight samples from each row become one lane of eight vectors.
        let load = |samples: &[S], column: usize| {
            let mut rows = [i16x8::ZERO; 8];
            for (row, samples) in rows.iter_mut().zip(samples.chunks(stride)).take(line_count) {
                *row = S::load(&samples[column..]);
            }
            i16x8::transpose(rows)
        };
        let store = |lines: [i16x8; 8], samples: &mut [S], column: usize| {
            let rows = i16x8::transpose(lines);
            for (row, samples) in rows.iter().zip(samples.chunks_mut(stride)).take(line_count) {
                S::store::<8>(*row, &mut samples[column..]);
            }
        };
        let has_fourteen = edges[0].length.max(edges[1].length) == Length::Fourteen;
        // Nothing changes where the samples are the same on both sides. This is often so on a screen.
        let mut rows = samples.chunks(stride).take(line_count);
        let is_uniform = if has_fourteen {
            rows.all(|samples| {
                let samples = &samples[column - 8..];
                samples[0] == samples[8] && S::is_uniform(samples) && S::is_uniform(&samples[8..])
            })
        } else {
            rows.all(|samples| S::is_uniform(&samples[column - 4..]))
        };
        if is_uniform {
            return;
        }
        if has_fourteen {
            let (left, right) = (load(samples, column - 8), load(samples, column));
            let mut before = std::array::from_fn(|index| left[7 - index]);
            let mut after = std::array::from_fn(|index| right[index]);
            if self.filter_lines::<7>(&mut before, &mut after, edges) {
                let [a, b, c, d, e, f, g] = before;
                store([left[0], g, f, e, d, c, b, a], samples, column - 8);
                let [a, b, c, d, e, f, g] = after;
                store([a, b, c, d, e, f, g, right[7]], samples, column);
            }
        } else {
            let [d, c, b, a, e, f, g, h] = load(samples, column - 4);
            let (mut before, mut after) = ([a, b, c, d], [e, f, g, h]);
            if self.filter_short_lines(&mut before, &mut after, edges) {
                let ([a, b, c, d], [e, f, g, h]) = (before, after);
                store([d, c, b, a, e, f, g, h], samples, column - 4);
            }
        }
    }

    /// Filters the edges between this row of blocks and the one above.
    fn filter_rows<S: Sample>(&self, plane: &mut Plane<S>, row: usize) {
        let (x, y) = self.shifts;
        let level_index = self.plane + 1;
        let (previous_cells, previous_levels) = match row.checked_sub(1) {
            Some(row) => (self.edges.row(row), self.levels.row(row << y | y)),
            None if self.has_above => self.last,
            None => return,
        };
        let previous_cells = &previous_cells[..self.columns];
        let cells = &self.edges.row(row)[..self.columns];
        let levels = self.levels.row(row << y | y);
        EdgeCell::for_each_above(cells, |column| {
            let edge = |column: usize| {
                let is_inside = column < self.columns;
                let column = column.min(self.columns - 1);
                let (previous, cell) = (previous_cells[column], cells[column]);
                let level = |levels: &[[u8; 4]]| levels[column << x | x][level_index];
                self.edge(
                    is_inside && cell.has_above(),
                    cell.height().min(previous.height()),
                    level(levels),
                    level(previous_levels),
                )
            };
            let edges = [edge(column), edge(column + 1)];
            if edges[0].level | edges[1].level > 0 {
                // The rows are often far from each other, so only those that the filter uses are read.
                let position = (self.margin + row * 4) * plane.stride + column * 4;
                match edges[0].length.max(edges[1].length) {
                    Length::Four => self.filter_row::<S, 2>(plane, position, edges),
                    Length::Six => self.filter_row::<S, 3>(plane, position, edges),
                    Length::Eight => self.filter_row::<S, 4>(plane, position, edges),
                    Length::Fourteen => self.filter_row::<S, 7>(plane, position, edges),
                }
            }
        });
    }

    /// Filters an edge between two rows, with `N` samples on each side.
    #[inline(always)]
    fn filter_row<S: Sample, const N: usize>(&self, plane: &mut Plane<S>, position: usize, edges: [Edge; 2]) {
        let stride = plane.stride;
        let samples = &mut plane.samples[position - N * stride..];
        let mut before = std::array::from_fn(|index| S::load(&samples[(N - 1 - index) * stride..]));
        let mut after = std::array::from_fn(|index| S::load(&samples[(N + index) * stride..]));
        // Nothing changes in the columns whose samples are all the same.
        let mut changes = i16x8::ZERO;
        for index in 0..N {
            changes |= (before[index] ^ after[0]) | (after[index] ^ after[0]);
        }
        if bytemuck::cast::<_, [u64; 2]>(changes) == [0; 2] {
            return;
        }
        if self.filter_lines::<N>(&mut before, &mut after, edges) {
            // The sample that is the furthest from the edge never changes, except in the narrow filter.
            for index in 0..N.max(3) - 1 {
                for (line, value) in [(N - 1 - index, before[index]), (N + index, after[index])] {
                    let out = &mut samples[line * stride..];
                    // The last column of blocks can be alone.
                    if out.len() >= 8 {
                        S::store::<8>(value, out);
                    } else {
                        S::store::<4>(value, out);
                    }
                }
            }
        }
    }

    #[inline(always)]
    fn filter_short_lines(&self, before: &mut [i16x8; 4], after: &mut [i16x8; 4], edges: [Edge; 2]) -> bool {
        #[inline(always)]
        fn filter<const N: usize>(
            filter: &PlaneFilter<'_>,
            before: &mut [i16x8; 4],
            after: &mut [i16x8; 4],
            edges: [Edge; 2],
        ) -> bool {
            let mut lines = [&*before, &*after].map(|lines| std::array::from_fn(|index| lines[index]));
            let [first, last] = &mut lines;
            let is_changed = filter.filter_lines::<N>(first, last, edges);
            before[..N].copy_from_slice(first);
            after[..N].copy_from_slice(last);
            is_changed
        }
        match edges[0].length.max(edges[1].length) {
            Length::Four => filter::<2>(self, before, after, edges),
            Length::Six => filter::<3>(self, before, after, edges),
            _ => filter::<4>(self, before, after, edges),
        }
    }

    /// Filters 8 positions along an edge. `p` and `q` are the samples before and after it, from the nearest ones.
    ///
    /// Each half of the lanes has its own edge. `N` must be enough for both. Returns whether something changed.
    #[inline(always)]
    fn filter_lines<const N: usize>(&self, p: &mut [i16x8; N], q: &mut [i16x8; N], edges: [Edge; 2]) -> bool {
        let [a, b] = edges.map(|edge| &self.strengths[usize::from(edge.level)]);
        let inside = halves(a.inside, b.inside);
        let limit = halves(a.edge, b.edge);
        let high_variance = halves(a.high_variance, b.high_variance);
        let has_length = |length: Length| {
            let [a, b] = edges.map(|edge| if edge.length >= length { -1 } else { 0 });
            halves(a, b)
        };
        let is_long = has_length(Length::Six);
        let ones = i16x8::splat(-1);

        // Largest difference with the nearest sample of the same side, or between neighbours.
        let across = difference(p[0], q[0]);
        let distance: i16x8 = across + across + (difference(p[1], q[1]) >> 1);
        let over_edge = distance.cmp_gt(limit);
        let first = difference(p[1], p[0]).max(difference(q[1], q[0]));
        let mut largest = first;
        for index in 2..N.min(4) {
            let neighbours = difference(p[index], p[index - 1]).max(difference(q[index], q[index - 1]));
            largest = largest.max(neighbours & is_long);
        }
        let is_filtered = (over_edge | largest.cmp_gt(inside)) ^ ones;
        if !is_filtered.any() {
            return false;
        }
        let (old_p, old_q) = (*p, *q);
        let one = i16x8::splat(1 << (self.bit_depth - 8));
        let is_flat = |range: std::ops::Range<usize>| {
            let mut most = i16x8::ZERO;
            for index in range {
                most = most
                    .max(difference(old_p[index], old_p[0]))
                    .max(difference(old_q[index], old_q[0]));
            }
            most.cmp_gt(one) ^ ones
        };

        let flat = if N > 2 {
            is_flat(1..N.min(4)) & is_long & is_filtered
        } else {
            i16x8::ZERO
        };
        let is_narrow = is_filtered & (flat ^ ones);
        if is_narrow.any() {
            let has_high_variance = first.cmp_gt(high_variance);
            let (new_p, new_q) = narrow([p[1], p[0]], [q[0], q[1]], has_high_variance, self.bit_depth);
            for index in 0..2 {
                p[index] = is_narrow.blend(new_p[index], p[index]);
                q[index] = is_narrow.blend(new_q[index], q[index]);
            }
        }
        if N > 2 && flat.any() {
            let very_flat = if N == 7 {
                is_flat(4..N) & has_length(Length::Fourteen) & flat
            } else {
                i16x8::ZERO
            };
            if N == 3 {
                smooth::<N, 2>(&old_p, &old_q, flat, p, q);
            } else if (flat & (very_flat ^ ones)).any() {
                smooth::<N, 3>(&old_p, &old_q, flat, p, q);
            }
            if N == 7 && very_flat.any() {
                smooth::<N, 6>(&old_p, &old_q, very_flat, p, q);
            }
        }
        true
    }
}

/// Wide filter process, which changes `T` samples on each side where `mask` is set.
#[inline(always)]
fn smooth<const N: usize, const T: usize>(
    old_p: &[i16x8; N],
    old_q: &[i16x8; N],
    mask: i16x8,
    p: &mut [i16x8; N],
    q: &mut [i16x8; N],
) {
    let taps = T as i32;
    // The samples in order: 0 is the first one after the edge.
    let at = |index: i32| {
        let index = index.clamp(-taps - 1, taps);
        if index < 0 {
            old_p[(-index - 1) as usize]
        } else {
            old_q[index as usize]
        }
    };
    // The sum of all samples at a distance of `T` at most. Those in the middle count twice.
    let mut sum = i16x8::ZERO;
    for index in -2 * taps..=0 {
        sum += at(index);
    }
    let shift = if T == 6 { 4 } else { 3 };
    let round = i16x8::splat(1 << (shift - 1));
    for index in -taps..taps {
        let middle = if T == 3 {
            at(index)
        } else {
            at(index - 1) + at(index) + at(index + 1)
        };
        let value = (sum + middle + round) >> shift;
        if index < 0 {
            let index = (-index - 1) as usize;
            p[index] = mask.blend(value, p[index]);
        } else {
            q[index as usize] = mask.blend(value, q[index as usize]);
        }
        sum += at(index + 1 + taps) - at(index - taps);
    }
}

/// Narrow filter process. Returns two samples of each side, from the nearest ones.
#[inline(always)]
fn narrow(
    [p1, p0]: [i16x8; 2],
    [q0, q1]: [i16x8; 2],
    has_high_variance: i16x8,
    bit_depth: u8,
) -> ([i16x8; 2], [i16x8; 2]) {
    let half = 1 << (bit_depth - 1);
    let limit = |values: i16x8| clamp(values, i16x8::splat(-half), i16x8::splat(half - 1));
    let base = limit(p1 - q1) & has_high_variance;
    let across = q0 - p0;
    let base = limit(base + across + across + across);
    let after = limit(base + i16x8::splat(4)) >> 3;
    let before = limit(base + i16x8::splat(3)) >> 3;
    let outer = ((after + i16x8::splat(1)) >> 1) & (has_high_variance ^ i16x8::splat(-1));
    let clip = |values: i16x8| clamp(values, i16x8::ZERO, i16x8::splat(2 * half - 1));
    (
        [clip(p0 + before), clip(p1 + outer)],
        [clip(q0 - after), clip(q1 - outer)],
    )
}
