//! Coding of the motion vectors, and its cost.

use crate::common::modes::Mv;
use crate::common::tables::mv_probs::{IS_LONG, LONG_BITS, SHORT_TREE, SIGN};
use crate::common::tables::{DEFAULT_MV_PROBS, MV_UPDATE_PROBS};
use crate::encoder::bool_encoder::{branch_cost, cost, count_branches, symbol_cost, BoolEncoder, BranchCounts};
use crate::encoder::trees::SHORT_MVS;

/// Largest value of a component: see [`component`].
const MAX: usize = 1023;
/// Number of bits of the components that are not short.
const LONG_WIDTH: usize = 10;
/// Order in which the bits are coded. The last one is only coded if there is a higher one.
const LONG_ORDER: [usize; LONG_WIDTH] = [0, 1, 2, 9, 8, 7, 6, 5, 4, 3];

type Probs = [u8; 19];

/// Value to code for the difference of two components, in quarters of a pixel. The components are in eighths.
fn component(value: i16, reference: i16) -> i32 {
    i32::from(value.wrapping_sub(reference)) >> 1
}

fn write_component(writer: &mut BoolEncoder<'_>, value: i32, probs: &Probs) {
    let magnitude = value.unsigned_abs() as usize;
    visit_component(magnitude, probs, |bit, prob| writer.write(bit, prob));
    if magnitude != 0 {
        writer.write(value < 0, probs[SIGN]);
    }
}

/// Gives all bits that code a magnitude, with their probabilities.
fn visit_component(magnitude: usize, probs: &Probs, mut visit: impl FnMut(bool, u8)) {
    if let Some(path) = SHORT_MVS.get(magnitude) {
        visit(false, probs[IS_LONG]);
        for &(node, bit) in *path {
            visit(bit, probs[SHORT_TREE + usize::from(node)]);
        }
        return;
    }
    visit(true, probs[IS_LONG]);
    for bit in LONG_ORDER {
        if bit != 3 || magnitude > 15 {
            visit(magnitude >> bit & 1 == 1, probs[LONG_BITS + bit]);
        }
    }
}

/// Costs of the vectors, in 1/256 of a bit.
///
/// They follow the probabilities of the last frames, even if these probabilities are not kept for the next frames.
#[derive(Clone)]
#[cfg_attr(test, derive(Debug, PartialEq))]
pub(crate) struct MvCosts {
    /// By component plus [`MAX`], for rows then columns.
    components: [Box<[i32; 2 * MAX + 1]>; 2],
}

impl MvCosts {
    pub(crate) fn new() -> Self {
        let mut costs = Self {
            components: [Box::new([0; 2 * MAX + 1]), Box::new([0; 2 * MAX + 1])],
        };
        costs.reset();
        costs
    }

    /// Goes back to the default probabilities.
    pub(crate) fn reset(&mut self) {
        for (axis, probs) in DEFAULT_MV_PROBS.iter().enumerate() {
            self.set(axis, probs);
        }
    }

    fn set(&mut self, axis: usize, probs: &Probs) {
        let costs = &mut self.components[axis];
        for magnitude in 0..=MAX {
            let total = if magnitude < SHORT_MVS.len() {
                cost(false, probs[IS_LONG]) + symbol_cost(SHORT_MVS[magnitude], &probs[SHORT_TREE..])
            } else {
                let mut total = 0;
                visit_component(magnitude, probs, |bit, prob| total += cost(bit, prob));
                total
            };
            costs[MAX - magnitude] = total + cost(true, probs[SIGN]);
            costs[MAX + magnitude] = total + cost(false, probs[SIGN]);
            if magnitude == 0 {
                costs[MAX] = total;
            }
        }
    }

    /// Cost of a difference, in quarters of a pixel, for rows (0) or columns (1).
    #[inline]
    pub(crate) fn component(&self, axis: usize, difference: i32) -> i32 {
        self.components[axis][(difference + MAX as i32).clamp(0, 2 * MAX as i32) as usize]
    }

