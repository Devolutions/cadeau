//! The intra macroblocks, and the transform coefficients of all of them.

use super::deep::{add_lossless, hadamard_2x4, Differences};
use super::factors::{scale, LOSSLESS_4X4, LOSSLESS_8X8};
use super::intra::{block_mode, mode_16x16, Available};
use super::macroblock::{counts_around, Kind, DC_MODE};
use super::samples::{ChromaFormat, Sample, Target};
use super::slice::SliceDecoder;
use super::syntax::{BlockKind, Syntax, MAYBE_CODED, NO_BLOCK};
use crate::common::intra::{Intra16x16, Intra4x4, IntraChroma};
use crate::common::tables::{BLOCK_TO_RASTER, ZIGZAG_4X4, ZIGZAG_8X8};
use crate::error::{corrupt, Result};

/// The 4x4 blocks that have samples above on their right in the macroblock or above it, by index in the stream.
///
/// This does not include the last block of the first row, which needs the next macroblock.
const HAS_RIGHT_4X4: u16 = 0b0101_0111_0101_0111;

/// The blocks of the DC coefficients of the chroma in 4:2:2, in the order of the stream.
const TALL_CHROMA_DC: [u8; 8] = [0, 2, 1, 4, 6, 3, 5, 7];

/// The factors of a plane for blocks of 4x4.
type Factors4x4 = [i32; 16];

