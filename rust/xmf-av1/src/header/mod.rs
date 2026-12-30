//! Headers of the sequence and of the frames: section 5.5 and following of the specification.

mod frame;
mod sequence;
mod write;

pub use frame::{
    CdefParams, DeltaParams, FilmGrain, FrameHeader, FrameSize, FrameType, GlobalMotion, GrainPlane, InterpFilter,
    LoopFilterParams, MotionType, QuantParams, References, RestorationParams, RestorationType, Segmentation,
    ShownFrame, TileInfo, TxMode, UncompressedHeader, REFS_PER_FRAME, REF_SLOTS, SEGMENTS,
};
pub use sequence::{Colour, DecoderModel, OperatingPoint, SequenceHeader, Toggle};
