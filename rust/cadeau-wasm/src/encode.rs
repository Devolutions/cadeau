//! Encodes pictures and sound, for a stream or for a file that something else writes.

use xmf_color::{Plane, Size};
use xmf_media::{screen_bitrate, Chroma, Colors, EncoderInput, EncoderSettings, VideoCodec, VideoEncoder};
use xmf_opus::{Application, Bitrate, Channels, Encoder, SampleRate, StreamHeader, MAX_PACKET_BYTES};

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
            // This would need a clock.
            is_live: false,
            threads: Some(1),
            tile_threads: None,
        };
        // This checks the size before there is memory for a picture.
        let encoder = VideoEncoder::new(options.codec, settings).map_err(Error::failed("create the encoder"))?;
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

/// Encodes sound at 48 kHz with Opus, in packets of 20 ms.
#[derive(Debug)]
pub struct SoundEncoder {
    encoder: Encoder,
    /// Copy of the encoder before the first sample.
    unused: Encoder,
    channels: Channels,
    /// Samples that do not fill a packet yet.
    waiting: Vec<f32>,
}

impl SoundEncoder {
    /// Samples per second.
    pub const SAMPLE_RATE: u32 = 48_000;
    /// Samples of each channel in a packet.
    const PACKET_LEN: usize = 960;
    /// For each channel, in bits per second.
    const DEFAULT_BITRATE: u32 = 32_000;

    /// Creates an encoder for one or two channels. The bitrate is in bits per second.
    ///
    /// # Errors
    ///
    /// Fails with another number of channels.
    pub fn new(channels: u32, bitrate: Option<u32>) -> Result<Self, Error> {
        let channels_enum = match channels {
            1 => Channels::Mono,
            2 => Channels::Stereo,
            _ => return Err(Error::InvalidArgument("the sound must have one or two channels")),
        };
        let mut encoder = Encoder::new(SampleRate::Hz48000, channels_enum, Application::Audio);
        let mut settings = encoder.settings().clone();
        settings.bitrate = Bitrate::BitsPerSecond(bitrate.unwrap_or(Self::DEFAULT_BITRATE * channels));
        encoder.set_settings(settings);
        Ok(Self {
            unused: encoder.clone(),
            encoder,
            channels: channels_enum,
            waiting: Vec::new(),
        })
    }

    /// Returns the header that a decoder and a file need, which starts with "`OpusHead`".
    #[must_use]
    pub fn header(&self) -> Vec<u8> {
        let header = StreamHeader::new(SampleRate::Hz48000, self.channels, self.encoder.lookahead());
        header.to_bytes().to_vec()
    }

    /// Encodes samples from -1 to 1, where the channels alternate. Returns the packets that are complete.
    ///
    /// # Errors
    ///
    /// Fails if a sample of a channel is missing.
    pub fn encode(&mut self, samples: &[f32]) -> Result<Vec<Vec<u8>>, Error> {
        let channels = self.channels.count();
        if samples.len() % channels != 0 {
            return Err(Error::InvalidArgument("a channel has more samples than the other"));
        }
        self.waiting.extend_from_slice(samples);
        let packet_len = Self::PACKET_LEN * channels;
        let mut packets = Vec::with_capacity(self.waiting.len() / packet_len);
        for samples in self.waiting.chunks_exact(packet_len) {
            let mut packet = vec![0; MAX_PACKET_BYTES];
            let len = self
                .encoder
                .encode(samples, &mut packet)
                .map_err(Error::failed("encode the sound"))?;
            packet.truncate(len);
            packets.push(packet);
        }
        self.waiting.drain(..packets.len() * packet_len);
        Ok(packets)
    }

    /// Encodes the last samples, with silence after them. Then, the encoder can start again.
    ///
    /// # Errors
    ///
    /// Never fails with the settings of this encoder.
    pub fn finish(&mut self) -> Result<Vec<Vec<u8>>, Error> {
        let channels = self.channels.count();
        // A decoder gives the sound a little later.
        let len = self.waiting.len() + self.encoder.lookahead() * channels;
        let len = len.next_multiple_of(Self::PACKET_LEN * channels);
        let packets = self.encode(&vec![0.0; len - self.waiting.len()]);
        self.encoder.clone_from(&self.unused);
        packets
    }
}
