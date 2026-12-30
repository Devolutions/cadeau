//! Modes of the blocks: sections 5.11.5 to 5.11.13, 5.11.18 to 5.11.22 and 5.11.42 to 5.11.45 of the specification.

use super::tile::Neighbours;
use super::{Block, Coder, TileCoder};
use crate::entropy::Cdf;
use crate::error::{DecodeError, Result};
use crate::header::{InterpFilter, Segmentation};
use crate::types::{BlockSize, FilterIntraMode, IntraMode, MvMode, INTRA_FRAME, NO_REF};

/// `DELTA_Q_SMALL` and `DELTA_LF_SMALL`: larger changes are coded in another way.
const LARGE_DELTA: usize = 3;
const MAX_FILTER_LEVEL: i32 = 63;
const MAX_ANGLE_DELTA: i8 = 3;

impl<C: Coder> TileCoder<'_, C> {
    /// Codes everything about a block except its coefficients, and adds it to the map.
    ///
    /// A reader fills the block from its position and its size.
    ///
    /// # Errors
    ///
    /// Fails when the values are not allowed.
    pub fn code_block(&mut self, block: &mut Block) -> Result<()> {
        let size = block.info.size;
        let colour = &self.frame.sequence.colour;
        let has_no_chroma = (colour.subsampling_y && size.height4() == 1 && block.row % 2 == 0)
            || (colour.subsampling_x && size.width4() == 1 && block.column % 2 == 0)
            || colour.is_monochrome;
        block.has_chroma = !has_no_chroma;

        let around = self.neighbours(block.row, block.column);
        if self.frame.header.is_intra() {
            self.code_intra_frame_modes(block, &around)?;
        } else {
            self.code_inter_frame_modes(block, &around)?;
        }
        self.code_colour_maps(block);
        self.code_tx_sizes(block);
        if block.info.skip {
            self.clear_coefs(block);
        }
        self.map.insert(block.row, block.column, block.info);
        Ok(())
    }

    /// `reset_block_context()`
    fn clear_coefs(&mut self, block: &Block) {
        let size = block.info.size;
        let (row, column) = self.offsets(block.row, block.column);
        self.above.clear_coefs(0, column, size.width4());
        self.left.clear_coefs(0, row, size.height4());
        if block.has_chroma {
            let colour = &self.frame.sequence.colour;
            let (x, y) = (usize::from(colour.subsampling_x), usize::from(colour.subsampling_y));
            for plane in 1..3 {
                self.above.clear_coefs(plane, column >> x, (size.width4() >> x).max(1));
                self.left.clear_coefs(plane, row >> y, (size.height4() >> y).max(1));
            }
        }
    }

    /// `intra_frame_mode_info()`
    fn code_intra_frame_modes(&mut self, block: &mut Block, around: &Neighbours) -> Result<()> {
        let segmentation = &self.frame.header.segmentation;
        let skip = block.info.skip;
        block.info.skip = false;
        if segmentation.is_enabled && segmentation.is_read_first {
            self.code_segment(block)?;
        }
        block.info.skip = skip;
        self.code_skip(block, around);
        if segmentation.is_enabled && !segmentation.is_read_first {
            self.code_segment(block)?;
        }
        self.code_filter_and_quantizer(block);

        block.info.refs = [INTRA_FRAME, NO_REF];
        if self.frame.header.allows_intra_block_copy {
            let cdf = &mut self.cdfs.modes.use_intra_block_copy;
            block.copies_frame = self.coder.flag(cdf, block.copies_frame);
        }
        block.info.is_inter = block.copies_frame;
        if block.copies_frame {
            block.info.y_mode = IntraMode::Dc;
            block.info.uv_mode = IntraMode::Dc;
            block.info.mv_modes = [MvMode::Nearest; 2];
            block.info.palette_sizes = [0; 2];
            block.info.filters = [InterpFilter::Bilinear; 2];
            return self.code_block_copy(block);
        }

        // `Intra_Mode_Context`
        const CONTEXTS: [usize; IntraMode::COUNT] = [0, 1, 2, 3, 4, 4, 4, 4, 3, 0, 1, 2, 0, 0];
        let above = around.above.map_or(0, |block| CONTEXTS[block.y_mode.index()]);
        let left = around.left.map_or(0, |block| CONTEXTS[block.y_mode.index()]);
        let cdf = &mut self.cdfs.modes.intra_frame_y_mode[above][left];
        block.info.y_mode = self.coder.choice(cdf, &IntraMode::ALL[..13], block.info.y_mode);
        self.code_other_intra_modes(block, around);
        Ok(())
    }

    /// `inter_frame_mode_info()`
    fn code_inter_frame_modes(&mut self, block: &mut Block, around: &Neighbours) -> Result<()> {
        let skip = block.info.skip;
        block.info.skip = false;
        self.code_inter_segment(block, true)?;
        block.info.skip = skip;
        self.code_skip_mode(block, around);
        if block.info.skip_mode {
            block.info.skip = true;
        } else {
            self.code_skip(block, around);
        }
        if !self.frame.header.segmentation.is_read_first {
            self.code_inter_segment(block, false)?;
        }
        self.code_filter_and_quantizer(block);

        self.code_is_inter(block, around);
        if block.info.is_inter {
            block.info.y_mode = IntraMode::Dc;
            block.info.uv_mode = IntraMode::Dc;
            block.info.palette_sizes = [0; 2];
            self.code_inter_modes(block, around)
        } else {
            block.info.refs = [INTRA_FRAME, NO_REF];
            let cdf = &mut self.cdfs.modes.y_mode[block.info.size.group()];
            block.info.y_mode = self.coder.choice(cdf, &IntraMode::ALL[..13], block.info.y_mode);
            self.code_other_intra_modes(block, around);
            Ok(())
        }
    }

    /// What comes after the luma mode of an intra block.
    fn code_other_intra_modes(&mut self, block: &mut Block, around: &Neighbours) {
        let size = block.info.size;
        block.angle_deltas[0] = self.code_angle_delta(size, block.info.y_mode, block.angle_deltas[0]);
        if block.has_chroma {
            // Chroma from luma needs the luma samples of the same transform.
            let allows_cfl = if block.is_lossless {
                let colour = &self.frame.sequence.colour;
                let width = size.width() >> u32::from(colour.subsampling_x);
                let height = size.height() >> u32::from(colour.subsampling_y);
                width.max(height) <= 4
            } else {
                size.width().max(size.height()) <= 32
            };
            let modes = &IntraMode::ALL[..if allows_cfl { 14 } else { 13 }];
            let cdf = &mut self.cdfs.modes.uv_mode[usize::from(allows_cfl)][block.info.y_mode.index()];
            block.info.uv_mode = self.coder.choice(cdf, modes, block.info.uv_mode);
            if block.info.uv_mode == IntraMode::Cfl {
                self.code_cfl_alphas(block);
            }
            block.angle_deltas[1] = self.code_angle_delta(size, block.info.uv_mode, block.angle_deltas[1]);
        }

        // `MiSize >= BLOCK_8X8`: the sizes from 4x16 are later in the list, so they count too.
        let has_palette = self.frame.header.allows_screen_content_tools
            && size >= BlockSize::B8x8
            && size.width().max(size.height()) <= 64;
        if has_palette {
            self.code_palettes(block, around);
        } else {
            block.info.palette_sizes = [0; 2];
        }

        if self.frame.sequence.enable_filter_intra
            && block.info.y_mode == IntraMode::Dc
            && block.info.palette_sizes[0] == 0
            && size.width().max(size.height()) <= 32
        {
            let cdfs = &mut self.cdfs.modes;
            let is_used = self
                .coder
                .flag(&mut cdfs.use_filter_intra[size.index()], block.filter_intra.is_some());
            let mode = block.filter_intra.unwrap_or(FilterIntraMode::Dc);
            block.filter_intra = is_used.then(|| {
                self.coder
                    .choice(&mut cdfs.filter_intra_mode, FilterIntraMode::ALL, mode)
            });
        } else {
            block.filter_intra = None;
        }
    }

    /// `intra_angle_info_y()` and `intra_angle_info_uv()`
    fn code_angle_delta(&mut self, size: BlockSize, mode: IntraMode, delta: i8) -> i8 {
        if size < BlockSize::B8x8 || !mode.is_directional() {
            return 0;
        }
        let cdf = &mut self.cdfs.modes.angle_delta[mode.index() - 1];
        self.coder.symbol(cdf, 7, (delta + MAX_ANGLE_DELTA) as usize) as i8 - MAX_ANGLE_DELTA
    }

    /// `read_cfl_alphas()`
    fn code_cfl_alphas(&mut self, block: &mut Block) {
        // 0 for zero, 1 for negative and 2 for positive.
        let sign = |alpha: i8| match alpha.signum() {
            0 => 0,
            -1 => 1,
            _ => 2,
        };
        let [u, v] = block.cfl_alphas;
        let cdfs = &mut self.cdfs.modes;
        // Both cannot be 0, so this case has no number.
        let signs = self
            .coder
            .symbol(&mut cdfs.cfl_sign, 8, (sign(u) * 3 + sign(v)).max(1) - 1)
            + 1;
        let (sign_u, sign_v) = (signs / 3, signs % 3);
        let signs = [(sign_u, sign_v), (sign_v, sign_u)];
        for (alpha, (sign, other)) in block.cfl_alphas.iter_mut().zip(signs) {
            if sign == 0 {
                *alpha = 0;
                continue;
            }
            let cdf = &mut cdfs.cfl_alpha[(sign - 1) * 3 + other];
            let size = usize::from(alpha.unsigned_abs()).wrapping_sub(1);
            let size = 1 + self.coder.symbol(cdf, 16, size) as i8;
            *alpha = if sign == 1 { -size } else { size };
        }
    }

    /// `read_segment_id()`
    fn code_segment(&mut self, block: &mut Block) -> Result<()> {
        let segment_at = |row: usize, column: usize| self.map.get(row, column).map(|block| block.segment);
        let (row, column) = (block.row, block.column);
        let above = segment_at(row.wrapping_sub(1), column);
        let left = segment_at(row, column.wrapping_sub(1));
        let above_left = match (above, left) {
            (Some(_), Some(_)) => segment_at(row.wrapping_sub(1), column.wrapping_sub(1)),
            _ => None,
        };
        let prediction = match (above, left) {
            (None, None) => 0,
            (None, Some(only)) | (Some(only), None) => only,
            (Some(above), Some(left)) => {
                if above_left == Some(above) {
                    above
                } else {
                    left
                }
            }
        };
        if block.info.skip {
            block.info.segment = prediction;
        } else {
            let context = match (above_left, above, left) {
                (Some(corner), Some(above), Some(left)) if corner == above && corner == left => 2,
                (Some(corner), Some(above), Some(left)) if corner == above || corner == left || above == left => 1,
                _ => 0,
            };
            let count = self.frame.header.segmentation.last_active + 1;
            let given = if C::IS_READER {
                0
            } else {
                let is_it = |code: &u8| segment_from_code(*code, prediction, count) == i32::from(block.info.segment);
                (0..count).find(is_it).unwrap_or(0)
            };
            let cdf = &mut self.cdfs.modes.segment_id[context];
            let code = self.coder.symbol(cdf, 8, usize::from(given)) as u8;
            let segment = segment_from_code(code, prediction, count);
            if !(0..i32::from(count)).contains(&segment) {
                return Err(DecodeError::Corrupt("a block has a segment that does not exist"));
            }
            block.info.segment = segment as u8;
        }
        Ok(())
    }

    /// `inter_segment_id()`
    fn code_inter_segment(&mut self, block: &mut Block, is_first: bool) -> Result<()> {
        let segmentation = &self.frame.header.segmentation;
        if !segmentation.is_enabled {
            block.info.segment = 0;
            return Ok(());
        }
        if !segmentation.updates_map {
            block.info.segment = self.previous_segment(block);
            return Ok(());
        }
        if is_first && !segmentation.is_read_first {
            if C::IS_READER {
                block.info.segment = 0;
            }
            return Ok(());
        }

        let size = block.info.size;
        let (row, column) = self.offsets(block.row, block.column);
        let mut is_predicted = false;
        if segmentation.updates_map_from_past && (is_first || !block.info.skip) {
            let previous = self.previous_segment(block);
            let context =
                usize::from(self.above.predicts_segment[column]) + usize::from(self.left.predicts_segment[row]);
            let cdf = &mut self.cdfs.modes.is_segment_id_predicted[context];
            is_predicted = self.coder.flag(cdf, block.info.segment == previous);
            if is_predicted {
                block.info.segment = previous;
            }
        }
        if !is_predicted {
            self.code_segment(block)?;
        }
        self.above.predicts_segment[column..column + size.width4()].fill(is_predicted);
        self.left.predicts_segment[row..row + size.height4()].fill(is_predicted);
        Ok(())
    }

    /// `get_segment_id()`: the smallest segment of the block in the previous map.
    fn previous_segment(&self, block: &Block) -> u8 {
        let Some(segments) = self.frame.previous_segments else {
            return 0;
        };
        let size = block.info.size;
        let columns = block.column..self.frame.columns.min(block.column + size.width4());
        let rows = segments
            .chunks_exact(self.frame.columns)
            .skip(block.row)
            .take(size.height4());
        rows.flat_map(|row| &row[columns.clone()])
            .copied()
            .min()
            .unwrap_or(0)
            .min(7)
    }

    /// `read_skip_mode()`
    fn code_skip_mode(&mut self, block: &mut Block, around: &Neighbours) {
        let header = self.frame.header;
        let has_feature = |feature: usize| header.segmentation.feature(block.info.segment, feature).is_some();
        let size = block.info.size;
        let is_allowed = header.skip_mode_refs.is_some()
            && size.width().min(size.height()) >= 8
            && !has_feature(Segmentation::SKIP)
            && !has_feature(Segmentation::REFERENCE)
            && !has_feature(Segmentation::GLOBAL_MV);
        block.info.skip_mode = is_allowed && {
            let context = around.count(|block| block.skip_mode);
            self.coder
                .flag(&mut self.cdfs.modes.skip_mode[context], block.info.skip_mode)
        };
    }

    /// `read_skip()`
    fn code_skip(&mut self, block: &mut Block, around: &Neighbours) {
        let segmentation = &self.frame.header.segmentation;
        let is_implied =
            segmentation.is_read_first && segmentation.feature(block.info.segment, Segmentation::SKIP).is_some();
        block.info.skip = is_implied || {
            let context = around.count(|block| block.skip);
            self.coder.flag(&mut self.cdfs.modes.skip[context], block.info.skip)
        };
    }

    /// `read_is_inter()`
    fn code_is_inter(&mut self, block: &mut Block, around: &Neighbours) {
        let segmentation = &self.frame.header.segmentation;
        let segment = block.info.segment;
        block.info.is_inter = if block.info.skip_mode {
            true
        } else if let Some(reference) = segmentation.feature(segment, Segmentation::REFERENCE) {
            reference != i16::from(INTRA_FRAME)
        } else if segmentation.feature(segment, Segmentation::GLOBAL_MV).is_some() {
            true
        } else {
            let intra = around.count(|block| block.refs[0] <= INTRA_FRAME);
            let context = match (&around.above, &around.left) {
                (Some(_), Some(_)) => [0, 1, 3][intra],
                (None, None) => 0,
                _ => 2 * intra,
            };
            self.coder
                .flag(&mut self.cdfs.modes.is_inter[context], block.info.is_inter)
        };
    }

    /// Codes what only the first blocks of a superblock have: `read_cdef()`, `read_delta_qindex()` and
    /// `read_delta_lf()`.
    fn code_filter_and_quantizer(&mut self, block: &mut Block) {
        let header = self.frame.header;
        block.is_lossless = header.is_lossless[usize::from(block.info.segment)];
        let size = block.info.size;

        if let Some(cdef) = header.cdef.as_ref().filter(|_| !block.info.skip) {
            // Number of the block of 64x64 in the superblock.
            let place = if self.frame.sequence.has_128x128_superblocks {
                (block.row >> 4 & 1) * 2 + (block.column >> 4 & 1)
            } else {
                0
            };
            if self.cdef_indices[place].is_none() {
                let index = self.coder.bits(cdef.index_bits, self.cdef_choice.into()) as u8;
                for row in 0..size.height4().div_ceil(16) {
                    for column in 0..size.width4().div_ceil(16) {
                        self.cdef_indices[place + 2 * row + column] = Some(index);
                    }
                }
            }
        }

        let is_whole_superblock = size.width4() == self.frame.superblock4() && size.height4() == size.width4();
        if self.has_deltas && !(is_whole_superblock && block.info.skip) {
            self.code_deltas(block.quantizer_index);
        }
        self.has_deltas = false;
        block.quantizer_index = header.quantizer_index(block.info.segment, self.quantizer_index);
    }

    /// `quantizer_index` is the one to write.
    fn code_deltas(&mut self, quantizer_index: u8) {
        let deltas = self.frame.header.deltas;
        let cdfs = &mut self.cdfs.modes;
        if let Some(shift) = deltas.quantizer {
            let given = (i32::from(quantizer_index) - i32::from(self.quantizer_index)) >> shift;
            let delta = code_delta(&mut self.coder, &mut cdfs.delta_q, given);
            if delta != 0 {
                let index = i32::from(self.quantizer_index) + (delta << shift);
                self.quantizer_index = index.clamp(1, 255) as u8;
            }
        }
        if let Some(shift) = deltas.loop_filter {
            let is_monochrome = self.frame.sequence.colour.is_monochrome;
            let count = match deltas.has_multiple_levels {
                false => 1,
                true if is_monochrome => 2,
                true => 4,
            };
            for (index, level) in self.level_deltas[..count].iter_mut().enumerate() {
                let cdf = if deltas.has_multiple_levels {
                    &mut cdfs.delta_lf_multi[index]
                } else {
                    &mut cdfs.delta_lf
                };
                let delta = code_delta(&mut self.coder, cdf, 0);
                let changed = i32::from(*level) + (delta << shift);
                *level = changed.clamp(-MAX_FILTER_LEVEL, MAX_FILTER_LEVEL) as i8;
            }
        }
    }
}

