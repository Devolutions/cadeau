//! Search of the motion vectors.

use super::bits::se_size;
use super::distortion::{sad, satd};
use super::features::Features;
use super::macroblock::Mv;
use crate::common::interpolate::{average, copy, filter_across, filter_center, filter_down};

/// Steps of the search around a position.
const MAX_STEPS: usize = 16;
/// Stride of the source blocks and of the predictions.
const STRIDE: usize = 16;
/// Stride of the blocks between the samples.
const HALF_STRIDE: usize = 32;
/// Size of these blocks, with one more column and row.
const HALF_SIZE: usize = HALF_STRIDE * 17;

/// Where the macroblock can move, in whole samples.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Range {
    pub(super) min: [i32; 2],
    /// The first values that are too large.
    pub(super) max: [i32; 2],
}

impl Range {
    /// Samples around the picture that the filters need.
    const MARGIN: i32 = 3;

    /// The range of the macroblock at `position` in a picture of `size` macroblocks, for vectors up to `limit` samples.
    pub(super) fn new(position: [usize; 2], size: [usize; 2], limit: i32) -> Self {
        let min = |i: usize| (Self::MARGIN - 16 * (position[i] as i32 + 1)).max(-limit);
        let max = |i: usize| (16 * (size[i] - position[i]) as i32 - Self::MARGIN).min(limit);
        Range {
            min: [min(0), min(1)],
            max: [max(0), max(1)],
        }
    }

    fn contains(&self, [x, y]: [i32; 2]) -> bool {
        (self.min[0]..self.max[0]).contains(&x) && (self.min[1]..self.max[1]).contains(&y)
    }

    /// The closest position of a vector in quarters of a sample.
    fn nearest(&self, mv: Mv) -> [i32; 2] {
        let nearest = |value: i16, i: usize| ((i32::from(value) + 2) >> 2).min(self.max[i]).max(self.min[i]);
        [nearest(mv.x, 0), nearest(mv.y, 1)]
    }
}

/// How to search when the best position around the first one is not good enough.
#[derive(Clone, Copy)]
pub(super) enum Effort<'a> {
    /// No other search.
    Low,
    /// Also searches in the column and the row of the block, above this cost.
    Cross(u32),
    /// Also searches the blocks with the same sum of samples.
    Features(&'a Features),
}

/// A block of the source, and what is known about its motion.
#[derive(Clone, Copy)]
pub(super) struct Block<'a> {
    pub(super) source: &'a [u8],
    pub(super) reference: &'a [u8],
    pub(super) stride: usize,
    /// Position of the block in the samples of the reference.
    pub(super) at: usize,
    /// Column and row of the block in the picture.
    pub(super) position: [i32; 2],
    pub(super) range: Range,
    pub(super) lambda: i32,
    /// Predicted vector.
    pub(super) predicted: Mv,
}

/// Result of a search.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Found {
    pub(super) mv: Mv,
    /// Cost with the sum of absolute differences.
    pub(super) sad_cost: u32,
    /// The difference after a transform, and the cost with it. The cost is `sad_cost` when it is not needed.
    pub(super) satd: i32,
    pub(super) cost: i32,
}

/// The offset of a vector in whole samples.
#[inline]
pub(super) fn offset(at: usize, stride: usize, [x, y]: [i32; 2]) -> usize {
    (at as isize + y as isize * stride as isize + x as isize) as usize
}

impl<'a> Block<'a> {
    /// The cost of a vector, in quarters of a sample.
    #[inline]
    fn mv_cost(&self, x: i32, y: i32) -> i32 {
        let bits = se_size(x - i32::from(self.predicted.x)) + se_size(y - i32::from(self.predicted.y));
        self.lambda * bits as i32
    }

