//! Which references a block uses: section 5.11.25 of the specification.

use super::tile::Neighbours;
use super::{Block, BlockInfo, Coder, TileCoder};
use crate::header::Segmentation;
use crate::types::{
    RefFrame, ALTREF2_FRAME, ALTREF_FRAME, BWDREF_FRAME, GOLDEN_FRAME, INTRA_FRAME, LAST2_FRAME, LAST3_FRAME,
    LAST_FRAME, NO_REF,
};

/// `check_backward()`
fn is_second_group(reference: RefFrame) -> bool {
    reference >= BWDREF_FRAME
}

/// How many times the blocks around use each reference.
struct RefCounts([u8; 8]);

impl RefCounts {
    fn new(around: &Neighbours) -> Self {
        let mut counts = [0; 8];
        for block in [&around.above, &around.left].into_iter().flatten() {
            for reference in block.refs {
                if reference > INTRA_FRAME {
                    counts[reference as usize] += 1;
                }
            }
        }
        Self(counts)
    }

    /// Context of a choice between two groups of references: `ref_count_ctx()`.
    fn context(&self, first: &[RefFrame], second: &[RefFrame]) -> usize {
        let count = |group: &[RefFrame]| -> u8 { group.iter().map(|reference| self.0[*reference as usize]).sum() };
        match count(first).cmp(&count(second)) {
            std::cmp::Ordering::Less => 0,
            std::cmp::Ordering::Equal => 1,
            std::cmp::Ordering::Greater => 2,
        }
    }
}

/// Context of `comp_mode`.
fn compound_context(around: &Neighbours) -> usize {
    let is_backward_or_intra = |block: &BlockInfo| is_second_group(block.refs[0]) || block.refs[0] <= INTRA_FRAME;
    match (&around.above, &around.left) {
        (Some(above), Some(left)) => match (above.is_compound(), left.is_compound()) {
            (false, false) => usize::from(is_second_group(above.refs[0]) != is_second_group(left.refs[0])),
            (false, true) => 2 + usize::from(is_backward_or_intra(above)),
            (true, false) => 2 + usize::from(is_backward_or_intra(left)),
            (true, true) => 4,
        },
        (Some(only), None) | (None, Some(only)) => {
            if only.is_compound() {
                3
            } else {
                usize::from(is_second_group(only.refs[0]))
            }
        }
        (None, None) => 1,
    }
}

/// Context of `comp_ref_type`.
fn same_group_context(around: &Neighbours) -> usize {
    let is_same_group = |a: RefFrame, b: RefFrame| is_second_group(a) == is_second_group(b);
    let is_intra = |block: &BlockInfo| block.refs[0] <= INTRA_FRAME;
    // Whether a block with two references has both in the same group.
    let has_one_group = |block: &BlockInfo| block.is_compound() && is_same_group(block.refs[0], block.refs[1]);

    match (&around.above, &around.left) {
        (Some(above), Some(left)) if !is_intra(above) && !is_intra(left) => {
            let same = usize::from(is_same_group(above.refs[0], left.refs[0]));
            match (above.is_compound(), left.is_compound()) {
                (false, false) => 1 + 2 * same,
                (false, true) if !has_one_group(left) => 1,
                (true, false) if !has_one_group(above) => 1,
                (false, true) | (true, false) => 3 + same,
                (true, true) => match (has_one_group(above), has_one_group(left)) {
                    (false, false) => 0,
                    (true, true) => 3 + usize::from((above.refs[0] == BWDREF_FRAME) == (left.refs[0] == BWDREF_FRAME)),
                    _ => 2,
                },
            }
        }
        (Some(above), Some(left)) => {
            if above.is_compound() {
                1 + 2 * usize::from(has_one_group(above))
            } else if left.is_compound() {
                1 + 2 * usize::from(has_one_group(left))
            } else {
                2
            }
        }
        (Some(only), None) | (None, Some(only)) if only.is_compound() => 4 * usize::from(has_one_group(only)),
        _ => 2,
    }
}

