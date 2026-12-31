//! State of the encoder inside a tile, and what is common to all the ways of choosing modes.

use std::ops::Range;

use super::bitstream::{FrameCounts, InterContext};
use super::block::{plane_block_size, ModeGrid, ModeInfo, Neighbors, PartitionContext};
use super::dsp::View;
use super::estimate_inter::EstimateFactors;
use super::motion::MotionCosts;
use super::picture::Picture;
use super::quantize::Quantizer;
use super::rd::{Costs, InterCosts, RdCost, NO_RATE};
use super::rdo_inter::{ModeThresholds, ThresholdFactors};
use super::speed::SpeedFeatures;
use super::token::{Energies, Token};
use super::variance_partition::{PartitionThresholds, SuperblockHistory};
use crate::codec::frame::Mv;
use crate::codec::probs::FrameContext;
use crate::codec::tables::{NUM_4X4_HIGH, NUM_4X4_WIDE, TX_MODE_SELECT};

/// Everything that stays the same during a frame.
pub struct FrameParams<'a> {
    /// Logarithm of the width and height of the luma, divided by those of the chroma: 1 for 4:2:0, 0 for 4:4:4.
    pub chroma_shift: usize,
    pub features: &'a SpeedFeatures,
    pub is_key: bool,
    pub qindex: i32,
    pub tx_mode: u8,
    pub quantizer: Quantizer,
    /// Cost of a bit in units of distortion.
    pub multiplier: i32,
    pub source: &'a Picture,
    /// The source of the frame before, even if it was dropped.
    pub last_source: Option<&'a Picture>,
    /// Number of frames before this one, with those that were dropped.
    pub video_frame: u32,
    pub probs: &'a FrameContext,
    pub costs: &'a Costs,
    pub inter_costs: &'a InterCosts,
    /// The last, golden and alternate frames, and which of them are different from those before them.
    pub references: [&'a Picture; 3],
    pub uses: [bool; 3],
    pub high_precision: bool,
    /// Whether intra blocks are predicted from the source, and blocks only coded once their superblock is complete.
    pub skips_encoding: bool,
    pub is_scene_change: bool,
    pub has_motion: bool,
    /// From 0 to 100.
    pub average_low_motion: i32,
    pub frames_since_key: i32,
    pub frames_since_golden: i32,
    pub motion: MotionCosts<'a>,
    /// The second one is for superblocks that keep their average.
    pub partition_thresholds: [PartitionThresholds; 2],
    /// The thresholds of the modes come from it.
    pub threshold_factor: i32,
    pub mode_thresholds: ModeThresholds,
}

impl FrameParams<'_> {
    pub fn is_lossless(&self) -> bool {
        self.qindex == 0
    }

    pub fn selects_tx_size(&self) -> bool {
        self.tx_mode == TX_MODE_SELECT
    }
}

/// What a tile column keeps from one frame to the next.
#[derive(Default)]
pub struct TileState {
    pub tokens: Vec<Token>,
    pub threshold_factors: ThresholdFactors,
    pub estimate_factors: EstimateFactors,
}

/// How much a superblock of the source changed since the last frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceChange {
    None,
    Low,
    High,
    VeryHigh,
}

/// What the estimates know about a superblock before its blocks are coded.
#[derive(Clone, Copy, Debug, Default)]
pub struct Superblock {
    /// Nothing if there is no last frame, or if the preset does not look at it.
    pub change: Option<SourceChange>,
    /// Whether the average of the source is about the same as in the last frame.
    pub keeps_average: bool,
    /// Whether the change is so small that intra modes are not worth a try.
    pub is_static: bool,
    /// The vector for its large blocks, if they do not look for their own.
    pub vector: Option<Mv>,
    /// Whether each of the chroma planes changes enough to matter.
    pub uses_chroma: [bool; 2],
    /// What the planes of the superblock are predicted from. This is true for each block until it is coded.
    pub predicted: [Option<Motion>; 3],
}

/// Where the prediction of a plane comes from. Planes with the same motion have the same samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Motion {
    pub reference: i8,
    /// Distance in sixteenths of a sample.
    pub distance: [i32; 2],
    /// Nothing if the distance is in whole samples.
    pub filter: Option<u8>,
}

/// The block that is being coded.
#[derive(Clone, Copy, Debug, Default)]
pub struct Block {
    /// Position in units of 8 samples.
    pub row: usize,
    pub column: usize,
    pub size: u8,
    /// The one of the frame.
    pub chroma_shift: usize,
    pub neighbors: Neighbors,
    /// Columns and rows of 4x4 luma blocks that are inside the frame.
    pub visible: [usize; 2],
    /// The motion of the prediction that is in the planes of the reconstruction, if there is one.
    pub predicted: [Option<Motion>; 3],
}