/// `neg_deinterleave()`: small codes are for the segments near the prediction. `count` is the number of segments.
fn segment_from_code(code: u8, prediction: u8, count: u8) -> i32 {
    let (code, prediction, count) = (i32::from(code), i32::from(prediction), i32::from(count));
    let near = if code & 1 == 1 {
        prediction + ((code + 1) >> 1)
    } else {
        prediction - (code >> 1)
    };
    if prediction == 0 {
        code
    } else if prediction >= count - 1 {
        count - code - 1
    } else if 2 * prediction < count {
        if code <= 2 * prediction {
            near
        } else {
            code
        }
    } else if code <= 2 * (count - prediction - 1) {
        near
    } else {
        count - (code + 1)
    }
}

/// `delta_q_abs` or `delta_lf_abs`, and what comes after it.
fn code_delta<C: Coder>(coder: &mut C, cdf: &mut Cdf<4>, given: i32) -> i32 {
    let size = given.unsigned_abs();
    let mut coded = coder.symbol(cdf, 4, (size as usize).min(LARGE_DELTA)) as u32;
    if coded == LARGE_DELTA as u32 {
        let given = size.saturating_sub(1).max(2);
        let bits = 1 + coder.bits(3, given.ilog2() - 1);
        coded = coder.bits(bits, given - (1 << given.ilog2())) + (1 << bits) + 1;
    }
    if coded != 0 && coder.bit(given < 0) {
        -(coded as i32)
    } else {
        coded as i32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entropy::{Cdfs, RangeDecoder, RangeEncoder};

    #[test]
    fn segments_have_one_code_each() {
        for count in 1..=8 {
            for prediction in 0..count {
                let mut segments: Vec<_> = (0..count)
                    .map(|code| segment_from_code(code, prediction, count))
                    .collect();
                assert_eq!(segments[0], i32::from(prediction));
                segments.sort_unstable();
                assert!(segments.into_iter().eq(0..i32::from(count)));
            }
        }
    }

    #[test]
    fn deltas_can_have_any_size() {
        let deltas = [0, 1, -2, 3, -3, 4, 5, -6, 9, 17, -100, 255];
        let mut cdfs = Cdfs::new(0);
        let mut encoder = RangeEncoder::new(true);
        for delta in deltas {
            assert_eq!(code_delta(&mut encoder, &mut cdfs.modes.delta_q, delta), delta);
        }
        let data = encoder.finish();
        let mut cdfs = Cdfs::new(0);
        let mut decoder = RangeDecoder::new(&data, true);
        for delta in deltas {
            assert_eq!(code_delta(&mut decoder, &mut cdfs.modes.delta_q, 0), delta);
        }
    }
}
