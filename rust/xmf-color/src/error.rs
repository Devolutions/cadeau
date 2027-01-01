use core::fmt;

use crate::plane::{Rect, Size};
use crate::yuv::YuvFormat;

/// Names the plane that a [`ConvertError`] is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlaneName {
    /// The packed BGRA image.
    Bgra,
    /// The luma plane.
    Y,
    /// The blue difference plane.
    U,
    /// The red difference plane.
    V,
    /// The plane of both differences in NV12.
    Uv,
    /// The luma plane of the auxiliary view of AVC444.
    AuxiliaryY,
    /// The first chroma plane of the auxiliary view of AVC444.
    AuxiliaryU,
    /// The second chroma plane of the auxiliary view of AVC444.
    AuxiliaryV,
    /// The plane of chroma of the auxiliary view of AVC444, in NV12.
    AuxiliaryUv,
}

impl fmt::Display for PlaneName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Bgra => "BGRA",
            Self::Y => "Y",
            Self::U => "U",
            Self::V => "V",
            Self::Uv => "UV",
            Self::AuxiliaryY => "auxiliary Y",
            Self::AuxiliaryU => "auxiliary U",
            Self::AuxiliaryV => "auxiliary V",
            Self::AuxiliaryUv => "auxiliary UV",
        })
    }
}

/// Why a conversion was refused. Nothing is written when a conversion fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ConvertError {
    /// The stride of a plane is shorter than one row.
    StrideTooSmall {
        /// The plane with the bad stride.
        plane: PlaneName,
        /// The stride that was given, in bytes.
        stride: usize,
        /// The size of one row, in bytes.
        required: usize,
    },
    /// The buffer of a plane ends before its last row does.
    BufferTooSmall {
        /// The plane with the short buffer.
        plane: PlaneName,
        /// The length of the buffer that was given, in bytes.
        len: usize,
        /// The length that the frame needs, in bytes.
        required: usize,
    },
    /// The rectangle is not inside the frame.
    RectOutOfBounds {
        /// The rectangle that was given.
        rect: Rect,
        /// The size of the frame.
        size: Size,
    },
    /// The frame is too large to address.
    SizeOverflow {
        /// The size of the frame.
        size: Size,
    },
    /// The views of AVC444 have a size that their layout cannot have, or that is smaller than the frame.
    InvalidViewSize {
        /// The size of the views.
        view: Size,
        /// The size of the frame.
        size: Size,
    },
    /// The list of blocks does not have those of the frame.
    BlockCount {
        /// The number of blocks that was given.
        len: usize,
        /// The number of blocks of the frame.
        required: usize,
    },
    /// There is no pixel to make the result from.
    EmptySource {
        /// The size of the source.
        size: Size,
    },
    /// No image can have this format, or it has too many bits.
    UnsupportedFormat {
        /// The format that was given.
        format: YuvFormat,
    },
}

impl fmt::Display for ConvertError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StrideTooSmall {
                plane,
                stride,
                required,
            } => write!(f, "{plane} stride is {stride} bytes, but a row is {required} bytes"),
            Self::BufferTooSmall { plane, len, required } => {
                write!(f, "{plane} buffer is {len} bytes, but the frame needs {required} bytes")
            }
            Self::RectOutOfBounds { rect, size } => write!(
                f,
                "rectangle {}x{} at ({}, {}) is outside the {}x{} frame",
                rect.width, rect.height, rect.x, rect.y, size.width, size.height
            ),
            Self::SizeOverflow { size } => write!(f, "{}x{} frame is too large", size.width, size.height),
            Self::InvalidViewSize { view, size } => write!(
                f,
                "views of {}x{} cannot hold a {}x{} frame in this layout",
                view.width, view.height, size.width, size.height
            ),
            Self::BlockCount { len, required } => write!(f, "{len} blocks were given, but the frame has {required}"),
            Self::EmptySource { size } => write!(f, "{}x{} source has no pixels", size.width, size.height),
            Self::UnsupportedFormat { format } => write!(f, "{format:?} is not supported"),
        }
    }
}

impl std::error::Error for ConvertError {}
