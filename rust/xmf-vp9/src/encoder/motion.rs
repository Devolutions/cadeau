//! Looks for the part of a reference that is the most like a block (`vp9_mcomp.c`).

use super::dsp::{
    by_width, column_sums, four_sads, interpolated_variance, row_sums, sad, sad_below, series_variance, variance, View,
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

/// The candidates of each step, in units of its distance. They are compared in groups of [`GROUP`].
const SQUARE: [[i32; 2]; 8] = [[-1, 0], [1, 0], [0, -1], [0, 1], [-1, -1], [-1, 1], [1, -1], [1, 1]];

/// How many candidates of a step libvpx compares at once.
const GROUP: usize = 4;

/// The four closest positions.
const NEXT: [[i32; 2]; 4] = [[-1, 0], [0, -1], [0, 1], [1, 0]];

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
            row - (i32::from(self.center.row) >> 3),
            column - (i32::from(self.center.col) >> 3),
        );
        (cost as u32).wrapping_mul(self.costs.sad_per_bit).wrapping_add(256) >> 9
    }

    /// Cost of a vector as a sum of squares. The vector is in eighths of a sample.
    #[inline]
    fn error_cost(&self, [row, column]: [i32; 2]) -> u32 {
        let cost = self
            .costs
            .vectors
            .cost(row - i32::from(self.center.row), column - i32::from(self.center.col));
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
            rows: limit(self.limits.rows, self.center.row),
            columns: limit(self.limits.columns, self.center.col),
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
            rows: limit(self.limits.rows, self.center.row),
            columns: limit(self.limits.columns, self.center.col),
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

    /// Finds the best of the candidates of a step, if one is better than `best_sad`.
    fn best_of_square(&self, position: [i32; 2], step: i32, best_sad: &mut u32) -> Option<[i32; 2]> {
        by_width!(self.width, best_of_square(self, position, step, best_sad))
    }

    /// Finds the best of the four closest positions, if one is better than `best_sad`.
    fn best_of_next(&self, position: [i32; 2], best_sad: &mut u32) -> Option<[i32; 2]> {
        by_width!(self.width, best_of_next(self, position, best_sad))
    }

    /// Tries candidates that get closer with each step (`vp9_diamond_search_sad_avx`). Gives the best position, and how
    /// many steps did not leave the start.
    fn search_steps(&self, start: Start, first_step: u32) -> ([i32; 2], u32) {
        let mut best = start.position;
        let mut best_sad = start.sad;
        let mut idle = 0;
        for step in (first_step..STEPS).map(|step| 1 << (STEPS - 1 - step)) {
            if let Some(position) = self.best_of_square(best, step, &mut best_sad) {
                best = position;
            } else if best == start.position {
                idle += 1;
            }
        }
        (best, idle)
    }

    /// Repeats the search in steps with ever smaller first distances, in whole samples (`full_pixel_diamond`).
    pub fn search_squares(&self, start: [i32; 2], first_step: u32) -> [i32; 2] {
        let start = self.limits.clamp(start);
        let error = |position: [i32; 2]| {
            let (error, _) = variance(self.at(position), self.source, self.width, self.height);
            error.wrapping_add(self.error_cost(position.map(|component| component * 8)))
        };
        let last_step = STEPS - 1;
        let from = Start {
            position: start,
            sad: self.sad(start) + self.search_cost(start),
        };
        let (mut best, idle) = self.search_steps(from, first_step);
        let mut best_error = error(best);
        let mut step = first_step + idle;
        let mut is_settled = step > last_step;
        // A search that starts with steps that did not leave the start would give the same result.
        let mut repeated = 0;
        while step < last_step {
            step += 1;
            if repeated > 0 {
                repeated -= 1;
                continue;
            }
            let (position, idle) = self.search_steps(from, step);
            repeated = idle;
            is_settled |= idle > last_step - step;
            let position_error = error(position);
            if position_error < best_error {
                (best, best_error) = (position, position_error);
            }
        }
        if !is_settled {
            let mut position = best;
            let mut sad = self.sad(position) + self.search_cost(position);
            for _ in 0..8 {
                let Some(next) = self.best_of_next(position, &mut sad) else {
                    break;
                };
                position = next;
            }
            if error(position) < best_error {
                best = position;
            }
        }
        best
    }

    /// Improves a vector of whole samples. Each round halves the distance to the candidates.
    pub fn refine(&self, start: [i32; 2], rounds: u32) -> Mv {
        let limits = self.precise_limits();
        let rounds = if self.costs.high_precision && allows_high_precision(self.center) {
            rounds
        } else {
            rounds.min(2)
        };
        let mut best = [start[0] * 8, start[1] * 8];
        let (error, _) = variance(self.at(start), self.source, self.width, self.height);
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
        let blocks = around.map(|position| self.at(position));
        let sads = by_width!(width, four_sads(self.source, blocks, height));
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

/// Where a search starts, and the difference there with the cost of its vector.
#[derive(Clone, Copy)]
struct Start {
    position: [i32; 2],
    sad: u32,
}

/// Positions at some distance from another one, and whether they are all inside the limits.
fn candidates_around<const N: usize>(
    search: &Search<'_>,
    [row, column]: [i32; 2],
    offsets: [[i32; 2]; N],
    step: i32,
) -> ([[i32; 2]; N], bool) {
    let are_allowed = [-step, step]
        .iter()
        .all(|distance| search.limits.contains([row + distance, column + distance]));
    (offsets.map(|[y, x]| [row + y * step, column + x * step]), are_allowed)
}

/// Differences at some positions, with the costs of their vectors. This is `u32::MAX` if it is not below `limit`.
#[inline(always)]
fn totals_below<const W: usize>(
    search: &Search<'_>,
    candidates: [[i32; 2]; GROUP],
    are_allowed: bool,
    limit: u32,
) -> [u32; GROUP] {
    let mut totals = if are_allowed {
        let blocks = candidates.map(|candidate| search.at(candidate));
        four_sads::<W>(search.source, blocks, search.height)
    } else {
        candidates.map(|candidate| match search.limits.contains(candidate) {
            true => sad::<W>(search.at(candidate), search.source, search.height),
            false => u32::MAX,
        })
    };
    for (total, candidate) in totals.iter_mut().zip(candidates) {
        // Most of them are not, and need no cost.
        if *total < limit {
            *total += search.search_cost(candidate);
        }
        if *total >= limit {
            *total = u32::MAX;
        }
    }
    totals
}

/// When candidates are as good, this takes the same one as the version of libvpx for processors with AVX.
fn best_of_square<const W: usize>(
    search: &Search<'_>,
    position: [i32; 2],
    step: i32,
    best_sad: &mut u32,
) -> Option<[i32; 2]> {
    let mut found = None;
    let (candidates, are_allowed) = candidates_around(search, position, SQUARE, step);
    for group in candidates.chunks_exact(GROUP) {
        let group: [[i32; 2]; GROUP] = group.try_into().expect("the chunks have this length");
        let totals = totals_below::<W>(search, group, are_allowed, *best_sad);
        let smallest = totals.into_iter().fold(u32::MAX, u32::min);
        if smallest == u32::MAX {
            continue;
        }
        // The totals that need more than 16 bits are compared in another way, which prefers the third to the second.
        let order = if smallest < 0xFFFF { [0, 1, 2, 3] } else { [0, 2, 1, 3] };
        found = order.into_iter().find(|&i| totals[i] == smallest).map(|i| group[i]);
        *best_sad = smallest;
    }
    found
}

fn best_of_next<const W: usize>(search: &Search<'_>, position: [i32; 2], best_sad: &mut u32) -> Option<[i32; 2]> {
    let mut found = None;
    let (candidates, are_allowed) = candidates_around(search, position, NEXT, 1);
    let totals = totals_below::<W>(search, candidates, are_allowed, *best_sad);
    for (total, candidate) in totals.into_iter().zip(candidates) {
        if total < *best_sad {
            *best_sad = total;
            found = Some(candidate);
        }
    }
    found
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
