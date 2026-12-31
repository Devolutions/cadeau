//! Codes what is left of a block after its prediction (`vp9_encodemb.c`, `vp9_tokenize.c`).

use super::dsp::{energy, subtract, View, RESIDUAL_STRIDE};
use super::forward::{forward_transform, walsh_hadamard};
use super::quantize::Quantized;
use super::tile::{Choice, TileCoder};
use super::token::{prob_set, tokenize, Coding, Token, END_OF_BLOCK, SEPARATOR};
use crate::codec::intra::{EdgeSource, Edges};
use crate::codec::tables::{B_WIDTH_LOG2, DCT_DCT, NUM_4X4_HIGH, NUM_4X4_WIDE, TX_16X16, TX_4X4, TX_8X8};
use crate::codec::transform::Residual;
use crate::codec::transform8::add_residual;

/// Whether one of the flags of the 4x4 blocks at a side of a transform block is set.
#[inline(always)]
pub fn any_flag(flags: &[u8], tx_size: u8) -> bool {
    // The lengths are constants, for the compiler to use one instruction.
    match tx_size {
        TX_4X4 => flags[0] != 0,
        TX_8X8 => flags[..2] != [0; 2],
        TX_16X16 => flags[..4] != [0; 4],
        _ => flags[..8] != [0; 8],
    }
}

/// A copy of the flags of the `count` 4x4 blocks at a side of a block.
#[inline(always)]
pub fn copy_flags(flags: &[u8], count: u8) -> [u8; 16] {
    let mut copy = [0; 16];
    macro_rules! copy_of {
        ($($len:literal),*) => {
            match count {
                $($len => copy[..$len].copy_from_slice(&flags[..$len]),)*
                _ => copy.copy_from_slice(&flags[..16]),
            }
        };
    }
    copy_of!(1, 2, 4, 8);
    copy
}

/// Sets the flags of the 4x4 blocks at a side of a transform block.
#[inline(always)]
pub fn set_flags(flags: &mut [u8], tx_size: u8, value: impl Fn(usize) -> bool) {
    let value = |i: usize| u8::from(value(i));
    match tx_size {
        TX_4X4 => flags[0] = value(0),
        TX_8X8 => flags[..2].copy_from_slice(&[value(0), value(1)]),
        TX_16X16 => flags[..4].copy_from_slice(&std::array::from_fn::<_, 4, _>(value)),
        _ => flags[..8].copy_from_slice(&std::array::from_fn::<_, 8, _>(value)),
    }
}

/// A transform block of the current block.
#[derive(Clone, Copy, Debug)]
pub struct TxBlock {
    pub plane: usize,
    pub tx_size: u8,
    /// Position in units of 4 samples.
    pub row: usize,
    pub column: usize,
    /// Position among the transform blocks, with those that are outside the frame.
    pub index: usize,
}

impl TxBlock {
    /// Width and height in samples.
    #[inline]
    pub fn samples(&self) -> usize {
        4 << self.tx_size
    }

    /// Where its residual is in the buffer of the plane.
    #[inline]
    pub fn start(&self) -> usize {
        (self.row * RESIDUAL_STRIDE + self.column) * 4
    }

    /// Where its levels are in the buffer of the plane.
    #[inline]
    pub fn levels(&self) -> std::ops::Range<usize> {
        let len = 16usize << (2 * self.tx_size);
        self.index * len..(self.index + 1) * len
    }

    /// Whether it is the only one of its luma quarter, which has its own mode if the block is smaller than 8x8.
    #[inline]
    fn quarter(&self) -> usize {
        if self.tx_size == TX_4X4 {
            self.index & 3
        } else {
            0
        }
    }
}

/// The visible transform blocks of a plane.
pub struct TxBlocks {
    next: TxBlock,
    visible: [usize; 2],
    /// Logarithm of the number of transform blocks in a row.
    row_log2: u8,
}

