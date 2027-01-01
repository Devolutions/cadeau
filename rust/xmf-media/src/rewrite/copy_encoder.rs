use core::fmt;
use core::ops::Range;
use core::time::Duration;

use xmf_color::ChromaFormat;

use super::{PictureBuffer, PictureEncoder, PictureFormat};
use crate::encoder::Frame;
use crate::picture::to_size;
use crate::{
    screen_bitrate, Chroma, EncodeError, EncodedPicture, EncoderInput, EncoderSettings, VideoCodec, VideoEncoder,
};

/// Highest frame rate that the settings are for.
const MAX_FRAME_RATE: u32 = 30;

impl EncoderSettings {
    /// Settings that lose little when the pictures of a recording are encoded again.
    ///
    /// `bitrate`, in kbit/s, and `frame_rate` are those of the recording, or of the [`Group`](crate::Group). The new pictures may
    /// take twice as much: at the same bitrate, the loss could be seen. The result does not depend on the computer.
    ///
    /// The colors are those of the stream, for groups that are next to others that are copied. When everything is encoded, use
    /// [`PictureFormat::known_colors`] instead. For H.264, the size is the next even one.
    ///
    /// # Errors
    ///
    /// Fails when the codec has no such pictures. They must then be [converted](PictureBuffer::picture) before.
    pub fn for_copy(
        codec: VideoCodec,
        format: &PictureFormat,
        bitrate: u32,
        frame_rate: u32,
    ) -> Result<Self, EncodeError> {
        const MIN_BITRATE: u32 = 32;
        const MAX_BITRATE: u32 = 100_000;

        if format.bit_depth != 8 {
            return Err(EncodeError::Unsupported("more than 8 bits for each color"));
        }
        let chroma = match format.chroma {
            ChromaFormat::I420 => Chroma::I420,
            ChromaFormat::I444 if codec == VideoCodec::Vp9 => Chroma::I444,
            _ => return Err(EncodeError::Unsupported("the size of the color planes")),
        };
        let even = |side: u32| match codec {
            VideoCodec::H264 => side.checked_next_multiple_of(2).unwrap_or(side),
            _ => side,
        };
        let frame_rate = frame_rate.clamp(1, MAX_FRAME_RATE);
        Ok(Self {
            bitrate: bitrate.saturating_mul(2).clamp(MIN_BITRATE, MAX_BITRATE),
            chroma,
            colors: format.colors,
            // Measured on recordings of screens. The best quality that the AV1 encoder uses for them is also 90.
            max_quantizer: match codec {
                VideoCodec::Vp8 | VideoCodec::Vp9 => Some(30),
                VideoCodec::H264 => Some(20),
                VideoCodec::Av1 => Some(90),
            },
            has_timed_key_frames: true,
            is_live: false,
            // The usual number of threads depends on the computer.
            tile_threads: Some(4),
            ..Self::screen(even(format.width), even(format.height), frame_rate, 10)
        })
    }

    /// Settings of the recorder for a screen. `quality` goes from 1 to 10.
    #[must_use]
    pub fn screen(width: u32, height: u32, frame_rate: u32, quality: u32) -> Self {
        Self {
            width,
            height,
            bitrate: screen_bitrate(width, height, frame_rate, quality),
            frame_rate,
            quality,
            has_timed_key_frames: false,
            chroma: Chroma::I420,
            colors: crate::Colors::SCREEN,
            max_quantizer: None,
            is_live: true,
            threads: None,
            tile_threads: None,
        }
    }
}

/// Encoder for [`rewrite_file`](crate::rewrite_file), with any codec.
///
/// It takes the pictures of the size of its settings, and those whose next even size is that one: the last column and row are then
/// repeated.
pub struct CopyEncoder {
    encoder: VideoEncoder,
    size: (u32, u32),
    chroma: Chroma,
    /// For the pictures that need another column or row.
    even: Option<EncoderInput>,
    key_frame_interval_ms: Option<u64>,
    last_key_frame_ms: u64,
    /// End of the last picture. The times of the encoder always increase.
    end_ms: u64,
}

impl fmt::Debug for CopyEncoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CopyEncoder")
            .field("size", &self.size)
            .field("chroma", &self.chroma)
            .finish_non_exhaustive()
    }
}

impl CopyEncoder {
    /// Creates an encoder.
    ///
    /// The first picture is a key frame. With an interval, there is another one at least that often, if there are pictures. It is
    /// needed to seek in a recording that has [one encoder](crate::Rewrite::keeps_encoder): most codecs add none by themselves.
    ///
    /// # Errors
    ///
    /// Fails when the codec does not support the settings, or without enough memory.
    pub fn new(
        codec: VideoCodec,
        settings: EncoderSettings,
        key_frame_interval: Option<Duration>,
    ) -> Result<Self, EncodeError> {
        Ok(Self {
            encoder: VideoEncoder::new(codec, settings)?,
            size: (settings.width, settings.height),
            chroma: settings.chroma,
            even: None,
            key_frame_interval_ms: key_frame_interval
                .map(|interval| u64::try_from(interval.as_millis()).unwrap_or(u64::MAX)),
            last_key_frame_ms: 0,
            end_ms: 0,
        })
    }
}

impl PictureEncoder for CopyEncoder {
    fn encode(&mut self, picture: &PictureBuffer, shown: Range<u64>) -> Result<EncodedPicture<'_>, EncodeError> {
        const NS_PER_MS: u64 = 1_000_000;

        let format = picture.format();
        let has_same_chroma = match format.chroma {
            ChromaFormat::I420 => self.chroma == Chroma::I420,
            ChromaFormat::I444 => self.chroma == Chroma::I444,
            _ => false,
        };
        if format.bit_depth != 8 || !has_same_chroma {
            return Err(EncodeError::Unsupported("they are not those of the encoder"));
        }

        // Two pictures can be in the same millisecond.
        let start_ms = (shown.start / NS_PER_MS).max(self.end_ms);
        let end_ms = (shown.end / NS_PER_MS).max(start_ms.saturating_add(1));
        self.end_ms = end_ms;
        let is_late = |interval| end_ms.saturating_sub(self.last_key_frame_ms) > interval;
        // The encoder makes the first one by itself.
        let force_key_frame = start_ms > 0 && self.key_frame_interval_ms.is_some_and(is_late);

        let planes = picture.planes();
        let frame = if (format.width, format.height) == self.size {
            Frame {
                width: format.width,
                height: format.height,
                chroma: self.chroma,
                planes: planes.map(|plane| (plane.data, plane.stride)),
            }
        } else {
            let to_size = |(width, height)| to_size(width, height).map_err(|_| EncodeError::OutOfMemory);
            let input = match self.even.take() {
                Some(input) => input,
                None => EncoderInput::with_chroma(to_size(self.size)?, self.chroma).ok_or(EncodeError::OutOfMemory)?,
            };
            let input = self.even.insert(input);
            if !input.copy_planes(planes, to_size((format.width, format.height))?) {
                return Err(EncodeError::Unsupported("their size is not the one of the encoder"));
            }
            input.frame()
        };

        let start = i64::try_from(start_ms).map_err(|_| EncodeError::TimeOutOfRange)?;
        let packet = self
            .encoder
            .encode_frame(&frame, start, end_ms - start_ms, force_key_frame)?
            .ok_or(EncodeError::Failed)?;
        if packet.is_key_frame {
            self.last_key_frame_ms = start_ms;
        }
        Ok(packet)
    }
}