impl Block {
    /// Logarithm of the width and height of the luma, divided by those of a plane.
    #[inline]
    pub fn shift(&self, plane: usize) -> usize {
        if plane == 0 {
            0
        } else {
            self.chroma_shift
        }
    }

    /// Size of the block in a plane.
    #[inline]
    pub fn plane_size(&self, plane: usize) -> u8 {
        plane_block_size(self.size, self.shift(plane))
    }

    /// Position of its first sample in a plane.
    #[inline]
    pub fn origin(&self, plane: usize) -> (usize, usize) {
        let shift = 3 - self.shift(plane);
        (self.column << shift, self.row << shift)
    }

    /// Columns and rows of 4x4 blocks of a plane that are inside the frame.
    #[inline]
    pub fn visible(&self, plane: usize) -> [usize; 2] {
        let shift = self.shift(plane);
        self.visible.map(|blocks| blocks >> shift)
    }
}

/// The best way that was found to code a block.
#[derive(Clone, Debug, Default)]
pub struct Choice {
    pub mode: ModeInfo,
    pub inter: InterContext,
    /// Whether the residual is not even computed.
    pub skip: bool,
    /// One bit for each luma transform block that is not worth coding.
    pub zero_blocks: [u64; 4],
}

impl Choice {
    /// Takes a new choice. If nothing was good enough, the one from an earlier search stays: a large block without any
    /// usable reference ends up with it.
    pub fn replace(&mut self, cost: &RdCost, choice: Choice, is_key: bool) {
        if cost.rate != NO_RATE {
            *self = choice;
        } else if is_key {
            self.skip = false;
        }
    }
}

/// The choices for a square block and for its parts.
#[derive(Clone, Debug, Default)]
pub struct PartitionNode {
    pub partition: usize,
    pub whole: Choice,
    pub horizontal: [Choice; 2],
    pub vertical: [Choice; 2],
    /// For the four quarters of an 8x8 block.
    pub quarters: Choice,
}

/// Number of square blocks of all sizes in a superblock.
pub const PARTITION_NODES: usize = 1 + 4 + 16 + 64;

/// Number of the node of one of the four parts of a node.
#[inline]
pub fn child_node(node: usize, part: usize) -> usize {
    node * 4 + 1 + part
}

/// Buffers for the coefficients of a block.
pub struct Scratch {
    /// For each plane, what is left after the prediction. There are 64 values in a row.
    pub residual: [Vec<i16>; 3],
    /// Energy of the residual of the last transform block.
    pub energy: u32,
    pub coefs: Box<[i16; 1024]>,
    pub dequantized: Box<[i32; 1024]>,
    /// For each plane, the quantized coefficients of all the transform blocks, one after the other.
    pub levels: [Vec<i16>; 3],
    /// For each plane and transform block, the position after the last level that is not zero.
    pub ends: [[u16; 256]; 3],
    /// For the contexts of the coefficients.
    pub energies: Box<Energies>,
    /// For each plane, a second prediction. There are 64 samples in a row.
    pub prediction: [Vec<u8>; 3],
}

impl Default for Scratch {
    fn default() -> Self {
        Scratch {
            residual: std::array::from_fn(|_| vec![0; 64 * 64]),
            energy: 0,
            coefs: Box::new([0; 1024]),
            dequantized: Box::new([0; 1024]),
            levels: std::array::from_fn(|_| vec![0; 64 * 64]),
            ends: [[0; 256]; 3],
            energies: Box::new([0; 1024]),
            prediction: std::array::from_fn(|_| vec![0; 64 * 64]),
        }
    }
}

/// What libvpx keeps in each of its worker threads.
pub struct Worker {
    pub counts: FrameCounts,
    pub scratch: Scratch,
    pub nodes: Vec<PartitionNode>,
    /// Smallest sum of absolute differences of the last block that could use the last frame.
    pub last_sad: i32,
}

impl Default for Worker {
    fn default() -> Self {
        Worker {
            counts: FrameCounts::default(),
            scratch: Scratch::default(),
            nodes: vec![PartitionNode::default(); PARTITION_NODES],
            last_sad: 0,
        }
    }
}

/// Which 4x4 blocks around the current one have coefficients.
#[derive(Clone, Debug)]
pub struct EntropyContext {
    pub above: [Vec<u8>; 3],
    pub left: [[u8; 16]; 3],
}

