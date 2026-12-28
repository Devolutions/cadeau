//! How the header and the modes are written: the trees of the format.

use crate::common::modes::{BlockMode, MbMode};
use crate::encoder::bool_encoder::Path;

/// Luma mode of a macroblock, in inter frames.
pub(crate) fn y_mode(mode: MbMode) -> Path {
    match mode {
        MbMode::Dc => &[(0, false)],
        MbMode::Vertical => &[(0, true), (1, false), (2, false)],
        MbMode::Horizontal => &[(0, true), (1, false), (2, true)],
        MbMode::TrueMotion => &[(0, true), (1, true), (3, false)],
        _ => &[(0, true), (1, true), (3, true)],
    }
}

/// Luma mode of a macroblock, in key frames.
pub(crate) fn key_frame_y_mode(mode: MbMode) -> Path {
    match mode {
        MbMode::Dc => &[(0, true), (1, false), (2, false)],
        MbMode::Vertical => &[(0, true), (1, false), (2, true)],
        MbMode::Horizontal => &[(0, true), (1, true), (3, false)],
        MbMode::TrueMotion => &[(0, true), (1, true), (3, true)],
        _ => &[(0, false)],
    }
}

/// Chroma mode of a macroblock.
pub(crate) fn uv_mode(mode: MbMode) -> Path {
    match mode {
        MbMode::Dc => &[(0, false)],
        MbMode::Vertical => &[(0, true), (1, false)],
        MbMode::Horizontal => &[(0, true), (1, true), (2, false)],
        _ => &[(0, true), (1, true), (2, true)],
    }
}

/// Mode of a 4x4 luma block.
pub(crate) fn block_mode(mode: BlockMode) -> Path {
    match mode {
        BlockMode::Dc => &[(0, false)],
        BlockMode::TrueMotion => &[(0, true), (1, false)],
        BlockMode::Vertical => &[(0, true), (1, true), (2, false)],
        BlockMode::Horizontal => &[(0, true), (1, true), (2, true), (3, false), (4, false)],
        BlockMode::LeftDown => &[(0, true), (1, true), (2, true), (3, true), (6, false)],
        BlockMode::RightDown => &[(0, true), (1, true), (2, true), (3, false), (4, true), (5, false)],
        BlockMode::VerticalRight => &[(0, true), (1, true), (2, true), (3, false), (4, true), (5, true)],
        BlockMode::VerticalLeft => &[(0, true), (1, true), (2, true), (3, true), (6, true), (7, false)],
        BlockMode::HorizontalDown => &[
            (0, true),
            (1, true),
            (2, true),
            (3, true),
            (6, true),
            (7, true),
            (8, false),
        ],
        BlockMode::HorizontalUp => &[
            (0, true),
            (1, true),
            (2, true),
            (3, true),
            (6, true),
            (7, true),
            (8, true),
        ],
    }
}

/// Mode of an inter macroblock. The encoder never splits macroblocks.
pub(crate) fn mv_mode(mode: MbMode) -> Path {
    match mode {
        MbMode::ZeroMv => &[(0, false)],
        MbMode::NearestMv => &[(0, true), (1, false)],
        MbMode::NearMv => &[(0, true), (1, true), (2, false)],
        MbMode::NewMv => &[(0, true), (1, true), (2, true), (3, false)],
        _ => &[(0, true), (1, true), (2, true), (3, true)],
    }
}

/// Magnitudes of motion vector components that are less than 8.
pub(crate) const SHORT_MVS: [Path; 8] = [
    &[(0, false), (1, false), (2, false)],
    &[(0, false), (1, false), (2, true)],
    &[(0, false), (1, true), (3, false)],
    &[(0, false), (1, true), (3, true)],
    &[(0, true), (4, false), (5, false)],
    &[(0, true), (4, false), (5, true)],
    &[(0, true), (4, true), (6, false)],
    &[(0, true), (4, true), (6, true)],
];
