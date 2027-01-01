//! Codes the blocks of a tile, once their modes are chosen.

use std::ops::Range;

use super::costs::{Costs, BIT};
use super::distortion::{absolute_sum, product, subtract, transformed_sum, with_width};
use super::memory::{boxed, reserve, resize, Boxed, OutOfMemory};
use super::quantize::{LevelRange, Quantized, Quantizer};
use super::samples::Samples;
use crate::block::coefficients::{code, code_all_zero, CoefBlock};
use crate::block::{self, chroma_tx_size, Block, BlockMap, CoefContexts, FrameInfo, TileCoder};
use crate::entropy::{Cdfs, RangeEncoder};
use crate::filter::{BlockGrids, EdgeCell};
use crate::picture::{resize_planes, Plane};
use crate::recon::{self, Reconstruction, ReferenceList, Surroundings};
use crate::transform::forward::{forward_transform, MAX_COEFS};
use crate::transform::InverseTransform;
use crate::types::{BlockSize, IntraMode, MotionVector, TxSize, TxType, INTRA_FRAME, LAST_FRAME};

/// Quantizer that has about the same error as chroma samples that were not corrected.
const BAD_QUALITY: u8 = 180;
/// The most samples in a transform.
const MAX_SAMPLES: usize = 64 * 64;
/// Side of a block of 64x64, in units of 4 samples.
const CHUNK: usize = 16;

/// A transform of the block, until its symbols are written.
#[derive(Debug, Clone, Copy)]
struct CodedTransform {
    plane: usize,
    /// Position in the plane, in units of 4 samples.
    row: usize,
    column: usize,
    size: TxSize,
    kind: TxType,
    /// See [`LevelRange`].
    count: usize,
    /// Where its levels start.
    start: usize,
}

/// Memory for the residual of one transform.
#[derive(Debug, Clone)]
struct Scratch {
    residual: [i16; MAX_SAMPLES],
    coefs: [i16; MAX_COEFS],
    quantized: [Quantized; 2],
}

impl Default for Scratch {
    fn default() -> Self {
        let quantized = || Quantized {
            levels: [0; MAX_COEFS],
            coefs: [0; MAX_COEFS],
        };
        Self {
            residual: [0; MAX_SAMPLES],
            coefs: [0; MAX_COEFS],
            quantized: [quantized(), quantized()],
        }
    }
}

/// Whether the identity transform can be better than the DCT, from the coefficients of the DCT.
///
/// Those of the identity transform are the residual with a factor. Both have about the same sum of squares, so the one
/// with the smaller sum of absolute values has more zeros.
fn can_be_identity(size: TxSize, residual: &[i16], coefs: &[i16]) -> bool {
    let factor = if size.width_log2() + size.height_log2() > 8 {
        4
    } else {
        8
    };
    absolute_sum(residual) * factor <= absolute_sum(coefs) / 4 * 5
}

/// What says that a block has the same luma prediction. The candidates all use the last picture.
fn predicted_luma(block: &Block) -> (usize, usize, BlockSize, MotionVector) {
    (block.row, block.column, block.info.size, block.info.mvs[0])
}

/// Which part of the residual to code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Residual {
    /// The prediction is already as good as it can be.
    None,
    /// Only chroma, when its error is easy to see. It is for blocks that moved by an odd number of samples: their chroma
    /// samples are between those of the reference.
    VisibleChroma,
    All,
}

