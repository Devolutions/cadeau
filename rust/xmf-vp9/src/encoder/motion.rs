//! Looks for the part of a reference that is the most like a block (`vp9_mcomp.c`).

use bytemuck::cast;
use wide::{i16x8, i32x4, CmpEq, CmpGt};

use super::dsp::{
    by_width, column_sums, four_sads, interpolated_variance, row_sums, sad, sad_below, series_variance, variance,
    Packed, View,
};
use super::inter::Limits;
use super::picture::Plane;
use super::quantize::ac_quant;
use super::vector::{allows_high_precision, VectorCosts};
use crate::codec::frame::Mv;

/// Largest distance of a search, in whole samples.
const MAX_DISTANCE: i32 = 1023;

/// Largest component of a vector, in eighths of a sample.
const MAX_COMPONENT: i32 = (1 << 14) - 1;

/// A search with steps can try distances from 1024 samples down to one.
const STEPS: u32 = 11;

/// How many candidates of a step libvpx compares at once.
const GROUP: usize = 4;

/// The candidates of each step, in units of its distance.
const SQUARE: [[[i32; 2]; GROUP]; 2] = [[[-1, 0], [1, 0], [0, -1], [0, 1]], [[-1, -1], [-1, 1], [1, -1], [1, 1]]];

/// The total of a position outside the limits. It is more than any other, and still fits with a few more bits.
const NEVER: i32 = 1 << 26;

/// The four closest positions.
const NEXT: [[i32; 2]; GROUP] = [[-1, 0], [0, -1], [0, 1], [1, 0]];

/// Around the current position, from the closest candidates to the farthest ones. They are in circular order.
const HEXAGONS: [&[[i32; 2]]; 2] = [
    &[[-1, -1], [0, -1], [1, -1], [1, 0], [1, 1], [0, 1], [-1, 1], [-1, 0]],
    &[[-1, -2], [1, -2], [2, 0], [1, 2], [-1, 2], [-2, 0]],
];

/// The four closest positions, in circular order.
const CROSS: [&[[i32; 2]]; 1] = [&[[0, -1], [1, 0], [0, 1], [-1, 0]]];

/// Costs of the vectors of a frame.
pub struct MotionCosts<'a> {
    pub high_precision: bool,
    pub vectors: &'a VectorCosts,
    /// For the search of whole samples.
    pub search: &'a VectorCosts,
    pub sad_per_bit: u32,
    pub error_per_bit: i32,
}

impl<'a> MotionCosts<'a> {
    pub fn new(
        qindex: i32,
        multiplier: i32,
        high_precision: bool,
        vectors: &'a VectorCosts,
        search: &'a VectorCosts,
    ) -> Self {
        MotionCosts {
            high_precision,
            vectors,
            search,
            sad_per_bit: (0.0418 * (f64::from(ac_quant(qindex)) / 4.0) + 2.4107) as u32,
            error_per_bit: (multiplier >> 6).max(1),
        }
    }

    /// Rate of a new vector.
    pub fn rate(&self, vector: Mv, reference: Mv) -> i32 {
        const WEIGHT: i32 = 108;
        (self.vectors.cost_between(vector, reference) * WEIGHT + 64) >> 7
    }
}

/// Compares a block with the parts of a reference.
pub struct Search<'a> {
    pub source: View<'a>,
    pub reference: &'a Plane,
    /// Position of the block.
    pub origin: [usize; 2],
    pub width: usize,
    pub height: usize,
    /// For the vectors, in whole samples.
    pub limits: Limits,
    pub costs: &'a MotionCosts<'a>,
    /// What the cost of a vector depends on.
    pub center: Mv,
}

