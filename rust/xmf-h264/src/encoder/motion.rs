//! Search of the motion vectors.

use xmf_vp9_avx2::{Avx2, Work};

use super::bits::se_size;
use super::distortion::{sad, sad_with_row, satd, satd_of_average};
use super::distortion_avx2::{Rows, Satd};
use super::features::Features;
use super::lines::{Candidates, LineSums};
use super::macroblock::Mv;
use crate::common::interpolate::{average, copy, filter_across, filter_center, filter_down};
use crate::common::interpolate_avx2::{Direction, HalfSamples};
use crate::common::plane::Plane;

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

    /// Leaves out the vectors to the rows of the reference from `rows` below the first one of the macroblock.
    pub(super) fn limit_rows(&mut self, rows: i32) {
        // One more row for the fractions of a sample.
        self.max[1] = self.max[1].min(rows - 16 - Self::MARGIN - 1).max(self.min[1]);
    }

    /// Whether the macroblock can have this vector, in quarters of a sample.
    pub(super) fn contains_block(&self, mv: Mv) -> bool {
        self.contains([i32::from(mv.x >> 2), i32::from(mv.y >> 2)])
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

/// The search in the column and in the row of a block, when the best position around the first one is not good enough.
pub(super) struct FarSearch<'a> {
    /// Cost from which it is worth it.
    pub(super) threshold: u32,
    /// Then also searches the blocks with the same sum of samples.
    pub(super) features: Option<&'a Features<'a>>,
    /// The samples of the reference, and their sums.
    pub(super) plane: &'a Plane,
    pub(super) sums: &'a mut LineSums,
    /// By how much the search with the features made the costs lower.
    pub(super) cost_down: &'a mut u32,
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
    #[inline(always)]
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
    pub(super) fn search<const W: usize, const H: usize>(
        &self,
        candidates: &[Mv],
        scroll: Option<([i32; 2], u32)>,
        good_cost: i32,
        far: Option<FarSearch<'_>>,
        need_satd: bool,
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
        if let Some(far) = far {
            for axis in [1, 0] {
                if best_cost as u32 >= far.threshold {
                    self.search_line::<W, H>(axis, far.plane, far.sums, &mut best, &mut best_cost);
                }
            }
            if let Some(features) = far.features.filter(|_| best_cost as u32 >= far.threshold) {
                *far.cost_down = far.cost_down.wrapping_add(best_cost as u32);
                self.search_features::<W, H>(features, &mut best, &mut best_cost);
                *far.cost_down = far.cost_down.wrapping_sub(best_cost as u32);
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
    ///
    /// The block is a square of 16x16 or 8x8.
    fn search_line<const W: usize, const H: usize>(
        &self,
        axis: usize,
        plane: &Plane,
        sums: &mut LineSums,
        best: &mut [i32; 2],
        best_cost: &mut i32,
    ) {
        // The line is the one of the block itself, which the range can leave out.
        if !(self.range.min[1 - axis]..self.range.max[1 - axis]).contains(&0) {
            return;
        }
        let mb = self.position.map(|position| position as usize / 16);
        let half = self.position.map(|position| position as usize % 16 / 8);
        let lines = if axis == 1 {
            sums.column(plane, mb[0])
        } else {
            sums.row(plane, mb[1])
        };
        let Some(lines) = lines else {
            return;
        };
        let sum = |along: usize, across: usize| {
            let start = if axis == 1 {
                STRIDE * along + across
            } else {
                STRIDE * across + along
            };
            sum_of_8x8(&self.source[start..], STRIDE)
        };
        let candidates = if W == 16 {
            Candidates::large(lines, [[sum(0, 0), sum(0, 8)], [sum(8, 0), sum(8, 8)]])
        } else {
            Candidates::small(lines[half[1 - axis]], sum(0, 0))
        };
        let (min, max) = (self.range.min[axis], self.range.max[axis]);
        // What all the vectors of the line cost.
        let least_mv_cost = self.mv_cost_on_line(axis);
        let (mut start, first) = (min, self.position[axis]);
        while let Some((found, mut mask)) = candidates.next(first + start, first + max, *best_cost - least_mv_cost) {
            let found = found - first;
            start = found + Candidates::step();
            while mask != 0 {
                let value = found + mask.trailing_zeros() as i32;
                mask &= mask - 1;
                if value >= max {
                    break;
                }
                let mut position = [0; 2];
                position[axis] = value;
                let cost = self.cost::<W, H>(position);
                if cost < *best_cost {
                    *best = position;
                    *best_cost = cost;
                }
            }
        }
    }

    /// The least that a vector of a line costs.
    fn mv_cost_on_line(&self, axis: usize) -> i32 {
        let across = [self.predicted.y, self.predicted.x][axis];
        self.lambda * (1 + se_size(-i32::from(across)) as i32)
    }

    /// Tries the blocks of the reference with the same sum of samples, except in the column and the row of the block.
    fn search_features<const W: usize, const H: usize>(
        &self,
        features: &Features<'_>,
        best: &mut [i32; 2],
        best_cost: &mut i32,
    ) {
        // openh264 also keeps only 16 bits.
        let good_cost = i32::from(features.threshold as u16);
        for [column, row] in features.positions(sum_of_8x8(self.source, STRIDE)) {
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
        if let Some(avx2) = Avx2::detect() {
            avx2.run(Refine::<W, H, CW, CH> {
                block: self,
                found,
                has_satd,
                buffers,
                out,
            });
        } else {
            self.refine_with::<W, H, CW, CH>(WithoutAvx2, found, has_satd, buffers, out);
        }
    }

    #[inline(always)]
    fn refine_with<const W: usize, const H: usize, const CW: usize, const CH: usize>(
        &self,
        functions: impl Functions,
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
        // There are no closures here: with AVX2, they would be functions that do not have its instructions.
        let source = (self.source, STRIDE);
        let satd = if has_satd {
            found.satd
        } else {
            functions.satd::<CW, CH>(source, (&reference[at..], stride))
        };
        let mut best_cost = satd + self.mv_cost(x, y);

        let Buffers { down, across, center } = buffers;
        let src = (reference, stride);
        functions.half_samples(Direction::Down, src, at - stride, down, [W, H + 1]);
        functions.half_samples(Direction::Across, src, at - 1, across, [W + 1, H]);
        let mut half = Half::None;
        let candidates = [
            (&down[..], [x, y - 2], Half::Above),
            (&down[HALF_STRIDE..], [x, y + 2], Half::Below),
            (&across[..], [x - 2, y], Half::Left),
            (&across[1..], [x + 2, y], Half::Right),
        ];
        for (samples, position, side) in candidates {
            let cost =
                functions.satd::<CW, CH>(source, (samples, HALF_STRIDE)) + self.mv_cost(position[0], position[1]);
            if cost < best_cost {
                best_cost = cost;
                half = side;
            }
        }
        // Only the blocks around the best position are needed.
        let start = at - 1 - stride;
        match half {
            Half::None => {}
            Half::Above => functions.half_samples(Direction::Center, src, start, center, [W + 1, H]),
            Half::Below => {
                functions.half_samples(
                    Direction::Center,
                    src,
                    start + stride,
                    &mut center[HALF_STRIDE..],
                    [W + 1, H],
                );
            }
            Half::Left => functions.half_samples(Direction::Center, src, start, center, [W, H + 1]),
            Half::Right => functions.half_samples(Direction::Center, src, start + 1, &mut center[1..], [W, H + 1]),
        }

        // The positions above, below, at the left and at the right are averages of two others.
        let (down, across, center) = (&down[..], &across[..], &center[..]);
        let whole = |at: usize| (&reference[at..], stride); // This has no vectors.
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
        let mut best_quarter = None;
        let positions = [
            [half_x, half_y - 1],
            [half_x, half_y + 1],
            [half_x - 1, half_y],
            [half_x + 1, half_y],
        ];
        for i in 0..4 {
            let ((first, (second, stride)), position) = ((first[i], second[i]), positions[i]);
            let cost = functions.satd_of_average::<CW, CH>(source, [(first, HALF_STRIDE), (second, stride)])
                + self.mv_cost(position[0], position[1]);
            if cost < best_cost {
                best_cost = cost;
                best = position;
                best_quarter = Some((first, second, stride));
            }
        }

        if let Some((first, second, stride)) = best_quarter {
            average(first, HALF_STRIDE, second, stride, out, STRIDE, [W, H]);
        } else {
            let (samples, stride) = match half {
                Half::None => whole(at),
                _ => (first[0], HALF_STRIDE),
            };
            copy(samples, stride, out, STRIDE, [W, H]);
        }
        found.mv = Mv::new(best[0], best[1]);
        found.cost = best_cost;
    }
}

/// The functions of [`Block::refine`]. They write the half samples with a stride of [`HALF_STRIDE`].
trait Functions: Copy {
    fn satd<const W: usize, const H: usize>(self, a: Rows<'_>, b: Rows<'_>) -> i32;

    fn satd_of_average<const W: usize, const H: usize>(self, block: Rows<'_>, others: [Rows<'_>; 2]) -> i32;

    fn half_samples(self, direction: Direction, src: Rows<'_>, at: usize, out: &mut [u8], size: [usize; 2]);
}

#[derive(Clone, Copy)]
struct WithoutAvx2;

impl Functions for WithoutAvx2 {
    #[inline(always)]
    fn satd<const W: usize, const H: usize>(self, a: Rows<'_>, b: Rows<'_>) -> i32 {
        satd::<W, H>(a.0, a.1, b.0, b.1)
    }

    #[inline(always)]
    fn satd_of_average<const W: usize, const H: usize>(self, block: Rows<'_>, [a, b]: [Rows<'_>; 2]) -> i32 {
        satd_of_average::<W, H>(block.0, block.1, a, b)
    }

    #[inline(always)]
    fn half_samples(self, direction: Direction, (src, stride): Rows<'_>, at: usize, out: &mut [u8], size: [usize; 2]) {
        let filter = match direction {
            Direction::Across => filter_across,
            Direction::Down => filter_down,
            Direction::Center => filter_center,
        };
        filter(src, at, stride, out, HALF_STRIDE, size);
    }
}

impl Functions for Avx2 {
    #[inline(always)]
    fn satd<const W: usize, const H: usize>(self, a: Rows<'_>, b: Rows<'_>) -> i32 {
        Satd::<_, W, H>(a, b).run(self)
    }

    #[inline(always)]
    fn satd_of_average<const W: usize, const H: usize>(self, block: Rows<'_>, others: [Rows<'_>; 2]) -> i32 {
        Satd::<_, W, H>(block, others).run(self)
    }

    #[inline(always)]
    fn half_samples(self, direction: Direction, (src, stride): Rows<'_>, at: usize, out: &mut [u8], size: [usize; 2]) {
        HalfSamples {
            direction,
            src,
            at,
            stride,
            out,
            out_stride: HALF_STRIDE,
            size,
        }
        .run(self);
    }
}

struct Refine<'a, 'b, const W: usize, const H: usize, const CW: usize, const CH: usize> {
    block: &'a Block<'b>,
    found: &'a mut Found,
    has_satd: bool,
    buffers: &'a mut Buffers,
    out: &'a mut [u8],
}

impl<const W: usize, const H: usize, const CW: usize, const CH: usize> Work for Refine<'_, '_, W, H, CW, CH> {
    type Output = ();

    #[inline(always)]
    fn run(self, avx2: Avx2) {
        self.block
            .refine_with::<W, H, CW, CH>(avx2, self.found, self.has_satd, self.buffers, self.out);
    }
}

/// Sum of the samples of a block.
pub(super) fn sum_of_8x8(samples: &[u8], stride: usize) -> u16 {
    sad_with_row::<8, 8>(samples, stride, &[0; 8]) as u16
}

/// Blocks between the samples of the reference.
pub(super) struct Buffers {
    down: [u8; HALF_SIZE],
    across: [u8; HALF_SIZE],
    center: [u8; HALF_SIZE],
}

impl Default for Buffers {
    fn default() -> Self {
        Buffers {
            down: [0; HALF_SIZE],
            across: [0; HALF_SIZE],
            center: [0; HALF_SIZE],
        }
    }
}
