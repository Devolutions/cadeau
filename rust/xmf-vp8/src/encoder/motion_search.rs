//! Motion search.

use crate::common::modes::Mv;
use crate::encoder::distortion::{distortion, sad_below, sads, Distortion, Reference};
use crate::encoder::motion_vectors::MvCosts;

/// Approximate cost of a component of a vector, by magnitude in pixels, in 1/256 of a bit.
static SAD_MV_COSTS: [i32; 256] = [
    300, 1843, 2355, 2654, 2867, 3032, 3166, 3280, 3379, 3466, 3544, 3614, 3678, 3737, 3792, 3843, 3891, 3935, 3978,
    4018, 4056, 4092, 4126, 4159, 4190, 4220, 4249, 4277, 4304, 4330, 4355, 4379, 4403, 4425, 4447, 4469, 4490, 4510,
    4530, 4549, 4568, 4586, 4604, 4621, 4638, 4655, 4671, 4687, 4702, 4717, 4732, 4747, 4761, 4775, 4789, 4803, 4816,
    4829, 4842, 4855, 4867, 4879, 4891, 4903, 4915, 4926, 4937, 4949, 4959, 4970, 4981, 4991, 5002, 5012, 5022, 5032,
    5042, 5051, 5061, 5070, 5080, 5089, 5098, 5107, 5116, 5124, 5133, 5141, 5150, 5158, 5167, 5175, 5183, 5191, 5199,
    5206, 5214, 5222, 5229, 5237, 5244, 5252, 5259, 5266, 5273, 5280, 5287, 5294, 5301, 5308, 5315, 5321, 5328, 5335,
    5341, 5348, 5354, 5360, 5367, 5373, 5379, 5385, 5391, 5397, 5403, 5409, 5415, 5421, 5427, 5432, 5438, 5444, 5449,
    5455, 5461, 5466, 5471, 5477, 5482, 5488, 5493, 5498, 5503, 5509, 5514, 5519, 5524, 5529, 5534, 5539, 5544, 5549,
    5554, 5558, 5563, 5568, 5573, 5578, 5582, 5587, 5592, 5596, 5601, 5605, 5610, 5614, 5619, 5623, 5628, 5632, 5636,
    5641, 5645, 5649, 5653, 5658, 5662, 5666, 5670, 5674, 5679, 5683, 5687, 5691, 5695, 5699, 5703, 5707, 5711, 5715,
    5718, 5722, 5726, 5730, 5734, 5738, 5741, 5745, 5749, 5753, 5756, 5760, 5764, 5767, 5771, 5775, 5778, 5782, 5785,
    5789, 5792, 5796, 5799, 5803, 5806, 5810, 5813, 5817, 5820, 5823, 5827, 5830, 5833, 5837, 5840, 5843, 5847, 5850,
    5853, 5856, 5860, 5863, 5866, 5869, 5872, 5875, 5879, 5882, 5885, 5888, 5891, 5894, 5897, 5900, 5903, 5906, 5909,
    5912, 5915, 5918, 5921, 5924, 5927, 5930, 5933, 5936,
];

/// Weight of the cost of the vectors when differences are absolute, by quantizer index.
pub(crate) static SAD_PER_BIT: [i32; 128] = [
    2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 4, 4, 4, 4, 4, 4, 4, 4,
    4, 4, 4, 4, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7,
    7, 7, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 10, 10, 10, 10, 10, 10, 10, 10, 11,
    11, 11, 11, 11, 11, 12, 12, 12, 12, 12, 12, 13, 13, 13, 13, 14, 14,
];

/// Number of steps of the diamond search. The first one looks 128 pixels away.
pub(crate) const DIAMOND_STEPS: usize = 8;
/// Longest distance between a vector and its prediction, in pixels.
pub(crate) const MAX_DISTANCE: i32 = 255;
/// The same, in quarters of a pixel.
const MAX_QUARTER_DISTANCE: i32 = 1023;

/// Longest vector, in pixels, that [`Mv`] can hold with any fraction of a pixel.
const MAX_LENGTH: i32 = 4095;

/// A vector in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FullMv {
    pub(crate) row: i32,
    pub(crate) col: i32,
}

impl FullMv {
    /// Rounds a vector down.
    pub(crate) fn from_mv(mv: Mv) -> Self {
        Self {
            row: i32::from(mv.row >> 3),
            col: i32::from(mv.col >> 3),
        }
    }

