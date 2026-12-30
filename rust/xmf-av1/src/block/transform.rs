//! Sizes and types of the transforms: sections 5.11.15 to 5.11.17, 5.11.40 and 5.11.47 to 5.11.48 of the specification.

use super::{Block, Coder, TileCoder};
use crate::header::TxMode;
use crate::types::{BlockSize, FilterIntraMode, IntraMode, TxSize, TxType};

/// Transform of the luma samples of an inter block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransformLeaf {
    pub size: TxSize,
    /// Position in the block, in units of 4 samples.
    pub row: u8,
    pub column: u8,
}

/// Sizes of the luma transforms of a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransformTree {
    /// `TxSize`. Intra blocks use it everywhere.
    pub size: TxSize,
    /// The transforms of an inter block without loss, in the order of the stream.
    leaves: [TransformLeaf; Self::MAX_LEAVES],
    count: u8,
}

impl Default for TransformTree {
    fn default() -> Self {
        Self {
            size: TxSize::T4x4,
            leaves: [TransformLeaf {
                size: TxSize::T4x4,
                row: 0,
                column: 0,
            }; Self::MAX_LEAVES],
            count: 0,
        }
    }
}

impl TransformTree {
    /// Largest blocks have 4 blocks of 64x64, which can be cut twice.
    const MAX_LEAVES: usize = 64;

    /// The same transform in the whole block: the largest one.
    pub fn largest(block: BlockSize) -> Self {
        let size = block.largest_tx();
        let mut tree = Self::default();
        for row in (0..block.height4()).step_by(size.height4()) {
            for column in (0..block.width4()).step_by(size.width4()) {
                tree.push(size, row, column);
            }
        }
        tree
    }

    /// The transforms of an inter block, in the order of the stream.
    pub fn leaves(&self) -> &[TransformLeaf] {
        &self.leaves[..usize::from(self.count)]
    }

    pub fn push(&mut self, size: TxSize, row: usize, column: usize) {
        self.leaves[usize::from(self.count)] = TransformLeaf {
            size,
            row: row as u8,
            column: column as u8,
        };
        self.count += 1;
        self.size = size;
    }
}

/// Types that a transform can have, in the order of the symbols: the sets of `get_tx_set()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxSet {
    DctOnly,
    Intra1,
    Intra2,
    Inter1,
    Inter2,
    Inter3,
}

impl TxSet {
    pub const fn new(size: TxSize, is_inter: bool, is_reduced: bool) -> Self {
        // 2 is for 16 samples, and 3 for 32.
        match (size.smallest_side(), size.largest_side()) {
            (_, 4..) => Self::DctOnly,
            (_, 3) if is_inter => Self::Inter3,
            (_, 3) => Self::DctOnly,
            _ if is_reduced && is_inter => Self::Inter3,
            _ if is_reduced => Self::Intra2,
            (2, _) if is_inter => Self::Inter2,
            (2, _) => Self::Intra2,
            _ if is_inter => Self::Inter1,
            _ => Self::Intra1,
        }
    }

    pub const fn types(self) -> &'static [TxType] {
        use TxType::*;
        match self {
            Self::DctOnly => &[DctDct],
            Self::Intra1 => &[Identity, DctDct, VerticalDct, HorizontalDct, AdstAdst, AdstDct, DctAdst],
            Self::Intra2 => &[Identity, DctDct, AdstAdst, AdstDct, DctAdst],
            Self::Inter1 => &[
                Identity,
                VerticalDct,
                HorizontalDct,
                VerticalAdst,
                HorizontalAdst,
                VerticalFlipAdst,
                HorizontalFlipAdst,
                DctDct,
                AdstDct,
                DctAdst,
                FlipAdstDct,
                DctFlipAdst,
                AdstAdst,
                FlipAdstFlipAdst,
                AdstFlipAdst,
                FlipAdstAdst,
            ],
            Self::Inter2 => &[
                Identity,
                VerticalDct,
                HorizontalDct,
                DctDct,
                AdstDct,
                DctAdst,
                FlipAdstDct,
                DctFlipAdst,
                AdstAdst,
                FlipAdstFlipAdst,
                AdstFlipAdst,
                FlipAdstAdst,
            ],
            Self::Inter3 => &[Identity, DctDct],
        }
    }
}

