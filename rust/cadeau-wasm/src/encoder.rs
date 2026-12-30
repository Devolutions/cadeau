//! Records pictures to a WebM.

use core::mem;
use core::time::Duration;
use std::io::Cursor;

use xmf_webm::{CodecId, Colour, Dimensions, Frame, Muxer, SegmentHeader, Track, TrackNumber};

use crate::pixels::{PixelFormat, YuvPicture};
use crate::Error;

const NANOSECONDS_PER_MILLISECOND: u64 = 1_000_000;

/// Longest distance between key frames, in milliseconds. Players can only seek to a key frame.
const KEY_FRAME_INTERVAL: u64 = 15_000;

/// Format of the video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Vp8,
    Vp9,
}

/// Settings of a [`WebmEncoder`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct EncoderOptions {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    /// In kbit/s. The default is [`default_bitrate`].
    pub bitrate: Option<u32>,
    /// Trade-off between speed and quality: from 4 to 16 for VP8, and 4, 6 or 9 for VP9. A higher speed gives a lower
    /// quality.
    ///
    /// By default, VP8 adapts to the speed of the computer, and VP9 has speed 4.
    pub speed: Option<u8>,
    /// Whether the output is a stream, which can be read with [`WebmEncoder::take_output`] while recording. Players cannot
    /// seek in it.
    pub is_live: bool,
}

impl EncoderOptions {
    pub fn new(codec: Codec, width: u32, height: u32) -> Self {
        Self {
            codec,
            width,
            height,
            bitrate: None,
            speed: None,
            is_live: false,
        }
    }
}

/// The bitrate of the native recorder with its default quality, at 24 frames per second. In kbit/s.
pub fn default_bitrate(width: u32, height: u32) -> u32 {
    // Quality 5 of 10, with 18.75 pixels per bit at the best quality.
    let bitrate = u64::from(width) * u64::from(height) * 24 * 5 * 4 / (10 * 1024 * 75);
    u32::try_from(bitrate).unwrap_or(u32::MAX).clamp(32, 2048)
}

enum VideoEncoder {
    Vp8(Box<xmf_vp8::Encoder>),
    Vp9(Box<xmf_vp9::Encoder>),
}

/// Encodes pictures as VP8 or VP9, in a WebM.
pub struct WebmEncoder {
    encoder: VideoEncoder,
    picture: YuvPicture,
    muxer: Muxer<Cursor<Vec<u8>>>,
    track: TrackNumber,
    is_live: bool,
    /// End of the last frame, in milliseconds.
    end: u64,
    last_key_frame: Option<u64>,
}

impl WebmEncoder {
    /// Creates an encoder. `clock` returns the time since any fixed instant. Only VP8 at its automatic speed reads it.
    ///
    /// # Errors
    ///
    /// Fails if an option is not valid, or if there is not enough memory.
    pub fn new(options: &EncoderOptions, clock: impl FnMut() -> Duration + Send + 'static) -> Result<Self, Error> {
        let &EncoderOptions { width, height, .. } = options;
        let encoder = match options.codec {
            Codec::Vp8 => VideoEncoder::Vp8(Box::new(create_vp8(options, clock)?)),
            Codec::Vp9 => VideoEncoder::Vp9(Box::new(create_vp9(options)?)),
        };

        let codec_id = match options.codec {
            Codec::Vp8 => CodecId::Vp8,
            Codec::Vp9 => CodecId::Vp9,
        };
        let mut track = Track::video(codec_id, Dimensions::new(width, height));
        // There is one track. `xmf-webm` would use random numbers, which are not random on WebAssembly.
        track.uid = Some(1);
        if let Some(video) = track.video_settings_mut() {
            video.colour = Some(Colour::full_range_bt709());
        }
        let mut header = SegmentHeader::new("cadeau-wasm");
        let track = header.add_track(track).map_err(Error::failed("start the recording"))?;
        let output = Cursor::new(Vec::new());
        let muxer = if options.is_live {
            Muxer::new_live(output, header)
        } else {
            Muxer::new_seekable(output, header)
        };
        Ok(Self {
            encoder,
            picture: YuvPicture::new(width, height)?,
            muxer: muxer.map_err(Error::failed("start the recording"))?,
            track,
            is_live: options.is_live,
            end: 0,
            last_key_frame: None,
        })
    }

