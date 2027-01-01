//! Makes a short video of pictures that are spread over a recording.

use core::fmt;
use core::num::NonZeroU32;
use std::error;
use std::io::{self, Seek, Write};

use xmf_color::{Plane, Size};
use xmf_media::{EncodeError, EncoderInput, EncoderSettings, Error, MaxSize, Preview, PreviewPicture, VideoEncoder};
use xmf_webm::Dimensions;

use crate::{Codec, Destination, EncodedFrame, FileKey, RecordingWriter, WriterConfig};

const BYTES_PER_PIXEL: usize = 4;

const NS_PER_MS: u64 = 1_000_000;

/// Limits of the settings.
const MAX_PICTURES: u32 = 1000;
const MIN_DURATION_NS: u64 = 20 * NS_PER_MS;
const MAX_DURATION_NS: u64 = 60_000 * NS_PER_MS;

/// For pictures of a screen with the same quality, VP8 is faster, but its files are 12 to 25 % larger.
const CODEC: Codec = Codec::Vp9;

/// Only a hint for the encoder.
const FRAME_RATE: u32 = 30;

/// Size of the encoded pictures. The first ones can be larger.
const PIXELS_PER_BIT: u64 = 2;

/// What to put in a clip.
#[derive(Debug)]
pub struct ClipSettings {
    /// From 1 to 1000.
    pub pictures: u32,
    /// How long each picture is shown, from 20 ms to one minute.
    pub picture_duration_ns: u64,
    pub max_size: MaxSize,
    /// Encrypts the clip. If the recording is encrypted, there must be one.
    pub encryption: Option<FileKey>,
    /// See [`WriterConfig::date_utc_ns`].
    pub date_utc_ns: Option<i64>,
    /// See [`WriterConfig::first_track_uid`].
    pub first_track_uid: Option<NonZeroU32>,
}

impl ClipSettings {
    /// Returns whether the number of pictures and their duration are in their ranges.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        (1..=MAX_PICTURES).contains(&self.pictures)
            && (MIN_DURATION_NS..=MAX_DURATION_NS).contains(&self.picture_duration_ns)
    }
}

/// Error returned when a clip cannot be made.
#[derive(Debug)]
#[non_exhaustive]
pub enum ClipError {
    /// The number of pictures or their duration is out of range.
    InvalidSettings,
    /// The recording is encrypted, and the clip would not be.
    KeyNeeded,
    /// The recording cannot be read.
    Read(Error),
    /// The pictures are too large.
    TooLarge,
    /// There is not enough memory.
    OutOfMemory,
    /// A picture cannot be encoded.
    Encode(EncodeError),
    /// The output cannot be opened.
    Open(io::Error),
    /// The output cannot be written.
    Write(crate::WriteError),
}

impl fmt::Display for ClipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidSettings => "the number of pictures or their duration is out of range",
            Self::KeyNeeded => "the recording is encrypted, and there is no key for the clip",
            Self::Read(_) => "failed to read the recording",
            Self::TooLarge => "the pictures are too large",
            Self::OutOfMemory => "there is not enough memory for the pictures",
            Self::Encode(_) => "failed to encode a picture",
            Self::Open(_) => "failed to open the output",
            Self::Write(_) => "failed to write the clip",
        })
    }
}

impl error::Error for ClipError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Read(error) => Some(error),
            Self::Encode(error) => Some(error),
            Self::Open(error) => Some(error),
            _ => None,
        }
    }
}

/// Rows of BGRA pixels, without bytes between them.
struct Canvas {
    data: Vec<u8>,
    size: Size,
}

impl Canvas {
    fn new(width: u32, height: u32) -> Result<Self, ClipError> {
        let size = to_size(width, height)?;
        let row = size.width.checked_mul(BYTES_PER_PIXEL);
        let len = row
            .and_then(|row| row.checked_mul(size.height))
            .ok_or(ClipError::OutOfMemory)?;
        let mut data = Vec::new();
        data.try_reserve_exact(len).map_err(|_| ClipError::OutOfMemory)?;
        data.resize(len, 0);
        Ok(Self { data, size })
    }

    /// Puts a picture, which is not larger, in the middle of a black one.
    fn draw(&mut self, picture: &PreviewPicture<'_>) -> Result<(), ClipError> {
        let inner = to_size(picture.width, picture.height)?;
        let (Some(left), Some(top)) = (
            self.size.width.checked_sub(inner.width),
            self.size.height.checked_sub(inner.height),
        ) else {
            return Err(ClipError::TooLarge);
        };
        self.data.fill(0);
        let rows = self.data.chunks_exact_mut(self.size.width * BYTES_PER_PIXEL);
        // The pictures of `Preview` have no bytes between their rows.
        let sources = picture.data.chunks_exact(inner.width * BYTES_PER_PIXEL);
        for (row, source) in rows.skip(top / 2).zip(sources) {
            row[left / 2 * BYTES_PER_PIXEL..][..source.len()].copy_from_slice(source);
        }
        Ok(())
    }
}

fn to_size(width: u32, height: u32) -> Result<Size, ClipError> {
    let size = |size: u32| usize::try_from(size).map_err(|_| ClipError::TooLarge);
    Ok(Size {
        width: size(width)?,
        height: size(height)?,
    })
}

