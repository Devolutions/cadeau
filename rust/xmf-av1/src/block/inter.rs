//! Modes and motion vectors of inter blocks: sections 5.11.7, 5.11.23 and 5.11.26 to 5.11.32 of the specification.

use super::tile::Neighbours;
use super::{Block, Coder, Compound, InterIntra, MotionMode, TileCoder};
use crate::entropy::{MvCdfs, MvComponentCdfs};
use crate::error::{DecodeError, Result};
use crate::header::{InterpFilter, MotionType, Segmentation};
use crate::predict::blend::{has_wedge, FadeMode};
use crate::types::{BlockSize, MotionVector, MvMode, ALTREF_FRAME, INTRA_FRAME, LAST_FRAME};

/// `compound_mode`
const COMPOUND_MODES: [[MvMode; 2]; 8] = [
    [MvMode::Nearest, MvMode::Nearest],
    [MvMode::Near, MvMode::Near],
    [MvMode::Nearest, MvMode::New],
    [MvMode::New, MvMode::Nearest],
    [MvMode::Near, MvMode::New],
    [MvMode::New, MvMode::Near],
    [MvMode::Global, MvMode::Global],
    [MvMode::New, MvMode::New],
];

/// `INTRABC_DELAY_SB64`: blocks of 64x64 that are not ready for the intra block copy.
const COPY_DELAY: usize = 4;

/// Which parts of a sample motion vectors can have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Precision {
    Integer,
    Quarter,
    Eighth,
}