impl<C: Coder> TileCoder<'_, C> {
    /// `read_ref_frames()`
    pub(super) fn code_references(&mut self, block: &mut Block, around: &Neighbours) {
        let header = self.frame.header;
        let feature = |feature: usize| header.segmentation.feature(block.info.segment, feature);
        let size = block.info.size;
        if let Some(refs) = header.skip_mode_refs.filter(|_| block.info.skip_mode) {
            block.info.refs = refs.map(|index| index as RefFrame + LAST_FRAME);
            return;
        }
        if let Some(reference) = feature(Segmentation::REFERENCE) {
            block.info.refs = [reference as RefFrame, NO_REF];
            return;
        }
        if feature(Segmentation::SKIP).is_some() || feature(Segmentation::GLOBAL_MV).is_some() {
            block.info.refs = [LAST_FRAME, NO_REF];
            return;
        }

        let given = block.info.refs;
        let can_be_compound = header.has_compound_references && size.width4().min(size.height4()) >= 2;
        let is_compound = can_be_compound
            && self.coder.flag(
                &mut self.cdfs.modes.is_compound[compound_context(around)],
                given[1] > INTRA_FRAME,
            );
        let counts = RefCounts::new(around);
        block.info.refs = if !is_compound {
            [self.code_single_reference(&counts, given[0]), NO_REF]
        } else {
            let has_two_groups = is_second_group(given[0]) != is_second_group(given[1]);
            let cdf = &mut self.cdfs.modes.comp_ref_type[same_group_context(around)];
            if self.coder.flag(cdf, has_two_groups) {
                self.code_two_groups(&counts, given)
            } else {
                self.code_one_group(&counts, given)
            }
        };
    }

    fn code_single_reference(&mut self, counts: &RefCounts, given: RefFrame) -> RefFrame {
        let cdfs = &mut self.cdfs.modes.single_ref;
        let mut flag = |bit: usize, first: &[RefFrame], second: &[RefFrame], value: bool| {
            self.coder.flag(&mut cdfs[counts.context(first, second)][bit], value)
        };
        const FIRST: [RefFrame; 4] = [LAST_FRAME, LAST2_FRAME, LAST3_FRAME, GOLDEN_FRAME];
        const SECOND: [RefFrame; 3] = [BWDREF_FRAME, ALTREF2_FRAME, ALTREF_FRAME];
        if flag(0, &FIRST, &SECOND, is_second_group(given)) {
            if flag(1, &SECOND[..2], &SECOND[2..], given == ALTREF_FRAME) {
                ALTREF_FRAME
            } else if flag(5, &SECOND[..1], &SECOND[1..2], given == ALTREF2_FRAME) {
                ALTREF2_FRAME
            } else {
                BWDREF_FRAME
            }
        } else if flag(2, &FIRST[..2], &FIRST[2..], given >= LAST3_FRAME) {
            if flag(4, &FIRST[2..3], &FIRST[3..], given == GOLDEN_FRAME) {
                GOLDEN_FRAME
            } else {
                LAST3_FRAME
            }
        } else if flag(3, &FIRST[..1], &FIRST[1..2], given == LAST2_FRAME) {
            LAST2_FRAME
        } else {
            LAST_FRAME
        }
    }

    /// Two references of the same group. Only a few pairs exist.
    fn code_one_group(&mut self, counts: &RefCounts, given: [RefFrame; 2]) -> [RefFrame; 2] {
        let cdfs = &mut self.cdfs.modes.uni_comp_ref;
        let mut flag = |bit: usize, first: &[RefFrame], second: &[RefFrame], value: bool| {
            self.coder.flag(&mut cdfs[counts.context(first, second)][bit], value)
        };
        let first = [LAST_FRAME, LAST2_FRAME, LAST3_FRAME, GOLDEN_FRAME];
        let second = [BWDREF_FRAME, ALTREF2_FRAME, ALTREF_FRAME];
        if flag(0, &first, &second, given[0] == BWDREF_FRAME) {
            [BWDREF_FRAME, ALTREF_FRAME]
        } else if !flag(1, &[LAST2_FRAME], &[LAST3_FRAME, GOLDEN_FRAME], given[1] != LAST2_FRAME) {
            [LAST_FRAME, LAST2_FRAME]
        } else if flag(2, &[LAST3_FRAME], &[GOLDEN_FRAME], given[1] == GOLDEN_FRAME) {
            [LAST_FRAME, GOLDEN_FRAME]
        } else {
            [LAST_FRAME, LAST3_FRAME]
        }
    }

    /// One reference of each group.
    fn code_two_groups(&mut self, counts: &RefCounts, given: [RefFrame; 2]) -> [RefFrame; 2] {
        let cdfs = &mut self.cdfs.modes;
        let coder = &mut self.coder;
        let mut flag = |bit: usize, first: &[RefFrame], second: &[RefFrame], value: bool| {
            coder.flag(&mut cdfs.comp_ref[counts.context(first, second)][bit], value)
        };
        let first = if flag(
            0,
            &[LAST_FRAME, LAST2_FRAME],
            &[LAST3_FRAME, GOLDEN_FRAME],
            given[0] >= LAST3_FRAME,
        ) {
            if flag(2, &[LAST3_FRAME], &[GOLDEN_FRAME], given[0] == GOLDEN_FRAME) {
                GOLDEN_FRAME
            } else {
                LAST3_FRAME
            }
        } else if flag(1, &[LAST_FRAME], &[LAST2_FRAME], given[0] == LAST2_FRAME) {
            LAST2_FRAME
        } else {
            LAST_FRAME
        };

        let mut flag = |bit: usize, first: &[RefFrame], second: &[RefFrame], value: bool| {
            coder.flag(&mut cdfs.comp_bwd_ref[counts.context(first, second)][bit], value)
        };
        let second = if flag(
            0,
            &[BWDREF_FRAME, ALTREF2_FRAME],
            &[ALTREF_FRAME],
            given[1] == ALTREF_FRAME,
        ) {
            ALTREF_FRAME
        } else if flag(1, &[BWDREF_FRAME], &[ALTREF2_FRAME], given[1] == ALTREF2_FRAME) {
            ALTREF2_FRAME
        } else {
            BWDREF_FRAME
        };
        [first, second]
    }
}
