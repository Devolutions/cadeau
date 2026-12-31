//! Prediction modes and motion vectors, for macroblocks and their 4x4 blocks.

use core::ops::Neg;

use crate::common::memory::filled;

/// Prediction mode of a macroblock. The chroma modes are the first four.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub(crate) enum MbMode {
    #[default]
    Dc,
    Vertical,
    Horizontal,
    TrueMotion,
    /// Each 4x4 luma block has its own intra mode.
    Blocks,
    NearestMv,
    NearMv,
    ZeroMv,
    NewMv,
    /// The macroblock is split in partitions, each with its own motion vector.
    SplitMv,
}

impl MbMode {
    /// Whether the 4x4 blocks have their own modes or vectors. If so, the macroblock has no Y2 block.
    pub(crate) fn is_4x4(self) -> bool {
        matches!(self, Self::Blocks | Self::SplitMv)
    }

    /// Mode that the neighbors of a macroblock see in place of the modes of its 4x4 blocks.
    pub(crate) fn as_block_mode(self) -> BlockMode {
        match self {
            Self::Vertical => BlockMode::Vertical,
            Self::Horizontal => BlockMode::Horizontal,
            Self::TrueMotion => BlockMode::TrueMotion,
            _ => BlockMode::Dc,
        }
    }
}

/// Intra prediction mode of a 4x4 luma block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub(crate) enum BlockMode {
    #[default]
    Dc,
    TrueMotion,
    Vertical,
    Horizontal,
    /// Down left.
    LeftDown,
    /// Down right.
    RightDown,
    VerticalRight,
    VerticalLeft,
    HorizontalDown,
    HorizontalUp,
}

/// What a macroblock is predicted from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub(crate) enum RefFrame {
    /// The macroblock is intra predicted.
    #[default]
    Intra,
    Last,
    Golden,
    AltRef,
}

/// Motion vector, in 1/8 of a pixel. Only even values are coded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Mv {
    pub(crate) row: i16,
    pub(crate) col: i16,
}

impl Mv {
    pub(crate) const ZERO: Self = Self { row: 0, col: 0 };

    pub(crate) fn is_zero(self) -> bool {
        self == Self::ZERO
    }

    /// Adds two vectors, which wrap around in damaged streams.
    pub(crate) fn wrapping_add(self, other: Self) -> Self {
        Self {
            row: self.row.wrapping_add(other.row),
            col: self.col.wrapping_add(other.col),
        }
    }
}

impl Neg for Mv {
    type Output = Self;

    fn neg(self) -> Self {
        Self {
            row: self.row.wrapping_neg(),
            col: self.col.wrapping_neg(),
        }
    }
}

/// How the prediction of a macroblock was chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct ModeInfo {
    pub(crate) mode: MbMode,
    pub(crate) uv_mode: MbMode,
    pub(crate) ref_frame: RefFrame,
    pub(crate) segment_id: u8,
    /// Index in the partition tables, for [`MbMode::SplitMv`]. 3 means 16 partitions.
    pub(crate) partitioning: u8,
    /// Whether the macroblock has no coefficient.
    pub(crate) skip_coeff: bool,
    /// Whether vectors go further out of the frame than the format allows.
    pub(crate) must_clamp_mvs: bool,
    /// The vector of the macroblock, or the one of its last block for [`MbMode::SplitMv`].
    pub(crate) mv: Mv,
    /// Vectors of the blocks, only for [`MbMode::SplitMv`].
    pub(crate) block_mvs: [Mv; 16],
    /// Modes of the blocks, only for [`MbMode::Blocks`].
    pub(crate) block_modes: [BlockMode; 16],
}

impl ModeInfo {
    /// Whether the prediction is the same macroblock of the reference frame.
    pub(crate) fn is_copy(&self) -> bool {
        self.ref_frame != RefFrame::Intra && self.mode != MbMode::SplitMv && self.mv.is_zero()
    }

    /// Vector of a block, as its neighbors see it.
    pub(crate) fn block_mv(&self, block: usize) -> Mv {
        if self.mode == MbMode::SplitMv {
            self.block_mvs[block]
        } else {
            self.mv
        }
    }

    /// Mode of a block, as its neighbors see it.
    pub(crate) fn block_mode(&self, block: usize) -> BlockMode {
        if self.mode == MbMode::Blocks {
            self.block_modes[block]
        } else {
            self.mode.as_block_mode()
        }
    }
}

/// Whether the vectors to each reference frame are inverted. Only golden and alt-ref frames can have this.
pub(crate) type SignBias = [bool; 4];

