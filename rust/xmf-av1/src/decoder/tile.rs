//! Decodes a tile: `decode_tile()` in section 5.11.2 of the specification and the parts below it.

use std::ops::Range;

use crate::block::coefficients::{code, code_all_zero, CoefBlock};
use crate::block::{
    Block, BlockMap, CoefContexts, FrameInfo, RestorationFilter, RestorationUnit, TileCoder, TileMemory,
};
use crate::entropy::{Cdfs, RangeDecoder};
use crate::error::{DecodeError, Result};
use crate::filter::{EdgeCell, RowBuffer};
use crate::memory::{filled, OutOfMemory};
use crate::picture::Grid;
use crate::recon::{Dequantizer, Reconstruction, ReferenceList, Scratch, Surroundings};
use crate::sample::Sample;
use crate::transform::InverseTransform;
use crate::types::{BlockSize, Partition, TxSize, TxType, INTRA_FRAME};

/// The largest number of coefficients in a transform.
const MAX_COEFS: usize = 32 * 32;

/// What a tile gives to the frame.
#[derive(Debug)]
pub struct DecodedTile<S> {
    pub cdfs: Cdfs,
    pub restoration: Vec<RestorationUnit>,
    pub parts: TileParts<S>,
}

impl<S> DecodedTile<S> {
    /// First row and column, in units of 4 samples.
    pub fn start(&self) -> (usize, usize) {
        let blocks = &self.parts.blocks;
        (blocks.rows().start, blocks.columns().start)
    }
}

/// What stays of the blocks of a tile. The memory can be the one of any other tile.
#[derive(Debug)]
pub struct TileParts<S> {
    pub blocks: BlockMap,
    /// By blocks of 4x4. Empty when the frame has no segments.
    pub segments: Grid<u8>,
    /// All rows of the tile, unless they went to the filters.
    pub rows: RowBuffer<S>,
}

impl<S> Default for TileParts<S> {
    fn default() -> Self {
        Self {
            blocks: BlockMap::default(),
            segments: Grid::default(),
            rows: RowBuffer::default(),
        }
    }
}

/// Takes each row of superblocks when it is done, and gives the memory of another one.
pub type NextRows<'a, S> = &'a mut dyn FnMut(RowBuffer<S>) -> std::result::Result<RowBuffer<S>, OutOfMemory>;

/// Memory for the work on a tile, which another one can use after it.
#[derive(Debug)]
pub struct WorkMemory<S> {
    coder: TileMemory,
    scratch: Scratch<S>,
    coefs: Vec<i32>,
    /// Samples of each plane above the next superblocks.
    line: [Vec<S>; 3],
}

impl<S: Sample> WorkMemory<S> {
    pub fn new() -> Result<Self> {
        Ok(Self {
            coder: TileMemory::new()?,
            scratch: Scratch::new()?,
            coefs: filled(0, MAX_COEFS)?,
            line: Default::default(),
        })
    }
}

struct TileDecoder<'a, 'data, S> {
    coder: TileCoder<'a, RangeDecoder<'data>>,
    recon: Reconstruction<'a, S>,
    /// The rows that are being decoded. Their planes are in `recon`.
    rows: RowBuffer<S>,
    segments: Grid<u8>,
    /// First row and column of the tile.
    origin: (usize, usize),
    /// Coefficients of a transform. They are zeros between two transforms.
    coefs: Vec<i32>,
    /// Types of the luma transforms in a block of 64x64, for each block of 4x4.
    tx_types: [[TxType; 16]; 16],
}