impl<C: Coder> TileCoder<'_, C> {
    /// `inter_block_mode_info()`
    pub(super) fn code_inter_modes(&mut self, block: &mut Block, around: &Neighbours) -> Result<()> {
        self.code_references(block, around);
        // The encoder already did it to choose the mode.
        if C::IS_READER {
            self.find_mvs(block);
        }
        self.code_mv_modes(block);
        self.code_mv_index(block);
        self.code_mvs(block)?;
        self.code_inter_intra(block);
        self.code_motion_mode(block);
        self.code_compound(block, around);
        self.code_filters(block, around);
        Ok(())
    }

    /// `intra_frame_mode_info()` for a block that is a copy of another part of the frame.
    pub(super) fn code_block_copy(&mut self, block: &mut Block) -> Result<()> {
        self.find_mvs(block);
        let mut prediction = [0, 1]
            .into_iter()
            .map(|index| self.mv_stack.mvs(index)[0])
            .find(|mv| *mv != MotionVector::default())
            .unwrap_or_default();
        if prediction == MotionVector::default() {
            let side = self.frame.superblock4();
            // `INTRABC_DELAY_PIXELS` is 256.
            if block.row < self.map.rows().start + side {
                prediction.column = -((side * 4 + 256) as i16 * 8);
            } else {
                prediction.row = -((side * 4) as i16 * 8);
            }
        }
        let cdfs = &mut self.cdfs.modes.mv[1];
        let mv = code_mv(&mut self.coder, cdfs, prediction, block.info.mvs[0], Precision::Integer);
        let mv = mv.filter(|mv| self.is_copy_valid(block, *mv));
        block.info.mvs[0] = mv.ok_or(DecodeError::Corrupt("a block copies samples that do not exist"))?;
        Ok(())
    }

    /// `is_mv_valid()` for the intra block copy: the samples have to be decoded for some time.
    pub fn is_copy_valid(&self, block: &Block, mv: MotionVector) -> bool {
        if mv.row % 8 != 0 || mv.column % 8 != 0 {
            return false;
        }
        let size = block.info.size;
        let (width, height) = (size.width(), size.height());
        let colour = &self.frame.sequence.colour;
        // Small blocks also copy the chroma samples of the block before.
        let more_columns = if block.has_chroma && width < 8 && colour.subsampling_x {
            4
        } else {
            0
        };
        let more_rows = if block.has_chroma && height < 8 && colour.subsampling_y {
            4
        } else {
            0
        };
        let start = |position: usize, delta: i16| (position * 4).checked_add_signed(isize::from(delta / 8));
        let (Some(top), Some(left)) = (start(block.row, mv.row), start(block.column, mv.column)) else {
            return false;
        };
        let (bottom, right) = (top + height, left + width);
        let (rows, columns) = (self.map.rows(), self.map.columns());
        if top < rows.start * 4 + more_rows
            || left < columns.start * 4 + more_columns
            || bottom > rows.end * 4
            || right > columns.end * 4
        {
            return false;
        }

        let side = self.frame.superblock4() * 4;
        let (own_row, own_column) = (block.row * 4 / side, block.column * 4 / 64);
        let (row, column) = ((bottom - 1) / side, (right - 1) / 64);
        let columns_64 = (columns.len() - 1) / 16 + 1;
        if row * columns_64 + column + COPY_DELAY >= own_row * columns_64 + own_column || row > own_row {
            return false;
        }
        // The rows of superblocks can be decoded at the same time, each one a little after the one above.
        let gradient = 1 + COPY_DELAY + usize::from(self.frame.sequence.has_128x128_superblocks);
        column + COPY_DELAY < own_column + gradient * (own_row - row)
    }

    fn code_mv_modes(&mut self, block: &mut Block) {
        let segmentation = &self.frame.header.segmentation;
        let has_feature = |feature: usize| segmentation.feature(block.info.segment, feature).is_some();
        let given = block.info.mv_modes;
        let (new_context, ref_context) = (self.mv_stack.new_mv_context, self.mv_stack.ref_mv_context);
        let cdfs = &mut self.cdfs.modes;
        let coder = &mut self.coder;
        block.info.mv_modes = if block.info.skip_mode {
            [MvMode::Nearest; 2]
        } else if has_feature(Segmentation::SKIP) || has_feature(Segmentation::GLOBAL_MV) {
            [MvMode::Global; 2]
        } else if block.info.is_compound() {
            /// `Compound_Mode_Ctx_Map`
            const CONTEXTS: [[u8; 5]; 3] = [[0, 1, 1, 1, 1], [1, 2, 3, 4, 4], [4, 4, 5, 6, 7]];
            let context = usize::from(CONTEXTS[ref_context >> 1][new_context.min(4)]);
            coder.choice(&mut cdfs.compound_mode[context], &COMPOUND_MODES, given)
        } else {
            let given = given[0];
            let zero_context = self.mv_stack.zero_mv_context;
            let mode = if !coder.flag(&mut cdfs.new_mv[new_context], given != MvMode::New) {
                MvMode::New
            } else if !coder.flag(&mut cdfs.zero_mv[zero_context], given != MvMode::Global) {
                MvMode::Global
            } else if !coder.flag(&mut cdfs.ref_mv[ref_context], given != MvMode::Nearest) {
                MvMode::Nearest
            } else {
                MvMode::Near
            };
            [mode; 2]
        };
    }

    /// `drl_mode`: which candidate the block uses.
    fn code_mv_index(&mut self, block: &mut Block) {
        let given = block.mv_index;
        let modes = block.info.mv_modes;
        let first = if modes == [MvMode::New; 2] {
            0
        } else if modes.contains(&MvMode::Near) {
            1
        } else {
            block.mv_index = 0;
            return;
        };
        block.mv_index = first;
        for index in first..first + 2 {
            if self.mv_stack.count > index + 1 {
                let cdf = &mut self.cdfs.modes.drl_mode[self.mv_stack.drl_context(index)];
                if !self.coder.flag(cdf, given > index) {
                    block.mv_index = index;
                    break;
                }
                block.mv_index = index + 1;
            }
        }
    }

    /// Returns what the motion vector of a mode is, or what [`MvMode::New`] adds something to.
    pub fn predicted_mv(&self, block: &Block, list: usize) -> MotionVector {
        let mode = block.info.mv_modes[list];
        let index = match mode {
            MvMode::Global => return self.mv_stack.global[list],
            MvMode::Nearest => 0,
            MvMode::New if self.mv_stack.count <= 1 => 0,
            MvMode::Near | MvMode::New => block.mv_index,
        };
        self.mv_stack.mvs(index)[list]
    }

    /// `assign_mv()`
    fn code_mvs(&mut self, block: &mut Block) -> Result<()> {
        let header = self.frame.header;
        let precision = if header.has_integer_mvs {
            Precision::Integer
        } else if header.has_high_precision_mvs {
            Precision::Eighth
        } else {
            Precision::Quarter
        };
        for list in 0..=usize::from(block.info.is_compound()) {
            let prediction = self.predicted_mv(block, list);
            block.info.mvs[list] = if block.info.mv_modes[list] == MvMode::New {
                let cdfs = &mut self.cdfs.modes.mv[0];
                let mv = code_mv(&mut self.coder, cdfs, prediction, block.info.mvs[list], precision);
                mv.ok_or(DecodeError::Corrupt("a motion vector is too long"))?
            } else {
                prediction
            };
        }
        Ok(())
    }

    /// `read_interintra_mode()`
    fn code_inter_intra(&mut self, block: &mut Block) {
        const MODES: [FadeMode; 4] = [FadeMode::Dc, FadeMode::Vertical, FadeMode::Horizontal, FadeMode::Smooth];
        let size = block.info.size;
        let given = block.inter_intra.take();
        let is_allowed = !block.info.skip_mode
            && self.frame.sequence.enable_inter_intra
            && !block.info.is_compound()
            && (BlockSize::B8x8..=BlockSize::B32x32).contains(&size);
        if !is_allowed {
            return;
        }
        let context = size.group() - 1;
        let cdfs = &mut self.cdfs.modes;
        let coder = &mut self.coder;
        if coder.flag(&mut cdfs.inter_intra[context], given.is_some()) {
            let mode = given.map_or(FadeMode::Dc, |given| given.mode);
            let wedge = given.and_then(|given| given.wedge);
            let mode = coder.choice(&mut cdfs.inter_intra_mode[context], &MODES, mode);
            let has_wedge = coder.flag(&mut cdfs.wedge_inter_intra[size.index()], wedge.is_some());
            let wedge = has_wedge.then(|| {
                let index = usize::from(wedge.unwrap_or(0));
                coder.symbol(&mut cdfs.wedge_index[size.index()], 16, index) as u8
            });
            block.inter_intra = Some(InterIntra { mode, wedge });
            block.info.refs[1] = INTRA_FRAME;
        }
    }

    /// `read_motion_mode()`
    fn code_motion_mode(&mut self, block: &mut Block) {
        let given = block.motion_mode;
        block.motion_mode = MotionMode::Simple;
        let header = self.frame.header;
        let size = block.info.size;
        if block.info.skip_mode
            || !header.has_switchable_motion_modes
            || size.width().min(size.height()) < 8
            || block.info.refs[1] >= INTRA_FRAME
        {
            return;
        }
        let reference = (block.info.refs[0] - LAST_FRAME) as usize;
        let has_warp = header.global_motion[reference].kind > MotionType::Translation;
        if !header.has_integer_mvs && block.info.has_global_mv() && has_warp {
            return;
        }
        if !self.has_inter_around(block) {
            return;
        }
        block.warp_samples = self.find_warp_samples(block);
        let cdfs = &mut self.cdfs.modes;
        block.motion_mode = if header.has_integer_mvs
            || block.warp_samples.as_slice().is_empty()
            || !header.allows_warped_motion
            || self.frame.is_scaled[reference]
        {
            let is_overlapped = given == MotionMode::Overlapped;
            if self.coder.flag(&mut cdfs.use_obmc[size.index()], is_overlapped) {
                MotionMode::Overlapped
            } else {
                MotionMode::Simple
            }
        } else {
            const MODES: [MotionMode; 3] = [MotionMode::Simple, MotionMode::Overlapped, MotionMode::LocalWarp];
            self.coder.choice(&mut cdfs.motion_mode[size.index()], &MODES, given)
        };
    }

    /// `read_compound_type()`
    fn code_compound(&mut self, block: &mut Block, around: &Neighbours) {
        let given = block.compound;
        block.info.comp_group_idx = false;
        block.info.compound_idx = true;
        block.compound = Compound::Average;
        if block.info.skip_mode || !block.info.is_compound() {
            return;
        }
        let sequence = self.frame.sequence;
        let size = block.info.size;
        let cdfs = &mut self.cdfs.modes;
        let coder = &mut self.coder;
        // What a block around adds to a context: a property if it is compound, or else a number for the farthest
        // reference.
        let around = |of_farthest: usize, has: fn(&super::BlockInfo) -> bool| -> usize {
            let blocks = [&around.above, &around.left].into_iter().flatten();
            let values = blocks.map(|block| {
                if block.is_compound() {
                    usize::from(has(block))
                } else if block.refs[0] == ALTREF_FRAME {
                    of_farthest
                } else {
                    0
                }
            });
            values.sum()
        };

        if sequence.enable_masked_compound {
            let context = around(3, |block| block.comp_group_idx).min(5);
            let has_mask = matches!(given, Compound::Wedge { .. } | Compound::Difference { .. });
            block.info.comp_group_idx = coder.flag(&mut cdfs.comp_group_idx[context], has_mask);
        }
        if !block.info.comp_group_idx {
            if sequence.enable_distance_weights {
                let [first, second] = block.info.refs.map(|reference| self.frame.distance(reference).abs());
                let context = if first == second { 3 } else { 0 } + around(1, |block| block.compound_idx);
                let is_average = given != Compound::Distance;
                block.info.compound_idx = coder.flag(&mut cdfs.compound_idx[context], is_average);
                if !block.info.compound_idx {
                    block.compound = Compound::Distance;
                }
            }
            return;
        }
        let is_difference = !has_wedge(size) || {
            let is_difference = matches!(given, Compound::Difference { .. });
            coder.flag(&mut cdfs.compound_type[size.index()], is_difference)
        };
        let (given_index, given_inverse) = match given {
            Compound::Wedge { index, is_inverse } => (index, is_inverse),
            Compound::Difference { is_inverse } => (0, is_inverse),
            _ => (0, false),
        };
        block.compound = if is_difference {
            Compound::Difference {
                is_inverse: coder.bit(given_inverse),
            }
        } else {
            Compound::Wedge {
                index: coder.symbol(&mut cdfs.wedge_index[size.index()], 16, given_index.into()) as u8,
                is_inverse: coder.bit(given_inverse),
            }
        };
    }

    /// `interp_filter`
    fn code_filters(&mut self, block: &mut Block, around: &Neighbours) {
        if let Some(filter) = self.frame.header.filter {
            block.info.filters = [filter; 2];
            return;
        }
        let given = block.info.filters;
        let is_needed = self.needs_filter(block);
        let has_two = self.frame.sequence.enable_dual_filter;
        for direction in 0..if has_two { 2 } else { 1 } {
            if !is_needed {
                block.info.filters[direction] = InterpFilter::Regular;
                continue;
            }
            const NONE: usize = 3;
            let filter_of = |other: &Option<super::BlockInfo>| {
                let other = other.as_ref().filter(|other| other.refs.contains(&block.info.refs[0]));
                other.map_or(NONE, |other| other.filters[direction] as usize)
            };
            let (left, above) = (filter_of(&around.left), filter_of(&around.above));
            let context = if left == above || above == NONE {
                left
            } else if left == NONE {
                above
            } else {
                NONE
            };
            let context = context + 4 * usize::from(block.info.is_compound()) + 8 * direction;
            let cdf = &mut self.cdfs.modes.interp_filter[context];
            block.info.filters[direction] = self.coder.choice(cdf, &InterpFilter::ALL[..3], given[direction]);
        }
        if !has_two {
            block.info.filters[1] = block.info.filters[0];
        }
    }

    /// `needs_interp_filter()`
    fn needs_filter(&self, block: &Block) -> bool {
        let size = block.info.size;
        if block.info.skip_mode || block.motion_mode == MotionMode::LocalWarp {
            return false;
        }
        if size.width().min(size.height()) < 8 || !block.info.has_global_mv() {
            return true;
        }
        let refs = block.info.refs.iter().filter(|reference| **reference > INTRA_FRAME);
        refs.map(|reference| &self.frame.header.global_motion[(reference - LAST_FRAME) as usize])
            .any(|motion| motion.kind == MotionType::Translation)
    }
}