impl Iterator for TxBlocks {
    type Item = TxBlock;

    #[inline]
    fn next(&mut self) -> Option<TxBlock> {
        let step = 1 << self.next.tx_size;
        if self.next.column >= self.visible[0] {
            self.next.column = 0;
            self.next.row += step;
        }
        if self.next.row >= self.visible[1] {
            return None;
        }
        let mut block = self.next;
        block.index = ((block.row >> block.tx_size) << self.row_log2) + (block.column >> block.tx_size);
        self.next.column += step;
        Some(block)
    }
}

impl TileCoder<'_> {
    /// The visible transform blocks of a plane of the current block, in coding order.
    #[inline]
    pub fn tx_blocks(&self, plane: usize, tx_size: u8) -> TxBlocks {
        let size = self.block.plane_size(plane);
        TxBlocks {
            next: TxBlock {
                plane,
                tx_size,
                row: 0,
                column: 0,
                index: 0,
            },
            visible: self.block.visible(plane),
            row_log2: B_WIDTH_LOG2[usize::from(size)] - tx_size,
        }
    }

    /// Transform size of the chroma planes of the current block.
    #[inline]
    pub fn uv_tx_size(&self) -> u8 {
        self.mode.uv_tx_size(self.frame.chroma_shift)
    }

    #[inline]
    pub fn plane_tx_size(&self, plane: usize) -> u8 {
        if plane == 0 {
            self.mode.tx_size
        } else {
            self.uv_tx_size()
        }
    }

    #[inline]
    pub fn tx_type(&self, block: &TxBlock) -> u8 {
        if block.plane > 0 || self.frame.is_lossless() {
            DCT_DCT
        } else {
            self.mode.tx_type(block.tx_size, block.quarter())
        }
    }

    /// Whether the blocks above and on the left of a transform block have coefficients.
    #[inline]
    fn entropy_context(&self, block: &TxBlock) -> usize {
        let (above, left) = self.context_start(block.plane);
        usize::from(any_flag(
            &self.entropy.above[block.plane][above + block.column..],
            block.tx_size,
        )) + usize::from(any_flag(
            &self.entropy.left[block.plane][left + block.row..],
            block.tx_size,
        ))
    }

    #[inline]
    fn set_entropy_context(&mut self, block: &TxBlock, has_levels: bool) {
        let (above, left) = self.context_start(block.plane);
        let [columns, rows] = self.block.visible(block.plane);
        for (flags, start, visible) in [
            (&mut self.entropy.above[block.plane][above..], block.column, columns),
            (&mut self.entropy.left[block.plane][left..], block.row, rows),
        ] {
            set_flags(&mut flags[start..], block.tx_size, |i| {
                has_levels && i < visible - start
            });
        }
    }

    fn clear_entropy_contexts(&mut self) {
        for plane in 0..3 {
            let size = usize::from(self.block.plane_size(plane));
            let (above, left) = self.context_start(plane);
            self.entropy.above[plane][above..][..usize::from(NUM_4X4_WIDE[size])].fill(0);
            self.entropy.left[plane][left..][..usize::from(NUM_4X4_HIGH[size])].fill(0);
        }
    }

    /// Predicts a transform block from the samples around it, which come from the source if `from_source` is set.
    pub fn predict_intra(&mut self, block: &TxBlock, mode: u8, from_source: bool) {
        let TxBlock {
            plane,
            tx_size,
            row,
            column,
            ..
        } = *block;
        let (x, y) = self.block.origin(plane);
        let (x, y) = (x + 4 * column, y + 4 * row);
        let size = self.block.plane_size(plane);
        let samples = if from_source {
            &self.frame.source.planes[plane]
        } else {
            &self.recon.planes[plane]
        };
        let source = EdgeSource {
            samples: &samples.data,
            stride: samples.stride,
            origin: samples.at(x, y),
            has_above: row > 0 || self.block.neighbors.above.is_some(),
            has_left: column > 0 || self.block.neighbors.left.is_some(),
            has_right: column + (1 << tx_size) < usize::from(NUM_4X4_WIDE[usize::from(size)]),
            columns: samples.width - x,
            rows: samples.height - y,
        };
        let mut edges = Edges::missing(255);
        edges.load(&source, 4 << tx_size, mode);
        self.block.predicted[plane] = None;
        let out = &mut self.recon.planes[plane];
        let (origin, stride) = (out.at(x, y), out.stride);
        let out = &mut out.data[origin..];
        match tx_size {
            0 => edges.predict::<4>(mode, out, stride),
            1 => edges.predict::<8>(mode, out, stride),
            2 => edges.predict::<16>(mode, out, stride),
            _ => edges.predict::<32>(mode, out, stride),
        }
    }

    /// Like [`transform`](Self::transform), but does nothing more when the energy of the residual shows that all the
    /// levels are zeros. The coefficients and the levels are then not up to date.
    #[inline]
    pub fn transform_if_needed(&mut self, block: &TxBlock, start: usize, tx_type: u8, is_fast: bool) -> u16 {
        self.measure_energy(block, start);
        let scratch = &mut self.worker.scratch;
        if self.frame.quantizer.gives_only_zeros(scratch.energy, block.tx_size) {
            scratch.ends[block.plane][block.index] = 0;
            return 0;
        }
        self.transform(block, start, tx_type, is_fast)
    }

    /// Computes the energy of the residual of a transform block, which is at `residual[start..]`.
    #[inline]
    pub fn measure_energy(&mut self, block: &TxBlock, start: usize) {
        let scratch = &mut self.worker.scratch;
        scratch.energy = energy(
            &scratch.residual[block.plane][start..],
            RESIDUAL_STRIDE,
            block.samples(),
        );
    }

    /// Transforms and quantizes a transform block, whose residual is at `residual[start..]`.
    #[inline]
    pub fn transform(&mut self, block: &TxBlock, start: usize, tx_type: u8, is_fast: bool) -> u16 {
        let scratch = &mut self.worker.scratch;
        let residual = &scratch.residual[block.plane][start..];
        if self.frame.is_lossless() {
            walsh_hadamard(residual, &mut scratch.coefs[..]);
        } else {
            forward_transform(residual, &mut scratch.coefs[..], block.tx_size, tx_type);
        }
        let out = Quantized {
            levels: &mut scratch.levels[block.plane][block.levels()],
            dequantized: &mut scratch.dequantized[..],
        };
        let quantizer = &self.frame.quantizer;
        let end = if is_fast {
            quantizer.quantize_fast(&scratch.coefs[..], out, block.tx_size)
        } else {
            quantizer.quantize(&scratch.coefs[..], out, block.tx_size, tx_type)
        };
        scratch.ends[block.plane][block.index] = end;
        end
    }

    /// Adds the last dequantized block to the prediction.
    #[inline]
    pub fn reconstruct(&mut self, block: &TxBlock, tx_type: u8, end: u16) {
        self.block.predicted[block.plane] = None;
        let (x, y) = self.block.origin(block.plane);
        let out = &mut self.recon.planes[block.plane];
        let (origin, stride) = (out.at(x + 4 * block.column, y + 4 * block.row), out.stride);
        let size = block.samples();
        let coefs = &self.worker.scratch.dequantized[..size * size];
        let rows = coefs
            .chunks_exact(size)
            .rposition(|row| row.iter().any(|&coef| coef != 0))
            .map_or(1, |row| row + 1);
        let residual = Residual {
            coefs,
            tx_size: block.tx_size,
            tx_type,
            is_lossless: self.frame.is_lossless(),
            end: usize::from(end),
            rows,
        };
        add_residual(&residual, &mut out.data[origin..], stride);
    }

    /// Predicts, transforms and reconstructs a transform block. With `keeps_prediction`, the reconstruction is the
    /// prediction.
    pub fn code_intra(&mut self, block: &TxBlock, keeps_prediction: bool) -> u16 {
        let mode = if block.plane == 0 {
            self.mode.luma_mode(block.quarter())
        } else {
            self.mode.uv_mode
        };
        let tx_type = self.tx_type(block);
        self.predict_intra(block, mode, keeps_prediction);
        let start = self.subtract(block);
        let end = self.transform_if_needed(block, start, tx_type, false);
        if end > 0 {
            if !keeps_prediction {
                self.reconstruct(block, tx_type, end);
            }
            self.mode.skip = false;
        }
        end
    }

    /// Computes the residual of a transform block, and gives its position in the buffer.
    #[inline]
    pub fn subtract(&mut self, block: &TxBlock) -> usize {
        let (x, y) = self.block.origin(block.plane);
        let (x, y) = (x + 4 * block.column, y + 4 * block.row);
        let start = block.start();
        let size = block.samples();
        subtract(
            &mut self.worker.scratch.residual[block.plane][start..],
            View::of(&self.frame.source.planes[block.plane], x, y),
            View::of(&self.recon.planes[block.plane], x, y),
            size,
            size,
        );
        start
    }

    /// Codes the three planes of an intra block.
    pub fn code_intra_block(&mut self) {
        self.mode.skip = true;
        for plane in 0..3 {
            for block in self.tx_blocks(plane, self.plane_tx_size(plane)) {
                self.code_intra(&block, false);
            }
        }
    }

    /// Codes the three planes of an inter block that is already predicted.
    pub fn code_inter_block(&mut self, choice: &Choice) {
        self.mode.skip = true;
        if choice.skip {
            return;
        }
        for plane in 0..3 {
            if plane > 0 || choice.zero_blocks != [u64::MAX; 4] {
                self.subtract_plane(plane);
            }
            for block in self.tx_blocks(plane, self.plane_tx_size(plane)) {
                if plane == 0 && choice.zero_blocks[block.index / 64] >> (block.index % 64) & 1 != 0 {
                    self.worker.scratch.ends[plane][block.index] = 0;
                    continue;
                }
                let end = self.transform_if_needed(&block, block.start(), DCT_DCT, true);
                if end > 0 {
                    self.reconstruct(&block, DCT_DCT, end);
                    self.mode.skip = false;
                }
            }
        }
    }

    /// Records the coefficients of the block, or only updates the contexts if the choice is not final.
    pub fn finish_block(&mut self, is_final: bool) {
        let context = self.block.neighbors.skip_context();
        let skip = self.mode.skip;
        if is_final {
            self.worker.counts.modes.skip[context][usize::from(skip)] += 1;
        }
        if skip {
            self.clear_entropy_contexts();
        } else {
            for plane in 0..3 {
                let tx_size = self.plane_tx_size(plane);
                let probs = prob_set(tx_size, plane, self.mode.is_inter());
                for block in self.tx_blocks(plane, tx_size) {
                    let end = self.worker.scratch.ends[plane][block.index];
                    if is_final {
                        let coding = Coding {
                            tx_size,
                            tx_type: self.tx_type(&block),
                            probs,
                            context: self.entropy_context(&block),
                        };
                        let scratch = &mut self.worker.scratch;
                        let levels = &scratch.levels[plane][block.levels()];
                        tokenize(
                            &mut self.tile.tokens,
                            &mut self.worker.counts.tokens,
                            &coding,
                            levels,
                            usize::from(end),
                            &mut scratch.energies,
                        );
                    }
                    self.set_entropy_context(&block, end > 0);
                }
            }
        }
        if is_final {
            self.tile.tokens.push(Token {
                probs: 0,
                extra: 0,
                token: SEPARATOR,
            });
        }
        const _: () = assert!(SEPARATOR > END_OF_BLOCK);
    }
}