/// Decodes the tile that has these rows and columns, in units of 4 samples.
///
/// With `next_rows`, which is only for a tile as large as the frame, the samples go there. `parts` gives the memory. Also
/// returns the memory for another tile.
pub fn decode_tile<'a, S: Sample>(
    frame: &'a FrameInfo<'a>,
    references: &'a ReferenceList<'a, S>,
    (rows, columns): (Range<usize>, Range<usize>),
    data: &[u8],
    cdfs: Cdfs,
    parts: TileParts<S>,
    mut next_rows: Option<NextRows<'_, S>>,
    memory: WorkMemory<S>,
) -> Result<(DecodedTile<S>, WorkMemory<S>)> {
    let origin = (rows.start, columns.start);
    let reader = RangeDecoder::new(data, frame.header.updates_cdfs);
    let segments_size = if frame.header.segmentation.is_enabled {
        (rows.len(), columns.len())
    } else {
        (0, 0)
    };
    let mut segments = parts.segments;
    segments.reset(segments_size.0, segments_size.1, 0)?;
    let mut tile = TileDecoder {
        coder: TileCoder::with_memory(
            frame,
            rows.clone(),
            columns.clone(),
            reader,
            cdfs,
            parts.blocks,
            memory.coder,
        )?,
        recon: Reconstruction::with_scratch(frame, references, origin, memory.scratch),
        rows: parts.rows,
        segments,
        origin,
        coefs: memory.coefs,
        tx_types: [[TxType::DctDct; 16]; 16],
    };
    if next_rows.is_none() {
        tile.rows.start_tile(frame, rows.len(), columns.len())?;
        tile.recon.set_planes(std::mem::take(&mut tile.rows.planes), 0, 0);
    }

    let superblock = if frame.sequence.has_128x128_superblocks {
        BlockSize::B128x128
    } else {
        BlockSize::B64x64
    };
    let mut line = memory.line;
    for row in rows.clone().step_by(superblock.height4()) {
        if next_rows.is_some() {
            tile.start_rows(row, &line)?;
        }
        tile.coder.start_row()?;
        for column in columns.clone().step_by(superblock.width4()) {
            tile.coder.start_superblock()?;
            tile.recon.start_superblock(&tile.coder.map, row, column);
            tile.coder
                .code_restoration(row, column, |_, _, _| RestorationFilter::None)?;
            tile.decode_partition(row, column, superblock)?;
            let place = (row - origin.0 - tile.rows.first_row, column - origin.1);
            tile.rows.grids.set_cdef(place, superblock, tile.coder.cdef_indices);
        }
        if let Some(next_rows) = &mut next_rows {
            tile.rows.planes = std::mem::take(&mut tile.recon.planes);
            if row + superblock.height4() < rows.end {
                tile.rows.save_last_line(&mut line)?;
            }
            tile.rows = next_rows(tile.rows)?;
        }
    }
    if !tile.coder.coder.has_valid_end() {
        return Err(DecodeError::Corrupt("a tile does not end where it should"));
    }
    if next_rows.is_none() {
        tile.rows.planes = std::mem::take(&mut tile.recon.planes);
    }
    let cdfs = tile.coder.cdfs.clone();
    let restoration = std::mem::take(&mut tile.coder.restoration);
    let (blocks, coder) = tile.coder.finish();
    let decoded = DecodedTile {
        cdfs,
        restoration,
        parts: TileParts {
            blocks,
            segments: tile.segments,
            rows: tile.rows,
        },
    };
    let memory = WorkMemory {
        coder,
        scratch: tile.recon.into_scratch(),
        coefs: tile.coefs,
        line,
    };
    Ok((decoded, memory))
}

impl<S: Sample> TileDecoder<'_, '_, S> {
    /// Prepares the memory for a row of superblocks. `line` has the samples above it.
    fn start_rows(&mut self, row: usize, line: &[Vec<S>; 3]) -> Result<()> {
        self.rows.start_superblocks(self.coder.frame, row)?;
        if row > 0 {
            self.rows.set_line_above(self.coder.frame, line);
        }
        let planes = std::mem::take(&mut self.rows.planes);
        self.recon.set_planes(planes, row, self.rows.margin);
        Ok(())
    }

    fn decode_partition(&mut self, row: usize, column: usize, square: BlockSize) -> Result<()> {
        let frame = self.coder.frame;
        if row >= frame.rows || column >= frame.columns {
            return Ok(());
        }
        let partition = self.coder.code_partition(row, column, square, Partition::None)?;
        let blocks = partition
            .blocks(square)
            .ok_or(DecodeError::Corrupt("a block has a wrong partition"))?;
        for (row_offset, column_offset, size) in blocks {
            let (row, column) = (row + row_offset, column + column_offset);
            if partition == Partition::Split {
                self.decode_partition(row, column, size)?;
            } else if row < frame.rows && column < frame.columns {
                self.decode_block(row, column, size)?;
            }
        }
        Ok(())
    }