    /// Records a picture. Returns whether it was written: the encoder can drop it to respect the bitrate.
    ///
    /// Times are in milliseconds. Pictures must not start before the end of the previous one.
    ///
    /// # Errors
    ///
    /// Fails if the size or the times are not valid, or if there is not enough memory.
    pub fn add_picture(
        &mut self,
        pixels: &[u8],
        format: PixelFormat,
        timestamp: u64,
        duration: u64,
    ) -> Result<bool, Error> {
        if duration == 0 {
            return Err(Error::InvalidArgument("the duration is zero"));
        }
        if timestamp < self.end {
            return Err(Error::InvalidArgument(
                "the picture starts before the end of the last one",
            ));
        }
        let (Ok(start), Some(end)) = (i64::try_from(timestamp), timestamp.checked_add(duration)) else {
            return Err(Error::InvalidArgument("the time is too large"));
        };
        self.picture.set(pixels, format)?;

        let needs_key_frame = self
            .last_key_frame
            .map_or(true, |last| timestamp - last >= KEY_FRAME_INTERVAL);
        macro_rules! encode {
            ($encoder:expr, $codec:ident) => {{
                let planes = self
                    .picture
                    .planes()
                    .map(|(data, stride)| $codec::ImagePlane { data, stride });
                let image = $codec::Image::new(self.picture.width, self.picture.height, planes)
                    .map_err(Error::failed("encode the picture"))?;
                let mut flags = $codec::FrameFlags::default();
                flags.force_key_frame = needs_key_frame;
                let packet = $encoder
                    .encode(&image, start, duration, flags)
                    .map_err(Error::failed("encode the picture"))?;
                packet.map(|packet| (packet.data, packet.is_key_frame))
            }};
        }
        let packet = match &mut self.encoder {
            VideoEncoder::Vp8(encoder) => encode!(encoder, xmf_vp8),
            VideoEncoder::Vp9(encoder) => encode!(encoder, xmf_vp9),
        };
        self.end = end;
        let Some((data, is_keyframe)) = packet else {
            return Ok(false);
        };
        if is_keyframe {
            self.last_key_frame = Some(timestamp);
        }
        self.muxer
            .write_frame(Frame {
                track: self.track,
                timestamp_ns: timestamp.saturating_mul(NANOSECONDS_PER_MILLISECOND),
                is_keyframe,
                discard_padding_ns: None,
                data,
            })
            .map_err(Error::failed("write the picture"))?;
        Ok(true)
    }

    /// Returns what was written since the last call. It is always empty unless the output is live.
    pub fn take_output(&mut self) -> Vec<u8> {
        if self.is_live {
            mem::take(self.muxer.get_mut()).into_inner()
        } else {
            Vec::new()
        }
    }

    /// Completes the recording. Returns the whole file, or the rest of the stream if the output is live.
    ///
    /// # Errors
    ///
    /// Fails if there is no picture.
    pub fn finish(self) -> Result<Vec<u8>, Error> {
        let output = self.muxer.finalize().map_err(Error::failed("complete the recording"))?;
        Ok(output.into_inner())
    }
}

fn create_vp8(
    options: &EncoderOptions,
    clock: impl FnMut() -> Duration + Send + 'static,
) -> Result<xmf_vp8::Encoder, Error> {
    // The same settings as the native recorder.
    let mut config = xmf_vp8::EncoderConfig::new(options.width, options.height);
    config.timebase = xmf_vp8::Timebase {
        numerator: 1,
        denominator: 1000,
    };
    config.bitrate = bitrate(options);
    if let Some(speed) = options.speed {
        config.speed = xmf_vp8::Speed::Fixed(speed);
    }
    xmf_vp8::Encoder::with_clock(config, clock).map_err(Error::failed("create the encoder"))
}

fn create_vp9(options: &EncoderOptions) -> Result<xmf_vp9::Encoder, Error> {
    let mut config = xmf_vp9::EncoderConfig::new(options.width, options.height);
    config.timebase = xmf_vp9::Timebase {
        numerator: 1,
        denominator: 1000,
    };
    config.bitrate = bitrate(options);
    config.speed = match options.speed {
        None | Some(4) => xmf_vp9::Speed::Four,
        Some(6) => xmf_vp9::Speed::Six,
        Some(9) => xmf_vp9::Speed::Nine,
        Some(_) => return Err(Error::InvalidArgument("the speeds of VP9 are 4, 6 and 9")),
    };
    xmf_vp9::Encoder::new(config).map_err(Error::failed("create the encoder"))
}

fn bitrate(options: &EncoderOptions) -> u32 {
    options
        .bitrate
        .unwrap_or_else(|| default_bitrate(options.width, options.height))
}
