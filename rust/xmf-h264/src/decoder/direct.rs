use std::sync::Arc;

use super::picture::{Motion, Picture, Vector};
use super::references::List;
use super::vectors::Grid;

/// First 4x4 block of each 8x8 block, in raster order.
const FIRST_BLOCKS: [usize; 4] = [0, 2, 8, 10];
/// The blocks at the corners of the macroblock, one for each 8x8 block.
const CORNERS: [usize; 4] = [0, 3, 12, 15];

/// What the direct predictions of a slice need: the first picture of the second list, and what it refers to.
#[derive(Debug)]
pub struct Direct {
    colocated: Arc<Picture>,
    is_long_term: bool,
    /// Whether all the blocks of an 8x8 block have the same motion.
    is_by_8x8: bool,
    /// For temporal predictions, what is known of each reference picture of `colocated`, by slot.
    temporal: Option<Vec<Option<Scaled>>>,
}

/// How a vector to a reference picture is divided between the two lists.
#[derive(Debug, Clone, Copy)]
struct Scaled {
    /// Index of the picture in the first list.
    reference: i8,
    /// 256 times the part of the first list, or `None` for a long-term reference.
    factor: Option<i32>,
}

/// `DistScaleFactor`: 256 times the distance from `first` to `current`, divided by the one from `first` to `second`.
///
/// `None` if `first` and `second` have the same order.
pub fn distance_factor(current: i32, first: i32, second: i32) -> Option<i32> {
    let distance = |to: i32| to.wrapping_sub(first).clamp(-128, 127);
    let (part, whole) = (distance(current), distance(second));
    if whole == 0 {
        return None;
    }
    let inverse = (16384 + (whole / 2).abs()) / whole;
    Some(((part * inverse + 32) >> 6).clamp(-1024, 1023))
}

impl Direct {
    /// Returns `None` if the first picture of the second list is missing.
    pub fn new(lists: &[List; 2], order: i32, is_spatial: bool, is_by_8x8: bool) -> Option<Self> {
        let colocated = lists[1].first()?.as_ref()?;
        let scaled = |id: u32| {
            let is_picture =
                |entry: &_| matches!(entry, Some(super::references::ListEntry { picture, .. }) if picture.id == id);
            let reference = lists[0].iter().position(is_picture)?;
            let entry = lists[0][reference].as_ref()?;
            Some(Scaled {
                reference: reference as i8,
                factor: if entry.is_long_term {
                    None
                } else {
                    distance_factor(order, entry.picture.order, colocated.picture.order)
                },
            })
        };
        Some(Self {
            colocated: Arc::clone(&colocated.picture),
            is_long_term: colocated.is_long_term,
            is_by_8x8,
            temporal: (!is_spatial).then(|| colocated.picture.slot_ids.iter().map(|&id| scaled(id)).collect()),
        })
    }

    /// Predicts the motion of a macroblock. The slots are not set.
    ///
    /// Returns `None` if a reference is missing.
    pub fn predict(&self, address: usize, grids: &[Grid; 2]) -> Option<[Motion; 2]> {
        let colocated = self
            .colocated
            .motion_of(address)
            .map(|motion| motion.unwrap_or(&Motion::NONE));
        match &self.temporal {
            Some(temporal) => self.predict_temporal(colocated, temporal),
            None => Some(self.predict_spatial(colocated, grids)),
        }
    }

    /// Calls a function with each 8x8 block, a 4x4 block in it, and the block with its motion in the other picture.
    fn for_each_block(&self, mut function: impl FnMut(usize, usize, usize)) {
        for (quarter, first) in FIRST_BLOCKS.into_iter().enumerate() {
            for block in [first, first + 1, first + 4, first + 5] {
                function(quarter, block, if self.is_by_8x8 { CORNERS[quarter] } else { block });
            }
        }
    }

    fn predict_spatial(&self, colocated: [&Motion; 2], grids: &[Grid; 2]) -> [Motion; 2] {
        let mut references = [0, 1].map(|list| grids[list].lowest_reference());
        let mut vectors: [Vector; 2] = [[0; 2]; 2];
        if references == [-1; 2] {
            references = [0; 2];
        } else {
            for (list, &reference) in references.iter().enumerate() {
                if reference >= 0 {
                    vectors[list] = grids[list].predict([0, 0], 4, reference);
                }
            }
        }
        let mut motion = [0, 1].map(|list| Motion {
            vectors: [vectors[list]; 16],
            references: [references[list]; 4],
            ..Motion::NONE
        });
        let can_be_still = !self.is_long_term && references.contains(&0) && vectors != [[0; 2]; 2];
        if can_be_still {
            self.for_each_block(|quarter, block, other| {
                let list = usize::from(colocated[0].references[quarter] < 0);
                let is_still = colocated[list].references[quarter] == 0
                    && colocated[list].vectors[other].iter().all(|v| (-1..=1).contains(v));
                if is_still {
                    for list in 0..2 {
                        if references[list] == 0 {
                            motion[list].vectors[block] = [0; 2];
                        }
                    }
                }
            });
        }
        motion
    }

    fn predict_temporal(&self, colocated: [&Motion; 2], temporal: &[Option<Scaled>]) -> Option<[Motion; 2]> {
        let mut motion = [Motion {
            references: [0; 4],
            ..Motion::NONE
        }; 2];
        let mut is_missing = false;
        self.for_each_block(|quarter, block, other| {
            let list = usize::from(colocated[0].slots[quarter] < 0);
            let slot = colocated[list].slots[quarter];
            if slot < 0 {
                return; // An intra macroblock: no motion, and the first references.
            }
            let Some(&Some(Scaled { reference, factor })) = temporal.get(slot as usize) else {
                is_missing = true;
                return;
            };
            motion[0].references[quarter] = reference;
            let vector = colocated[list].vectors[other];
            let first = match factor {
                Some(factor) => vector.map(|v| ((factor * i32::from(v) + 128) >> 8) as i16),
                None => vector,
            };
            motion[0].vectors[block] = first;
            motion[1].vectors[block] = [0, 1].map(|i| first[i].wrapping_sub(vector[i]));
        });
        (!is_missing).then_some(motion)
    }
}