    /// Cost of a vector, as libvpx computes it: negative differences cost as much as zero.
    #[inline]
    pub(crate) fn approximate(&self, mv: Mv, reference: Mv) -> i32 {
        self.component(0, component(mv.row, reference.row).max(0))
            + self.component(1, component(mv.col, reference.col).max(0))
    }
}

/// How many times each vector was used in a frame.
pub(crate) struct MvCounts {
    /// By component plus [`MAX`], for rows then columns.
    components: [Box<[u32; 2 * MAX + 1]>; 2],
}

impl MvCounts {
    pub(crate) fn new() -> Self {
        Self {
            components: [Box::new([0; 2 * MAX + 1]), Box::new([0; 2 * MAX + 1])],
        }
    }

    pub(crate) fn clear(&mut self) {
        for counts in &mut self.components {
            **counts = [0; 2 * MAX + 1];
        }
    }

    pub(crate) fn add(&mut self, mv: Mv, reference: Mv) {
        let values = [component(mv.row, reference.row), component(mv.col, reference.col)];
        for (counts, value) in self.components.iter_mut().zip(values) {
            counts[(value + MAX as i32) as usize] += 1;
        }
    }
}

/// Probabilities of the vectors of a frame.
pub(crate) struct MvProbs([Probs; 2]);

impl MvProbs {
    /// Writes the probabilities that are better than the default ones, and updates the costs.
    pub(crate) fn write(writer: &mut BoolEncoder<'_>, counts: &MvCounts, costs: &mut MvCosts) -> Self {
        let mut probs = Self(DEFAULT_MV_PROBS);
        for (axis, probs) in probs.0.iter_mut().enumerate() {
            if write_updates(writer, &counts.components[axis], probs, &MV_UPDATE_PROBS[axis]) {
                costs.set(axis, probs);
            }
        }
        probs
    }

    /// Writes a vector.
    pub(crate) fn write_mv(&self, writer: &mut BoolEncoder<'_>, mv: Mv, reference: Mv) {
        write_component(writer, component(mv.row, reference.row), &self.0[0]);
        write_component(writer, component(mv.col, reference.col), &self.0[1]);
    }
}

fn write_updates(
    writer: &mut BoolEncoder<'_>,
    counts: &[u32; 2 * MAX + 1],
    probs: &mut Probs,
    update_probs: &Probs,
) -> bool {
    let mut branches: [BranchCounts; 19] = [[0; 2]; 19];
    let mut short = [0; 8];
    short[0] = counts[MAX];
    branches[IS_LONG][0] = counts[MAX];
    for magnitude in 1..=MAX {
        let (positive, negative) = (counts[MAX + magnitude], counts[MAX - magnitude]);
        let count = positive + negative;
        branches[SIGN][0] += positive;
        branches[SIGN][1] += negative;
        if let Some(short) = short.get_mut(magnitude) {
            branches[IS_LONG][0] += count;
            *short += count;
        } else {
            branches[IS_LONG][1] += count;
            for bit in 0..LONG_WIDTH {
                branches[LONG_BITS + bit][magnitude >> bit & 1] += count;
            }
        }
    }
    branches[SHORT_TREE..LONG_BITS].copy_from_slice(&count_branches::<7>(&SHORT_MVS, &short));

    let mut is_updated = false;
    for ((prob, branches), &update) in probs.iter_mut().zip(branches).zip(update_probs) {
        let total = branches[0] + branches[1];
        let new = if total == 0 {
            *prob
        } else {
            // The lowest bit is not coded.
            ((branches[0].wrapping_mul(255) / total) as u8 & !1).max(1)
        };
        let update_cost = 6 + ((cost(true, update) - cost(false, update) + 128) >> 8);
        let is_better = branch_cost(branches, *prob) - branch_cost(branches, new) > update_cost;
        writer.write(is_better, update);
        if is_better {
            *prob = new;
            writer.write_literal(u32::from(new >> 1), 7);
            is_updated = true;
        }
    }
    is_updated
}
