//! Search of the motion of a block, by whole samples.

use std::ops::RangeInclusive;

use super::distortion::{four_sads, sad};
use super::moves::Move;
use super::samples::Samples;

/// Where a block is searched.
#[derive(Debug, Clone)]
pub struct MotionSearch<'a> {
    /// Samples of the block.
    pub source: Samples<'a>,
    /// The whole plane of the reference.
    pub reference: Samples<'a>,
    /// Width and height of the block.
    pub size: (usize, usize),
    /// Position of the block in the plane.
    pub position: (usize, usize),
    /// Motions that stay in the plane.
    limits: (RangeInclusive<i32>, RangeInclusive<i32>),
    /// Motion that costs nothing.
    pub expected: Move,
    /// Cost of a bit, in 1/4 of a sample difference.
    pub bit_cost: u32,
}

/// A motion, and how good it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Match {
    pub motion: Move,
    /// Sum of the absolute differences.
    pub sad: u32,
    /// `sad` and the cost of the bits.
    pub cost: u32,
}

impl<'a> MotionSearch<'a> {
    /// `plane_size` is the size of both planes. The whole block must be inside.
    pub fn new(
        source: Samples<'a>,
        reference: Samples<'a>,
        (width, height): (usize, usize),
        position: (usize, usize),
        plane_size: (usize, usize),
        expected: Move,
        bit_cost: u32,
    ) -> Self {
        /// Motion vectors of the stream are shorter than this, in samples.
        const LIMIT: i32 = 2047;
        let limits = |position: usize, side: usize, plane_side: usize| {
            let end = plane_side as i32 - (position + side) as i32;
            (-(position as i32)).max(-LIMIT)..=end.min(LIMIT)
        };
        Self {
            source: source.at(position.0, position.1),
            reference,
            size: (width, height),
            position,
            limits: (
                limits(position.0, width, plane_size.0),
                limits(position.1, height, plane_size.1),
            ),
            expected,
            bit_cost,
        }
    }

    /// Compares the block with a place of the reference. `None` when it is not entirely inside.
    pub fn compare(&self, motion: Move) -> Option<Match> {
        self.is_inside(motion).then(|| {
            let sad = sad(self.source, self.place(motion), self.size);
            self.result(motion, sad)
        })
    }

    /// Goes from a motion to the best one around, with smaller and smaller steps.
    pub fn refine(&self, start: Match, first_step: i32) -> Match {
        /// Moves with the same step.
        const MAX_MOVES: usize = 8;

        let mut best = start;
        let mut step = first_step;
        while step > 0 {
            for _ in 0..MAX_MOVES {
                let centre = best.motion;
                let around = [(0, -step), (-step, 0), (step, 0), (0, step)].map(|(x, y)| Move {
                    x: centre.x + x,
                    y: centre.y + y,
                });
                if around.iter().all(|motion| self.is_inside(*motion)) {
                    let sads = four_sads(self.source, around.map(|motion| self.place(motion)), self.size);
                    for (motion, sad) in around.into_iter().zip(sads) {
                        best = best.or(self.result(motion, sad));
                    }
                } else {
                    for motion in around {
                        best = self.compare(motion).map_or(best, |found| best.or(found));
                    }
                }
                if best.motion == centre {
                    break;
                }
            }
            step /= 2;
        }
        best
    }

    /// Estimates how far the true motion is from the best one, in quarters of a sample, from the motions around it.
    pub fn fraction(&self, best: Match) -> Move {
        let centre = best.motion;
        let side = |x: i32, y: i32| {
            let motion = Move {
                x: centre.x + x,
                y: centre.y + y,
            };
            self.compare(motion).map(|found| found.sad)
        };
        let offset = |before: Option<u32>, after: Option<u32>| {
            let (Some(before), Some(after)) = (before, after) else {
                return 0;
            };
            // The sum of the differences grows about as much as the distance from the true motion.
            let slope = before.max(after).saturating_sub(best.sad).max(1);
            let distance = (i64::from(before) - i64::from(after)) * 2;
            let rounding = i64::from(slope) / 2 * distance.signum();
            ((distance + rounding) / i64::from(slope)).clamp(-2, 2) as i32
        };
        Move {
            x: offset(side(-1, 0), side(1, 0)),
            y: offset(side(0, -1), side(0, 1)),
        }
    }

    fn is_inside(&self, motion: Move) -> bool {
        self.limits.0.contains(&motion.x) && self.limits.1.contains(&motion.y)
    }

    #[inline(always)]
    fn place(&self, motion: Move) -> Samples<'a> {
        let x = self.position.0.wrapping_add_signed(motion.x as isize);
        let y = self.position.1.wrapping_add_signed(motion.y as isize);
        self.reference.at(x, y)
    }

    #[inline(always)]
    fn result(&self, motion: Move, sad: u32) -> Match {
        let bits = component_bits(motion.x - self.expected.x) + component_bits(motion.y - self.expected.y);
        Match {
            motion,
            sad,
            cost: sad + ((bits * self.bit_cost) >> 2),
        }
    }
}

impl Match {
    /// The best of two. The first one when they are as good.
    #[must_use]
    pub fn or(self, other: Self) -> Self {
        if other.cost < self.cost {
            other
        } else {
            self
        }
    }
}

/// About how many bits a component of the difference between two motion vectors takes.
#[inline(always)]
fn component_bits(difference: i32) -> u32 {
    if difference == 0 {
        1
    } else {
        2 + 2 * (difference.unsigned_abs().ilog2() + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIDE: usize = 128;

    /// Waves, so that the differences become smaller when the motion gets closer.
    fn waves(move_x: f64, move_y: f64) -> Vec<u8> {
        let sample = |index: usize| {
            let (x, y) = ((index % SIDE) as f64 + move_x, (index / SIDE) as f64 + move_y);
            (128.0 + 60.0 * (x / 9.0).sin() + 60.0 * (y / 11.0).cos()) as u8
        };
        (0..SIDE * SIDE).map(sample).collect()
    }

    #[test]
    fn small_motions_are_found() {
        let reference = waves(0.0, 0.0);
        for (x, y) in [(0, 0), (3, -2), (-9, 4), (7, 7)] {
            let source = waves(x.into(), y.into());
            let search = MotionSearch::new(
                Samples::new(&source, SIDE),
                Samples::new(&reference, SIDE),
                (32, 16),
                (48, 64),
                (SIDE, SIDE),
                Move::default(),
                4,
            );
            let start = search.compare(Move::default()).unwrap();
            assert_eq!(search.refine(start, 8).motion, Move { x, y });
        }
    }

    #[test]
    fn motions_stay_inside_of_the_plane() {
        let samples = waves(0.0, 0.0);
        for position in [(0, 0), (112, 0), (0, 112), (112, 112), (56, 0)] {
            let view = Samples::new(&samples, SIDE);
            let search = MotionSearch::new(view, view, (16, 16), position, (SIDE, SIDE), Move { x: 5, y: 5 }, 0);
            for (x, y) in [(-1000, 0), (0, 1000), (-113, 0), (0, 113)] {
                assert_eq!(search.compare(Move { x, y }), None);
            }
            let start = search.compare(Move::default()).unwrap();
            assert_eq!(search.refine(start, 64).sad, 0);
        }
    }
}
