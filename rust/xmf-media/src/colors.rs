use xmf_color::{Matrix, Range};
use xmf_webm::{Colour, VideoSettings};

/// Meaning of the samples of a picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Colors {
    /// Matrix, as a code of H.273. [`UNKNOWN_MATRIX`](Self::UNKNOWN_MATRIX) when nothing tells it.
    pub matrix: u32,
    /// Meaning of the lowest and highest values, or `None` when nothing tells it.
    pub range: Option<Range>,
}

impl Colors {
    /// Code of H.273 for a matrix that is not known.
    pub const UNKNOWN_MATRIX: u32 = 2;

    /// Colors that nothing describes.
    pub const UNKNOWN: Self = Self {
        matrix: Self::UNKNOWN_MATRIX,
        range: None,
    };

    /// Colors that the recorder writes: BT.709 with the full range.
    pub const SCREEN: Self = Self {
        matrix: 1,
        range: Some(Range::Full),
    };

    /// Returns what a WebM file tells about the colors of a track, or `None` if it tells nothing.
    ///
    /// A matrix of 0 without a range counts as nothing: it is what a program writes when it did not set the colors.
    #[must_use]
    pub fn from_webm(video: &VideoSettings) -> Option<Self> {
        let colour = video.colour.as_ref()?;
        let matrix = colour.matrix_coefficients.and_then(|code| u32::try_from(code).ok());
        let colors = Self {
            matrix: matrix.unwrap_or(Self::UNKNOWN_MATRIX),
            range: match colour.range {
                Some(1) => Some(Range::Studio),
                Some(2) => Some(Range::Full),
                _ => None,
            },
        };
        (colors.matrix != 0 || colors.range.is_some()).then_some(colors)
    }

    /// Returns the description for a WebM file, or `None` if nothing is known.
    ///
    /// It always has the four values that players use. Some show wrong colors when only a part of them is there.
    #[must_use]
    pub fn to_webm(self) -> Option<Colour> {
        if self == Self::UNKNOWN {
            return None;
        }
        let (primaries, transfer) = self.primaries_and_transfer();
        Some(Colour {
            matrix_coefficients: Some(self.matrix.into()),
            range: Some(match self.range {
                None => 0,
                Some(Range::Studio) => 1,
                Some(Range::Full) => 2,
            }),
            transfer_characteristics: Some(transfer.into()),
            primaries: Some(primaries.into()),
            ..Colour::default()
        })
    }

    /// Returns the description for an MP4 file, or `None` if nothing is known, or if MP4 has no such matrix.
    #[must_use]
    pub fn to_mp4(self) -> Option<xmf_mp4::Colour> {
        if self == Self::UNKNOWN {
            return None;
        }
        let (primaries, transfer) = self.primaries_and_transfer();
        Some(xmf_mp4::Colour {
            primaries: primaries.into(),
            transfer_characteristics: transfer.into(),
            matrix_coefficients: self.matrix.try_into().ok()?,
            is_full_range: self.range != Some(Range::Studio),
        })
    }

    /// Returns the other codes of H.273. They are only known for the recorder.
    pub(crate) fn primaries_and_transfer(self) -> (u8, u8) {
        const BT709: u8 = 1;
        const SRGB: u8 = 13;
        const UNKNOWN: u8 = 2;

        if self == Self::SCREEN {
            (BT709, SRGB)
        } else {
            (UNKNOWN, UNKNOWN)
        }
    }

    pub(crate) fn new(matrix: u32, is_full_range: bool) -> Self {
        Self {
            matrix,
            range: Some(if is_full_range { Range::Full } else { Range::Studio }),
        }
    }

    /// Uses the colors of the file for a stream that does not tell its own.
    ///
    /// VP9 and H.264 streams without colors have the studio range, but the encoder may just not have been told.
    pub(crate) fn or(self, of_file: Self) -> Self {
        if self.matrix == Self::UNKNOWN_MATRIX {
            Self {
                matrix: of_file.matrix,
                range: of_file.range.or(self.range),
            }
        } else {
            self
        }
    }

    /// Returns `None` if the conversion to BGRA does not have this matrix.
    pub(crate) fn for_conversion(self) -> Option<(Matrix, Range)> {
        let matrix = match self.matrix {
            0 => Matrix::Identity,
            1 | Self::UNKNOWN_MATRIX => Matrix::Bt709,
            4 => Matrix::Fcc,
            5 | 6 => Matrix::Bt601,
            7 => Matrix::Smpte240,
            9 => Matrix::Bt2020,
            _ => return None,
        };
        Some((matrix, self.range.unwrap_or(Range::Full)))
    }
}