impl Search<'_> {
    #[inline]
    fn at(&self, [row, column]: [i32; 2]) -> View<'_> {
        let [y, x] = self.origin;
        View::around(self.reference, x as isize + column as isize, y as isize + row as isize)
    }

    /// Sum of the absolute differences at a position.
    #[inline]
    pub fn sad(&self, position: [i32; 2]) -> u32 {
        by_width!(self.width, sad(self.source, self.at(position), self.height))
    }

    #[inline]
    fn sad_below(&self, position: [i32; 2], limit: u32) -> Option<u32> {
        by_width!(
            self.width,
            sad_below(self.source, self.at(position), self.height, limit)
        )
    }

    /// Cost of a vector as a sum of absolute differences.
    #[inline]
    fn search_cost(&self, [row, column]: [i32; 2]) -> u32 {
        let cost = self.costs.search.cost(
            row - (i32::from(self.center.row()) >> 3),
            column - (i32::from(self.center.col()) >> 3),
        );
        (cost as u32).wrapping_mul(self.costs.sad_per_bit).wrapping_add(256) >> 9
    }

    /// The [`search_cost`](Self::search_cost) of the candidates of a step, in the order of [`SQUARE`].
    #[inline(always)]
    fn square_costs(&self, [row, column]: [i32; 2], distance: i32) -> [i32x4; 2] {
        let costs = self.costs.search;
        let [up, middle, down] = costs.around(0, row - (i32::from(self.center.row()) >> 3), distance);
        let [left, center, right] = costs.around(1, column - (i32::from(self.center.col()) >> 3), distance);
        let rows = [[up, down, middle, middle], [up, up, down, down]].map(i32x4::new);
        let columns = [[center, center, left, right], [left, right, left, right]].map(i32x4::new);
        // 16 bits are enough for the costs, so this multiplies them.
        let by: i16x8 = cast(i32x4::splat(self.costs.sad_per_bit as i32));
        [0, 1].map(|i| {
            let sums = rows[i] + columns[i];
            let joint = i32x4::splat(costs.joint[1])
                + (sums.cmp_eq(i32x4::ZERO) & i32x4::splat(costs.joint[0] - costs.joint[1]));
            (cast::<i32x4, i16x8>(sums + joint).dot(by) + i32x4::splat(256)) >> 9
        })
    }

    /// Cost of a vector as a sum of squares. The vector is in eighths of a sample.
    #[inline]
    fn error_cost(&self, [row, column]: [i32; 2]) -> u32 {
        let cost = self.costs.vectors.cost(
            row - i32::from(self.center.row()),
            column - i32::from(self.center.col()),
        );
        ((i64::from(cost) * i64::from(self.costs.error_per_bit) + (1 << 13)) >> 14) as u32
    }

    /// Keeps the vectors close to the center.
    pub fn limit_distance(&mut self) {
        let limit = |[first, last]: [i32; 2], center: i16| {
            let center = i32::from(center);
            let start = (center >> 3) - MAX_DISTANCE + i32::from(center & 7 != 0);
            let end = (center >> 3) + MAX_DISTANCE;
            const LIMIT: i32 = 1 << 11;
            [first.max(start.max(-LIMIT + 1)), last.min(end.min(LIMIT - 2))]
        };
        self.limits = Limits {
            rows: limit(self.limits.rows, self.center.row()),
            columns: limit(self.limits.columns, self.center.col()),
        };
    }

    /// Limits of the vectors in eighths of a sample.
    fn precise_limits(&self) -> Limits {
        let limit = |[first, last]: [i32; 2], center: i16| {
            let center = i32::from(center);
            [
                (first * 8).max(center - MAX_DISTANCE * 8).max(-MAX_COMPONENT),
                (last * 8).min(center + MAX_DISTANCE * 8).min(MAX_COMPONENT - 1),
            ]
        };
        Limits {
            rows: limit(self.limits.rows, self.center.row()),
            columns: limit(self.limits.columns, self.center.col()),
        }
    }

    /// Follows the best of a few candidates around a position until there is no better one, in whole samples.
    pub fn search_hexagons(&self, start: [i32; 2]) -> [i32; 2] {
        self.search_patterns(start, &HEXAGONS)
    }

    /// Like [`search_hexagons`](Self::search_hexagons), but only with the four closest candidates.
    pub fn search_cross(&self, start: [i32; 2]) -> [i32; 2] {
        self.search_patterns(start, &CROSS)
    }

    fn search_patterns(&self, start: [i32; 2], patterns: &[&[[i32; 2]]]) -> [i32; 2] {
        let mut best = self.limits.clamp(start);
        let mut best_sad = self.sad(best) + self.search_cost(best);
        for pattern in patterns.iter().rev() {
            // The first round tries all the candidates, and the next ones those that are not close to the last ones.
            let mut last: Option<usize> = None;
            loop {
                let end = pattern.len() - 1;
                let after = |i: usize| if i == end { 0 } else { i + 1 };
                let (mut next, tried) = last.map_or((0, pattern.len()), |last| (last.checked_sub(1).unwrap_or(end), 3));
                let position = best;
                let mut found = None;
                for _ in 0..tried {
                    let i = next;
                    next = after(i);
                    let candidate = [position[0] + pattern[i][0], position[1] + pattern[i][1]];
                    if !self.limits.contains(candidate) {
                        continue;
                    }
                    let cost = self.search_cost(candidate);
                    if let Some(sad) = self.sad_below(candidate, best_sad.saturating_sub(cost)) {
                        best_sad = sad + cost;
                        best = candidate;
                        found = Some(i);
                    }
                }
                if found.is_none() {
                    break;
                }
                last = found;
            }
        }
        best
    }

    /// Repeats the search in steps with ever smaller first distances, in whole samples (`full_pixel_diamond`).
    pub fn search_squares(&self, start: [i32; 2], first_step: u32) -> Found {
        by_width!(self.width, search_squares(self, start, first_step))
    }

    /// Where a position is in the reference.
    #[inline(always)]
    fn index(&self, [row, column]: [i32; 2]) -> usize {
        let [y, x] = self.origin;
        self.reference
            .at_signed(x as isize + column as isize, y as isize + row as isize)
    }

    /// Variance of the differences at a position.
    #[inline]
    fn error(&self, position: [i32; 2]) -> u32 {
        variance(self.at(position), self.source, self.width, self.height).0
    }

    /// Improves a vector of whole samples. Each round halves the distance to the candidates.
    pub fn refine(&self, start: Found, rounds: u32) -> Mv {
        let limits = self.precise_limits();
        let rounds = if self.costs.high_precision && allows_high_precision(self.center) {
            rounds
        } else {
            rounds.min(2)
        };
        let mut best = start.position.map(|component| component * 8);
        let error = start.error.unwrap_or_else(|| self.error(start.position));
        let mut best_cost = error.saturating_add(self.error_cost(best));
        let mut try_at = |position: [i32; 2], best: &mut [i32; 2]| {
            if !limits.contains(position) {
                return u32::MAX;
            }
            let reference = self.at([position[0] >> 3, position[1] >> 3]);
            let offset = [(position[1] & 7) as usize, (position[0] & 7) as usize];
            let (error, _) = interpolated_variance(self.source, reference, offset, self.width, self.height);
            let cost = error.wrapping_add(self.error_cost(position));
            if cost < best_cost {
                best_cost = cost;
                *best = position;
            }
            cost
        };
        for round in 0..rounds {
            let step = 4 >> round;
            let [row, column] = best;
            let left = try_at([row, column - step], &mut best);
            let right = try_at([row, column + step], &mut best);
            let up = try_at([row - step, column], &mut best);
            let down = try_at([row + step, column], &mut best);
            let diagonal = [
                row + if up <= down { -step } else { step },
                column + if left <= right { -step } else { step },
            ];
            try_at(diagonal, &mut best);
        }
        Mv::new(best[0], best[1])
    }

    /// Estimates the vector of a large block from the sums of its rows and columns. Gives the sum of the absolute
    /// differences too.
    pub fn estimate(&self) -> (Mv, u32) {
        let (width, height) = (self.width, self.height);
        let half = [height as i32 / 2, width as i32 / 2];
        let (mut reference, mut source) = ([0i16; 128], [0i16; 64]);
        column_sums(self.at([0, -half[1]]), height, &mut reference[..2 * width]);
        column_sums(self.source, height, &mut source[..width]);
        let column = match_series(&reference[..2 * width], &source[..width]) - half[1];
        row_sums(self.at([-half[0], 0]), width, &mut reference[..2 * height]);
        row_sums(self.source, width, &mut source[..height]);
        let row = match_series(&reference[..2 * height], &source[..height]) - half[0];

        let mut best = [row, column];
        let mut best_sad = self.sad(best);
        let around = [
            [row - 1, column],
            [row, column - 1],
            [row, column + 1],
            [row + 1, column],
        ];
        let starts = around.map(|position| self.index(position));
        let sads = by_width!(width, sads_at(self, starts));
        for (position, sad) in around.into_iter().zip(sads) {
            if sad < best_sad {
                best_sad = sad;
                best = position;
            }
        }
        let [up, left, right, down] = sads;
        let diagonal = [
            row + if up < down { -1 } else { 1 },
            column + if left < right { -1 } else { 1 },
        ];
        let sad = self.sad(diagonal);
        if sad < best_sad {
            best_sad = sad;
            best = diagonal;
        }
        let [row, column] = self.precise_limits().clamp([best[0] * 8, best[1] * 8]);
        (Mv::new(row, column), best_sad)
    }
}

