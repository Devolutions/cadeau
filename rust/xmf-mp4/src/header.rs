//! Description of a recording, as given by the caller.

use crate::codec::{AudioCodec, Codec};
use crate::file::CoverFormat;
use crate::opus;
use crate::MuxError;

const DEFAULT_FRAGMENT_DURATION_NS: u64 = 1_000_000_000;
const DEFAULT_FRAGMENT_BYTES: usize = 1024 * 1024;

/// Keeps the size of a fragment below 32 bits, whatever the last frame is.
pub(crate) const MAX_FRAGMENT_BYTES: usize = 1024 * 1024 * 1024;

/// Limit on the size of all the tags of a file that is written, in bytes.
const MAX_TAGS_LEN: usize = 8 * 1024 * 1024;

/// Limit on the size of all the covers of a file that is written, in bytes.
const MAX_COVERS_LEN: usize = 16 * 1024 * 1024;

/// Description of a recording: its tracks, and how it is cut into fragments.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct MovieHeader {
    /// The video track.
    pub video: VideoTrack,
    /// The sound, if there is some.
    pub audio: Option<AudioTrack>,
    /// Whether there is a track for [events](crate::Muxer::write_event).
    pub events: bool,
    /// Names and values, such as `TITLE`, that tell what the file is. An interrupted file has them too.
    ///
    /// Each name is there once. Programs know few of them: Windows only shows `TITLE` and `COMMENT`.
    pub tags: Vec<(String, String)>,
    /// Pictures that programs show for the file, with their format. The first one is the main one. They can have 16 MiB together.
    ///
    /// They are written twice: an interrupted file has them too.
    pub covers: Vec<(CoverFormat, Vec<u8>)>,
    /// When the recording was made, in nanoseconds since the start of 2001, as in WebM files. The file has the second.
    pub date_utc_ns: Option<i64>,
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
            audio: None,
            events: false,
            tags: Vec::new(),
            covers: Vec::new(),
            date_utc_ns: None,
            max_fragment_duration_ns: DEFAULT_FRAGMENT_DURATION_NS,
            max_fragment_bytes: DEFAULT_FRAGMENT_BYTES,
        }
    }

    pub(crate) fn validate(&self) -> Result<(), MuxError> {
        if self.max_fragment_bytes > MAX_FRAGMENT_BYTES {
            return Err(MuxError::InvalidHeader("the fragments are too large"));
        }
        if self.audio.as_ref().is_some_and(|audio| audio.opus_head().is_none()) {
            return Err(MuxError::InvalidHeader("the header of the sound is invalid"));
        }
        if self.tags.iter().any(|(name, _)| name.is_empty()) {
            return Err(MuxError::InvalidHeader("a tag has no name"));
        }
        let tags_len: usize = self.tags.iter().map(|(name, value)| name.len() + value.len()).sum();
        if tags_len > MAX_TAGS_LEN {
            return Err(MuxError::InvalidHeader("the tags are too long"));
        }
        if self.covers.iter().map(|(_, data)| data.len()).sum::<usize>() > MAX_COVERS_LEN {
            return Err(MuxError::InvalidHeader("the covers are too large"));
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

/// Description of a sound track.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct AudioTrack {
    /// Codec of the packets.
    pub codec: AudioCodec,
    /// What the decoder needs before the packets, in the same form as in WebM. For Opus, this is the header `OpusHead`.
    pub codec_private: Vec<u8>,
}

impl AudioTrack {
    /// Creates a track for a stream of Opus, from its header `OpusHead`.
    ///
    /// Old Apple devices cannot play Opus in MP4 files. They show the video without sound.
    ///
    /// The sound should start with the first frame, with silence if needed: a file can say that it starts later, but some
    /// players, such as those of Windows, then play it too early.
    #[must_use]
    pub fn opus(head: impl Into<Vec<u8>>) -> Self {
        Self {
            codec: AudioCodec::Opus,
            codec_private: head.into(),
        }
    }

    /// Returns the number of channels, or `None` if the header is not valid.
    #[must_use]
    pub fn channels(&self) -> Option<u8> {
        self.opus_head().map(|head| head.channels)
    }

    /// Returns the duration of the sound to drop at the start, in nanoseconds. The times of the packets include it.
    #[must_use]
    pub fn codec_delay_ns(&self) -> u64 {
        let samples = self.opus_head().map_or(0, |head| head.pre_skip);
        u64::from(samples) * 1_000_000_000 / u64::from(opus::TIMESCALE)
    }

    /// Returns a packet with 20 ms of silence, or `None` if there are more than two channels.
    ///
    /// Such packets can fill the time before the sound.
    #[must_use]
    pub fn silence(&self) -> Option<Vec<u8>> {
        opus::silence(&self.opus_head()?)
    }

    pub(crate) fn opus_head(&self) -> Option<opus::Head<'_>> {
        let AudioCodec::Opus = self.codec;
        opus::Head::parse(&self.codec_private)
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