/// Encodes the pictures and writes them.
struct ClipWriter<F, S> {
    encoder: VideoEncoder,
    writer: RecordingWriter<F, S>,
    /// All the pictures have its size.
    canvas: Canvas,
    size: Dimensions,
    picture: EncoderInput,
    duration_ns: u64,
    /// Time of the next picture.
    time_ns: u64,
}

impl<F: Write + Seek, S: Write> ClipWriter<F, S> {
    fn new(
        (width, height): (u32, u32),
        settings: ClipSettings,
        open: impl FnOnce() -> io::Result<Destination<F, S>>,
    ) -> Result<Self, ClipError> {
        let duration_ns = settings.picture_duration_ns;
        let bits_per_picture = u64::from(width) * u64::from(height) / PIXELS_PER_BIT;
        let bitrate = (bits_per_picture * NS_PER_MS / duration_ns).clamp(10, 100_000);
        let encoder_settings = EncoderSettings {
            bitrate: u32::try_from(bitrate).unwrap_or(u32::MAX),
            has_timed_key_frames: true,
            ..EncoderSettings::screen(width, height, FRAME_RATE, 10)
        };
        let encoder = VideoEncoder::new(CODEC.video(), encoder_settings).map_err(ClipError::Encode)?;
        let canvas = Canvas::new(width, height)?;
        let picture = EncoderInput::new(canvas.size).ok_or(ClipError::OutOfMemory)?;
        let config = WriterConfig {
            codec: CODEC,
            sound: None,
            has_events: false,
            tags: Vec::new(),
            encryption: settings.encryption,
            signing_key: None,
            has_cues_first: false,
            date_utc_ns: settings.date_utc_ns,
            first_track_uid: settings.first_track_uid,
        };
        let output = open().map_err(ClipError::Open)?;
        let writer = RecordingWriter::new(config, output);
        Ok(Self {
            encoder,
            writer,
            canvas,
            size: Dimensions { width, height },
            picture,
            duration_ns,
            time_ns: 0,
        })
    }

    /// Shows a picture that is not larger than the clip, in its middle. Without one, the last picture stays.
    fn add(&mut self, picture: Option<&PreviewPicture<'_>>) -> Result<(), ClipError> {
        if let Some(picture) = picture {
            self.canvas.draw(picture)?;
        }
        let size = self.canvas.size;
        let frame = Plane {
            data: &self.canvas.data,
            stride: size.width * BYTES_PER_PIXEL,
        };
        if !self.picture.update(frame, size) {
            return Err(ClipError::TooLarge);
        }
        let (start, end) = (self.time_ns, self.time_ns + self.duration_ns);
        let (start_ms, end_ms) = (start / NS_PER_MS, end / NS_PER_MS);
        // There are at most 1000 pictures of a minute.
        let timestamp = i64::try_from(start_ms).unwrap_or(i64::MAX);
        let packet = self.encoder.encode(&self.picture, timestamp, end_ms - start_ms, false);
        let packet = packet.map_err(ClipError::Encode)?;
        if let Some(packet) = packet {
            let frame = EncodedFrame {
                data: packet.data,
                size: self.size,
                timestamp_ns: start,
                end_ns: end,
                is_key_frame: packet.is_key_frame,
            };
            self.writer.write(&frame).map_err(ClipError::Write)?;
        }
        self.time_ns = end;
        Ok(())
    }
}

/// Makes a clip: a WebM file in VP9, with pictures that are spread over the recording of `preview`. The first one is the first that shows
/// something.
///
/// `open` gives the output, where a file must be empty. It is only called when the clip can start.
///
/// # Errors
///
/// What is in the output is then useless.
pub fn write_clip<F: Write + Seek, S: Write>(
    preview: &mut Preview,
    settings: ClipSettings,
    open: impl FnOnce() -> io::Result<Destination<F, S>>,
) -> Result<Destination<F, S>, ClipError> {
    if !settings.is_valid() {
        return Err(ClipError::InvalidSettings);
    }
    let first = preview.first_picture(settings.max_size).map_err(ClipError::Read)?;
    let start_ns = first.time_ns;
    // The colors of 2x2 pixels are together, and some decoders only have even sizes.
    let even = |side: u32| if side > 1 { side & !1 } else { side };
    let (width, height) = (even(first.width), even(first.height));
    let max = MaxSize {
        width: Some(width),
        height: Some(height),
    };
    let end_ns = preview.end_ns().map_err(ClipError::Read)?;
    if settings.encryption.is_none() && preview.file().key_id().is_some() {
        return Err(ClipError::KeyNeeded);
    }

    let pictures = settings.pictures;
    let mut clip = ClipWriter::new((width, height), settings, open)?;
    for index in 0..pictures {
        if index == 0 {
            clip.add(Some(&preview.last_picture(max).map_err(ClipError::Read)?))?;
            continue;
        }
        let part = u128::from(end_ns.saturating_sub(start_ns)) * u128::from(index);
        let offset = u64::try_from(part / u128::from(pictures)).unwrap_or(0);
        match preview.next_picture(start_ns.saturating_add(offset), max) {
            Ok(picture) => clip.add(Some(&picture))?,
            Err(error @ Error::OutOfMemory) => return Err(ClipError::Read(error)),
            // It is damaged, or its packet has no picture. The other ones can still be good.
            Err(_) => clip.add(None)?,
        }
    }
    // A file ends when its last picture starts. Without this, players would not show the last one for its whole time.
    clip.add(None)?;
    clip.writer.finish().map_err(ClipError::Write)
}