/// The result of a search in whole samples.
#[derive(Clone, Copy, Debug)]
pub struct Found {
    pub position: [i32; 2],
    /// Variance of the differences there, if the search needed it.
    error: Option<u32>,
}

impl From<[i32; 2]> for Found {
    fn from(position: [i32; 2]) -> Self {
        Found { position, error: None }
    }
}

/// A position, and the difference there with the cost of its vector.
#[derive(Clone, Copy)]
struct Place {
    position: [i32; 2],
    sad: u32,
}

/// Sums of the absolute differences at four places of the reference.
fn sads_at<const W: usize>(search: &Search<'_>, starts: [usize; GROUP]) -> [u32; GROUP] {
    let block = Packed::new::<W>(search.source, search.height);
    four_sads::<W>(&block, search.reference, starts, search.height)
        .to_array()
        .map(|sad| sad as u32)
}

/// What the candidates at `position + offsets` cost, with the sums of their absolute differences.
///
/// A candidate outside the limits gets a sum that is too large to win. `is_inside` tells that there is none.
#[inline(always)]
fn totals<const W: usize>(
    search: &Search<'_>,
    block: &Packed<'_>,
    position: [i32; 2],
    offsets: &[[i32; 2]; GROUP],
    is_inside: bool,
    vector_costs: i32x4,
) -> i32x4 {
    let start = search.index(position) as isize;
    let stride = search.reference.stride as isize;
    let index = |i: usize| (start + offsets[i][0] as isize * stride + offsets[i][1] as isize) as usize;
    let sads = if is_inside {
        four_sads::<W>(
            block,
            search.reference,
            [index(0), index(1), index(2), index(3)],
            search.height,
        )
    } else {
        let mut sads = [NEVER; GROUP];
        for (i, sad) in sads.iter_mut().enumerate() {
            let candidate = [position[0] + offsets[i][0], position[1] + offsets[i][1]];
            if search.limits.contains(candidate) {
                *sad = self::sad::<W>(search.at(candidate), search.source, search.height) as i32;
            }
        }
        i32x4::new(sads)
    };
    sads + vector_costs
}