/// The modes of all macroblocks, surrounded by default ones above and on the left.
#[derive(Debug, Clone, Default)]
pub(crate) struct ModeGrid {
    infos: Vec<ModeInfo>,
    stride: usize,
    /// Index of the first macroblock. In a [window](Self::new_window), it wraps around if it is before the start.
    origin: usize,
}

impl ModeGrid {
    /// Returns `None` if there is not enough memory.
    pub(crate) fn new(mb_cols: usize, mb_rows: usize) -> Option<Self> {
        let stride = mb_cols + 1;
        let infos = filled(ModeInfo::default(), stride * (mb_rows + 1))?;
        Some(Self {
            infos,
            stride,
            origin: stride + 1,
        })
    }

    /// Creates the modes for two rows of macroblocks of a frame: one that is processed, and the one above.
    ///
    /// The positions are the ones in the frame. Returns `None` if there is not enough memory.
    pub(crate) fn new_window(mb_cols: usize) -> Option<Self> {
        Self::new(mb_cols, 1)
    }

    /// Changes which rows of macroblocks a window has: `mb_row` and the one above. This does not move the modes.
    pub(crate) fn move_window(&mut self, mb_row: usize) {
        self.origin = (self.stride + 1).wrapping_sub(mb_row * self.stride);
        if mb_row == 0 {
            self.infos[..self.stride].fill(ModeInfo::default());
        }
    }

    /// Same as [`move_window`](Self::move_window), from the row before. Its modes become those above.
    pub(crate) fn move_to_next_row(&mut self, mb_row: usize) {
        self.infos.copy_within(self.stride.., 0);
        self.move_window(mb_row);
    }

    /// The macroblocks of all rows.
    pub(crate) fn rows_mut(&mut self) -> impl Iterator<Item = &mut [ModeInfo]> {
        self.infos
            .chunks_exact_mut(self.stride)
            .skip(1)
            .map(|row| &mut row[1..])
    }

    /// Index of a macroblock. The one on its left is just before.
    pub(crate) fn index(&self, mb_row: usize, mb_col: usize) -> usize {
        self.origin.wrapping_add(mb_row * self.stride + mb_col)
    }

    pub(crate) fn get(&self, index: usize) -> &ModeInfo {
        &self.infos[index]
    }

    pub(crate) fn get_mut(&mut self, index: usize) -> &mut ModeInfo {
        &mut self.infos[index]
    }

    /// Copies rows to the start of the grid.
    pub(crate) fn move_up(&mut self, mb_start: usize, mb_count: usize) {
        let (from, to) = (self.index(mb_start, 0), self.index(0, 0));
        self.infos.copy_within(from..from + mb_count * self.stride - 1, to);
    }

    /// The macroblocks of a row.
    pub(crate) fn row(&self, mb_row: usize) -> &[ModeInfo] {
        &self.infos[self.index(mb_row, 0)..][..self.stride - 1]
    }

    pub(crate) fn row_mut(&mut self, mb_row: usize) -> &mut [ModeInfo] {
        let start = self.index(mb_row, 0);
        &mut self.infos[start..][..self.stride - 1]
    }

    /// The macroblocks above a row, except above the first one.
    pub(crate) fn row_above_mut(&mut self, mb_row: usize) -> &mut [ModeInfo] {
        let start = self.index(mb_row, 0) - self.stride;
        &mut self.infos[start..][..self.stride - 1]
    }

    /// Modes of the 4x4 blocks above and on the left of a block.
    pub(crate) fn block_mode_context(&self, index: usize, block: usize) -> (BlockMode, BlockMode) {
        let above = if block < 4 {
            self.infos[index - self.stride].block_mode(block + 12)
        } else {
            self.infos[index].block_mode(block - 4)
        };
        let left = if block % 4 == 0 {
            self.infos[index - 1].block_mode(block + 3)
        } else {
            self.infos[index].block_mode(block - 1)
        };
        (above, left)
    }

    /// The neighbors of a macroblock.
    pub(crate) fn neighbors(&self, index: usize) -> Neighbors<'_> {
        Neighbors {
            above: &self.infos[index - self.stride],
            left: &self.infos[index - 1],
            above_left: &self.infos[index - self.stride - 1],
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Neighbors<'a> {
    pub(crate) above: &'a ModeInfo,
    pub(crate) left: &'a ModeInfo,
    pub(crate) above_left: &'a ModeInfo,
}

/// The vectors of the neighbors of a macroblock, with the weights that choose the probabilities of the inter modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NearMvs {
    pub(crate) nearest: Mv,
    pub(crate) near: Mv,
    /// Base of new vectors, not clamped.
    pub(crate) best: Mv,
    pub(crate) counts: [usize; 4],
}

