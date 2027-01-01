//! Chooses how to code each part of a tile.

use std::ops::Range;

use super::analysis::{palette_bits, Analysis, Colours, Origin, Pictures, Square, MOTIONS, SQUARE};
use super::coding::{BlockWriter, Residual, TileMemory, WrittenTile};
use super::costs::{Costs, BIT};
use super::direction::Direction;
use super::distortion::{lost_energy, subtract, transformed_sum};
use super::history::MAX_OLDER;
use super::memory::{boxed, filled, Boxed, OutOfMemory};
use super::motion::MotionSearch;
use super::moves::Move;
use super::palette::{Histogram, Palette};
use super::samples::Samples;
use crate::block::{Block, ColourMap, FrameInfo, MAX_COLOURS};
use crate::entropy::Cdfs;
use crate::recon::{ReferenceList, Surroundings};
use crate::types::{BlockSize, IntraMode, MotionVector, MvMode, Partition, RefFrame, INTRA_FRAME, LAST_FRAME, NO_REF};

/// Side of a superblock, in units of 4 samples.
const SUPERBLOCK: usize = 16;

/// The sizes of the squares of each level.
const SIZES: [BlockSize; 4] = [BlockSize::B8x8, BlockSize::B16x16, BlockSize::B32x32, BlockSize::B64x64];
/// Cost of cutting a square, without its parts.
const SPLIT_COST: u32 = 2 * BIT;

/// The pictures of a frame, and what is known about them.
#[derive(Debug, Clone, Copy)]
pub struct FrameInput<'a> {
    pub pictures: Pictures<'a>,
    pub analysis: &'a Analysis,
    /// The quantizer of each square of 8x8 of the previous picture, then of the older ones.
    pub qualities: [&'a [u8]; 1 + MAX_OLDER],
    /// Whether this is a single picture: it has more time than a frame of a recording.
    pub is_single: bool,
}

/// Kinds of blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Choice {
    /// Smaller blocks.
    #[default]
    Split,
    /// The same samples as somewhere in the previous picture.
    Copy,
    Palette,
    /// A prediction and a residual.
    Residual,
}

/// The best way to code a square, before it is tried.
#[derive(Debug, Clone, Copy, Default)]
struct Node {
    square: Square,
    /// Costs of the residual: for intra prediction, then for each motion of [`Square::differences`].
    residuals: [u32; 1 + MOTIONS],
    /// The largest cost that each of them has in a square of 8x8, or between two parts.
    worst: [u32; 1 + MOTIONS],
    choice: Choice,
    cost: u32,
    /// The palette, when it was already needed for the choice.
    palette: Option<Palette>,
    /// Whether the search has already found that no direction is good.
    has_no_direction: bool,
}

/// Choices for all the squares of a superblock.
#[derive(Debug, Clone)]
struct Tree {
    /// Squares of 8x8, 16x16, 32x32 and 64x64.
    levels: [[Node; 64]; 4],
}

/// How to code a block.
#[derive(Debug, Clone)]
struct Plan {
    block: Block,
    cost: u32,
}

struct TileEncoder<'a> {
    writer: BlockWriter<'a>,
    frame: &'a FrameInfo<'a>,
    input: FrameInput<'a>,
    source: Samples<'a>,
    /// Luma samples of the reference.
    reference: Option<Samples<'a>>,
    costs: Costs,
    tree: Boxed<Tree>,
    residual: Vec<i16>,
}

