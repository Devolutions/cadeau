//! Motion vectors as symbols: how they are counted, priced and written (`vp9_encodemv.c`).

use std::collections::TryReserveError;

use super::boolcoder::BoolEncoder;
use super::cost::{
    binary_prob, branch_counts, cost_bit, cost_branch, cost_one, cost_zero, tree_costs, MV_CLASS, MV_FRACTION,
    MV_JOINT, PROB_COST_SHIFT,
};
use super::picture::try_filled;
use super::subexp::DIFF_UPDATE_PROB;
use crate::codec::frame::Mv;
use crate::codec::probs::{Counts, FrameContext};
use crate::codec::tables::{COMPANDED_MVREF_THRESH, MV_CLASS_TREE, MV_FR_TREE, MV_JOINT_TREE};

/// Largest magnitude of a component, in eighths of a sample.
const MAX: i32 = (1 << 14) - 1;

/// Whether a vector close to `reference` can have a precision of an eighth of a sample.
#[inline]
pub fn allows_high_precision(reference: Mv) -> bool {
    let is_small = |component: i16| i32::from(component).abs() >> 3 < COMPANDED_MVREF_THRESH;
    is_small(reference.row()) && is_small(reference.col())
}

/// Which components are not zero.
#[inline]
fn joint(difference: [i32; 2]) -> usize {
    usize::from(difference[0] != 0) * 2 + usize::from(difference[1] != 0)
}

fn difference(vector: Mv, reference: Mv) -> [i32; 2] {
    [
        i32::from(vector.row()) - i32::from(reference.row()),
        i32::from(vector.col()) - i32::from(reference.col()),
    ]
}

/// The symbols of a component that is not zero.
struct Component {
    negative: bool,
    class: usize,
    integer: usize,
    fraction: usize,
    high_precision: usize,
}

impl Component {
    fn new(value: i32) -> Self {
        let offset = value.unsigned_abs() - 1;
        let class = (offset >> 3).checked_ilog2().unwrap_or(0).min(10);
        let base = if class == 0 { 0 } else { 2 << (class + 2) };
        let offset = (offset - base) as usize;
        Component {
            negative: value < 0,
            class: class as usize,
            integer: offset >> 3,
            fraction: (offset >> 1) & 3,
            high_precision: offset & 1,
        }
    }
}

/// Writes a vector as the difference with its reference.
pub fn write(encoder: &mut BoolEncoder, probs: &FrameContext, vector: Mv, reference: Mv, high_precision: bool) {
    let high_precision = high_precision && allows_high_precision(reference);
    let difference = difference(vector, reference);
    MV_JOINT.write(encoder, &probs.mv_joint, joint(difference));
    for (i, &value) in difference.iter().enumerate().filter(|(_, &value)| value != 0) {
        let component = Component::new(value);
        encoder.write(component.negative, probs.mv_sign[i]);
        MV_CLASS.write(encoder, &probs.mv_class[i], component.class);
        let (fraction_probs, high_precision_prob) = if component.class == 0 {
            encoder.write(component.integer != 0, probs.mv_class0_bit[i]);
            (&probs.mv_class0_fr[i][component.integer], probs.mv_class0_hp[i])
        } else {
            for (bit, &prob) in probs.mv_bits[i][..component.class].iter().enumerate() {
                encoder.write((component.integer >> bit) & 1 != 0, prob);
            }
            (&probs.mv_fr[i], probs.mv_hp[i])
        };
        MV_FRACTION.write(encoder, fraction_probs, component.fraction);
        if high_precision {
            encoder.write(component.high_precision != 0, high_precision_prob);
        }
    }
}

/// Counts the symbols of a vector.
pub fn count(counts: &mut Counts, vector: Mv, reference: Mv) {
    let difference = difference(vector, reference);
    counts.mv_joint[joint(difference)] += 1;
    for (i, &value) in difference.iter().enumerate().filter(|(_, &value)| value != 0) {
        let component = Component::new(value);
        counts.mv_sign[i][usize::from(component.negative)] += 1;
        counts.mv_class[i][component.class] += 1;
        if component.class == 0 {
            counts.mv_class0_bit[i][component.integer] += 1;
            counts.mv_class0_fr[i][component.integer][component.fraction] += 1;
            counts.mv_class0_hp[i][component.high_precision] += 1;
        } else {
            for (bit, counts) in counts.mv_bits[i][..component.class].iter_mut().enumerate() {
                counts[(component.integer >> bit) & 1] += 1;
            }
            counts.mv_fr[i][component.fraction] += 1;
            counts.mv_hp[i][component.high_precision] += 1;
        }
    }
}

fn update_prob(encoder: &mut BoolEncoder, prob: &mut u8, counts: [u32; 2]) {
    let new = binary_prob(counts) | 1;
    let cost = |prob, update| cost_branch(counts, prob).wrapping_add(cost_bit(DIFF_UPDATE_PROB, update));
    let update = cost(*prob, false) > cost(new, true).wrapping_add(7 << PROB_COST_SHIFT);
    encoder.write(update, DIFF_UPDATE_PROB);
    if update {
        *prob = new;
        encoder.write_literal(u32::from(new >> 1), 7);
    }
}

fn update_tree<const NODES: usize>(encoder: &mut BoolEncoder, tree: &[i8], probs: &mut [u8; NODES], counts: &[u32]) {
    for (prob, counts) in probs.iter_mut().zip(branch_counts::<NODES>(tree, counts)) {
        update_prob(encoder, prob, counts);
    }
}