/// Writes the blocks of a tile, and makes the same samples as a decoder.
#[derive(Debug)]
pub struct BlockWriter<'a> {
    pub coder: TileCoder<'a, RangeEncoder>,
    pub recon: Reconstruction<'a, u8>,
    pub grids: BlockGrids,
    /// For each square of 8x8, the quantizer of its last residual.
    qualities: Vec<u8>,
    references: &'a ReferenceList<'a, u8>,
    source: [Samples<'a>; 3],
    quantizer: Quantizer,
    /// See [`Quantizer::zero_limit`].
    zero_limit: u32,
    /// Size of the tile, in units of 4 samples.
    rows: usize,
    columns: usize,
    origin: (usize, usize),
    /// Whether the picture has chroma planes.
    has_chroma: bool,
    /// Whether the chroma of the block is worse than what its quality says.
    has_chroma_error: bool,
    /// Whether the superblock looks like a film.
    pub is_film: bool,
    /// To choose the modes of the chroma samples of intra blocks.
    costs: Costs,
    /// Position and motion of the inter block whose luma samples are already predicted.
    predicted: Option<(usize, usize, BlockSize, MotionVector)>,
    /// Transforms of the block.
    transforms: Vec<CodedTransform>,
    /// Levels of these transforms that have some.
    levels: Vec<i32>,
    scratch: Boxed<Scratch>,
    /// Types of the luma transforms in a block of 64x64, for each block of 4x4.
    tx_types: [[TxType; CHUNK]; CHUNK],
}

/// Results of a tile, or of a whole frame.
#[derive(Debug, Default)]
pub struct Results {
    pub planes: [Plane<u8>; 3],
    pub grids: BlockGrids,
    /// For each square of 8x8, the quantizer of its last residual.
    pub qualities: Vec<u8>,
}

/// Memory of a tile, which the next frames use again.
#[derive(Debug, Default)]
pub struct TileMemory {
    pub results: Results,
    /// The symbols.
    pub data: Vec<u8>,
    map: BlockMap,
    coder: Option<block::TileMemory>,
    recon: Option<recon::Scratch<u8>>,
    transforms: Vec<CodedTransform>,
    levels: Vec<i32>,
    scratch: Option<Boxed<Scratch>>,
}

/// What a tile gives to the frame.
#[derive(Debug)]
pub struct WrittenTile {
    /// First row and column, in units of 4 samples.
    pub origin: (usize, usize),
    /// Width, in units of 4 samples.
    pub columns: usize,
    pub cdfs: Cdfs,
    /// Has the results.
    pub memory: TileMemory,
}