/// Codes the tile that has these rows and columns, in units of 4 samples.
pub fn encode_tile<'a>(
    frame: &'a FrameInfo<'a>,
    references: &'a ReferenceList<'a, u8>,
    (rows, columns): (Range<usize>, Range<usize>),
    input: &FrameInput<'a>,
    cdfs: Cdfs,
    memory: TileMemory,
) -> Result<WrittenTile, OutOfMemory> {
    let source = input.pictures.source.planes;
    let costs = Costs::new(frame.header.quant.base_index);
    let writer = BlockWriter::new(frame, references, (rows.clone(), columns.clone()), source, cdfs, memory)?;
    let mut tile = TileEncoder {
        writer,
        frame,
        input: *input,
        source: source[0],
        reference: input.pictures.previous.map(|(_, decoded)| decoded),
        costs,
        tree: boxed(Tree {
            levels: [[Node::default(); 64]; 4],
        })?,
        residual: filled(0, 64 * 64)?,
    };
    for row in rows.clone().step_by(SUPERBLOCK) {
        tile.writer.coder.start_row()?;
        for column in columns.clone().step_by(SUPERBLOCK) {
            tile.writer.start_superblock()?;
            tile.writer.coder.start_superblock()?;
            tile.writer.recon.start_superblock(&tile.writer.coder.map, row, column);
            tile.writer.is_film = input.analysis.has_film_at(row / 2, column / 2);
            tile.choose(row, column);
            if input.is_single {
                tile.search((row, column), (0, 0), 3);
                // The search has filled the picture with samples of the source.
                tile.writer.recon.start_superblock(&tile.writer.coder.map, row, column);
            }
            tile.encode_square((row, column), (0, 0), 3);
            let place = (row - rows.start, column - columns.start);
            let indices = tile.writer.coder.cdef_indices;
            tile.writer.grids.set_cdef(place, BlockSize::B64x64, indices);
        }
    }
    Ok(tile.writer.finish())
}