impl NearMvs {
    pub(crate) fn find(neighbors: Neighbors<'_>, ref_frame: RefFrame, sign_bias: &SignBias) -> Self {
        if neighbors.above.is_copy() && neighbors.left.is_copy() && neighbors.above_left.is_copy() {
            // By far the most common case when a part of the picture does not change.
            return Self {
                nearest: Mv::ZERO,
                near: Mv::ZERO,
                best: Mv::ZERO,
                counts: [5, 0, 0, 0],
            };
        }
        // The first vector stays zero.
        let mut mvs = [Mv::ZERO; 4];
        let mut counts = [0; 4];
        let mut found = 0;
        for (info, weight) in [(neighbors.above, 2), (neighbors.left, 2), (neighbors.above_left, 1)] {
            // Branches would be hard to predict when the content is noisy.
            let is_inter = info.ref_frame != RefFrame::Intra;
            let is_inverted = sign_bias[info.ref_frame as usize] != sign_bias[ref_frame as usize];
            let mv = if is_inverted { -info.mv } else { info.mv };
            let mv = if is_inter { mv } else { Mv::ZERO };
            let is_zero = mv.is_zero();
            found += usize::from(!is_zero & (mv != mvs[found]));
            let slot = if is_zero { 0 } else { found };
            mvs[slot] = mv;
            counts[slot] += if is_inter { weight } else { 0 };
        }
        // The three neighbors have vectors, and the last one is the same as the first one.
        if counts[3] > 0 && mvs[3] == mvs[1] {
            counts[1] += 1;
        }
        let is_split = |info: &ModeInfo| usize::from(info.mode == MbMode::SplitMv);
        counts[3] = (is_split(neighbors.above) + is_split(neighbors.left)) * 2 + is_split(neighbors.above_left);
        if counts[2] > counts[1] {
            counts.swap(1, 2);
            mvs.swap(1, 2);
        }
        Self {
            nearest: mvs[1],
            near: mvs[2],
            best: if counts[1] >= counts[0] { mvs[1] } else { Mv::ZERO },
            counts,
        }
    }
}

/// Distances from a macroblock to the edges of the frame, in 1/8 of a pixel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MbEdges {
    pub(crate) left: i32,
    pub(crate) right: i32,
    pub(crate) top: i32,
    pub(crate) bottom: i32,
}

impl MbEdges {
    /// How far a vector can go out of the frame.
    const MARGIN: i32 = 16 << 3;

    pub(crate) fn new(mb_row: usize, mb_col: usize, mb_rows: usize, mb_cols: usize) -> Self {
        // A frame has at most 1024 macroblocks in each direction.
        let distance = |mbs: usize| (mbs as i32 * 16) << 3;
        Self {
            left: -distance(mb_col),
            right: distance(mb_cols - 1 - mb_col),
            top: -distance(mb_row),
            bottom: distance(mb_rows - 1 - mb_row),
        }
    }

    /// Moves a vector inside the area that the format allows.
    pub(crate) fn clamp(&self, mv: Mv) -> Mv {
        let clamp =
            |value: i16, min: i32, max: i32| i32::from(value).clamp(min - Self::MARGIN, max + Self::MARGIN) as i16;
        Mv {
            row: clamp(mv.row, self.top, self.bottom),
            col: clamp(mv.col, self.left, self.right),
        }
    }

    pub(crate) fn contains(&self, mv: Mv) -> bool {
        self.clamp(mv) == mv
    }
}

/// Context that chooses the row of `SUB_MV_REF_PROBS`, from the vectors on the left and above.
pub(crate) fn sub_mv_context(left: Mv, above: Mv) -> usize {
    usize::from(above.is_zero()) << 2 | usize::from(left.is_zero()) << 1 | usize::from(left == above)
}

/// Partition of each block, for each way to split a macroblock.
pub(crate) const SPLIT_PARTITIONS: [[u8; 16]; 4] = [
    [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1],
    [0, 0, 1, 1, 0, 0, 1, 1, 0, 0, 1, 1, 0, 0, 1, 1],
    [0, 0, 1, 1, 0, 0, 1, 1, 2, 2, 3, 3, 2, 2, 3, 3],
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
];

/// First block of each partition, for each way to split a macroblock.
pub(crate) const SPLIT_FIRST_BLOCKS: [&[usize]; 4] = [
    &[0, 8],
    &[0, 2],
    &[0, 2, 8, 10],
    &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
];

/// Probabilities of the ways to split a macroblock.
pub(crate) const SPLIT_PROBS: [u8; 3] = [110, 111, 150];