impl EntropyContext {
    pub fn new(mode_columns: usize, chroma_shift: usize) -> Self {
        let blocks = mode_columns.div_ceil(8) * 16;
        EntropyContext {
            above: [blocks, blocks >> chroma_shift, blocks >> chroma_shift].map(|len| vec![0; len]),
            left: [[0; 16]; 3],
        }
    }
}

/// A copy of the contexts around a block.
pub struct SavedContexts {
    above: [[u8; 16]; 3],
    left: [[u8; 16]; 3],
    partition: [[u8; 8]; 2],
}

/// Codes one tile of a frame.
pub struct TileCoder<'a> {
    pub frame: &'a FrameParams<'a>,
    pub recon: &'a mut Picture,
    pub modes: &'a mut ModeGrid,
    pub inter: &'a mut [InterContext],
    pub history: &'a mut SuperblockHistory,
    pub columns: Range<usize>,
    pub tile: &'a mut TileState,
    pub worker: &'a mut Worker,
    pub entropy: EntropyContext,
    pub partitions: PartitionContext,
    pub block: Block,
    /// Mode of the current block, or the one that is being tried.
    pub mode: ModeInfo,
    pub superblock: Superblock,
    /// The last vectors that were found for each reference in the superblock.
    pub best_vectors: [Option<Mv>; 3],
    /// Variance of the samples of the current block.
    pub source_variance: u32,
    /// For each transform size, one bit for each luma block that is not worth coding.
    pub zero_blocks: [[u64; 4]; 4],
}

impl TileCoder<'_> {
    /// Moves to another block.
    pub fn set_block(&mut self, row: usize, column: usize, size: u8) {
        let index = usize::from(size.max(crate::codec::tables::BLOCK_8X8));
        self.block = Block {
            row,
            column,
            size,
            chroma_shift: self.frame.chroma_shift,
            neighbors: self.modes.neighbors(row, column, self.columns.start),
            visible: [
                usize::from(NUM_4X4_WIDE[index]).min((self.modes.columns - column) * 2),
                usize::from(NUM_4X4_HIGH[index]).min((self.modes.rows - row) * 2),
            ],
            predicted: self.superblock.predicted,
        };
    }

    #[inline]
    pub fn is_inside(&self, row: usize, column: usize) -> bool {
        row < self.modes.rows && column < self.modes.columns
    }

    /// The source, from the start of the block.
    #[inline]
    pub fn source(&self, plane: usize) -> View<'_> {
        let (x, y) = self.block.origin(plane);
        View::of(&self.frame.source.planes[plane], x, y)
    }

    /// The reconstruction or the prediction, from the start of the block.
    #[inline]
    pub fn output(&self, plane: usize) -> View<'_> {
        let (x, y) = self.block.origin(plane);
        View::of(&self.recon.planes[plane], x, y)
    }

    /// Index of the first above and left entropy contexts of the block.
    #[inline]
    pub fn context_start(&self, plane: usize) -> (usize, usize) {
        let shift = 1 - self.block.shift(plane);
        (self.block.column << shift, (self.block.row % 8) << shift)
    }

    pub fn save_contexts(&self, row: usize, column: usize) -> SavedContexts {
        let mut saved = SavedContexts {
            above: [[0; 16]; 3],
            left: self.entropy.left,
            partition: [[0; 8], self.partitions.left],
        };
        // The blocks around the current one do not change, so it is enough to keep the whole superblock.
        let first = column / 8 * 8;
        for (plane, saved) in saved.above.iter_mut().enumerate() {
            let len = 16 >> if plane == 0 { 0 } else { self.frame.chroma_shift };
            saved[..len].copy_from_slice(&self.entropy.above[plane][first / 8 * len..][..len]);
        }
        saved.partition[0].copy_from_slice(&self.partitions.above[first..first + 8]);
        debug_assert!(row < self.modes.rows);
        saved
    }

    pub fn restore_contexts(&mut self, column: usize, saved: &SavedContexts) {
        let first = column / 8 * 8;
        for (plane, saved) in saved.above.iter().enumerate() {
            let len = 16 >> if plane == 0 { 0 } else { self.frame.chroma_shift };
            self.entropy.above[plane][first / 8 * len..][..len].copy_from_slice(&saved[..len]);
        }
        self.entropy.left = saved.left;
        self.partitions.above[first..first + 8].copy_from_slice(&saved.partition[0]);
        self.partitions.left = saved.partition[1];
    }
}
