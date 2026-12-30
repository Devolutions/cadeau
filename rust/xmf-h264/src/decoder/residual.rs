//! The intra macroblocks, and the transform coefficients of all of them.

use super::factors::scale;
use super::intra::{around_4x4, block_mode, mode_16x16, predict_8x8, Around8x8, Available};
use super::macroblock::{counts_around, Kind, DC_MODE};
use super::slice::SliceDecoder;
use super::syntax::{BlockKind, Syntax, NO_BLOCK};
use crate::common::intra::{predict_16x16, predict_4x4, Around};
use crate::common::tables::{BLOCK_TO_RASTER, ZIGZAG_4X4, ZIGZAG_8X8};
use crate::common::transform::{add_4x4, add_8x8, add_four_4x4, hadamard_2x2, hadamard_4x4};
use crate::error::{corrupt, Result};

/// The 4x4 blocks that have samples above on their right in the macroblock or above it, by index in the stream.
///
/// This does not include the last block of the first row, which needs the next macroblock.
const HAS_RIGHT_4X4: u16 = 0b0101_0111_0101_0111;

impl<S: Syntax> SliceDecoder<'_, S> {
    /// A macroblock with an intra prediction for each block of 4x4 or 8x8.
    pub fn intra_blocks(&mut self) -> Result<()> {
        self.info.kind = Kind::IntraBlocks;
        self.info.has_transform_8x8 = self.slice.set.transform_8x8 && {
            let context = self.count_near(|near| near.has_transform_8x8);
            self.syntax.has_transform_8x8(context)
        };
        self.read_modes();
        self.read_chroma_mode()?;
        let pattern = self.read_pattern(true)?;
        if pattern != 0 {
            self.read_qp()?;
            self.read_luma(pattern, true)?;
        } else {
            self.has_qp_changed = false;
        }
        let available = self.available();
        let has_right = self.is_usable(self.near.above_right);
        if self.info.has_transform_8x8 {
            self.rebuild_8x8(available, has_right)?;
        } else {
            self.rebuild_4x4(available, has_right)?;
        }
        self.predict_intra_chroma(available)?;
        self.chroma(pattern, true)?;
        self.clear(pattern != 0);
        Ok(())
    }

    /// Reads the modes of the luma blocks.
    fn read_modes(&mut self) {
        let is_constrained = self.slice.set.constrained_intra;
        // `None` for a macroblock that makes the prediction the average.
        let left = self.left().filter(|near| near.kind.is_intra() || !is_constrained);
        let left = left.map(|near| [near.modes[3], near.modes[7], near.modes[11], near.modes[15]]);
        let above = self.above().filter(|near| near.kind.is_intra() || !is_constrained);
        let above = above.map(|near| [near.modes[12], near.modes[13], near.modes[14], near.modes[15]]);
        let is_8x8 = self.info.has_transform_8x8;
        for block in (0..16).step_by(if is_8x8 { 4 } else { 1 }) {
            let raster = usize::from(BLOCK_TO_RASTER[block]);
            let (x, y) = (raster % 4, raster / 4);
            let before = if x > 0 {
                Some(self.info.modes[raster - 1])
            } else {
                left.map(|modes| modes[y])
            };
            let over = if y > 0 {
                Some(self.info.modes[raster - 4])
            } else {
                above.map(|modes| modes[x])
            };
            let predicted = match (before, over) {
                (Some(before), Some(over)) => before.min(over),
                _ => DC_MODE,
            };
            let mode = match self.syntax.intra_mode() {
                None => predicted,
                Some(mode) => mode + u8::from(mode >= predicted),
            };
            self.info.modes[raster] = mode;
            if is_8x8 {
                for other in [raster + 1, raster + 4, raster + 5] {
                    self.info.modes[other] = mode;
                }
            }
        }
    }

    fn rebuild_4x4(&mut self, available: Available, has_right: bool) -> Result<()> {
        let plane = &mut self.picture.planes[0];
        let stride = plane.stride();
        let start = plane.position(self.position[0] * 16, self.position[1] * 16);
        let samples = plane.samples_mut();
        for (block, coefficients) in self.coefficients[..256].chunks_exact(16).enumerate() {
            let raster = usize::from(BLOCK_TO_RASTER[block]);
            let (x, y) = (raster % 4, raster / 4);
            let available = Available {
                left: x > 0 || available.left,
                above: y > 0 || available.above,
                corner: match (x > 0, y > 0) {
                    (true, true) => true,
                    (true, false) => available.above,
                    (false, true) => available.left,
                    (false, false) => available.corner,
                },
            };
            let has_right = if block == 5 {
                has_right
            } else {
                HAS_RIGHT_4X4 >> block & 1 != 0
            };
            let mode = block_mode(self.info.modes[raster], available)?;
            let at = start + 4 * (y * stride + x);
            let around = around_4x4(samples, at, stride, has_right && available.above);
            let out = &mut samples[at..];
            for (row, out) in predict_4x4(mode, &around).iter().zip(out.chunks_mut(stride)) {
                out[..4].copy_from_slice(row);
            }
            if self.info.counts[raster] != 0 {
                add_4x4(coefficients.try_into().expect("the chunk has this length"), out, stride);
            }
        }
        Ok(())
    }

    fn rebuild_8x8(&mut self, available: Available, has_right: bool) -> Result<()> {
        let plane = &mut self.picture.planes[0];
        let stride = plane.stride();
        let start = plane.position(self.position[0] * 16, self.position[1] * 16);
        let samples = plane.samples_mut();
        for (block, coefficients) in self.coefficients[..256].chunks_exact(64).enumerate() {
            let (x, y) = (block % 2, block / 2);
            let available = Available {
                left: x > 0 || available.left,
                above: y > 0 || available.above,
                corner: [available.corner, available.above, available.left, true][block],
            };
            let has_right = [available.above, has_right, true, false][block];
            let mode = block_mode(self.info.modes[2 * (y * 4 + x)], available)?;
            let at = start + 8 * (y * stride + x);
            let around = Around8x8::new(samples, at, stride, available, has_right);
            let out = &mut samples[at..];
            for (row, out) in predict_8x8(mode, &around).iter().zip(out.chunks_mut(stride)) {
                out[..8].copy_from_slice(row);
            }
            if self.info.pattern >> block & 1 != 0 {
                add_8x8(coefficients.try_into().expect("the chunk has this length"), out, stride);
            }
        }
        Ok(())
    }

    /// A macroblock with one intra prediction for the luma. `kind` is its type from 0 to 23.
    pub fn intra_16x16(&mut self, kind: u32) -> Result<()> {
        self.info.kind = Kind::Intra16x16;
        let available = self.available();
        let mode = mode_16x16(kind % 4, available)?;
        self.read_chroma_mode()?;
        let pattern = (kind / 4 % 3) << 4 | if kind >= 12 { 15 } else { 0 };
        self.info.pattern = pattern as u8;
        self.read_qp()?;
        let has_coefficients = self.read_luma_16x16(pattern)?;

        let plane = &mut self.picture.planes[0];
        let stride = plane.stride();
        let at = plane.position(self.position[0] * 16, self.position[1] * 16);
        let around = Around::<16>::new(plane.samples(), at, stride);
        predict_16x16(mode, &around, &mut plane.samples_mut()[at..], stride);
        if has_coefficients {
            self.add_luma(15);
        }
        self.predict_intra_chroma(available)?;
        self.chroma(pattern, true)?;
        self.clear(has_coefficients || pattern != 0);
        Ok(())
    }

    /// Reads the coefficients of the luma of an intra 16x16 macroblock. Returns whether there are any.
    fn read_luma_16x16(&mut self, pattern: u32) -> Result<bool> {
        let factors = self.slice.factors.blocks_4x4(true, 0, self.qp);
        let counts = if S::IS_CABAC {
            // Only macroblocks of the same type have this block. The others have a count of 0.
            [
                self.left().map_or(NO_BLOCK, |near| near.dc_counts[0]),
                self.above().map_or(NO_BLOCK, |near| near.dc_counts[0]),
            ]
        } else {
            counts_around::<4>(&self.info.counts, self.left(), self.above(), 0, 0)
        };
        let mut dc = [0i16; 16];
        let count = self
            .syntax
            .block(BlockKind::LumaDc, S::block_context(counts, true), 16, |i, level| {
                dc[usize::from(ZIGZAG_4X4[i & 15])] = level as i16;
            })?;
        self.info.dc_counts[0] = count;
        if count != 0 {
            hadamard_4x4(&mut dc);
            for (block, coefficients) in self.coefficients[..256].chunks_exact_mut(16).enumerate() {
                let level = dc[usize::from(BLOCK_TO_RASTER[block])];
                coefficients[0] = scale::<6>(level.into(), factors[0]);
            }
        }
        if pattern & 15 != 0 {
            for block in 0..16 {
                let raster = usize::from(BLOCK_TO_RASTER[block]);
                let counts = counts_around::<4>(&self.info.counts, self.left(), self.above(), 0, raster);
                let context = S::block_context(counts, true);
                let coefficients = &mut self.coefficients[block * 16..][..16];
                self.info.counts[raster] = self.syntax.block(BlockKind::LumaAc, context, 15, |i, level| {
                    let position = usize::from(ZIGZAG_4X4[(i + 1) & 15]);
                    coefficients[position] = scale::<4>(level, factors[position]);
                })?;
            }
        }
        Ok(count != 0 || pattern & 15 != 0)
    }

    /// Reads `coded_block_pattern`.
    pub fn read_pattern(&mut self, is_intra: bool) -> Result<u32> {
        // The missing macroblocks count as if their luma blocks had coefficients.
        let near = [self.left(), self.above()].map(|near| near.map_or(0x0f, |near| near.pattern));
        let pattern = self.syntax.coded_block_pattern(is_intra, near);
        if pattern > 47 {
            return Err(corrupt("invalid coded block pattern"));
        }
        self.info.pattern = pattern as u8;
        Ok(pattern)
    }

    /// Reads the coefficients of the luma, except those of intra 16x16 macroblocks.
    pub fn read_luma(&mut self, pattern: u32, is_intra: bool) -> Result<()> {
        for quarter in (0..4).filter(|quarter| pattern >> quarter & 1 != 0) {
            let first = usize::from(BLOCK_TO_RASTER[quarter * 4]);
            let blocks = [first, first + 1, first + 4, first + 5];
            let coefficients = &mut self.coefficients[quarter * 64..][..64];
            let coefficients: &mut [i16; 64] = coefficients.try_into().expect("the slice has this length");
            if S::IS_CABAC && self.info.has_transform_8x8 {
                let factors = self.slice.factors.blocks_8x8(is_intra, self.qp);
                let count = self.syntax.block(BlockKind::Luma8x8, 0, 64, |i, level| {
                    let position = usize::from(ZIGZAG_8X8[i & 63]) & 63;
                    coefficients[position] = scale::<6>(level, factors[position]);
                })?;
                for block in blocks {
                    self.info.counts[block] = count;
                    self.info.coded_blocks |= 1 << block;
                }
                continue;
            }
            for (i, block) in blocks.into_iter().enumerate() {
                let near = [self.near.left, self.near.above].map(|near| near.map(|near| &self.infos[near]));
                let counts = counts_around::<4>(&self.info.counts, near[0], near[1], 0, block);
                let context = S::block_context(counts, is_intra);
                let count = if self.info.has_transform_8x8 {
                    // Each block has one coefficient of four.
                    let factors = self.slice.factors.blocks_8x8(is_intra, self.qp);
                    self.syntax.block(BlockKind::Luma4x4, context, 16, |index, level| {
                        let position = usize::from(ZIGZAG_8X8[(4 * index + i) & 63]) & 63;
                        coefficients[position] = scale::<6>(level, factors[position]);
                    })?
                } else {
                    let factors = self.slice.factors.blocks_4x4(is_intra, 0, self.qp);
                    let coefficients = &mut coefficients[i * 16..][..16];
                    self.syntax.block(BlockKind::Luma4x4, context, 16, |index, level| {
                        let position = usize::from(ZIGZAG_4X4[index & 15]);
                        coefficients[position] = scale::<4>(level, factors[position]);
                    })?
                };
                self.info.counts[block] = count;
                if count != 0 {
                    self.info.coded_blocks |= 1 << block;
                }
            }
            if self.info.has_transform_8x8 {
                let mask = blocks.iter().fold(0, |mask, block| mask | 1 << block);
                if self.info.coded_blocks & mask != 0 {
                    self.info.coded_blocks |= mask;
                }
            }
        }
        Ok(())
    }

    /// Adds the residual of the luma to the prediction, for the 8x8 blocks in `pattern`.
    pub fn add_luma(&mut self, pattern: u32) {
        let plane = &mut self.picture.planes[0];
        let stride = plane.stride();
        let start = plane.position(self.position[0] * 16, self.position[1] * 16);
        for (quarter, coefficients) in self.coefficients[..256].chunks_exact(64).enumerate() {
            if pattern >> quarter & 1 == 0 {
                continue;
            }
            let coefficients = coefficients.try_into().expect("the chunk has this length");
            let out = &mut plane.samples_mut()[start + 8 * (quarter / 2 * stride + quarter % 2)..];
            if self.info.has_transform_8x8 {
                add_8x8(coefficients, out, stride);
            } else {
                add_four_4x4(coefficients, out, stride);
            }
        }
    }

    /// Reads the coefficients of the chroma and adds the residual to the prediction.
    pub fn chroma(&mut self, pattern: u32, is_intra: bool) -> Result<()> {
        if pattern >> 4 == 0 {
            return Ok(());
        }
        let factors = [1, 2].map(|plane| self.slice.factors.blocks_4x4(is_intra, plane, self.chroma_qp(plane)));
        for plane in 1..3 {
            let context = if S::IS_CABAC {
                let near = [self.left(), self.above()];
                S::block_context(
                    near.map(|near| near.map_or(NO_BLOCK, |near| near.dc_counts[plane])),
                    is_intra,
                )
            } else {
                0
            };
            let mut dc = [0i16; 4];
            let count = self.syntax.block(BlockKind::ChromaDc, context, 4, |i, level| {
                dc[i & 3] = level as i16;
            })?;
            self.info.dc_counts[plane] = count;
            if count != 0 {
                hadamard_2x2(&mut dc);
                let coefficients = &mut self.coefficients[192 + plane * 64..][..64];
                for (coefficients, &level) in coefficients.chunks_exact_mut(16).zip(&dc) {
                    coefficients[0] = (i32::from(level).wrapping_mul(factors[plane - 1][0]) >> 5) as i16;
                }
            }
        }
        if pattern >> 4 == 2 {
            for plane in 1..3 {
                let first = 12 + plane * 4;
                for block in 0..4 {
                    let counts = counts_around::<2>(&self.info.counts, self.left(), self.above(), first, block);
                    let context = S::block_context(counts, is_intra);
                    let factors = factors[plane - 1];
                    let coefficients = &mut self.coefficients[192 + plane * 64 + block * 16..][..16];
                    self.info.counts[first + block] =
                        self.syntax.block(BlockKind::ChromaAc, context, 15, |i, level| {
                            let position = usize::from(ZIGZAG_4X4[(i + 1) & 15]);
                            coefficients[position] = scale::<4>(level, factors[position]);
                        })?;
                }
            }
        }
        for (i, plane) in self.picture.planes[1..].iter_mut().enumerate() {
            let (at, stride) = (
                plane.position(self.position[0] * 8, self.position[1] * 8),
                plane.stride(),
            );
            let coefficients = &self.coefficients[256 + i * 64..][..64];
            let coefficients = coefficients.try_into().expect("the slice has this length");
            add_four_4x4(coefficients, &mut plane.samples_mut()[at..], stride);
        }
        Ok(())
    }

    /// Prepares the coefficients for the next macroblock.
    pub fn clear(&mut self, has_coefficients: bool) {
        if has_coefficients {
            self.coefficients.fill(0);
        }
    }
}