    pub(crate) fn to_mv(self) -> Mv {
        Mv {
            row: (self.row * 8) as i16,
            col: (self.col * 8) as i16,
        }
    }

    fn offset(self, (row, col): (i32, i32)) -> Self {
        Self {
            row: self.row + row,
            col: self.col + col,
        }
    }
}

/// Range of the vectors, in pixels. The limits are included.
#[derive(Debug, Clone, Copy)]
pub(crate) struct MvBounds {
    pub(crate) min: FullMv,
    pub(crate) max: FullMv,
}

impl MvBounds {
    /// Vectors that stay in the borders of the reference frames, and that are not too long for [`Mv`].
    pub(crate) fn new(mb_row: usize, mb_col: usize, mb_rows: usize, mb_cols: usize) -> Self {
        let distance = |mbs: usize| (mbs as i32 * 16 + 16).min(MAX_LENGTH);
        Self {
            min: FullMv {
                row: -distance(mb_row),
                col: -distance(mb_col),
            },
            max: FullMv {
                row: distance(mb_rows - 1 - mb_row),
                col: distance(mb_cols - 1 - mb_col),
            },
        }
    }

    /// Keeps the vectors that can be coded with a prediction.
    pub(crate) fn around(&self, best: Mv) -> Self {
        let min = |min: i32, best: i16| min.max(((i32::from(best) + 7) >> 3) - MAX_DISTANCE);
        let max = |max: i32, best: i16| max.min((i32::from(best) >> 3) + MAX_DISTANCE);
        Self {
            min: FullMv {
                row: min(self.min.row, best.row),
                col: min(self.min.col, best.col),
            },
            max: FullMv {
                row: max(self.max.row, best.row),
                col: max(self.max.col, best.col),
            },
        }
    }

    pub(crate) fn contains(&self, mv: FullMv) -> bool {
        mv.row >= self.min.row && mv.row <= self.max.row && mv.col >= self.min.col && mv.col <= self.max.col
    }

    /// Whether a vector is in the range and is not one of the limits.
    fn strictly_contains(&self, mv: FullMv) -> bool {
        mv.row > self.min.row && mv.row < self.max.row && mv.col > self.min.col && mv.col < self.max.col
    }

    fn clamp(&self, mv: FullMv) -> FullMv {
        FullMv {
            row: mv.row.max(self.min.row).min(self.max.row),
            col: mv.col.max(self.min.col).min(self.max.col),
        }
    }
}

/// Search of the best vector of a macroblock.
pub(crate) struct MotionSearch<'a> {
    pub(crate) src: &'a [u8; 256],
    pub(crate) reference: Reference<'a>,
    /// Where the vector can be. The searches by whole pixels also stay close to the prediction.
    pub(crate) bounds: MvBounds,
    /// Prediction of the vector.
    pub(crate) best: Mv,
    pub(crate) sad_per_bit: i32,
    pub(crate) error_per_bit: i32,
    pub(crate) costs: &'a MvCosts,
}

/// A vector and the differences that it gives.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Match {
    pub(crate) mv: Mv,
    pub(crate) distortion: Distortion,
}

