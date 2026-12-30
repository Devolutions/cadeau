//! Syntax of the blocks: section 5.11 of the specification, and the choice of the probabilities in section 8.3.2.
//!
//! The decoder and the encoder use the same functions, see [`Coder`].

mod coder;
pub mod coefficients;
mod contexts;
mod filter_units;
mod inter;
mod map;
mod mode_info;
mod motion_field;
mod mv_stack;
mod palette;
mod partition;
mod reference;
mod tile;
mod transform;

pub use coder::Coder;
pub use contexts::{CoefContexts, EdgeContexts};
pub use filter_units::{unit_counts, RestorationFilter, RestorationUnit};
pub use map::BlockMap;
pub use motion_field::{MotionField, SavedMotion, SavedMvs};
pub use mv_stack::MvStack;
pub use palette::{ColourMap, MAX_COLOURS};
pub use tile::{FrameInfo, TileCoder};
pub use transform::{chroma_tx_size, TransformTree};

use crate::header::InterpFilter;
use crate::predict::blend::FadeMode;
use crate::predict::warp::WarpSample;
use crate::types::{
    BlockSize, FilterIntraMode, IntraMode, MotionVector, MvMode, RefFrame, TxSize, INTRA_FRAME, NO_REF,
};

/// What the next blocks, and the filters after the prediction, need to know about a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockInfo {
    /// `Mv`
    pub mvs: [MotionVector; 2],
    /// `RefFrame`. The second one is [`INTRA_FRAME`] when a prediction of each kind are blended.
    pub refs: [RefFrame; 2],
    /// `YMode` of inter blocks. Both are the same when there is one reference.
    pub mv_modes: [MvMode; 2],
    /// Vertical, then horizontal.
    pub filters: [InterpFilter; 2],
    pub size: BlockSize,
    /// `YMode` of intra blocks. [`IntraMode::Dc`] for the others.
    pub y_mode: IntraMode,
    pub uv_mode: IntraMode,
    pub segment: u8,
    /// Whether the prediction comes from other samples, in another frame or in this one.
    pub is_inter: bool,
    /// Whether there are no coefficients.
    pub skip: bool,
    pub skip_mode: bool,
    /// Whether the compound prediction uses a mask.
    pub comp_group_idx: bool,
    /// Whether the compound prediction does not depend on the distances.
    pub compound_idx: bool,
    /// Colours of luma and chroma, or 0 when the block does not use a palette.
    pub palette_sizes: [u8; 2],
    /// Levels of the loop filter: luma vertical, luma horizontal, U and V.
    pub filter_levels: [u8; 4],
}

impl Default for BlockInfo {
    fn default() -> Self {
        Self {
            mvs: [MotionVector::default(); 2],
            refs: [INTRA_FRAME, NO_REF],
            mv_modes: [MvMode::Nearest; 2],
            filters: [InterpFilter::Regular; 2],
            size: BlockSize::B4x4,
            y_mode: IntraMode::Dc,
            uv_mode: IntraMode::Dc,
            segment: 0,
            is_inter: false,
            skip: false,
            skip_mode: false,
            comp_group_idx: false,
            compound_idx: true,
            palette_sizes: [0; 2],
            filter_levels: [0; 4],
        }
    }
}

impl BlockInfo {
    /// Whether the block uses two reference frames.
    #[inline(always)]
    pub fn is_compound(&self) -> bool {
        self.refs[1] > INTRA_FRAME
    }

    /// `has_newmv()`
    #[inline(always)]
    pub fn has_new_mv(&self) -> bool {
        self.mv_modes.contains(&MvMode::New)
    }

    /// Whether the motion is the one of the frame: `GLOBALMV` or `GLOBAL_GLOBALMV`.
    #[inline(always)]
    pub fn has_global_mv(&self) -> bool {
        self.mv_modes[0] == MvMode::Global
    }
}

/// How the prediction of an inter block is refined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MotionMode {
    #[default]
    Simple,
    /// Blended with the predictions of the blocks around.
    Overlapped,
    LocalWarp,
}

/// How two inter predictions are blended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Compound {
    #[default]
    Average,
    /// With weights that depend on the distances of the frames.
    Distance,
    Wedge {
        index: u8,
        is_inverse: bool,
    },
    /// With a mask made of the differences.
    Difference {
        is_inverse: bool,
    },
}

/// Intra prediction to blend with an inter prediction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InterIntra {
    pub mode: FadeMode,
    /// Index of the wedge, or `None` when the mask depends on the mode.
    pub wedge: Option<u8>,
}

/// Everything that the stream says about a block, except its coefficients.
#[derive(Debug, Clone)]
pub struct Block {
    /// `MiRow`: position in units of 4 samples.
    pub row: usize,
    pub column: usize,
    pub info: BlockInfo,
    /// Whether the chroma samples are coded with this block. For small ones, only the last block has them.
    pub has_chroma: bool,
    /// `use_intrabc`
    pub copies_frame: bool,
    /// What to add to the angles of luma and chroma, from -3 to 3.
    pub angle_deltas: [i8; 2],
    /// Factors of luma for U and V, in 1/8, when the mode is [`IntraMode::Cfl`].
    pub cfl_alphas: [i8; 2],
    pub filter_intra: Option<FilterIntraMode>,
    /// Colours of Y, U and V.
    pub palettes: [[u16; MAX_COLOURS]; 3],
    /// `RefMvIdx`
    pub mv_index: usize,
    pub inter_intra: Option<InterIntra>,
    pub motion_mode: MotionMode,
    pub compound: Compound,
    /// Motion around the block, for [`MotionMode::LocalWarp`].
    pub warp_samples: WarpSamples,
    /// `get_qindex()`: index of the quantizer.
    pub quantizer_index: u8,
    pub is_lossless: bool,
    /// Sizes of the luma transforms.
    pub transforms: TransformTree,
}

/// Up to 8 samples.
#[derive(Debug, Clone, Copy, Default)]
pub struct WarpSamples {
    samples: [WarpSample; 8],
    count: usize,
}

impl WarpSamples {
    pub fn as_slice(&self) -> &[WarpSample] {
        &self.samples[..self.count]
    }
}

impl Block {
    pub fn new(row: usize, column: usize, size: BlockSize) -> Self {
        Self {
            row,
            column,
            info: BlockInfo {
                size,
                ..BlockInfo::default()
            },
            has_chroma: false,
            copies_frame: false,
            angle_deltas: [0; 2],
            cfl_alphas: [0; 2],
            filter_intra: None,
            palettes: [[0; MAX_COLOURS]; 3],
            mv_index: 0,
            inter_intra: None,
            motion_mode: MotionMode::Simple,
            compound: Compound::Average,
            warp_samples: WarpSamples::default(),
            quantizer_index: 0,
            is_lossless: false,
            transforms: TransformTree::default(),
        }
    }
}