/// Returns the size of the chroma transforms: `get_tx_size()`. `size` is the one of the block in the chroma planes.
pub const fn chroma_tx_size(size: BlockSize, is_lossless: bool) -> TxSize {
    if is_lossless {
        return TxSize::T4x4;
    }
    let largest = size.largest_tx();
    let width = if largest.width_log2() > 5 {
        5
    } else {
        largest.width_log2()
    };
    let height = if largest.height_log2() > 5 {
        5
    } else {
        largest.height_log2()
    };
    TxSize::from_log2(width as u8, height as u8)
}

impl<C: Coder> TileCoder<'_, C> {
    /// `read_block_tx_size()`
    pub(super) fn code_tx_sizes(&mut self, block: &mut Block) {
        let size = block.info.size;
        let (is_inter, skip) = (block.info.is_inter, block.info.skip);
        let selects = self.frame.header.tx_mode == TxMode::Select && size != BlockSize::B4x4 && !block.is_lossless;
        let (row, column) = self.offsets(block.row, block.column);
        let (rows, columns) = (row..row + size.height4(), column..column + size.width4());

        if selects && is_inter && !skip {
            let given = block.transforms;
            let mut given = given.leaves().iter();
            block.transforms = TransformTree::default();
            let largest = size.largest_tx();
            for row in (0..size.height4()).step_by(largest.height4()) {
                for column in (0..size.width4()).step_by(largest.width4()) {
                    self.code_tx_tree(block, &mut given, (row, column), largest, 0);
                }
            }
            return;
        }

        let mut tx_size = if block.is_lossless {
            TxSize::T4x4
        } else {
            size.largest_tx()
        };
        if selects && !is_inter {
            tx_size = self.code_tx_depth(block, tx_size);
        }
        if is_inter {
            block.transforms = TransformTree::largest(size);
        }
        block.transforms.size = tx_size;
        // The next blocks look at the size of the block when it has no transforms.
        let (width, height) = if skip && is_inter {
            (size.width(), size.height())
        } else {
            (tx_size.width(), tx_size.height())
        };
        self.above.tx_sides[columns].fill(width as u8);
        self.left.tx_sides[rows].fill(height as u8);
    }

    /// `tx_depth`: how many times the largest transform is cut.
    fn code_tx_depth(&mut self, block: &Block, largest: TxSize) -> TxSize {
        let around = self.neighbours(block.row, block.column);
        let (row, column) = self.offsets(block.row, block.column);
        let above = match around.above {
            Some(above) if above.is_inter => above.size.width(),
            Some(_) => usize::from(self.above.tx_sides[column]),
            None => 0,
        };
        let left = match around.left {
            Some(left) if left.is_inter => left.size.height(),
            Some(_) => usize::from(self.left.tx_sides[row]),
            None => 0,
        };
        let context = usize::from(above >= largest.width()) + usize::from(left >= largest.height());

        let sizes = [largest, largest.split(), largest.split().split()];
        // `Max_Tx_Depth`: how many times it can be cut until 4x4.
        let mut depth = 0;
        let mut size = largest;
        while size != TxSize::T4x4 {
            size = size.split();
            depth += 1;
        }
        let sizes = &sizes[..if depth == 1 { 2 } else { 3 }];
        let cdf = &mut self.cdfs.modes.tx_depth[depth.min(4) - 1][context];
        self.coder.choice(cdf, sizes, block.transforms.size)
    }

    /// `read_var_tx_size()`. The position is the one in the block, and `given` are the leaves to write.
    fn code_tx_tree(
        &mut self,
        block: &mut Block,
        given: &mut std::slice::Iter<'_, TransformLeaf>,
        (row, column): (usize, usize),
        size: TxSize,
        depth: u32,
    ) {
        if block.row + row >= self.frame.rows || block.column + column >= self.frame.columns {
            return;
        }
        let (tile_row, tile_column) = self.offsets(block.row + row, block.column + column);
        let is_split = size != TxSize::T4x4 && depth < 2 && {
            let above = usize::from(self.above.tx_sides[tile_column]) < size.width();
            let left = usize::from(self.left.tx_sides[tile_row]) < size.height();
            let block_size = block.info.size;
            let largest_side = block_size.width4_log2().max(block_size.height4_log2()).min(4);
            let context = usize::from(size.largest_side() != largest_side) * 3
                + (4 - largest_side) * 6
                + usize::from(above)
                + usize::from(left);
            let next = given.clone().next();
            let is_split = !C::IS_READER && next.is_some_and(|leaf| leaf.size != size);
            self.coder.flag(&mut self.cdfs.modes.splits_tx[context], is_split)
        };
        if is_split {
            let part = size.split();
            for row in (row..row + size.height4()).step_by(part.height4()) {
                for column in (column..column + size.width4()).step_by(part.width4()) {
                    self.code_tx_tree(block, given, (row, column), part, depth + 1);
                }
            }
        } else {
            given.next();
            block.transforms.push(size, row, column);
            self.above.tx_sides[tile_column..tile_column + size.width4()].fill(size.width() as u8);
            self.left.tx_sides[tile_row..tile_row + size.height4()].fill(size.height() as u8);
        }
    }

    /// `transform_type()`: type of a luma transform that has coefficients.
    pub fn code_tx_type(&mut self, block: &Block, size: TxSize, kind: TxType) -> TxType {
        let header = self.frame.header;
        let set = TxSet::new(size, block.info.is_inter, header.has_reduced_tx_set);
        if set == TxSet::DctOnly || header.quantizer_index(block.info.segment, header.quant.base_index) == 0 {
            return TxType::DctDct;
        }
        let side = size.smallest_side();
        let mode = match block.filter_intra {
            None => block.info.y_mode,
            Some(FilterIntraMode::Dc | FilterIntraMode::Paeth) => IntraMode::Dc,
            Some(FilterIntraMode::Vertical) => IntraMode::Vertical,
            Some(FilterIntraMode::Horizontal) => IntraMode::Horizontal,
            Some(FilterIntraMode::D157) => IntraMode::D157,
        };
        let cdfs = &mut self.cdfs.modes;
        let coder = &mut self.coder;
        match set {
            TxSet::DctOnly => TxType::DctDct,
            TxSet::Intra1 => coder.choice(&mut cdfs.intra_tx_set1[side][mode.index()], set.types(), kind),
            TxSet::Intra2 => coder.choice(&mut cdfs.intra_tx_set2[side][mode.index()], set.types(), kind),
            TxSet::Inter1 => coder.choice(&mut cdfs.inter_tx_set1[side], set.types(), kind),
            TxSet::Inter2 => coder.choice(&mut cdfs.inter_tx_set2, set.types(), kind),
            TxSet::Inter3 => coder.choice(&mut cdfs.inter_tx_set3[side], set.types(), kind),
        }
    }

    /// `compute_tx_type()` for the chroma planes. `luma` is the type of the luma transform at the same place.
    pub fn chroma_tx_type(&self, block: &Block, size: TxSize, luma: TxType) -> TxType {
        if block.is_lossless {
            return TxType::DctDct;
        }
        let is_inter = block.info.is_inter;
        let kind = if is_inter { luma } else { block.info.uv_mode.tx_type() };
        let set = TxSet::new(size, is_inter, self.frame.header.has_reduced_tx_set);
        if set.types().contains(&kind) {
            kind
        } else {
            TxType::DctDct
        }
    }
}