impl<'a> BlockWriter<'a> {
    /// Starts a tile. The positions are in units of 4 samples, `source` has the whole planes, and `memory` the
    /// memory.
    pub fn new(
        frame: &'a FrameInfo<'a>,
        references: &'a ReferenceList<'a, u8>,
        (rows, columns): (Range<usize>, Range<usize>),
        source: [Samples<'a>; 3],
        cdfs: Cdfs,
        memory: TileMemory,
    ) -> Result<Self, OutOfMemory> {
        /// Rounds levels down a little more than up: zeros and small levels take less bits.
        const ROUNDING: u32 = 28;

        let quantizer = Quantizer::new(frame.header.quant.base_index, ROUNDING);
        let encoder = RangeEncoder::with_memory(memory.data, frame.header.updates_cdfs);
        let Results {
            mut planes,
            mut grids,
            mut qualities,
        } = memory.results;
        let (colour, side) = (&frame.sequence.colour, frame.superblock4());
        resize_planes(&mut planes, colour, side, (rows.len(), columns.len()), 0)?;
        grids.reset(frame, rows.len(), columns.len())?;
        qualities.clear();
        resize(
            &mut qualities,
            rows.len() * columns.len() / 4,
            frame.header.quant.base_index,
        )?;
        let mut levels = memory.levels;
        levels.clear();
        reserve(&mut levels, MAX_SAMPLES * 3 / 2)?;
        let scratch = match memory.scratch {
            Some(scratch) => scratch,
            None => boxed(Scratch::default())?,
        };
        let recon_memory = match memory.recon {
            Some(memory) => memory,
            None => recon::Scratch::new()?,
        };
        let coder_memory = match memory.coder {
            Some(memory) => memory,
            None => block::TileMemory::new()?,
        };
        let origin = (rows.start, columns.start);
        let mut recon = Reconstruction::with_scratch(frame, references, origin, recon_memory);
        recon.planes = planes;
        Ok(Self {
            recon,
            qualities,
            grids,
            references,
            source,
            zero_limit: quantizer.zero_limit(),
            quantizer,
            rows: rows.len(),
            columns: columns.len(),
            origin,
            has_chroma: !colour.is_monochrome,
            has_chroma_error: false,
            is_film: false,
            costs: Costs::new(frame.header.quant.base_index),
            predicted: None,
            transforms: memory.transforms,
            levels,
            scratch,
            tx_types: [[TxType::DctDct; CHUNK]; CHUNK],
            coder: TileCoder::with_memory(frame, rows, columns, encoder, cdfs, memory.map, coder_memory)?,
        })
    }

    /// Prepares the memory for the symbols of the next superblock.
    pub fn start_superblock(&mut self) -> Result<(), OutOfMemory> {
        /// More than the largest superblock: 6144 coefficients of 13 bytes, and the modes.
        const MAX_BYTES: usize = 128 << 10;

        reserve(self.coder.coder.data_mut(), MAX_BYTES)
    }

    pub fn finish(mut self) -> WrittenTile {
        let planes = std::mem::take(&mut self.recon.planes);
        let encoder = std::mem::replace(&mut self.coder.coder, RangeEncoder::with_memory(Vec::new(), false));
        let cdfs = self.coder.cdfs.clone();
        let (map, coder) = self.coder.finish();
        WrittenTile {
            origin: self.origin,
            columns: self.columns,
            cdfs,
            memory: TileMemory {
                results: Results {
                    planes,
                    grids: self.grids,
                    qualities: self.qualities,
                },
                data: encoder.finish(),
                map,
                coder: Some(coder),
                recon: Some(self.recon.into_scratch()),
                transforms: self.transforms,
                levels: self.levels,
                scratch: Some(self.scratch),
            },
        }
    }

    /// Predicts the luma samples of a block with one of the previous pictures, to compare motions.
    pub fn predict_luma(&mut self, block: &Block) {
        let around = self.recon.surroundings(&self.coder.map, block);
        self.recon.predict_inter_planes(&self.coder.map, block, &around, 0..1);
        self.predicted = Some(predicted_luma(block));
    }

    /// Predicts the luma samples of an intra block that has one transform, to compare modes.
    pub fn predict_intra_luma(&mut self, block: &Block, around: &Surroundings) {
        let place = self.recon.place(block, 0);
        let maps = &self.coder.colour_maps;
        self.recon
            .predict_intra(block, around, maps, 0, place, block.transforms.size);
        self.predicted = None;
    }

    /// Writes a block whose modes are chosen. Whether it has a residual is only known here.
    pub fn write_block(&mut self, block: &mut Block, residual: Residual) {
        let around = self.recon.surroundings(&self.coder.map, block);
        let size = block.info.size;
        block.has_chroma = self.has_chroma && has_chroma(block);
        block.quantizer_index = self.coder.frame.header.quant.base_index;
        block.transforms.size = size.largest_tx();
        if block.info.is_inter {
            block.transforms = block::TransformTree::largest(size);
            if !self.copy_block(block) {
                let first = usize::from(self.predicted == Some(predicted_luma(block)));
                let end = if block.has_chroma { 3 } else { 1 };
                self.recon
                    .predict_inter_planes(&self.coder.map, block, &around, first..end);
            }
        }

        self.predicted = None;
        self.transforms.clear();
        self.levels.clear();
        self.has_chroma_error = false;
        let is_copy = residual == Residual::None && size.width() <= 64 && size.height() <= 64;
        if !is_copy {
            self.add_transforms(block, &around, residual);
        }
        block.info.skip = self.levels.is_empty();
        let result = self.coder.code_block(block);
        debug_assert_eq!(result, Ok(()));

        let levels = if self.grids.has_loop_filter() {
            self.coder.filter_levels(&block.info)
        } else {
            [0; 4]
        };
        let place = (block.row - self.origin.0, block.column - self.origin.1);
        self.grids.set_block(place, &block.info, levels);
        if is_copy {
            self.finish_copy(block);
        }
        for index in 0..self.transforms.len() {
            self.write_transform(block, index);
        }
    }

    /// Finishes an inter block without a residual, which has one transform in each plane.
    fn finish_copy(&mut self, block: &Block) {
        let size = block.info.size;
        for plane in 0..if block.has_chroma { 3 } else { 1 } {
            let tx = if plane == 0 {
                block.transforms.size
            } else {
                chroma_tx_size(size.halved(), false)
            };
            let place = self.recon.place(block, plane);
            self.recon.finish_transform(plane, place, tx);
            self.grids
                .set_transform(plane, place, tx, EdgeCell::new(tx, true, true));
        }
    }

    /// Predicts an inter block by copying it, when it moves by whole samples in all planes. Returns whether it did.
    fn copy_block(&mut self, block: &Block) -> bool {
        let mv = block.info.mvs[0];
        let index = usize::from(block.info.refs[0].abs_diff(LAST_FRAME));
        let Some(reference) = self.references[index].filter(|_| mv.row % 16 == 0 && mv.column % 16 == 0) else {
            return false;
        };
        let size = block.info.size;
        if size.width4() == 1 || size.height4() == 1 {
            return false;
        }
        let from = |position: usize, delta: i16| (position * 4).checked_add_signed(isize::from(delta) / 8);
        let (Some(from_x), Some(from_y)) = (from(block.column, mv.column), from(block.row, mv.row)) else {
            return false;
        };
        for (plane, out) in self.recon.planes.iter_mut().enumerate() {
            let shift = usize::from(plane > 0);
            let (width, height) = (size.width() >> shift, size.height() >> shift);
            let (from_x, from_y) = (from_x >> shift, from_y >> shift);
            let source = &reference.planes[plane];
            // The samples after the end are not those of the plane.
            if from_x + width > source.width || from_y + height > source.height {
                return false;
            }
            let x = ((block.column - self.origin.1) * 4) >> shift;
            let y = ((block.row - self.origin.0) * 4) >> shift;
            let rows = source.samples[from_y * source.stride + from_x..].chunks(source.stride);
            let out = out.samples[y * out.stride + x..].chunks_mut(out.stride);
            with_width!(width, W => for (out, row) in out.zip(rows).take(height) {
                // Much faster than a copy whose length is not known.
                let (out, row) = (out.first_chunk_mut::<W>(), row.first_chunk::<W>());
                *out.expect("the plane has these columns") = *row.expect("the reference has these columns");
            })
        }
        true
    }

    /// Remembers that a block has the quality of other squares, whose position is in squares of 8x8.
    ///
    /// `old` has the qualities of the reference, in rows of `columns` squares.
    /// Call it after [`write_block`](Self::write_block).
    pub fn keep_quality(&mut self, block: &Block, old: &[u8], columns: usize) {
        let mv = block.info.mvs[0];
        // The square that has the middle of the one that moves.
        let place = |position: usize, delta: i16| (position * 8 + 4).saturating_add_signed(isize::from(delta) / 8) / 8;
        let size = (block.info.size.width4() / 2, block.info.size.height4() / 2);
        let tile = (self.columns / 2, self.rows / 2);
        for row in block.row / 2..block.row / 2 + size.1 {
            for column in block.column / 2..block.column / 2 + size.0 {
                let (y, x) = (row - self.origin.0 / 2, column - self.origin.1 / 2);
                if y < tile.1 && x < tile.0 {
                    let from = place(row, mv.row) * columns + place(column, mv.column).min(columns - 1);
                    let quality = old[from.min(old.len() - 1)];
                    // Then it is coded again when it does not move any more.
                    self.qualities[y * tile.0 + x] = quality.max(if self.has_chroma_error { BAD_QUALITY } else { 0 });
                }
            }
        }
    }

    /// Goes through the transforms in the order of the stream.
    fn add_transforms(&mut self, block: &mut Block, around: &Surroundings, residual: Residual) {
        let size = block.info.size;
        let chroma_size = size.halved();
        let chroma_tx = chroma_tx_size(chroma_size, false);
        let luma_tx = block.transforms.size;
        for chunk_row in (0..size.height4()).step_by(CHUNK) {
            for chunk_column in (0..size.width4()).step_by(CHUNK) {
                for plane in 0..if block.has_chroma { 3 } else { 1 } {
                    if plane == 1 && !block.info.is_inter && size.width().max(size.height()) <= 32 {
                        self.choose_chroma(block, around);
                    }
                    let shift = usize::from(plane > 0);
                    let (size, tx) = if plane == 0 {
                        (size, luma_tx)
                    } else {
                        (chroma_size, chroma_tx)
                    };
                    let (row, column) = self.recon.place(block, plane);
                    let start = (row + (chunk_row >> shift), column + (chunk_column >> shift));
                    for y in (0..size.height4().min(CHUNK >> shift)).step_by(tx.height4()) {
                        for x in (0..size.width4().min(CHUNK >> shift)).step_by(tx.width4()) {
                            let place = (start.0 + y, start.1 + x);
                            if place.0 < self.rows >> shift && place.1 < self.columns >> shift {
                                self.add_transform(block, around, plane, place, tx, residual);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Chooses the mode of the chroma samples of an intra block, whose luma samples are done: the one of luma, their
    /// average, or chroma from luma. The sides of the block are at most 32.
    fn choose_chroma(&mut self, block: &mut Block, around: &Surroundings) {
        const DC_COST: u32 = 3 * BIT;
        /// Has the bits of the scales.
        const CFL_COST: u32 = 6 * BIT;
        /// Scale that adds the differences of luma as they are.
        const ONE: i8 = 8;
        const MAX_SCALE: f64 = 16.0;

        let costs = &self.costs;
        let tx = chroma_tx_size(block.info.size.halved(), false);
        let size = (tx.width(), tx.height());
        let count = size.0 * size.1;
        let mut parts = self.scratch[0].residual.chunks_exact_mut(count);
        let [first, second, detail] =
            std::array::from_fn(|_| parts.next().expect("a chroma block has at most 256 samples"));
        let places = [1, 2].map(|plane| self.recon.place(block, plane));
        let mut predict = |block: &Block, plane: usize, residual: &mut [i16]| {
            let (row, column) = places[plane - 1];
            let colours = &self.coder.colour_maps;
            self.recon
                .predict_intra(block, around, colours, plane, (row, column), tx);
            let source = self.source[plane].at(column * 4 + self.origin.1 * 2, row * 4 + self.origin.0 * 2);
            let Plane { samples, stride, .. } = &self.recon.planes[plane];
            let prediction = Samples::new(samples, *stride).at(column * 4, row * 4);
            subtract(source, prediction, size, residual);
        };
        let cost = |residual: &[i16]| {
            let sum = transformed_sum(residual, size);
            if count < 64 {
                costs.residual(sum * 4, 1) / 4
            } else {
                costs.residual(sum, count / 64)
            }
        };

        let mut best = (block.info.uv_mode, block.angle_deltas[1]);
        predict(block, 1, first);
        predict(block, 2, second);
        let mut best_cost = cost(first) + cost(second);
        if best_cost <= DC_COST {
            return;
        }
        if best.0 != IntraMode::Dc {
            (block.info.uv_mode, block.angle_deltas[1]) = (IntraMode::Dc, 0);
            predict(block, 1, first);
            predict(block, 2, second);
            let dc_cost = cost(first) + cost(second) + DC_COST;
            if dc_cost < best_cost {
                (best, best_cost) = ((IntraMode::Dc, 0), dc_cost);
            }
        }
        if best_cost <= CFL_COST {
            (block.info.uv_mode, block.angle_deltas[1]) = best;
            return;
        }

        // What chroma from luma adds to the average, which misses `first` and `second`.
        block.info.uv_mode = IntraMode::Cfl;
        block.cfl_alphas = [ONE; 2];
        predict(block, 1, detail);
        for (detail, missing) in detail.iter_mut().zip(&*first) {
            *detail = missing - *detail;
        }
        // The scales with the least squares of what stays.
        let energy = f64::from(product(detail, detail).max(1));
        block.cfl_alphas = [&*first, &*second].map(|missing| {
            let scale = f64::from(product(detail, missing)) * f64::from(ONE) / energy;
            scale.round().clamp(-MAX_SCALE, MAX_SCALE) as i8
        });
        if block.cfl_alphas != [0; 2] {
            let mut cfl_cost = CFL_COST;
            for (missing, scale) in [first, second].into_iter().zip(block.cfl_alphas) {
                // Close to the real prediction, but faster.
                for (missing, detail) in missing.iter_mut().zip(&*detail) {
                    *missing -= (*detail * i16::from(scale) + i16::from(ONE) / 2) >> ONE.ilog2();
                }
                cfl_cost += cost(missing);
            }
            if cfl_cost < best_cost {
                return;
            }
        }
        (block.info.uv_mode, block.angle_deltas[1]) = best;
    }

    /// Predicts the samples of an intra transform, finds its levels, and makes its samples.
    fn add_transform(
        &mut self,
        block: &Block,
        around: &Surroundings,
        plane: usize,
        place: (usize, usize),
        size: TxSize,
        residual: Residual,
    ) {
        if !block.info.is_inter {
            let colours = &self.coder.colour_maps;
            self.recon.predict_intra(block, around, colours, plane, place, size);
        }
        let mut transform = CodedTransform {
            plane,
            row: place.0,
            column: place.1,
            size,
            kind: TxType::DctDct,
            count: 0,
            start: self.levels.len(),
        };
        let is_coded = match residual {
            Residual::None => false,
            Residual::VisibleChroma => plane > 0,
            Residual::All => true,
        };
        if is_coded {
            self.add_levels(block, &mut transform, residual);
        }
        if plane == 0 && block.info.is_inter {
            let (row, column) = (place.0 % CHUNK, place.1 % CHUNK);
            let rows = self.tx_types[row..].iter_mut().take(size.height4());
            rows.for_each(|types| types[column..column + size.width4()].fill(transform.kind));
        }
        self.recon.finish_transform(plane, place, size);
        self.transforms.push(transform);
    }

    fn add_levels(&mut self, block: &Block, transform: &mut CodedTransform, part: Residual) {
        /// Mean error of the chroma samples that can be seen while they move, in 1/4.
        const VISIBLE: u32 = 32;
        let CodedTransform {
            plane,
            row,
            column,
            size,
            ..
        } = *transform;
        let (width, height) = (size.width(), size.height());
        let shift = usize::from(plane > 0);
        let (x, y) = (
            column * 4 + ((self.origin.1 * 4) >> shift),
            row * 4 + ((self.origin.0 * 4) >> shift),
        );
        let source = self.source[plane].at(x, y);
        let Plane { samples, stride, .. } = &self.recon.planes[plane];
        let prediction = Samples::new(samples, *stride).at(column * 4, row * 4);
        let Scratch {
            residual,
            coefs,
            quantized: [first, second],
        } = &mut self.scratch[0];
        let residual = &mut residual[..width * height];
        subtract(source, prediction, (width, height), residual);
        let sum = absolute_sum(residual);
        if part == Residual::VisibleChroma && sum * 4 < VISIBLE * (width * height) as u32 {
            self.has_chroma_error |= sum * 4 > (width * height) as u32;
            return;
        }
        // The basis functions of a transform are at most `2 / sqrt(count)`.
        let sum = sum >> ((size.width_log2() + size.height_log2()) / 2);
        // With a few times the limit, there are almost never levels either, and this is much faster. In a film, losing a
        // few of them does not make the colours worse.
        let factor = if plane == 0 || self.is_film { 12 } else { 10 };
        if sum * 4 <= self.zero_limit * factor {
            return;
        }

        let count = 1 << (size.coded_width_log2() + size.coded_height_log2());
        let mut second_range = LevelRange::default();
        let quantize = |kind: TxType, coefs: &mut _, out: &mut Quantized| -> LevelRange {
            forward_transform(residual, width, size, kind, coefs);
            self.quantizer.quantize(size, kind, coefs, out)
        };
        let (kind, range, chosen) = if plane > 0 {
            let luma = self.tx_types[(row << 1) % CHUNK][(column << 1) % CHUNK];
            let kind = self.coder.chroma_tx_type(block, size, luma);
            (kind, quantize(kind, coefs, first), &*first)
        } else {
            /// Squared error that is worth one bit, in 1/256 of the squared step.
            const BIT_WORTH: u32 = 12;

            let range = quantize(TxType::DctDct, coefs, first);
            let has_identity = size.largest_side() < 3 || (block.info.is_inter && size.largest_side() == 3);
            let is_usual = !has_identity || range.count < 2 || !can_be_identity(size, residual, &coefs[..count]) || {
                let cost = |bits: u32, error: u32| (bits * BIT_WORTH).saturating_add(error);
                let first_error = self.quantizer.error(size, &coefs[..count], &first.coefs[..count]);
                let first_cost = cost(level_bits(&first.levels[..count], range), first_error);
                second_range = quantize(TxType::Identity, coefs, second);
                let second_error = self.quantizer.error(size, &coefs[..count], &second.coefs[..count]);
                first_cost <= cost(level_bits(&second.levels[..count], second_range), second_error)
            };
            if is_usual {
                (TxType::DctDct, range, &*first)
            } else {
                (TxType::Identity, second_range, &*second)
            }
        };
        if range.count == 0 {
            return;
        }

        transform.kind = kind;
        transform.count = range.count;
        self.levels.extend_from_slice(&chosen.levels[..count]);
        let inverse = InverseTransform {
            coefs: &chosen.coefs,
            size,
            kind: transform.kind,
            is_lossless: false,
            rows: range.rows,
        };
        self.recon.add_residual(plane, (row, column), &inverse);
    }

    /// Writes the symbols of a transform.
    fn write_transform(&mut self, block: &Block, index: usize) {
        let CodedTransform {
            plane,
            row,
            column,
            size,
            kind,
            count,
            start,
        } = self.transforms[index];
        let first = self.recon.place(block, plane);
        let has_inner_edges = !block.info.skip || block.info.refs[0] <= INTRA_FRAME;
        let cell = EdgeCell::new(
            size,
            column == first.1 || has_inner_edges,
            row == first.0 || has_inner_edges,
        );
        self.grids.set_transform(plane, (row, column), size, cell);
        if block.info.skip {
            return;
        }

        let coder = &mut self.coder;
        let block_size = if plane == 0 {
            block.info.size
        } else {
            block.info.size.halved()
        };
        let is_whole_block = size.width() >= block_size.width() && size.height() >= block_size.height();
        let contexts = CoefContexts::new(&coder.above, &coder.left, plane, (row, column), size, is_whole_block);
        let cdfs = &mut coder.cdfs.coefs;
        code_all_zero(&mut coder.coder, cdfs, size, contexts.all_zero, count == 0);
        let (mut level_sum, mut dc_category) = (0, 0);
        if count > 0 {
            if plane == 0 {
                coder.code_tx_type(block, size, kind);
            }
            let coef_block = CoefBlock {
                size,
                kind,
                is_chroma: plane > 0,
                dc_sign_context: contexts.dc_sign,
            };
            let levels = &mut self.levels[start..];
            let cdfs = &mut coder.cdfs.coefs;
            let coder_levels = &mut coder.levels;
            let summary = code(
                &mut coder.coder,
                cdfs,
                coder_levels,
                coef_block,
                count,
                levels,
                |_, _, _| 0,
            );
            (level_sum, dc_category) = (summary.level_sum, summary.dc_category);
        }
        let shift = usize::from(plane > 0);
        let (rows, columns) = (self.rows >> shift, self.columns >> shift);
        let (above, left) = (&mut coder.above, &mut coder.left);
        above.set_coefs(plane, column, size.width4(), columns, level_sum, dc_category);
        left.set_coefs(plane, row, size.height4(), rows, level_sum, dc_category);
    }
}

/// Whether a block has chroma samples: only the last one of several small blocks does.
fn has_chroma(block: &Block) -> bool {
    let size = block.info.size;
    (size.height4() > 1 || block.row % 2 == 1) && (size.width4() > 1 || block.column % 2 == 1)
}

/// Returns about how many bits some levels take.
fn level_bits(levels: &[i32], range: LevelRange) -> u32 {
    let bits = levels.iter().map(|level| match level.unsigned_abs() {
        0 => 0,
        level => 2 + 4 * (1 + 2 * level).ilog2(),
    });
    bits.sum::<u32>() + range.count as u32
}