    #[inline]
    fn reference_at(&self, position: [i32; 2]) -> &'a [u8] {
        &self.reference[offset(self.at, self.stride, position)..]
    }

    /// The cost of a position.
    #[inline]
    fn cost<const W: usize, const H: usize>(&self, position: [i32; 2]) -> i32 {
        sad::<W, H>(self.source, STRIDE, self.reference_at(position), self.stride)
            + self.mv_cost(4 * position[0], 4 * position[1])
    }

    fn result<const W: usize, const H: usize>(&self, [x, y]: [i32; 2], cost: i32, need_satd: bool) -> Found {
        let mut found = Found {
            mv: Mv::new(4 * x, 4 * y),
            sad_cost: cost as u32,
            satd: 0,
            cost,
        };
        if need_satd {
            found.satd = satd::<W, H>(self.source, STRIDE, self.reference_at([x, y]), self.stride);
            found.cost = found.satd + self.mv_cost(4 * x, 4 * y);
        }
        found
    }

    /// Uses this position without any search.
    pub(super) fn stay<const W: usize, const H: usize>(&self, position: [i32; 2], need_satd: bool) -> Found {
        self.result::<W, H>(position, self.cost::<W, H>(position), need_satd)
    }

    /// Searches the best whole position.
    ///
    /// `scroll` is a position to try, with the cost that it must not reach. The search stops below `good_cost`.
    /// `cost_down` is by how much the search with the features made the costs lower.
    pub(super) fn search<const W: usize, const H: usize>(
        &self,
        candidates: &[Mv],
        scroll: Option<([i32; 2], u32)>,
        good_cost: i32,
        effort: Effort<'_>,
        need_satd: bool,
        cost_down: &mut u32,
    ) -> Found {
        let mut best = self.range.nearest(self.predicted);
        let mut best_cost = self.cost::<W, H>(best);
        for &mv in candidates {
            let position = self.range.nearest(mv);
            if position != best {
                let cost = self.cost::<W, H>(position);
                if cost < best_cost {
                    best = position;
                    best_cost = cost;
                }
            }
        }
        if let Some((position, limit)) = scroll {
            if position != [0, 0] && self.range.contains(position) {
                let cost = self.cost::<W, H>(position);
                if (cost as u32) < limit {
                    best = position;
                    best_cost = cost;
                }
            }
        }
        if best_cost < good_cost {
            return self.result::<W, H>(best, best_cost, need_satd);
        }

        self.search_around::<W, H>(&mut best, &mut best_cost);
        let threshold = match effort {
            Effort::Low => u32::MAX,
            Effort::Cross(threshold) => threshold,
            Effort::Features(features) => features.threshold_8x8,
        };
        if best_cost as u32 >= threshold {
            self.search_line::<W, H>(1, &mut best, &mut best_cost);
            if best_cost as u32 >= threshold {
                self.search_line::<W, H>(0, &mut best, &mut best_cost);
            }
        }
        if let Effort::Features(features) = effort {
            if best_cost as u32 >= threshold {
                *cost_down = cost_down.wrapping_add(best_cost as u32);
                self.search_features::<W, H>(features, &mut best, &mut best_cost);
                *cost_down = cost_down.wrapping_sub(best_cost as u32);
            }
        }
        self.result::<W, H>(best, best_cost, need_satd)
    }

    /// Moves by one sample while it makes the cost lower.
    #[inline]
    fn search_around<const W: usize, const H: usize>(&self, best: &mut [i32; 2], best_cost: &mut i32) {
        for _ in 0..MAX_STEPS {
            if !self.range.contains(*best) {
                break;
            }
            let [x, y] = *best;
            for position in [[x, y - 1], [x, y + 1], [x - 1, y], [x + 1, y]] {
                let cost = self.cost::<W, H>(position);
                if cost < *best_cost {
                    *best = position;
                    *best_cost = cost;
                }
            }
            if *best == [x, y] {
                break;
            }
        }
    }

    /// Tries all the positions on a line: the row of the block (`axis` 0) or its column (`axis` 1).
    fn search_line<const W: usize, const H: usize>(&self, axis: usize, best: &mut [i32; 2], best_cost: &mut i32) {
        for value in self.range.min[axis]..self.range.max[axis] {
            let mut position = [0; 2];
            position[axis] = value;
            let cost = self.cost::<W, H>(position);
            if cost < *best_cost {
                *best = position;
                *best_cost = cost;
            }
        }
    }

    /// Tries the blocks of the reference with the same sum of samples, except in the column and the row of the block.
    fn search_features<const W: usize, const H: usize>(
        &self,
        features: &Features,
        best: &mut [i32; 2],
        best_cost: &mut i32,
    ) {
        let sum = self
            .source
            .chunks(STRIDE)
            .take(H)
            .flat_map(|row| &row[..W])
            .map(|&sample| usize::from(sample))
            .sum();
        // openh264 also keeps only 16 bits.
        let good_cost = i32::from(features.threshold_8x8 as u16);
        for &[column, row] in features.positions(sum) {
            let position = [i32::from(column) - self.position[0], i32::from(row) - self.position[1]];
            let [x, y] = position;
            let is_inside = |i: usize| (self.range.min[i]..=self.range.max[i]).contains(&position[i]);
            if !is_inside(0) || !is_inside(1) || x == 0 || y == 0 {
                continue;
            }
            let mv_cost = self.mv_cost(4 * x, 4 * y);
            if mv_cost >= *best_cost {
                continue;
            }
            let cost = mv_cost + sad::<W, H>(self.source, STRIDE, self.reference_at(position), self.stride);
            if cost < *best_cost {
                *best = position;
                *best_cost = cost;
                if cost < good_cost {
                    break;
                }
            }
        }
    }

    /// Searches the best position around `found` in halves, then quarters of a sample, and writes the prediction to
    /// `out`.
    ///
    /// The cost only uses the first `CW` columns and `CH` rows. `has_satd` is whether `found` has the difference after a
    /// transform.
    pub(super) fn refine<const W: usize, const H: usize, const CW: usize, const CH: usize>(
        &self,
        found: &mut Found,
        has_satd: bool,
        buffers: &mut Buffers,
        out: &mut [u8],
    ) {
        #[derive(Clone, Copy, PartialEq)]
        enum Half {
            None,
            Above,
            Below,
            Left,
            Right,
        }

        let (reference, stride) = (self.reference, self.stride);
        let [x, y] = [i32::from(found.mv.x), i32::from(found.mv.y)];
        let at = offset(self.at, stride, [x >> 2, y >> 2]);
        let cost = |samples: &[u8], stride: usize, x: i32, y: i32| {
            satd::<CW, CH>(self.source, STRIDE, samples, stride) + self.mv_cost(x, y)
        };
        let mut best_cost = if has_satd {
            found.satd + self.mv_cost(x, y)
        } else {
            cost(&reference[at..], stride, x, y)
        };

        let Buffers {
            down,
            across,
            center,
            quarters: [best_quarter, quarter],
        } = buffers;
        filter_down(reference, at - stride, stride, down, HALF_STRIDE, [W, H + 1]);
        filter_across(reference, at - 1, stride, across, HALF_STRIDE, [W + 1, H]);
        let mut half = Half::None;
        for (samples, position, side) in [
            (&down[..], [x, y - 2], Half::Above),
            (&down[HALF_STRIDE..], [x, y + 2], Half::Below),
            (&across[..], [x - 2, y], Half::Left),
            (&across[1..], [x + 2, y], Half::Right),
        ] {
            let cost = cost(samples, HALF_STRIDE, position[0], position[1]);
            if cost < best_cost {
                best_cost = cost;
                half = side;
            }
        }
        if half != Half::None {
            filter_center(reference, at - 1 - stride, stride, center, HALF_STRIDE, [W + 1, H + 1]);
        }

        // The positions above, below, at the left and at the right are averages of two others.
        let (down, across, center) = (&down[..], &across[..], &center[..]);
        let whole = |at: usize| (&reference[at..], stride);
        let (first, second, [half_x, half_y]) = match half {
            Half::None => (
                [down, &down[HALF_STRIDE..], across, &across[1..]],
                [whole(at); 4],
                [x, y],
            ),
            Half::Above => (
                [down; 4],
                [
                    whole(at - stride),
                    whole(at),
                    (center, HALF_STRIDE),
                    (&center[1..], HALF_STRIDE),
                ],
                [x, y - 2],
            ),
            Half::Below => (
                [&down[HALF_STRIDE..]; 4],
                [
                    whole(at),
                    whole(at + stride),
                    (&center[HALF_STRIDE..], HALF_STRIDE),
                    (&center[HALF_STRIDE + 1..], HALF_STRIDE),
                ],
                [x, y + 2],
            ),
            Half::Left => (
                [across; 4],
                [
                    (center, HALF_STRIDE),
                    (&center[HALF_STRIDE..], HALF_STRIDE),
                    whole(at - 1),
                    whole(at),
                ],
                [x - 2, y],
            ),
            Half::Right => (
                [&across[1..]; 4],
                [
                    (&center[1..], HALF_STRIDE),
                    (&center[HALF_STRIDE + 1..], HALF_STRIDE),
                    whole(at),
                    whole(at + 1),
                ],
                [x + 2, y],
            ),
        };
        let mut best = [half_x, half_y];
        let mut is_quarter = false;
        let positions = [
            [half_x, half_y - 1],
            [half_x, half_y + 1],
            [half_x - 1, half_y],
            [half_x + 1, half_y],
        ];
        for ((first, (second, stride)), position) in first.into_iter().zip(second).zip(positions) {
            average(
                first,
                HALF_STRIDE,
                second,
                stride,
                &mut quarter[..],
                HALF_STRIDE,
                [W, H],
            );
            let cost = cost(&quarter[..], HALF_STRIDE, position[0], position[1]);
            if cost < best_cost {
                best_cost = cost;
                best = position;
                is_quarter = true;
                std::mem::swap(best_quarter, quarter);
            }
        }

        let (samples, stride) = match half {
            _ if is_quarter => (&best_quarter[..], HALF_STRIDE),
            Half::None => whole(at),
            _ => (first[0], HALF_STRIDE),
        };
        copy(samples, stride, out, STRIDE, [W, H]);
        found.mv = Mv::new(best[0], best[1]);
        found.cost = best_cost;
    }
}

/// Blocks between the samples of the reference.
pub(super) struct Buffers {
    down: [u8; HALF_SIZE],
    across: [u8; HALF_SIZE],
    center: [u8; HALF_SIZE],
    quarters: [Box<[u8; HALF_SIZE]>; 2],
}

impl Default for Buffers {
    fn default() -> Self {
        Buffers {
            down: [0; HALF_SIZE],
            across: [0; HALF_SIZE],
            center: [0; HALF_SIZE],
            quarters: [Box::new([0; HALF_SIZE]), Box::new([0; HALF_SIZE])],
        }
    }
}
