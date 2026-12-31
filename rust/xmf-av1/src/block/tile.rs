//! State of the syntax in a tile.

use std::ops::Range;

use super::coefficients::Levels;
use super::filter_units::RestorationState;
use super::{BlockInfo, BlockMap, ColourMap, EdgeContexts, MotionField, MvStack, RestorationUnit};
use crate::entropy::Cdfs;
use crate::header::{FrameHeader, Segmentation, SequenceHeader, REFS_PER_FRAME};
use crate::memory::OutOfMemory;
use crate::types::{RefFrame, INTRA_FRAME, LAST_FRAME};

/// What all the blocks of a frame share.
#[derive(Debug, Clone)]
pub struct FrameInfo<'a> {
    pub sequence: &'a SequenceHeader,
    pub header: &'a FrameHeader,
    /// `MotionFieldMvs`, when the frame uses the motion of other frames.
    pub motion_field: Option<&'a MotionField>,
    /// `PrevSegmentIds`, in rows of `columns` units. `None` when they are all 0.
    pub previous_segments: Option<&'a [u8]>,
    /// Whether each reference, from `LAST_FRAME`, has another size than the frame.
    pub is_scaled: [bool; REFS_PER_FRAME],
    /// `MiRows`
    pub rows: usize,
    /// `MiCols`
    pub columns: usize,
    /// `RefFrameSignBias`: whether each reference is shown after the frame.
    is_backward: [bool; REFS_PER_FRAME],
}

impl<'a> FrameInfo<'a> {
    pub fn new(
        sequence: &'a SequenceHeader,
        header: &'a FrameHeader,
        motion_field: Option<&'a MotionField>,
        previous_segments: Option<&'a [u8]>,
        is_scaled: [bool; REFS_PER_FRAME],
    ) -> Self {
        Self {
            sequence,
            header,
            motion_field,
            previous_segments,
            is_scaled,
            rows: header.size.rows4(),
            columns: header.size.columns4(),
            is_backward: header
                .ref_order_hints
                .map(|hint| sequence.distance(hint, header.order_hint) > 0),
        }
    }

    pub fn is_backward(&self, reference: RefFrame) -> bool {
        self.is_backward[(reference - LAST_FRAME) as usize]
    }

    /// Distance between the frame and one of its references. It is negative for a reference that is shown before.
    pub fn distance(&self, reference: RefFrame) -> i32 {
        let hint = self.header.ref_order_hints[(reference - LAST_FRAME) as usize];
        self.sequence.distance(hint, self.header.order_hint)
    }

    /// Size of the superblocks, in units of 4 samples.
    pub fn superblock4(&self) -> usize {
        if self.sequence.has_128x128_superblocks {
            32
        } else {
            16
        }
    }
}

/// Memory of a tile that is done, for the next one.
#[derive(Debug, Clone)]
pub struct TileMemory {
    above: EdgeContexts,
    left: EdgeContexts,
    levels: Levels,
    colour_maps: [ColourMap; 2],
}

impl TileMemory {
    pub fn new() -> Result<Self, OutOfMemory> {
        Ok(Self {
            above: EdgeContexts::default(),
            left: EdgeContexts::default(),
            levels: Levels::default(),
            colour_maps: [ColourMap::new()?, ColourMap::new()?],
        })
    }
}

/// Reads or writes a tile.
#[derive(Debug, Clone)]
pub struct TileCoder<'a, C> {
    pub frame: &'a FrameInfo<'a>,
    pub coder: C,
    pub cdfs: Cdfs,
    /// Blocks of the tile that are done.
    pub map: BlockMap,
    pub above: EdgeContexts,
    pub left: EdgeContexts,
    pub levels: Levels,
    /// Colours of the samples of the block, for luma and chroma.
    pub colour_maps: [ColourMap; 2],
    pub mv_stack: MvStack,
    /// Units of the loop restoration in the tile.
    pub restoration: Vec<RestorationUnit>,
    pub(super) restoration_state: RestorationState,
    /// `CurrentQIndex`
    pub(super) quantizer_index: u8,
    /// `DeltaLF`
    pub(super) level_deltas: [i8; 4],
    /// `ReadDeltas`: whether the next block has the changes of the quantizer.
    pub(super) has_deltas: bool,
    /// `cdef_idx` of the blocks of 64x64 of the superblock, or `None` when it is not known yet.
    pub cdef_indices: [Option<u8>; 4],
    /// The one to write for the next blocks.
    pub cdef_choice: u8,
}