impl MotionSearch<'_> {
    /// Sum of absolute differences, or any value from `limit` if it is not below it.
    fn sad_below(&self, mv: FullMv, limit: u32) -> u32 {
        let prediction = self.reference.at(mv.row, mv.col);
        sad_below(self.src, prediction, self.reference.stride, limit)
    }

    /// Sum of absolute differences, and cost of the vector.
    fn total_sad(&self, mv: FullMv) -> u32 {
        self.sad_below(mv, u32::MAX) + self.sad_cost(mv)
    }

    /// Cost of a vector, to add to a sum of absolute differences.
    fn sad_cost(&self, mv: FullMv) -> u32 {
        let center = FullMv::from_mv(self.best);
        let cost = |a: i32, b: i32| SAD_MV_COSTS[(a.abs_diff(b) as usize).min(255)];
        (((cost(mv.row, center.row) + cost(mv.col, center.col)) * self.sad_per_bit + 128) >> 8) as u32
    }

    /// Cost of a vector, to add to a variance.
    fn error_cost(&self, mv: Mv) -> u32 {
        ((self.costs.approximate(mv, self.best) * self.error_per_bit + 128) >> 8) as u32
    }

    /// Returns the first of the best sites around a vector if it is better than `best_sad`, which is updated.
    fn best_site(
        &self,
        center: FullMv,
        sites: &[(i32, i32)],
        best_sad: &mut u32,
        is_valid: impl Fn(FullMv) -> bool,
    ) -> Option<usize> {
        let mut best_site = None;
        let mut check = |i: usize, mv: FullMv, sad: u32, best_sad: &mut u32| {
            if sad < *best_sad {
                let sad = sad + self.sad_cost(mv);
                if sad < *best_sad {
                    *best_sad = sad;
                    best_site = Some(i);
                }
            }
        };
        for (group, sites) in sites.chunks(4).enumerate() {
            if let &[a, b, c, d] = sites {
                let mvs = [a, b, c, d].map(|site| center.offset(site));
                if mvs.iter().all(|&mv| is_valid(mv)) {
                    let predictions = mvs.map(|mv| self.reference.at(mv.row, mv.col));
                    let sads = sads(self.src, predictions, self.reference.stride);
                    for (i, (mv, sad)) in mvs.into_iter().zip(sads).enumerate() {
                        check(4 * group + i, mv, sad, best_sad);
                    }
                    continue;
                }
            }
            for (i, &site) in sites.iter().enumerate() {
                let mv = center.offset(site);
                if is_valid(mv) {
                    check(4 * group + i, mv, self.sad_below(mv, *best_sad), best_sad);
                }
            }
        }
        best_site
    }

    /// Follows the best vertex of a hexagon, then looks at the closest vectors.
    pub(crate) fn hexagon(&self, start: FullMv) -> FullMv {
        const HEXAGON: [(i32, i32); 6] = [(-1, -2), (1, -2), (2, 0), (1, 2), (-1, 2), (-2, 0)];
        const NEIGHBORS: [(i32, i32); 4] = [(0, -1), (-1, 0), (1, 0), (0, 1)];
        const MAX_MOVES: usize = 127;
        const MAX_NEIGHBOR_MOVES: usize = 8;

        let bounds = self.bounds.around(self.best);
        let is_valid = |mv| bounds.contains(mv);
        let mut center = bounds.clamp(start);
        let mut best_sad = self.total_sad(center);
        if let Some(mut vertex) = self.best_site(center, &HEXAGON, &mut best_sad, is_valid) {
            center = center.offset(HEXAGON[vertex]);
            for _ in 1..MAX_MOVES {
                // The other vertices were already around the last center.
                let sites = [5, 0, 1].map(|next| HEXAGON[(vertex + next) % 6]);
                let Some(site) = self.best_site(center, &sites, &mut best_sad, is_valid) else {
                    break;
                };
                center = center.offset(sites[site]);
                vertex = (vertex + 5 + site) % 6;
            }
        }
        for _ in 0..MAX_NEIGHBOR_MOVES {
            let Some(site) = self.best_site(center, &NEIGHBORS, &mut best_sad, is_valid) else {
                break;
            };
            center = center.offset(NEIGHBORS[site]);
        }
        center
    }

    /// Runs diamond searches from the first step, then from the next ones, and returns the best result.
    pub(crate) fn diamonds(&self, start: FullMv, first_step: usize) -> Match {
        let bounds = self.bounds.around(self.best);
        let start = bounds.clamp(start);
        let start_sad = self.total_sad(start);
        let matched = |mv: FullMv| {
            let found = Match {
                mv: mv.to_mv(),
                distortion: distortion(self.src, self.reference.at(mv.row, mv.col), self.reference.stride),
            };
            (found, found.distortion.variance + self.error_cost(found.mv))
        };

        let (mut best_mv, first_idle_steps) = self.diamond(&bounds, start, start_sad, first_step);
        let (mut best, mut best_error) = matched(best_mv);
        let mut n = first_idle_steps;
        let mut idle_steps = 0;
        while n + first_step + 1 < DIAMOND_STEPS {
            n += 1;
            // The search would do the same as the last one.
            if idle_steps > 0 {
                idle_steps -= 1;
                continue;
            }
            let (mv, idle) = self.diamond(&bounds, start, start_sad, first_step + n);
            idle_steps = idle;
            if mv == best_mv {
                continue;
            }
            let (found, error) = matched(mv);
            if error < best_error {
                (best_mv, best, best_error) = (mv, found, error);
            }
        }
        best
    }

    /// Looks at the eight vectors around the best one, with shorter and shorter distances.
    ///
    /// `best_sad` is the one of `start`. Also returns the number of steps at the start that changed nothing.
    fn diamond(&self, bounds: &MvBounds, start: FullMv, mut best_sad: u32, first_step: usize) -> (FullMv, usize) {
        let mut center = start;
        let mut idle_steps = 0;
        for step in first_step..DIAMOND_STEPS {
            let d = 1 << (DIAMOND_STEPS - 1 - step);
            let sites = [(-d, 0), (d, 0), (0, -d), (0, d), (-d, -d), (-d, d), (d, -d), (d, d)];
            if let Some(site) = self.best_site(center, &sites, &mut best_sad, |mv| bounds.strictly_contains(mv)) {
                center = center.offset(sites[site]);
            } else if center == start {
                idle_steps += 1;
            }
        }
        (center, idle_steps)
    }

    pub(crate) fn matched(&self, mv: Mv) -> Match {
        Match {
            mv,
            distortion: self.reference.distortion(self.src, mv),
        }
    }

    /// Refines a vector to half a pixel, then to a quarter of a pixel if `has_quarters` is set.
    pub(crate) fn sub_pixel(&self, start: Match, has_quarters: bool) -> Match {
        let mut best = start;
        let mut best_error = best.distortion.variance + self.error_cost(best.mv);
        self.sub_pixel_step(4, &mut best, &mut best_error);
        if has_quarters {
            self.sub_pixel_step(2, &mut best, &mut best_error);
        }
        best
    }

    /// Looks at the four vectors around the best one, then at the most promising diagonal.
    fn sub_pixel_step(&self, step: i16, best: &mut Match, best_error: &mut u32) {
        let start = best.mv;
        let mut check = |row: i16, col: i16| {
            let candidate = self.matched(Mv {
                row: start.row + row,
                col: start.col + col,
            });
            let error = candidate.distortion.variance + self.error_cost(candidate.mv);
            if error < *best_error {
                *best = candidate;
                *best_error = error;
            }
            error
        };
        let left = check(0, -step);
        let right = check(0, step);
        let up = check(-step, 0);
        let down = check(step, 0);
        check(
            if up < down { -step } else { step },
            if left < right { -step } else { step },
        );
    }

    /// Refines a vector to a quarter of a pixel, with several rounds and a more exact cost of the vectors.
    pub(crate) fn sub_pixel_iterative(&self, start: Match) -> Match {
        const MAX_ROUNDS: usize = 3;
        let reference = (i32::from(self.best.row) >> 1, i32::from(self.best.col) >> 1);
        let (min, max) = (&self.bounds.min, &self.bounds.max);
        let rows = (min.row * 4).max(reference.0 - MAX_QUARTER_DISTANCE)
            ..=(max.row * 4).min(reference.0 + MAX_QUARTER_DISTANCE);
        let cols = (min.col * 4).max(reference.1 - MAX_QUARTER_DISTANCE)
            ..=(max.col * 4).min(reference.1 + MAX_QUARTER_DISTANCE);

        let mut best = start;
        let mut best_error = best.distortion.variance + self.error_cost(best.mv);
        // The last vectors: a round looks again at some of those of the round before.
        let mut seen = [start; 8];
        let mut seen_count = 0;
        // From here, the vectors are in quarters of a pixel.
        for step in [2, 1] {
            for _ in 0..MAX_ROUNDS {
                let center = best.mv;
                let mut check = |row: i32, col: i32| {
                    let (row, col) = (i32::from(center.row >> 1) + row, i32::from(center.col >> 1) + col);
                    if !rows.contains(&row) || !cols.contains(&col) {
                        return u32::MAX;
                    }
                    let mv = Mv {
                        row: (row * 2) as i16,
                        col: (col * 2) as i16,
                    };
                    let candidate = seen.iter().find(|seen| seen.mv == mv).copied().unwrap_or_else(|| {
                        let candidate = self.matched(mv);
                        seen_count += 1;
                        seen[seen_count % 8] = candidate;
                        candidate
                    });
                    let cost = self.costs.component(0, row - reference.0) + self.costs.component(1, col - reference.1);
                    let error = candidate.distortion.variance + ((cost * self.error_per_bit + 128) >> 8) as u32;
                    if error < best_error {
                        best = candidate;
                        best_error = error;
                    }
                    error
                };
                let left = check(0, -step);
                let right = check(0, step);
                let up = check(-step, 0);
                let down = check(step, 0);
                check(
                    if up < down { -step } else { step },
                    if left < right { -step } else { step },
                );
                if best.mv == center {
                    break;
                }
            }
        }
        best
    }
}