/// Tries candidates that get closer with each step (`vp9_diamond_search_sad_avx`). Gives the best one, and how many steps
/// did not leave the start.
///
/// The steps only depend on the position where they start. `path` has the position of an earlier search before each step.
/// This gives nothing once a search goes to one of them, because the rest would be the same.
fn search_steps<const W: usize>(
    search: &Search<'_>,
    block: &Packed<'_>,
    start: Place,
    first_step: u32,
    path: &mut [Option<[i32; 2]>; STEPS as usize],
) -> Option<(Place, u32)> {
    let mut best = start;
    let mut idle = 0;
    for step in first_step..STEPS {
        let known = &mut path[step as usize];
        if *known == Some(best.position) {
            return None;
        }
        *known = Some(best.position);
        let distance = 1 << (STEPS - 1 - step);
        let position = best.position;
        let is_inside = search.limits.extended(-distance).contains(position);
        let costs = search.square_costs(position, distance);
        let mut smallest = u32::MAX;
        for (group, (offsets, costs)) in SQUARE.iter().zip(costs).enumerate() {
            let offsets = offsets.map(|[row, column]| [row * distance, column * distance]);
            let totals = totals::<W>(search, block, position, &offsets, is_inside, costs);
            // When candidates are as good, this takes the same one as the version of libvpx for processors with AVX: the
            // first one, but the totals that need more than 16 bits are compared in another way, which prefers the third
            // to the second.
            let order = i32x4::new([0, 1, 2, 3]) + (totals.cmp_gt(i32x4::splat(0xFFFE)) & i32x4::new([0, 1, -1, 0]));
            let keys: i32x4 = (totals << 3) + order + i32x4::splat(4 * group as i32);
            smallest = keys
                .to_array()
                .into_iter()
                .fold(smallest, |smallest, key| smallest.min(key as u32));
        }
        let total = smallest >> 3;
        if total < best.sad {
            let order = if total < 0xFFFF { [0, 1, 2, 3] } else { [0, 2, 1, 3] };
            let [row, column] = SQUARE[(smallest >> 2 & 1) as usize][order[(smallest & 3) as usize]];
            best = Place {
                position: [position[0] + row * distance, position[1] + column * distance],
                sad: total,
            };
        } else if position == start.position {
            idle += 1;
        }
    }
    Some((best, idle))
}