/// Writes the changes of the probabilities.
pub fn write_probs(encoder: &mut BoolEncoder, probs: &mut FrameContext, counts: &Counts, high_precision: bool) {
    update_tree(encoder, &MV_JOINT_TREE, &mut probs.mv_joint, &counts.mv_joint);
    for i in 0..2 {
        update_prob(encoder, &mut probs.mv_sign[i], counts.mv_sign[i]);
        update_tree(encoder, &MV_CLASS_TREE, &mut probs.mv_class[i], &counts.mv_class[i]);
        update_prob(encoder, &mut probs.mv_class0_bit[i], counts.mv_class0_bit[i]);
        for (prob, &counts) in probs.mv_bits[i].iter_mut().zip(&counts.mv_bits[i]) {
            update_prob(encoder, prob, counts);
        }
    }
    for i in 0..2 {
        for (probs, counts) in probs.mv_class0_fr[i].iter_mut().zip(&counts.mv_class0_fr[i]) {
            update_tree(encoder, &MV_FR_TREE, probs, counts);
        }
        update_tree(encoder, &MV_FR_TREE, &mut probs.mv_fr[i], &counts.mv_fr[i]);
    }
    if high_precision {
        for i in 0..2 {
            update_prob(encoder, &mut probs.mv_class0_hp[i], counts.mv_class0_hp[i]);
            update_prob(encoder, &mut probs.mv_hp[i], counts.mv_hp[i]);
        }
    }
}

/// Prices of the differences between a vector and its reference.
#[derive(Clone, Debug)]
pub struct VectorCosts {
    pub joint: [i32; 4],
    /// Costs of the rows and of the columns, from `-MAX` to `MAX`.
    components: [Vec<i32>; 2],
}

impl VectorCosts {
    /// Everything is free until the encoder fills the tables. Fails if there is not enough memory.
    pub fn new() -> Result<Self, TryReserveError> {
        let component = || try_filled(0, 2 * MAX as usize + 1);
        Ok(VectorCosts {
            joint: [0; 4],
            components: [component()?, component()?],
        })
    }

    /// The prices for these probabilities.
    pub fn fill(&mut self, probs: &FrameContext, high_precision: bool) {
        for (i, costs) in self.components.iter_mut().enumerate() {
            let classes: [i32; 11] = tree_costs(&MV_CLASS_TREE, &probs.mv_class[i]);
            let small_fractions = probs.mv_class0_fr[i].map(|probs| tree_costs::<4>(&MV_FR_TREE, &probs));
            let fractions: [i32; 4] = tree_costs(&MV_FR_TREE, &probs.mv_fr[i]);
            // Indexed by magnitude, without the sign.
            let cost = |value: i32| {
                let component = Component::new(value);
                let mut cost = classes[component.class];
                let high_precision_prob = if component.class == 0 {
                    cost += cost_bit(probs.mv_class0_bit[i], component.integer != 0) as i32;
                    cost += small_fractions[component.integer][component.fraction];
                    probs.mv_class0_hp[i]
                } else {
                    for (bit, &prob) in probs.mv_bits[i][..component.class].iter().enumerate() {
                        cost += cost_bit(prob, (component.integer >> bit) & 1 != 0) as i32;
                    }
                    cost += fractions[component.fraction];
                    probs.mv_hp[i]
                };
                if high_precision {
                    cost += cost_bit(high_precision_prob, component.high_precision != 0) as i32;
                }
                cost
            };
            for value in 1..=MAX {
                let cost = cost(value);
                costs[(MAX + value) as usize] = cost + cost_zero(probs.mv_sign[i]) as i32;
                costs[(MAX - value) as usize] = cost + cost_one(probs.mv_sign[i]) as i32;
            }
        }
        self.joint = tree_costs(&MV_JOINT_TREE, &probs.mv_joint);
    }

    /// The prices that the search on whole samples uses. They only grow with the logarithm of the difference.
    ///
    /// Fails if there is not enough memory.
    pub fn for_search() -> Result<Self, TryReserveError> {
        let ln_2 = f64::from(std::f32::consts::LN_2);
        let mut costs = Self::new()?;
        costs.joint = [600, 300, 300, 300];
        for value in 1..=MAX {
            let log2 = f64::from(8 * value).ln() / ln_2;
            let cost = (256.0 * (2.0 * (log2 + 0.6))) as i32;
            for component in &mut costs.components {
                component[(MAX + value) as usize] = cost;
                component[(MAX - value) as usize] = cost;
            }
        }
        Ok(costs)
    }

    pub fn is_filled(&self) -> bool {
        self.components[0][0] != 0
    }

    /// Prices of a component at `value - distance`, `value` and `value + distance`.
    #[inline(always)]
    pub fn around(&self, component: usize, value: i32, distance: i32) -> [i32; 3] {
        let costs = &self.components[component];
        [value - distance, value, value + distance].map(|value| costs[(MAX + value) as usize])
    }

    /// Price of a difference, in the units of [`PROB_COST_SHIFT`].
    #[inline]
    pub fn cost(&self, row: i32, column: i32) -> i32 {
        self.joint[joint([row, column])]
            + self.components[0][(MAX + row) as usize]
            + self.components[1][(MAX + column) as usize]
    }

    #[inline]
    pub fn cost_between(&self, vector: Mv, reference: Mv) -> i32 {
        let [row, column] = difference(vector, reference);
        self.cost(row, column)
    }
}