    fn decode_block(&mut self, row: usize, column: usize, size: BlockSize) -> Result<()> {
        let mut block = Block::new(row, column, size);
        self.coder.code_block(&mut block)?;

        let levels = if self.rows.grids.has_loop_filter() {
            self.coder.filter_levels(&block.info)
        } else {
            [0; 4]
        };
        let place = (row - self.origin.0, column - self.origin.1);
        self.segments
            .fill(place, (size.height4(), size.width4()), block.info.segment);
        let place = (place.0 - self.rows.first_row, place.1);
        self.rows.grids.set_block(place, &block.info, levels);

        let around = self.recon.surroundings(&self.coder.map, &block);
        if block.info.is_inter {
            self.recon.predict_inter(&self.coder.map, &block, &around);
        }
        self.decode_residual(&block, &around);
        Ok(())
    }

    /// `residual()`
    fn decode_residual(&mut self, block: &Block, around: &Surroundings) {
        /// Side of a block of 64x64.
        const CHUNK: usize = 16;

        let colour = &self.coder.frame.sequence.colour;
        let (x, y) = (usize::from(colour.subsampling_x), usize::from(colour.subsampling_y));
        let size = block.info.size;
        let chroma_size = if x == 1 { size.halved() } else { size };
        let chroma_tx = crate::block::chroma_tx_size(chroma_size, block.is_lossless);
        let quantizers = if block.info.skip {
            // There are no coefficients.
            [Dequantizer::default(); 3]
        } else {
            [0, 1, 2].map(|plane| self.recon.dequantizer(block, plane))
        };
        let has_leaves = block.info.is_inter && !block.is_lossless;
        let mut leaves = block.transforms.leaves().iter().peekable();

        for chunk_row in (0..size.height4()).step_by(CHUNK) {
            for chunk_column in (0..size.width4()).step_by(CHUNK) {
                let (row, column) = self.recon.place(block, 0);
                if has_leaves {
                    let is_in_chunk = |row: u8, column: u8| {
                        (usize::from(row) & !(CHUNK - 1), usize::from(column) & !(CHUNK - 1))
                            == (chunk_row, chunk_column)
                    };
                    while let Some(leaf) = leaves.next_if(|leaf| is_in_chunk(leaf.row, leaf.column)) {
                        let place = (row + usize::from(leaf.row), column + usize::from(leaf.column));
                        self.decode_transform(block, around, 0, place, leaf.size, &quantizers[0]);
                    }
                } else {
                    let size = (size.height4().min(CHUNK), size.width4().min(CHUNK));
                    let start = (row + chunk_row, column + chunk_column);
                    self.decode_transforms(block, around, 0, start, size, block.transforms.size, &quantizers[0]);
                }
                if !block.has_chroma {
                    continue;
                }
                let size = (
                    chroma_size.height4().min(CHUNK >> y),
                    chroma_size.width4().min(CHUNK >> x),
                );
                for plane in 1..3 {
                    let (row, column) = self.recon.place(block, plane);
                    let start = (row + (chunk_row >> y), column + (chunk_column >> x));
                    self.decode_transforms(block, around, plane, start, size, chroma_tx, &quantizers[plane]);
                }
            }
        }
    }

    /// Decodes the same transforms in a rectangle of a plane. The positions and sizes are in units of 4 samples.
    fn decode_transforms(
        &mut self,
        block: &Block,
        around: &Surroundings,
        plane: usize,
        (row, column): (usize, usize),
        (height, width): (usize, usize),
        size: TxSize,
        quantizer: &Dequantizer,
    ) {
        for y in (0..height).step_by(size.height4()) {
            for x in (0..width).step_by(size.width4()) {
                self.decode_transform(block, around, plane, (row + y, column + x), size, quantizer);
            }
        }
    }

