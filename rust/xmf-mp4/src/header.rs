//! Description of a recording, as given by the caller.

use crate::codec::Codec;
use crate::MuxError;

const DEFAULT_FRAGMENT_DURATION_NS: u64 = 1_000_000_000;
const DEFAULT_FRAGMENT_BYTES: usize = 1024 * 1024;

/// Keeps the size of a fragment below 32 bits, whatever the last frame is.
pub(crate) const MAX_FRAGMENT_BYTES: usize = 1024 * 1024 * 1024;

/// Description of a recording: its track, and how it is cut into fragments.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct MovieHeader {
    /// The video track.
    pub video: VideoTrack,
    /// Duration after which a new fragment starts even without a key frame, in nanoseconds. Defaults to one second.
    ///
    /// An interrupted recording loses about as much.
    pub max_fragment_duration_ns: u64,
    /// Size after which a new fragment starts even without a key frame, in bytes. Defaults to 1 MiB, and cannot be more
    /// than 1 GiB.
    ///
    /// This is also the memory used, unless one frame is larger.
    pub max_fragment_bytes: usize,
}

impl MovieHeader {
    /// Creates a header with the default limits for fragments.
    #[must_use]
    pub fn new(video: VideoTrack) -> Self {
        Self {
            video,
            max_fragment_duration_ns: DEFAULT_FRAGMENT_DURATION_NS,
            max_fragment_bytes: DEFAULT_FRAGMENT_BYTES,
        }
    }

    pub(crate) fn validate(&self) -> Result<(), MuxError> {
        if self.max_fragment_bytes > MAX_FRAGMENT_BYTES {
            return Err(MuxError::InvalidHeader("the fragments are too large"));
        }
        match self.video.size {
            Some(size) if !size.is_valid() => Err(MuxError::InvalidHeader(
                "the width and the height must be from 1 to 65535",
            )),
            _ => Ok(()),
        }
    }
}

/// Description of a video track.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct VideoTrack {
    /// Codec of the frames.
    pub codec: Codec,
    /// Size of the frames, in pixels. It is read from the first key frame when it is absent.
    pub size: Option<Dimensions>,
    /// Colour description. When it is absent, players use what the frames say, or guess.
    pub colour: Option<Colour>,
}

impl VideoTrack {
    /// Creates a track whose size comes from the frames, without a colour description.
    #[must_use]
    pub fn new(codec: Codec) -> Self {
        Self {
            codec,
            size: None,
            colour: None,
        }
    }
}

/// Width and height of a picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Dimensions {
    /// Horizontal size.
    pub width: u32,
    /// Vertical size.
    pub height: u32,
}

impl Dimensions {
    /// Groups a width and a height.
    #[must_use]
    pub const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }

    /// Returns whether both sizes fit in the 16 bits that they have in a file.
    pub(crate) fn is_valid(self) -> bool {
        let is_valid = |size| (1..=u32::from(u16::MAX)).contains(&size);
        is_valid(self.width) && is_valid(self.height)
    }
}

/// Colour description of a video track, with the code points of ITU-T H.273.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Colour {
    /// Colour primaries.
    pub primaries: u16,
    /// Transfer characteristics.
    pub transfer_characteristics: u16,
    /// Matrix used to derive luma and chroma.
    pub matrix_coefficients: u16,
    /// Whether luma goes from 0 to 255, rather than from 16 to 235.
    pub is_full_range: bool,
}

impl Colour {
    /// Full range BT.709 with the sRGB transfer function, which is what XMF encodes.
    ///
    /// Players assume limited range when a recording is not tagged, and show washed out or crushed colours.
    #[must_use]
    pub const fn full_range_bt709() -> Self {
        const BT709: u16 = 1;
        const SRGB: u16 = 13;

        Self {
            primaries: BT709,
            transfer_characteristics: SRGB,
            matrix_coefficients: BT709,
            is_full_range: true,
        }
    }
}