/// `read_mv()`. Returns `None` when the motion vector is too long.
fn code_mv<C: Coder>(
    coder: &mut C,
    cdfs: &mut MvCdfs,
    prediction: MotionVector,
    mv: MotionVector,
    precision: Precision,
) -> Option<MotionVector> {
    const LIMIT: i32 = 1 << 14;
    let given = [
        i32::from(mv.row) - i32::from(prediction.row),
        i32::from(mv.column) - i32::from(prediction.column),
    ];
    let joint = 2 * usize::from(given[0] != 0) + usize::from(given[1] != 0);
    let joint = coder.symbol(&mut cdfs.joint, 4, joint);
    let mut code = |index: usize, start: i16| {
        let cdfs = &mut cdfs.components[index];
        let is_changed = joint >> (1 - index) & 1 == 1;
        let difference = if is_changed {
            code_mv_component(coder, cdfs, given[index], precision)
        } else {
            0
        };
        let value = i32::from(start) + difference;
        (value.abs() < LIMIT).then_some(value as i16)
    };
    let row = code(0, prediction.row);
    let column = code(1, prediction.column);
    Some(MotionVector {
        row: row?,
        column: column?,
    })
}

/// `read_mv_component()`. The value is not 0.
fn code_mv_component<C: Coder>(coder: &mut C, cdfs: &mut MvComponentCdfs, given: i32, precision: Precision) -> i32 {
    let is_negative = coder.flag(&mut cdfs.sign, given < 0);
    // Each class has twice as many values as the one before, except the first two.
    let size = given.unsigned_abs().wrapping_sub(1);
    let class = if C::IS_READER || size < 16 {
        0
    } else {
        size.ilog2() as usize - 3
    };
    let class = coder.symbol(&mut cdfs.class, 11, class);
    let start = if class == 0 { 0 } else { 8 << class };
    let offset = size.wrapping_sub(start);

    // Whole samples, then quarters, then eighths.
    let (whole, fraction_cdf, high_cdf);
    if class == 0 {
        whole = u32::from(coder.flag(&mut cdfs.class0_bit, offset >> 3 & 1 == 1));
        fraction_cdf = &mut cdfs.class0_fraction[whole as usize];
        high_cdf = &mut cdfs.class0_high_precision;
    } else {
        whole = (0..class).fold(0, |whole, bit| {
            whole | u32::from(coder.flag(&mut cdfs.bits[bit], offset >> (3 + bit) & 1 == 1)) << bit
        });
        fraction_cdf = &mut cdfs.fraction;
        high_cdf = &mut cdfs.high_precision;
    }
    let mut fraction = 3;
    if precision != Precision::Integer {
        fraction = coder.symbol(fraction_cdf, 4, (offset >> 1 & 3) as usize) as u32;
    }
    let mut high = true;
    if precision == Precision::Eighth {
        high = coder.flag(high_cdf, offset & 1 == 1);
    }
    let size = (start + (whole << 3 | fraction << 1 | u32::from(high)) + 1) as i32;
    if is_negative {
        -size
    } else {
        size
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entropy::{Cdfs, RangeDecoder, RangeEncoder};

    #[test]
    fn motion_vectors_are_read_as_written() {
        for (precision, step) in [(Precision::Eighth, 1), (Precision::Quarter, 2), (Precision::Integer, 8)] {
            let prediction = MotionVector { row: -8, column: 16 };
            let rows = [0, 1, -1, 2, 15, 16, 17, -200, 1000].map(|row| row * step - 8);
            let mvs = rows.map(|row| MotionVector {
                row,
                column: 16 - row * 2 / 16 * 16,
            });
            let mut cdfs = Cdfs::new(0);
            let mut encoder = RangeEncoder::new(true);
            for mv in mvs {
                let coded = code_mv(&mut encoder, &mut cdfs.modes.mv[0], prediction, mv, precision);
                assert_eq!(coded, Some(mv));
            }
            let data = encoder.finish();
            let mut cdfs = Cdfs::new(0);
            let mut decoder = RangeDecoder::new(&data, true);
            for mv in mvs {
                let none = MotionVector::default();
                let coded = code_mv(&mut decoder, &mut cdfs.modes.mv[0], prediction, none, precision);
                assert_eq!(coded, Some(mv));
            }
        }
    }
}