impl<S: Syntax, P: Sample, const IS_USUAL: bool> SliceDecoder<'_, S, P, IS_USUAL> {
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
        self.rebuild_blocks(0, available, has_right)?;
        if self.is_444() {
            self.rebuild_blocks(1, available, has_right)?;
            self.rebuild_blocks(2, available, has_right)?;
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

    /// Whether the chroma is coded like the luma.
    #[inline(always)]
    fn is_444(&self) -> bool {
        self.format().chroma == ChromaFormat::Yuv444
    }

    fn rebuild_blocks(&mut self, plane: usize, available: Available, has_right: bool) -> Result<()> {
        if self.info.has_transform_8x8 {
            self.rebuild_8x8(plane, available, has_right)
        } else {
            self.rebuild_4x4(plane, available, has_right)
        }
    }

    #[inline(always)]
    fn rebuild_4x4(&mut self, plane: usize, available: Available, has_right: bool) -> Result<()> {
        let is_lossless = self.is_lossless();
        let mut target = Target::macroblock(self.picture, plane, self.position);
        for (block, coefficients) in self.coefficients[plane * 256..][..256].chunks_exact(16).enumerate() {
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
            let mut target = target.part(4 * x, 4 * y);
            P::intra_4x4(target.part(0, 0), mode, has_right && available.above);
            if self.info.counts[16 * plane + raster] == 0 {
                continue;
            }
            if is_lossless {
                add_lossless::<P, 4, 4>(target, differences(mode), |x, y| coefficients[4 * y + x].into());
            } else {
                P::add_4x4(coefficients.try_into().expect("the chunk has this length"), target);
            }
        }
        Ok(())
    }

    #[inline(always)]
    fn rebuild_8x8(&mut self, plane: usize, available: Available, has_right: bool) -> Result<()> {
        let is_lossless = self.is_lossless();
        let mut target = Target::macroblock(self.picture, plane, self.position);
        for (block, coefficients) in self.coefficients[plane * 256..][..256].chunks_exact(64).enumerate() {
            let (x, y) = (block % 2, block / 2);
            let available = Available {
                left: x > 0 || available.left,
                above: y > 0 || available.above,
                corner: [available.corner, available.above, available.left, true][block],
            };
            let has_right = [available.above, has_right, true, false][block];
            let mode = block_mode(self.info.modes[2 * (y * 4 + x)], available)?;
            let mut target = target.part(8 * x, 8 * y);
            P::intra_8x8(target.part(0, 0), mode, available, has_right);
            if self.info.pattern >> block & 1 == 0 {
                continue;
            }
            if is_lossless {
                add_lossless::<P, 8, 8>(target, differences(mode), |x, y| coefficients[8 * y + x].into());
            } else {
                P::add_8x8(coefficients.try_into().expect("the chunk has this length"), target);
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
        // The types have a value for the chroma, which only these formats use.
        let pattern = if self.format().chroma.is_subsampled() {
            pattern
        } else {
            pattern & 15
        };
        self.info.pattern = pattern as u8;
        self.read_qp()?;
        let mut has_coefficients = self.read_luma_16x16(0, pattern)?;
        if self.is_444() {
            has_coefficients |= self.read_luma_16x16(1, pattern)?;
            has_coefficients |= self.read_luma_16x16(2, pattern)?;
        }

        P::intra_16x16(self.target(0), mode);
        if self.is_444() {
            P::intra_16x16(self.target(1), mode);
            P::intra_16x16(self.target(2), mode);
        }
        if has_coefficients {
            self.add_luma(
                15,
                match mode {
                    Intra16x16::Vertical => Differences::Down,
                    Intra16x16::Horizontal => Differences::Across,
                    _ => Differences::None,
                },
            );
        }
        self.predict_intra_chroma(available)?;
        self.chroma(pattern, true)?;
        self.clear(has_coefficients || pattern != 0);
        Ok(())
    }

    /// The factors of the 4x4 blocks of a plane.
    #[inline(always)]
    fn factors_4x4(&self, is_intra: bool, plane: usize) -> &'_ Factors4x4 {
        if self.is_lossless() {
            return &LOSSLESS_4X4;
        }
        self.slice.factors.blocks_4x4(is_intra, plane, self.plane_qp(plane))
    }

    /// Reads the coefficients of the luma of an intra 16x16 macroblock, or of a plane that is coded like it. Returns whether
    /// there are any.
    #[inline(always)]
    fn read_luma_16x16(&mut self, plane: usize, pattern: u32) -> Result<bool> {
        let is_lossless = self.is_lossless();
        let factors = *self.factors_4x4(true, plane);
        let counts = if S::IS_CABAC {
            // Only macroblocks of the same type have this block. The others have a count of 0.
            [
                self.left().map_or(NO_BLOCK, |near| near.dc_counts[plane]),
                self.above().map_or(NO_BLOCK, |near| near.dc_counts[plane]),
            ]
        } else {
            counts_around::<4, 16>(&self.info.counts, self.left(), self.above(), 16 * plane, 0)
        };
        let mut dc = [P::Coefficient::default(); 16];
        let count = self.syntax.block(
            BlockKind::LumaDc,
            plane,
            S::block_context(counts, true),
            16,
            |i, level| {
                dc[usize::from(ZIGZAG_4X4[i & 15])] = P::coefficient(level);
            },
        )?;
        self.info.dc_counts[plane] = count;
        if count != 0 {
            if !is_lossless {
                P::hadamard_4x4(&mut dc);
            }
            let coefficients = self.coefficients[plane * 256..][..256].chunks_exact_mut(16);
            for (block, coefficients) in coefficients.enumerate() {
                let level = dc[usize::from(BLOCK_TO_RASTER[block])];
                coefficients[0] = if is_lossless {
                    level
                } else {
                    scale::<P, 6>(level.into(), factors[0])
                };
            }
        }
        if pattern & 15 != 0 {
            for block in 0..16 {
                let raster = usize::from(BLOCK_TO_RASTER[block]);
                let first = 16 * plane;
                let counts = counts_around::<4, 16>(&self.info.counts, self.left(), self.above(), first, raster);
                let context = S::block_context(counts, true);
                let coefficients = &mut self.coefficients[plane * 256 + block * 16..][..16];
                self.info.counts[first + raster] =
                    self.syntax.block(BlockKind::LumaAc, plane, context, 15, |i, level| {
                        let position = usize::from(ZIGZAG_4X4[(i + 1) & 15]);
                        coefficients[position] = scale::<P, 4>(level, factors[position]);
                    })?;
            }
        }
        Ok(count != 0 || pattern & 15 != 0)
    }

    /// Reads `coded_block_pattern`.
    pub fn read_pattern(&mut self, is_intra: bool) -> Result<u32> {
        // The missing macroblocks count as if their luma blocks had coefficients.
        let near = [self.left(), self.above()].map(|near| near.map_or(0x0f, |near| near.pattern));
        let has_chroma = self.format().chroma.is_subsampled();
        let pattern = self.syntax.coded_block_pattern(is_intra, near, has_chroma);
        if pattern > 47 {
            return Err(corrupt("invalid coded block pattern"));
        }
        self.info.pattern = pattern as u8;
        Ok(pattern)
    }

    /// Reads the coefficients of the luma, except those of intra 16x16 macroblocks. In 4:4:4, this includes the chroma.
    pub fn read_luma(&mut self, pattern: u32, is_intra: bool) -> Result<()> {
        self.read_plane(0, pattern, is_intra)?;
        if self.is_444() {
            self.read_chroma_plane(1, pattern, is_intra)?;
            self.read_chroma_plane(2, pattern, is_intra)?;
        }
        Ok(())
    }

    #[inline(never)]
    fn read_chroma_plane(&mut self, plane: usize, pattern: u32, is_intra: bool) -> Result<()> {
        self.read_plane(plane, pattern, is_intra)
    }

    #[inline(always)]
    fn read_plane(&mut self, plane: usize, pattern: u32, is_intra: bool) -> Result<()> {
        let (is_lossless, qp) = (self.is_lossless(), self.plane_qp(plane));
        let first_count = 16 * plane;
        for quarter in (0..4).filter(|quarter| pattern >> quarter & 1 != 0) {
            let first = usize::from(BLOCK_TO_RASTER[quarter * 4]);
            let blocks = [first, first + 1, first + 4, first + 5];
            let factors_8x8 = || match is_lossless {
                true => &LOSSLESS_8X8,
                false => self.slice.factors.blocks_8x8(is_intra, plane, qp),
            };
            if S::IS_CABAC && self.info.has_transform_8x8 {
                let context = if self.is_444() {
                    MAYBE_CODED + self.context_8x8(plane, quarter, is_intra)
                } else {
                    0
                };
                let factors = factors_8x8();
                let coefficients = &mut self.coefficients[plane * 256 + quarter * 64..][..64];
                let coefficients: &mut [P::Coefficient; 64] =
                    coefficients.try_into().expect("the slice has this length");
                let count = self.syntax.block(BlockKind::Luma8x8, plane, context, 64, |i, level| {
                    let position = usize::from(ZIGZAG_8X8[i & 63]) & 63;
                    coefficients[position] = scale::<P, 6>(level, factors[position]);
                })?;
                for block in blocks {
                    self.info.counts[first_count + block] = count;
                    if plane == 0 && count != 0 {
                        self.info.coded_blocks |= 1 << block;
                    }
                }
                continue;
            }
            for (i, block) in blocks.into_iter().enumerate() {
                let near = [self.near.left, self.near.above].map(|near| near.map(|near| &self.infos[near]));
                let counts = counts_around::<4, 16>(&self.info.counts, near[0], near[1], first_count, block);
                let context = S::block_context(counts, is_intra);
                let coefficients = &mut self.coefficients[plane * 256 + quarter * 64..][..64];
                let coefficients: &mut [P::Coefficient; 64] =
                    coefficients.try_into().expect("the slice has this length");
                let count = if self.info.has_transform_8x8 {
                    // Each block has one coefficient of four.
                    let factors = match is_lossless {
                        true => &LOSSLESS_8X8,
                        false => self.slice.factors.blocks_8x8(is_intra, plane, qp),
                    };
                    self.syntax
                        .block(BlockKind::Luma4x4, plane, context, 16, |index, level| {
                            let position = usize::from(ZIGZAG_8X8[(4 * index + i) & 63]) & 63;
                            coefficients[position] = scale::<P, 6>(level, factors[position]);
                        })?
                } else {
                    let factors = match is_lossless {
                        true => &LOSSLESS_4X4,
                        false => self.slice.factors.blocks_4x4(is_intra, plane, qp),
                    };
                    let coefficients = &mut coefficients[i * 16..][..16];
                    self.syntax
                        .block(BlockKind::Luma4x4, plane, context, 16, |index, level| {
                            let position = usize::from(ZIGZAG_4X4[index & 15]);
                            coefficients[position] = scale::<P, 4>(level, factors[position]);
                        })?
                };
                self.info.counts[first_count + block] = count;
                if plane == 0 && count != 0 {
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

    /// The context of the bit that tells if a block of 8x8 is coded, in 4:4:4.
    ///
    /// In the macroblocks around, only blocks of 8x8 count.
    fn context_8x8(&self, plane: usize, quarter: usize, is_intra: bool) -> usize {
        let block = quarter / 2 * 8 + quarter % 2 * 2;
        let counts = counts_around::<4, 16>(&self.info.counts, self.left(), self.above(), 16 * plane, block);
        let is_outside = [quarter % 2 == 0, quarter < 2];
        let near = [self.left(), self.above()];
        let count = |i: usize| match near[i].filter(|_| is_outside[i]) {
            Some(near) if !near.has_transform_8x8 && near.kind != Kind::Samples => 0,
            _ => counts[i],
        };
        S::block_context([count(0), count(1)], is_intra)
    }

    /// Adds the residual of the luma to the prediction, for the 8x8 blocks in `pattern`. In 4:4:4, this includes the chroma.
    ///
    /// `differences` is how an intra 16x16 prediction changes the residual of a lossless macroblock.
    pub fn add_luma(&mut self, pattern: u32, differences: Differences) {
        self.add_plane(0, pattern, differences);
        if self.is_444() {
            self.add_plane(1, pattern, differences);
            self.add_plane(2, pattern, differences);
        }
    }

    #[inline(always)]
    fn add_plane(&mut self, plane: usize, pattern: u32, differences: Differences) {
        if self.is_lossless() {
            self.add_lossless_plane(plane, differences);
            return;
        }
        let mut target = Target::macroblock(self.picture, plane, self.position);
        for (quarter, coefficients) in self.coefficients[plane * 256..][..256].chunks_exact(64).enumerate() {
            if pattern >> quarter & 1 == 0 {
                continue;
            }
            let coefficients = coefficients.try_into().expect("the chunk has this length");
            let target = target.part(quarter % 2 * 8, quarter / 2 * 8);
            if self.info.has_transform_8x8 {
                P::add_8x8(coefficients, target);
            } else {
                P::add_four_4x4(coefficients, target);
            }
        }
    }

    #[cold]
    fn add_lossless_plane(&mut self, plane: usize, differences: Differences) {
        let coefficients: [P::Coefficient; 256] = self.coefficients[plane * 256..][..256]
            .try_into()
            .expect("the slice has this length");
        let is_8x8 = self.info.has_transform_8x8;
        add_lossless::<P, 16, 16>(self.target(plane), differences, |x, y| {
            let quarter = y / 8 * 2 + x / 8;
            let (x, y) = (x % 8, y % 8);
            let inside = if is_8x8 {
                8 * y + x
            } else {
                16 * (y / 4 * 2 + x / 4) + y % 4 * 4 + x % 4
            };
            coefficients[64 * quarter + inside].into()
        });
    }

    /// Reads the coefficients of the chroma and adds the residual to the prediction, in 4:2:0 and 4:2:2.
    pub fn chroma(&mut self, pattern: u32, is_intra: bool) -> Result<()> {
        if pattern >> 4 == 0 {
            return Ok(());
        }
        if self.format().chroma == ChromaFormat::Yuv422 {
            self.chroma_blocks::<8>(pattern, is_intra)
        } else {
            self.chroma_blocks::<4>(pattern, is_intra)
        }
    }

    /// The same for `COUNT` blocks of 4x4 in each plane.
    #[inline(always)]
    fn chroma_blocks<const COUNT: usize>(&mut self, pattern: u32, is_intra: bool) -> Result<()> {
        let is_lossless = self.is_lossless();
        let start = |plane: usize| 256 + (plane - 1) * COUNT * 16;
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
            let mut levels = [0i32; 8];
            let count = self.syntax.block(BlockKind::ChromaDc, 0, context, COUNT, |i, level| {
                levels[if COUNT == 8 {
                    usize::from(TALL_CHROMA_DC[i & 7])
                } else {
                    i & 3
                }] = level;
            })?;
            self.info.dc_counts[plane] = count;
            if count == 0 {
                continue;
            }
            let qp = self.plane_qp(plane);
            let coefficients = self.coefficients[start(plane)..][..COUNT * 16].chunks_exact_mut(16);
            if is_lossless {
                for (coefficients, level) in coefficients.zip(levels) {
                    coefficients[0] = P::coefficient(level);
                }
            } else if COUNT == 8 {
                let factor = self.slice.factors.blocks_4x4(is_intra, plane, qp + 3)[0];
                hadamard_2x4(&mut levels);
                for (coefficients, level) in coefficients.zip(levels) {
                    coefficients[0] = scale::<P, 6>(level, factor);
                }
            } else {
                let factor = self.slice.factors.blocks_4x4(is_intra, plane, qp)[0];
                let mut dc = [0, 1, 2, 3].map(|i| P::coefficient(levels[i]));
                P::hadamard_2x2(&mut dc);
                for (coefficients, level) in coefficients.zip(dc) {
                    coefficients[0] = P::coefficient(level.into().wrapping_mul(factor) >> 5);
                }
            }
        }
        if pattern >> 4 == 2 {
            for plane in 1..3 {
                let factors = *self.factors_4x4(is_intra, plane);
                let first = 16 * plane;
                for block in 0..COUNT {
                    let counts = counts_around::<2, COUNT>(&self.info.counts, self.left(), self.above(), first, block);
                    let context = S::block_context(counts, is_intra);
                    let coefficients = &mut self.coefficients[start(plane) + block * 16..][..16];
                    self.info.counts[first + block] =
                        self.syntax.block(BlockKind::ChromaAc, 0, context, 15, |i, level| {
                            let position = usize::from(ZIGZAG_4X4[(i + 1) & 15]);
                            coefficients[position] = scale::<P, 4>(level, factors[position]);
                        })?;
                }
            }
        }
        if is_lossless {
            self.add_lossless_chroma(COUNT, is_intra);
            return Ok(());
        }
        for plane in 1..3 {
            let mut target = Target::macroblock(self.picture, plane, self.position);
            let blocks = self.coefficients[start(plane)..][..COUNT * 16].chunks_exact(64);
            for (half, coefficients) in blocks.enumerate() {
                let coefficients = coefficients.try_into().expect("the chunk has this length");
                P::add_four_4x4(coefficients, target.part(0, 8 * half));
            }
        }
        Ok(())
    }

    #[cold]
    fn add_lossless_chroma(&mut self, block_count: usize, is_intra: bool) {
        let differences = match self.info.chroma_mode {
            _ if !is_intra => Differences::None,
            mode if mode == IntraChroma::Horizontal as u8 => Differences::Across,
            mode if mode == IntraChroma::Vertical as u8 => Differences::Down,
            _ => Differences::None,
        };
        for plane in 1..3 {
            let mut coefficients = [P::Coefficient::default(); 128];
            let coefficients = &mut coefficients[..block_count * 16];
            coefficients
                .copy_from_slice(&self.coefficients[256 + (plane - 1) * block_count * 16..][..block_count * 16]);
            let residual = |x: usize, y: usize| coefficients[16 * (y / 4 * 2 + x / 4) + y % 4 * 4 + x % 4].into();
            let target = self.target(plane);
            if block_count == 8 {
                add_lossless::<P, 8, 16>(target, differences, residual);
            } else {
                add_lossless::<P, 8, 8>(target, differences, residual);
            }
        }
    }

    /// Prepares the coefficients for the next macroblock.
    pub fn clear(&mut self, has_coefficients: bool) {
        if has_coefficients {
            self.coefficients[..self.coefficient_count].fill(P::Coefficient::default());
        }
    }
}

/// How the prediction of a block changes its residual, if it is lossless.
fn differences(mode: Intra4x4) -> Differences {
    match mode {
        Intra4x4::Vertical => Differences::Down,
        Intra4x4::Horizontal => Differences::Across,
        _ => Differences::None,
    }
}