impl<'a, C> TileCoder<'a, C> {
    /// Starts a tile. The positions are in units of 4 samples.
    pub fn new(
        frame: &'a FrameInfo<'a>,
        rows: Range<usize>,
        columns: Range<usize>,
        coder: C,
        cdfs: Cdfs,
    ) -> Result<Self, OutOfMemory> {
        let memory = TileMemory::new()?;
        Self::with_memory(frame, rows, columns, coder, cdfs, BlockMap::default(), memory)
    }

    /// The same as [`Self::new`], with the memory of another tile. The blocks of `map` are removed.
    pub fn with_memory(
        frame: &'a FrameInfo<'a>,
        rows: Range<usize>,
        columns: Range<usize>,
        coder: C,
        cdfs: Cdfs,
        mut map: BlockMap,
        memory: TileMemory,
    ) -> Result<Self, OutOfMemory> {
        let TileMemory {
            mut above,
            mut left,
            levels,
            colour_maps,
        } = memory;
        above.reset(columns.len())?;
        left.reset(rows.len())?;
        map.reset(rows, columns)?;
        Ok(Self {
            frame,
            coder,
            cdfs,
            map,
            above,
            left,
            levels,
            colour_maps,
            mv_stack: MvStack::default(),
            restoration: Vec::new(),
            restoration_state: RestorationState::default(),
            quantizer_index: frame.header.quant.base_index,
            level_deltas: [0; 4],
            has_deltas: false,
            cdef_indices: [None; 4],
            cdef_choice: 0,
        })
    }

    /// Returns the blocks, and the memory for another tile.
    pub fn finish(self) -> (BlockMap, TileMemory) {
        let memory = TileMemory {
            above: self.above,
            left: self.left,
            levels: self.levels,
            colour_maps: self.colour_maps,
        };
        (self.map, memory)
    }

    /// Prepares the state for a row of superblocks: `clear_left_context()`.
    pub fn start_row(&mut self) -> Result<(), OutOfMemory> {
        self.left.reset(self.map.rows().len())
    }

    /// Prepares the state for a superblock.
    pub fn start_superblock(&mut self) -> Result<(), OutOfMemory> {
        self.has_deltas = self.frame.header.deltas.quantizer.is_some();
        self.cdef_indices = [None; 4];
        self.map.start_superblock()
    }

    /// Levels of the loop filter for a block: section 7.14.5 of the specification.
    pub fn filter_levels(&self, block: &BlockInfo) -> [u8; 4] {
        let header = self.frame.header;
        let params = &header.loop_filter;
        let has_one_delta = !header.deltas.has_multiple_levels;
        std::array::from_fn(|index| {
            let limit = |level: i32| level.clamp(0, 63);
            let delta = self.level_deltas[if has_one_delta { 0 } else { index }];
            let mut level = limit(i32::from(params.levels[index]) + i32::from(delta));
            let feature = Segmentation::LOOP_FILTER + index;
            if let Some(change) = header.segmentation.feature(block.segment, feature) {
                level = limit(level + i32::from(change));
            }
            if params.has_deltas {
                let reference = block.refs[0].max(INTRA_FRAME);
                let mut change = i32::from(params.ref_deltas[reference as usize]);
                if reference > INTRA_FRAME {
                    change += i32::from(params.mode_deltas[usize::from(!block.has_global_mv())]);
                }
                level = limit(level + (change << (level >> 5)));
            }
            level as u8
        })
    }

    /// Row and column from the start of the tile.
    #[inline(always)]
    pub(super) fn offsets(&self, row: usize, column: usize) -> (usize, usize) {
        (row - self.map.rows().start, column - self.map.columns().start)
    }

    /// The blocks above and on the left of a position.
    #[inline(always)]
    pub(super) fn neighbours(&self, row: usize, column: usize) -> Neighbours {
        Neighbours {
            above: self.map.get(row.wrapping_sub(1), column).copied(),
            left: self.map.get(row, column.wrapping_sub(1)).copied(),
        }
    }
}

/// The blocks above and on the left of the first sample of a block.
#[derive(Debug, Clone, Copy)]
pub struct Neighbours {
    pub above: Option<BlockInfo>,
    pub left: Option<BlockInfo>,
}

impl Neighbours {
    /// Returns how many of them have a property.
    #[inline(always)]
    pub(super) fn count(&self, has: impl Fn(&BlockInfo) -> bool) -> usize {
        usize::from(self.above.as_ref().is_some_and(&has)) + usize::from(self.left.as_ref().is_some_and(&has))
    }
}
