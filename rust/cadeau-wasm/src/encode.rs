//! Encodes pictures, for a stream or for a file that something else writes.

use core::time::Duration;

use xmf_color::{Plane, Size};
use xmf_media::{screen_bitrate, Chroma, Colors, EncoderInput, EncoderSettings, VideoCodec, VideoEncoder};

use crate::pixels::{swap_red_blue, PixelFormat, BYTES_PER_PIXEL};
use crate::Error;

/// Settings of a [`PictureEncoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct PictureEncoderOptions {
    /// How to encode.
    pub codec: VideoCodec,
    /// In pixels.
    pub width: u32,
    /// In pixels.
    pub height: u32,
    /// In kbit/s, or `None` to compute it from the size, the quality and the frame rate.
    pub bitrate: Option<u32>,
    /// From 1 to 10.
    pub quality: u32,
    /// Highest number of pictures per second.
    pub frame_rate: u32,
    /// Keeps the color of each pixel, with VP9 only.
    pub has_full_color: bool,
    /// Whether the pictures must be encoded as fast as they come. VP8 is then faster when the computer is slow, so its packets are not
    /// always the same.
    pub is_live: bool,
}

impl PictureEncoderOptions {
    /// The default settings, which are those of the recorder.
    #[must_use]
    pub fn new(codec: VideoCodec, width: u32, height: u32) -> Self {
        Self {
            codec,
            width,
            height,
            bitrate: None,
            quality: 5,
            frame_rate: 24,
            has_full_color: false,
            is_live: false,
        }
    }
}

/// Encoded picture.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct EncodedPicture {
    /// Data for a decoder.
    pub data: Vec<u8>,
    /// Whether a decoder can start here.
    pub is_key_frame: bool,
}

/// Encodes pictures with VP8, VP9, AV1 or H.264.
#[derive(Debug)]
pub struct PictureEncoder {
    encoder: VideoEncoder,
    input: EncoderInput,
    size: Size,
}

impl PictureEncoder {
    /// Creates an encoder.
    ///
    /// # Errors
    ///
    /// Fails if the codec does not support the settings.
    pub fn new(options: &PictureEncoderOptions) -> Result<Self, Error> {
        Self::with_clock(options, None)
    }

    /// Creates an encoder with the clock that VP8 uses for [live](PictureEncoderOptions::is_live) pictures, which gives the time since any
    /// origin. Without one, it is the clock of Rust, which does not exist in a browser.
    ///
    /// # Errors
    ///
    /// Fails if the codec does not support the settings.
    pub fn with_clock(options: &PictureEncoderOptions, clock: Option<fn() -> Duration>) -> Result<Self, Error> {
        const TOO_LARGE: Error = Error::InvalidArgument("the picture is too large");
        let (width, height) = (options.width, options.height);
        if width == 0 || height == 0 {
            return Err(Error::InvalidArgument("the width and the height cannot be zero"));
        }
        let size = Size {
            width: width as usize,
            height: height as usize,
        };
        let chroma = if options.has_full_color {
            Chroma::I444
        } else {
            Chroma::I420
        };
        // The size of H.264 is even.
        let is_even = options.codec == VideoCodec::H264;
        let (width, height) = if is_even {
            let even = |len: u32| len.checked_next_multiple_of(2).ok_or(TOO_LARGE);
            (even(width)?, even(height)?)
        } else {
            (width, height)
        };
        let bitrate = options.bitrate;
        let settings = EncoderSettings {
            width,
            height,
            bitrate: bitrate.unwrap_or_else(|| screen_bitrate(width, height, options.frame_rate, options.quality)),
            frame_rate: options.frame_rate,
            quality: options.quality,
            has_timed_key_frames: true,
            chroma,
            colors: Colors::SCREEN,
            max_quantizer: None,
            is_live: options.is_live,
            threads: Some(1),
            tile_threads: None,
        };
        // This checks the size before there is memory for a picture.
        let encoder =
            VideoEncoder::with_clock(options.codec, settings, clock).map_err(Error::failed("create the encoder"))?;
        let input = if is_even {
            EncoderInput::even(size, chroma)
        } else {
            EncoderInput::with_chroma(size, chroma)
        };
        Ok(Self {
            encoder,
            input: input.ok_or(TOO_LARGE)?,
            size,
        })
    }

    /// Encodes a picture, with its time and its duration in milliseconds. Returns `None` if the encoder leaves it out, to keep the bitrate.
    ///
    /// The first picture is a key frame, and the next ones only when they must be.
    ///
    /// # Errors
    ///
    /// Fails if the pixels do not have the size of the encoder, or if the times are out of range.
    pub fn encode(
        &mut self,
        mut pixels: Vec<u8>,
        format: PixelFormat,
        timestamp: i64,
        duration: u64,
        is_key_frame: bool,
    ) -> Result<Option<EncodedPicture>, Error> {
        if duration == 0 {
            return Err(Error::InvalidArgument("the duration must not be zero"));
        }
        if Some(pixels.len()) != self.size.width.checked_mul(self.size.height * BYTES_PER_PIXEL) {
            return Err(Error::InvalidArgument(
                "the pixels do not have the size of the pictures",
            ));
        }
        if format == PixelFormat::Rgba {
            swap_red_blue(&mut pixels);
        }
        let plane = Plane {
            data: &pixels,
            stride: self.size.width * BYTES_PER_PIXEL,
        };
        if !self.input.update_all(plane, self.size) {
            return Err(Error::InvalidArgument(
                "the pixels do not have the size of the pictures",
            ));
        }
        let encoded = self.encoder.encode(&self.input, timestamp, duration, is_key_frame);
        let encoded = encoded.map_err(Error::failed("encode the picture"))?;
        Ok(encoded.map(|picture| EncodedPicture {
            data: picture.data.to_vec(),
            is_key_frame: picture.is_key_frame,
        }))
    }
}