impl TileEncoder<'_> {
    /// Chooses the blocks of a superblock, from the smallest ones.
    fn choose(&mut self, row: usize, column: usize) {
        /// Most bits for a square of 8x8 in a transform of 64x64, which only has a quarter of the coefficients.
        const MAX_WORST_COST: u32 = 8 * BIT;

        let is_unchanged = self.input.pictures.previous.is_some()
            && self
                .input
                .pictures
                .changes
                .superblock(row / SUPERBLOCK, column / SUPERBLOCK)
                == 0
            && !self.input.analysis.is_refined(row / 2, column / 2);
        if is_unchanged {
            self.tree[0].levels[3][0] = Node {
                square: Square {
                    origin: Origin::Unchanged,
                    ..Square::default()
                },
                choice: Choice::Copy,
                ..Node::default()
            };
            // A block that crosses the end of the picture can still be cut: its parts are the same.
            if row + SUPERBLOCK <= self.frame.rows && column + SUPERBLOCK <= self.frame.columns {
                return;
            }
        } else if let Some(origin) = self.whole_copy(row, column) {
            self.tree[0].levels[3][0] = Node {
                square: Square {
                    origin,
                    ..Square::default()
                },
                choice: Choice::Copy,
                ..Node::default()
            };
            return;
        }
        for index in 0..64 {
            let square = *self.input.analysis.square(row / 2 + index / 8, column / 2 + index % 8);
            let place = (row + index / 8 * 2, column + index % 8 * 2);
            // Costs of the copied squares with another prediction. They are not known, but a copy is better.
            const NOT_COPIED: u32 = 200 * BIT;
            let mut residuals = match square.origin {
                Origin::Outside => [0; 1 + MOTIONS],
                _ => [NOT_COPIED; 1 + MOTIONS],
            };
            match square.origin {
                Origin::New => {
                    let sums = std::iter::once(square.detail).chain(square.differences);
                    for (cost, sum) in residuals.iter_mut().zip(sums) {
                        *cost = self.costs.residual(sum, 1);
                    }
                }
                Origin::Unchanged => residuals[1] = 0,
                Origin::Moved(motion) => {
                    // The last cost is for the motion of the superblock.
                    if let Some(cost) = residuals[2..MOTIONS].get_mut(usize::from(motion)) {
                        *cost = 0;
                    }
                }
                Origin::Older(_) | Origin::Outside => {}
            }
            self.tree[0].levels[0][index] = self.whole(square, residuals, place, 0);
            self.tree[0].levels[0][index].worst = residuals;
        }
        for level in 1..4 {
            let side = 8 >> level;
            for index in 0..side * side {
                let (y, x) = (index / side, index % side);
                let first = 4 * y * side + 2 * x;
                let below = &self.tree[0].levels[level - 1];
                let parts = [0, 1, 2 * side, 2 * side + 1].map(|offset| &below[first + offset]);
                let cost = SPLIT_COST + parts.iter().map(|part| part.cost).sum::<u32>();
                let square = Square::merge(parts.map(|part| &part.square));
                let place = (row + (y << level) * 2, column + (x << level) * 2);
                let (mut residuals, mut worst) = ([0; 1 + MOTIONS], [0; 1 + MOTIONS]);
                for part in parts {
                    for (sum, cost) in residuals.iter_mut().zip(part.residuals) {
                        *sum += cost;
                    }
                    let step = self.costs.residual(part.square.step(square.mean, level - 1), 1);
                    residuals[0] += step;
                    worst[0] = worst[0].max(step);
                    for (worst, cost) in worst.iter_mut().zip(part.worst) {
                        *worst = cost.max(*worst);
                    }
                }
                if level == 3 {
                    // An edge is lost there, even when the rest of the block is flat.
                    for (cost, worst) in residuals.iter_mut().zip(worst) {
                        if worst > MAX_WORST_COST {
                            *cost = u32::MAX;
                        }
                    }
                }
                let mut node = self.whole(square, residuals, place, level);
                node.worst = worst;
                let is_inside = |size: usize| place.0 + size <= self.frame.rows && place.1 + size <= self.frame.columns;
                // The stream cannot have a block whose second half is outside. And only blocks that are inside can have a
                // motion: the others would be coded again without the previous picture.
                let can_be_whole = if node.choice == Choice::Residual && self.reference.is_some() {
                    is_inside(2 << level)
                } else {
                    is_inside((1 << level) + 1)
                };
                if !can_be_whole || cost < node.cost {
                    (node.choice, node.cost) = (Choice::Split, cost);
                }
                self.tree[0].levels[level][index] = node;
            }
        }
    }

    /// Returns where the samples of a superblock are, when all of them come from the same place.
    fn whole_copy(&self, row: usize, column: usize) -> Option<Origin> {
        let square = |index: usize| {
            self.input
                .analysis
                .square(row / 2 + index / 8, column / 2 + index % 8)
                .origin
        };
        let origin = square(0);
        let is_copy = !matches!(origin, Origin::New | Origin::Outside);
        (is_copy && (1..64).all(|index| square(index) == origin)).then_some(origin)
    }

    /// Returns the best way to code a square as one block.
    fn whole(
        &self,
        square: Square,
        residuals: [u32; 1 + MOTIONS],
        (row, column): (usize, usize),
        level: usize,
    ) -> Node {
        /// Most colours of blocks that can be text.
        const MAX_USED: usize = 40;
        const COPY_COST: u32 = BIT;
        const MODE_COST: u32 = 4 * BIT;
        /// Most bits for each square of 8x8 with a transform of 64x64, which only has a quarter of the coefficients.
        const MAX_LARGE_COST: u32 = BIT;
        /// Larger transforms are worse for text than what the costs say, in 1/16.
        const SIZE_FACTORS: [u32; 4] = [16, 18, 20, 20];
        const FILM_FACTORS: [u32; 4] = [16, 17, 17, 17];

        let node = |choice: Choice, cost: u32| Node {
            square,
            residuals,
            choice,
            cost,
            palette: None,
            ..Node::default()
        };
        match square.origin {
            Origin::New => {}
            // Any block is good there, because it is not seen.
            Origin::Outside => return node(Choice::Copy, 0),
            _ => return node(Choice::Copy, COPY_COST),
        }
        let best = residuals.into_iter().fold(u32::MAX, u32::min);
        let residual = if level == 3 && best > 64 * MAX_LARGE_COST {
            u32::MAX
        } else {
            let is_film = square.is_film(1 << (2 * level)) && self.input.analysis.has_film_at(row / 2, column / 2);
            let factors = if is_film { FILM_FACTORS } else { SIZE_FACTORS };
            MODE_COST + best / 16 * factors[level]
        };
        let colours = square.colours.count();
        if colours < 2 {
            return node(Choice::Residual, residual);
        }
        let palette = BIT * palette_bits(colours.min(MAX_COLOURS), square.edges);
        if palette >= residual {
            return node(Choice::Residual, residual);
        }
        if colours <= MAX_COLOURS {
            return node(Choice::Palette, palette);
        }
        // The other palettes have errors.
        if colours <= MAX_USED && level < 2 {
            if let Some(found) = self.find_palette(row, column, SQUARE << level, square.colours) {
                let palette = palette + self.costs.error(found.error);
                if palette < residual {
                    return Node {
                        palette: Some(found),
                        ..node(Choice::Palette, palette)
                    };
                }
            }
        }
        node(Choice::Residual, residual)
    }

    /// Finds the colours of a square.
    fn find_palette(&self, row: usize, column: usize, side: usize, colours: Colours) -> Option<Palette> {
        let source = self.source.at(column * 4, row * 4);
        Palette::exact(colours).or_else(|| Histogram::new(source, (side, side), colours).palette(MAX_COLOURS))
    }

    /// Chooses again the sizes of the blocks in a square, with their real predictions, and returns their cost. The
    /// position is the one of [`Self::encode_square`].
    ///
    /// The blocks around are not coded yet, so the predictions come from the samples of the source.
    fn search(&mut self, origin: (usize, usize), (y, x): (usize, usize), level: usize) -> u32 {
        /// Costs of whole squares of each level that are good enough: they are not cut.
        const GOOD_COSTS: [u32; 4] = [0, 40 * BIT, 100 * BIT, 400 * BIT];
        /// Cost of a cut, whose parts also have more chroma blocks.
        const CUT_COST: u32 = 5 * BIT;

        let (row, column) = (origin.0 + (y << level) * 2, origin.1 + (x << level) * 2);
        if row >= self.frame.rows || column >= self.frame.columns {
            return 0;
        }
        let side = 8 >> level;
        let index = y * side + x;
        let old = self.tree[0].levels[level][index];
        let mut node = if old.choice == Choice::Split {
            self.whole(old.square, old.residuals, (row, column), level)
        } else {
            old
        };

        // A way that is much worse according to the quick costs is not tried.
        let is_close = |cost: u32, other: u32| cost <= other.saturating_add(other / 8);
        let half = (1 << level) + 1;
        let can_be_whole = level == 0 || (row + half <= self.frame.rows && column + half <= self.frame.columns);
        let (mut is_whole, mut is_cut) = (can_be_whole, level > 0);
        if level > 0 && can_be_whole {
            let first = 4 * y * side + 2 * x;
            let parts =
                [0, 1, 2 * side, 2 * side + 1].map(|offset| self.tree[0].levels[level - 1][first + offset].cost);
            let parts = SPLIT_COST + parts.iter().sum::<u32>();
            is_whole = node.cost != u32::MAX && is_close(node.cost, parts);
            is_cut = !is_whole || is_close(parts, node.cost);
        }
        if is_whole {
            self.find_real_cost(&mut node, (row, column), level);
            is_cut &= node.cost > GOOD_COSTS[level];
        } else {
            node.cost = u32::MAX;
        }
        if is_cut {
            let mut cost = CUT_COST;
            for (part_y, part_x) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                cost += self.search(origin, (2 * y + part_y, 2 * x + part_x), level - 1);
            }
            if cost < node.cost {
                (node.choice, node.cost) = (Choice::Split, cost);
            }
        } else {
            self.fill(row, column, SIZES[level]);
        }
        self.tree[0].levels[level][index] = node;
        node.cost
    }

    /// Replaces the quick cost of a whole square, and says if a residual is better than its palette.
    fn find_real_cost(&mut self, node: &mut Node, (row, column): (usize, usize), level: usize) {
        /// Cost of a block, with its chroma modes.
        const BLOCK_COST: u32 = 5 * BIT;
        /// Large transforms are worse than what the costs say, in 1/16.
        const SIZE_FACTORS: [u32; 4] = [16, 16, 17, 18];

        if node.choice == Choice::Copy || node.square.colours.count() < 2 {
            return;
        }
        let costs = self.quick_intra(row, column, SIZES[level]);
        node.has_no_direction = costs[1] > costs[0].saturating_add(costs[0] / 8);
        let cost = BLOCK_COST + costs[0].min(costs[1]) / 16 * SIZE_FACTORS[level];
        if node.choice != Choice::Palette || cost < node.cost {
            (node.choice, node.cost, node.palette) = (Choice::Residual, cost, None);
        }
    }

    /// Copies a block of the source to the picture, for the predictions of the next ones.
    fn fill(&mut self, row: usize, column: usize, size: BlockSize) {
        let place = self.writer.recon.place(&Block::new(row, column, size), 0);
        let source = self.source.at(column * 4, row * 4);
        let plane = &mut self.writer.recon.planes[0];
        let lines = plane.samples[place.0 * 4 * plane.stride..].chunks_mut(plane.stride);
        for (y, line) in lines.enumerate().take(size.height()) {
            line[place.1 * 4..][..size.width()].copy_from_slice(source.row(y, size.width()));
        }
        self.writer.recon.finish_transform(0, place, size.largest_tx());
    }

    /// Codes a square, whole or cut in four. `origin` is the place of the superblock, and the other position is in
    /// squares of the level.
    fn encode_square(&mut self, origin: (usize, usize), (y, x): (usize, usize), level: usize) {
        let (row, column) = (origin.0 + (y << level) * 2, origin.1 + (x << level) * 2);
        if row >= self.frame.rows || column >= self.frame.columns {
            return;
        }
        let size = SIZES[level];
        let node = self.tree[0].levels[level][y * (8 >> level) + x];
        let partition = if node.choice == Choice::Split {
            Partition::Split
        } else {
            Partition::None
        };
        self.write_partition(row, column, size, partition);
        if node.choice != Choice::Split {
            self.encode_block(row, column, size, &node);
            return;
        }
        for (part_y, part_x) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
            self.encode_square(origin, (2 * y + part_y, 2 * x + part_x), level - 1);
        }
    }

    fn encode_block(&mut self, row: usize, column: usize, size: BlockSize, node: &Node) {
        match node.choice {
            Choice::Copy if node.square.origin != Origin::Outside => {
                let (motion, reference) = match node.square.origin {
                    Origin::Moved(index) => (self.input.pictures.moves[usize::from(index)], 0),
                    Origin::Older(index) => (Move::default(), 1 + usize::from(index)),
                    _ => (Move::default(), 0),
                };
                let qualities = self.input.qualities[reference];
                let mut block = inter_block(row, column, size, whole_vector(motion));
                block.info.refs[0] += reference as RefFrame;
                self.choose_mv_mode(&mut block);
                if motion == Move::default() && self.is_better_than_filter(&block, qualities) {
                    block.info.mv_modes = [MvMode::Global; 2];
                }
                let residual = if motion.is_even() {
                    Residual::None
                } else {
                    Residual::VisibleChroma
                };
                self.writer.write_block(&mut block, residual);
                self.writer.keep_quality(&block, qualities, self.frame.columns / 2);
            }
            Choice::Palette => {
                let colours = node.square.colours;
                let palette = node
                    .palette
                    .or_else(|| self.find_palette(row, column, size.width(), colours));
                if let Some(palette) = palette {
                    self.encode_palette(row, column, size, &palette);
                } else {
                    self.encode_residual(row, column, size, node);
                }
            }
            _ => self.encode_residual(row, column, size, node),
        }
    }

    /// Whether the loop filter would make a block that did not change worse: it was coded with a better quality.
    fn is_better_than_filter(&self, block: &Block, qualities: &[u8]) -> bool {
        /// With a smaller difference, the filter does about the same as before.
        const MIN_DIFFERENCE: u8 = 25;

        let header = &self.frame.header;
        if header.loop_filter.levels[0] == 0 {
            return false;
        }
        let limit = header.quant.base_index.saturating_sub(MIN_DIFFERENCE);
        let (row, column, size) = (block.row, block.column, block.info.size);
        let columns = self.frame.columns / 2;
        let end = (row / 2 + size.height4() / 2).min(self.frame.rows / 2);
        (row / 2..end).any(|row| {
            let line = &qualities[row * columns..][..columns];
            let end = (column / 2 + size.width4() / 2).min(columns);
            line[column / 2..end].iter().any(|quality| *quality < limit)
        })
    }

    fn encode_residual(&mut self, row: usize, column: usize, size: BlockSize, node: &Node) {
        let square = &node.square;
        let inter = self.best_inter(row, column, size);
        let count = size.width() * size.height() / 64;
        // Intra prediction is almost never better in a film, even when the motion is not good.
        let is_film = square.is_film(count) && self.input.analysis.has_film_at(row / 2, column / 2);
        let detail = if is_film { square.detail } else { square.detail / 4 };
        let good_cost = self.costs.residual(detail, count);
        let mut plan = match inter {
            Some(inter) if inter.cost <= good_cost => inter,
            inter => {
                let intra = self.best_intra(row, column, size, !node.has_no_direction);
                inter.filter(|inter| inter.cost < intra.cost).unwrap_or(intra)
            }
        };
        if plan.block.info.is_inter {
            self.choose_mv_mode(&mut plan.block);
        }
        self.writer.write_block(&mut plan.block, Residual::All);
    }

    fn encode_palette(&mut self, row: usize, column: usize, size: BlockSize, palette: &Palette) {
        let mut block = Block::new(row, column, size);
        block.info.refs = [INTRA_FRAME, NO_REF];
        block.info.palette_sizes[0] = palette.colours().len() as u8;
        for (out, colour) in block.palettes[0].iter_mut().zip(palette.colours()) {
            *out = u16::from(*colour);
        }
        let indices = palette.indices();
        let source = self.source.at(column * 4, row * 4);
        let map = self.writer.coder.colour_maps[0].as_mut_slice();
        for (y, line) in map.chunks_exact_mut(ColourMap::STRIDE).enumerate().take(size.height()) {
            for (out, sample) in line.iter_mut().zip(source.row(y, size.width())) {
                *out = indices[usize::from(*sample)];
            }
        }
        self.writer.write_block(&mut block, Residual::All);
    }

    fn write_partition(&mut self, row: usize, column: usize, square: BlockSize, partition: Partition) {
        let result = self.writer.coder.code_partition(row, column, square, partition);
        debug_assert_eq!(result, Ok(partition));
    }

    /// Cost of the residual between the source and the samples that are in the reconstruction.
    fn residual_cost(&mut self, block: &Block) -> u32 {
        let size = (block.info.size.width(), block.info.size.height());
        let place = self.writer.recon.place(block, 0);
        let plane = &self.writer.recon.planes[0];
        let prediction = Samples::new(&plane.samples, plane.stride).at(place.1 * 4, place.0 * 4);
        let source = self.source.at(block.column * 4, block.row * 4);
        let residual = &mut self.residual[..size.0 * size.1];
        subtract(source, prediction, size, residual);
        let sum = transformed_sum(residual, size);
        self.transform_cost(sum, size)
    }

    /// Returns the cost of the last residual, from its sum of transformed differences.
    fn transform_cost(&self, sum: u32, size: (usize, usize)) -> u32 {
        let cost = self.costs.residual(sum, size.0 * size.1 / 64);
        if size == (64, 64) {
            cost + self.costs.error(lost_energy(&self.residual))
        } else {
            cost
        }
    }

    /// Returns the costs of the average and of the best direction. They are enough for the search.
    fn quick_intra(&mut self, row: usize, column: usize, size: BlockSize) -> [u32; 2] {
        const DC_COST: u32 = 2 * BIT;

        let mut block = Block::new(row, column, size);
        block.info.refs = [INTRA_FRAME, NO_REF];
        block.transforms.size = size.largest_tx();
        let mut around = self.writer.recon.surroundings(&self.writer.coder.map, &block);
        // The blocks of the search are not in the map.
        let place = self.writer.recon.place(&block, 0);
        (around.has_above, around.has_left) = ([place.0 > 0; 2], [place.1 > 0; 2]);
        self.writer.predict_intra_luma(&block, &around);
        let cost = self.residual_cost(&block) + DC_COST;
        let mut plan = Plan { block, cost };
        [cost, self.find_direction(&mut plan, &around, cost)]
    }

    fn best_intra(&mut self, row: usize, column: usize, size: BlockSize, can_have_direction: bool) -> Plan {
        const MODES: [(IntraMode, u32); 5] = [
            (IntraMode::Dc, 2 * BIT),
            (IntraMode::Vertical, 3 * BIT),
            (IntraMode::Horizontal, 3 * BIT),
            (IntraMode::Smooth, 4 * BIT),
            (IntraMode::Paeth, 4 * BIT),
        ];
        let mut block = Block::new(row, column, size);
        block.info.refs = [INTRA_FRAME, NO_REF];
        block.transforms.size = size.largest_tx();
        let around = self.writer.recon.surroundings(&self.writer.coder.map, &block);
        let mut best = (u32::MAX, IntraMode::Dc);
        for (mode, mode_cost) in MODES {
            // The next modes cost more, even with no residual.
            if best.0 < mode_cost {
                break;
            }
            block.info.y_mode = mode;
            self.writer.predict_intra_luma(&block, &around);
            let cost = self.residual_cost(&block) + mode_cost;
            best = best.min((cost, mode));
        }
        block.info.y_mode = best.1;
        let mut plan = Plan { block, cost: best.0 };
        if self.reference.is_none() && can_have_direction {
            let max_cost = plan.cost + plan.cost / 4;
            self.find_direction(&mut plan, &around, max_cost);
        }
        plan.block.info.uv_mode = plan.block.info.y_mode;
        plan.block.angle_deltas[1] = plan.block.angle_deltas[0];
        plan
    }

    /// Tries to continue the edges of the samples around the block. The directions next to the best one are only tried
    /// when it costs at most `max_cost`: the block has a clear direction. Returns the best cost.
    fn find_direction(&mut self, plan: &mut Plan, around: &Surroundings, max_cost: u32) -> u32 {
        const COST: u32 = 6 * BIT;
        /// Steps from the best direction, in both ways.
        const STEPS: [i32; 2] = [2, 1];

        if plan.cost <= COST {
            return u32::MAX;
        }
        let block = &mut plan.block;
        let source = self.source.at(block.column * 4, block.row * 4);
        let direction = Direction::find(source, (block.info.size.width(), block.info.size.height()));
        let mode = block.info.y_mode;
        let mut cost = |direction: Direction| {
            (block.info.y_mode, block.angle_deltas[0]) = direction.mode();
            self.writer.predict_intra_luma(block, around);
            self.residual_cost(block) + COST + u32::from(block.angle_deltas[0] != 0) * BIT
        };
        let mut best = (cost(direction), direction);
        if best.0 <= max_cost {
            for step in STEPS {
                let from = best.1;
                for direction in [-step, step].into_iter().filter_map(|steps| from.turned(steps)) {
                    let cost = cost(direction);
                    if cost < best.0 {
                        best = (cost, direction);
                    }
                }
            }
        }
        if best.0 < plan.cost {
            plan.cost = best.0;
            (block.info.y_mode, block.angle_deltas[0]) = best.1.mode();
        } else {
            (block.info.y_mode, block.angle_deltas[0]) = (mode, 0);
        }
        best.0
    }

    fn best_inter(&mut self, row: usize, column: usize, size: BlockSize) -> Option<Plan> {
        /// Cost of a bit of the motion vector, in sums of absolute differences.
        const MOTION_BIT_COST: u32 = 8;
        /// Mean difference of the samples that is worth a search, and its first step.
        const SEARCH: (u32, i32) = (1, 8);
        /// The same in films, where the superblock already has a motion. Blocks with the same one as those around take
        /// fewer bits.
        const FILM_SEARCH: (u32, i32) = (4, 1);

        let reference = self.reference?;
        let (x, y) = (column * 4, row * 4);
        let search = MotionSearch::new(
            self.source,
            reference,
            (size.width(), size.height()),
            (x, y),
            (self.frame.columns * 4, self.frame.rows * 4),
            Move::default(),
            MOTION_BIT_COST,
        );
        let mut found = search.compare(Move::default())?;
        let local = self.input.analysis.motion(row / 2, column / 2);
        for motion in self.input.pictures.moves.iter().chain(&local) {
            found = search.compare(*motion).map_or(found, |other| found.or(other));
        }
        let around = [(row.wrapping_sub(1), column), (row, column.wrapping_sub(1))].map(|(row, column)| {
            let block = self.writer.coder.map.get(row, column);
            block
                .filter(|block| block.refs[0] == LAST_FRAME)
                .map(|block| block.mvs[0])
        });
        for mv in around.into_iter().flatten() {
            let motion = Move {
                x: (i32::from(mv.column) + 4) >> 3,
                y: (i32::from(mv.row) + 4) >> 3,
            };
            found = search.compare(motion).map_or(found, |other| found.or(other));
        }
        let (min_difference, first_step) = if local.is_some() { FILM_SEARCH } else { SEARCH };
        if found.sad > (size.width() * size.height()) as u32 * min_difference {
            found = search.refine(found, first_step);
        }

        let samples = (size.width(), size.height());
        let from = (
            x.wrapping_add_signed(found.motion.x as isize),
            y.wrapping_add_signed(found.motion.y as isize),
        );
        let residual = &mut self.residual[..samples.0 * samples.1];
        let source = self.source.at(x, y);
        subtract(source, reference.at(from.0, from.1), samples, residual);
        let sum = transformed_sum(residual, samples);
        let motion_cost = |mv: MotionVector| {
            if mv == MotionVector::default() || around.contains(&Some(mv)) {
                2 * BIT
            } else {
                8 * BIT
            }
        };
        let whole = whole_vector(found.motion);
        let mut plan = Plan {
            block: inter_block(row, column, size, whole),
            cost: self.transform_cost(sum, samples) + motion_cost(whole),
        };
        if self.frame.header.has_integer_mvs || sum < (samples.0 * samples.1) as u32 {
            return Some(plan);
        }

        // The motions between samples: the one that the differences show, and those of the blocks around.
        let fraction = search.fraction(found);
        let estimate = MotionVector {
            row: whole.row + 2 * fraction.y as i16,
            column: whole.column + 2 * fraction.x as i16,
        };
        let is_close = |mv: &MotionVector| mv.row.abs_diff(whole.row) < 8 && mv.column.abs_diff(whole.column) < 8;
        let [above, left] = around.map(|mv| mv.filter(is_close));
        let candidates = [Some(estimate), above, left];
        for (index, mv) in candidates.into_iter().enumerate() {
            let Some(mv) = mv.filter(|mv| *mv != whole && !candidates[..index].contains(&Some(*mv))) else {
                continue;
            };
            let block = inter_block(row, column, size, mv);
            self.writer.predict_luma(&block);
            let cost = self.residual_cost(&block) + motion_cost(mv);
            if cost < plan.cost {
                plan = Plan { block, cost };
            }
        }
        Some(plan)
    }

    /// Finds the shortest way to code the motion vector of a block.
    fn choose_mv_mode(&mut self, block: &mut Block) {
        let coder = &mut self.writer.coder;
        coder.find_mvs(block);
        let stack = &coder.mv_stack;
        let mv = block.info.mvs[0];
        let candidate = |index: usize| stack.mvs(index)[0];
        let (mode, index) = if candidate(0) == mv {
            (MvMode::Nearest, 0)
        } else if let Some(index) = (1..4).find(|&index| index < stack.count.max(2) && candidate(index) == mv) {
            (MvMode::Near, index)
        } else if stack.global[0] == mv {
            (MvMode::Global, 0)
        } else {
            let distance = |index: &usize| {
                let other = candidate(*index);
                other.row.abs_diff(mv.row).leading_zeros() + other.column.abs_diff(mv.column).leading_zeros()
            };
            let closest = (0..stack.count.clamp(1, 3)).rev().max_by_key(distance);
            (MvMode::New, closest.unwrap_or(0))
        };
        block.info.mv_modes = [mode; 2];
        block.mv_index = index;
    }
}

fn inter_block(row: usize, column: usize, size: BlockSize, mv: MotionVector) -> Block {
    let mut block = Block::new(row, column, size);
    block.info.refs = [LAST_FRAME, NO_REF];
    block.info.is_inter = true;
    block.info.mvs[0] = mv;
    block
}

fn whole_vector(motion: Move) -> MotionVector {
    MotionVector {
        row: (motion.y * 8) as i16,
        column: (motion.x * 8) as i16,
    }
}