    /// `transform_block()`
    fn decode_transform(
        &mut self,
        block: &Block,
        around: &Surroundings,
        plane: usize,
        (row, column): (usize, usize),
        size: TxSize,
        quantizer: &Dequantizer,
    ) {
        let frame = self.coder.frame;
        let colour = &frame.sequence.colour;
        let (x, y) = if plane == 0 {
            (0, 0)
        } else {
            (u32::from(colour.subsampling_x), u32::from(colour.subsampling_y))
        };
        let end = ((frame.rows - self.origin.0) >> y, (frame.columns - self.origin.1) >> x);
        if row >= end.0 || column >= end.1 {
            return;
        }
        if !block.info.is_inter {
            let colours = &self.coder.colour_maps;
            self.recon
                .predict_intra(block, around, colours, plane, (row, column), size);
        }
        if !block.info.skip {
            self.decode_coefs(block, plane, (row, column), end, size, quantizer);
        }
        self.recon.finish_transform(plane, (row, column), size);

        // The edges inside of a block are only filtered when it has a residual, or intra prediction.
        let start = self.recon.place(block, plane);
        let has_inner_edges = !block.info.skip || block.info.refs[0] <= INTRA_FRAME;
        let cell = EdgeCell::new(
            size,
            column == start.1 || has_inner_edges,
            row == start.0 || has_inner_edges,
        );
        let row = row - (self.rows.first_row >> y);
        self.rows.grids.set_transform(plane, (row, column), size, cell);
    }

    /// `coeffs()`, then `reconstruct()`
    fn decode_coefs(
        &mut self,
        block: &Block,
        plane: usize,
        (row, column): (usize, usize),
        end: (usize, usize),
        size: TxSize,
        quantizer: &Dequantizer,
    ) {
        let coder = &mut self.coder;
        let colour = &coder.frame.sequence.colour;
        let block_size = if plane > 0 && colour.subsampling_x {
            block.info.size.halved()
        } else {
            block.info.size
        };
        let is_whole_block = size.width() >= block_size.width() && size.height() >= block_size.height();
        let contexts = CoefContexts::new(&coder.above, &coder.left, plane, (row, column), size, is_whole_block);
        let cdfs = &mut coder.cdfs.coefs;
        let is_all_zero = code_all_zero(&mut coder.coder, cdfs, size, contexts.all_zero, true);

        let mut kind = TxType::DctDct;
        if plane == 0 {
            if !is_all_zero {
                kind = coder.code_tx_type(block, size, kind);
            }
            if block.info.is_inter && block.has_chroma {
                let (row, column) = (row & 15, column & 15);
                let rows = self.tx_types[row..].iter_mut().take(size.height4());
                rows.for_each(|types| types[column..column + size.width4()].fill(kind));
            }
        } else if !is_all_zero {
            let (x, y) = (u32::from(colour.subsampling_x), u32::from(colour.subsampling_y));
            // Small blocks have the chroma samples of the blocks before, but their own transform.
            let luma = (
                (row << y).max(block.row - self.origin.0) & 15,
                (column << x).max(block.column - self.origin.1) & 15,
            );
            kind = coder.chroma_tx_type(block, size, self.tx_types[luma.0][luma.1]);
        }
        if is_all_zero {
            coder.above.set_coefs(plane, column, size.width4(), end.1, 0, 0);
            coder.left.set_coefs(plane, row, size.height4(), end.0, 0, 0);
            return;
        }

        let coef_block = CoefBlock {
            size,
            kind,
            is_chroma: plane > 0,
            dc_sign_context: contexts.dc_sign,
        };
        let quantizer = quantizer.transform(size, kind);
        let coefs = &mut self.coefs;
        let finish =
            |position: usize, level: u32, is_negative: bool| quantizer.coefficient(position, level, is_negative);
        let cdfs = &mut coder.cdfs.coefs;
        let summary = code(&mut coder.coder, cdfs, &mut coder.levels, coef_block, 0, coefs, finish);
        let (level_sum, dc_category) = (summary.level_sum, summary.dc_category);
        coder
            .above
            .set_coefs(plane, column, size.width4(), end.1, level_sum, dc_category);
        coder
            .left
            .set_coefs(plane, row, size.height4(), end.0, level_sum, dc_category);

        let transform = InverseTransform {
            coefs,
            size,
            kind,
            is_lossless: block.is_lossless,
            rows: summary.last_row + 1,
        };
        self.recon.add_residual(plane, (row, column), &transform);
        self.coefs[..1 << (size.coded_width_log2() + size.coded_height_log2())].fill(0);
    }
}
