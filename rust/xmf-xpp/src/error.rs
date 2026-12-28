use core::fmt;

/// Names the plane that a [`PlaneError`] is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PlaneName {
    /// The image to read, or the first of two images to compare.
    Source,
    /// The image to write, or the second of two images to compare.
    Destination,
    /// The luma plane.
    Y,
    /// The orange difference plane.
    Co,
    /// The green difference plane.
    Cg,
    /// The blue difference plane.
    U,
    /// The red difference plane.
    V,
}

impl fmt::Display for PlaneName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Source => "source",
            Self::Destination => "destination",
            Self::Y => "Y",
            Self::Co => "Co",
            Self::Cg => "Cg",
            Self::U => "U",
            Self::V => "V",
        })
    }
}

/// Why a plane was refused. Lengths are in elements of the plane, which are bytes or `i16`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PlaneError {
    /// The rows of a plane overlap each other.
    StrideTooSmall {
        /// The plane with the bad stride.
        plane: PlaneName,
        /// The stride that was given.
        stride: isize,
        /// The length of one row.
        required: usize,
    },
    /// Some rows are not inside the buffer of a plane.
    OutOfBounds {
        /// The plane with the short buffer.
        plane: PlaneName,
        /// The length of the buffer that was given.
        len: usize,
    },
}

impl fmt::Display for PlaneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StrideTooSmall {
                plane,
                stride,
                required,
            } => write!(f, "{plane} stride is {stride}, but a row needs {required}"),
            Self::OutOfBounds { plane, len } => {
                write!(
                    f,
                    "{plane} buffer has a length of {len}, but the image does not fit in it"
                )
            }
        }
    }
}

impl std::error::Error for PlaneError {}