/// Follows the best of the four closest positions, up to eight times.
fn search_next<const W: usize>(search: &Search<'_>, block: &Packed<'_>, mut best: Place) -> [i32; 2] {
    for _ in 0..8 {
        let position = best.position;
        let is_inside = search.limits.extended(-1).contains(position);
        let [costs, _] = search.square_costs(position, 1);
        // The same positions in another order.
        let [up, down, left, right] = totals::<W>(search, block, position, &SQUARE[0], is_inside, costs).to_array();
        for (total, [row, column]) in [up, left, right, down].into_iter().zip(NEXT) {
            if (total as u32) < best.sad {
                best = Place {
                    position: [position[0] + row, position[1] + column],
                    sad: total as u32,
                };
            }
        }
        if best.position == position {
            break;
        }
    }
    best.position
}

fn search_squares<const W: usize>(search: &Search<'_>, start: [i32; 2], first_step: u32) -> Found {
    let block = &Packed::new::<W>(search.source, search.height);
    let place = |position: [i32; 2]| Place {
        position,
        sad: sad::<W>(search.source, search.at(position), search.height) + search.search_cost(position),
    };
    let measure = |position: [i32; 2]| {
        let error = search.error(position);
        let cost = error.wrapping_add(search.error_cost(position.map(|component| component * 8)));
        (error, cost)
    };
    let last_step = STEPS - 1;
    let start = place(search.limits.clamp(start));
    let mut path = [None; STEPS as usize];
    let (mut best, idle) = search_steps::<W>(search, block, start, first_step, &mut path).unwrap_or((start, 0));
    let (mut error, mut best_cost) = measure(best.position);
    let mut is_settled = first_step + idle > last_step;
    for step in first_step + idle + 1..STEPS {
        let Some((place, idle)) = search_steps::<W>(search, block, start, step, &mut path) else {
            continue;
        };
        is_settled |= idle > last_step - step;
        let (new_error, cost) = measure(place.position);
        if cost < best_cost {
            (best, error, best_cost) = (place, new_error, cost);
        }
    }
    if !is_settled {
        let position = search_next::<W>(search, block, best);
        if position != best.position {
            let (new_error, cost) = measure(position);
            if cost < best_cost {
                (best.position, error) = (position, new_error);
            }
        }
    }
    Found {
        position: best.position,
        error: Some(error),
    }
}

/// Where a series is the most like a part of another one, which is twice as long.
fn match_series(reference: &[i16], series: &[i16]) -> i32 {
    let len = series.len() as i32;
    let difference = |position: i32| series_variance(&reference[position as usize..], series);
    let mut best = 0;
    let mut smallest = i32::MAX;
    for position in (0..=len).step_by(16) {
        let difference = difference(position);
        if difference < smallest {
            smallest = difference;
            best = position;
        }
    }
    for step in [8, 4, 2, 1] {
        let center = best;
        for position in [center - step, center + step] {
            if (0..=len).contains(&position) {
                let difference = difference(position);
                if difference < smallest {
                    smallest = difference;
                    best = position;
                }
            }
        }
    }
    best
}
