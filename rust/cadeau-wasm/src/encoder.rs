//! Records pictures to a WebM.

use core::mem;
use core::time::Duration;
use std::io::Cursor;

use xmf_webm::{BlockAddition, CodecId, Colour, Dimensions, Frame, Muxer, Packet, SegmentHeader, Track, TrackNumber};

use crate::pixels::{flatten_hidden, PixelFormat, YuvPicture};
use crate::Error;

const NANOSECONDS_PER_MILLISECOND: u64 = 1_000_000;

/// Longest distance between key frames, in milliseconds. Players can only seek to a key frame.
const KEY_FRAME_INTERVAL: u64 = 15_000;

/// ID of the transparency of VP8 and VP9 in a WebM.
pub(crate) const ALPHA_ID: u64 = 1;

/// Quantizer of the alpha by default. It is the same as the one of the native encoder.
const ALPHA_QUANTIZER: u8 = 12;

/// Format of the video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Vp8,
    Vp9,
}

/// How to record pictures that are partly transparent. Colors are not multiplied by alpha.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Transparency {
    /// Keeps the colors of the hidden pixels.
    KeepColors,
    /// Makes the areas where nothing is visible black, which can be smaller.
    FlatColors,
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
    /// By default, the alpha of the pictures is ignored, and the video is opaque.
    pub transparency: Option<Transparency>,
    /// Quality of the alpha, from 0, which is the best one, to 63. The default is 12. It is not part of the bitrate.
    pub alpha_quantizer: Option<u8>,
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
            transparency: None,
            alpha_quantizer: None,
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

impl VideoEncoder {
    /// Encodes a picture. Returns the data, and whether it is a key frame, or `None` if the picture is dropped.
    fn encode(
        &mut self,
        picture: &YuvPicture,
        start: i64,
        duration: u64,
        needs_key_frame: bool,
    ) -> Result<Option<(&[u8], bool)>, Error> {
        macro_rules! encode {
            ($encoder:expr, $codec:ident) => {{
                let planes = picture
                    .planes()
                    .map(|(data, stride)| $codec::ImagePlane { data, stride });
                let image = $codec::Image::new(picture.width, picture.height, planes)
                    .map_err(Error::failed("encode the picture"))?;
                let mut flags = $codec::FrameFlags::default();
                flags.force_key_frame = needs_key_frame;
                let packet = $encoder
                    .encode(&image, start, duration, flags)
                    .map_err(Error::failed("encode the picture"))?;
                packet.map(|packet| (packet.data, packet.is_key_frame))
            }};
        }
        Ok(match self {
            Self::Vp8(encoder) => encode!(encoder, xmf_vp8),
            Self::Vp9(encoder) => encode!(encoder, xmf_vp9),
        })
    }
}

/// Encodes the alpha as the luma of another video.
struct AlphaEncoder {
    encoder: VideoEncoder,
    /// Its chroma is always grey.
    picture: YuvPicture,
    /// Copy of the pixels, to change their colors. Absent when they are kept.
    flat: Option<Vec<u8>>,
}

/// Encodes pictures as VP8 or VP9, in a WebM.
pub struct WebmEncoder {
    encoder: VideoEncoder,
    picture: YuvPicture,
    alpha: Option<AlphaEncoder>,
    muxer: Muxer<Cursor<Vec<u8>>>,
    track: TrackNumber,
    is_live: bool,
    /// End of the last frame, in milliseconds.
    end: u64,
    last_key_frame: Option<u64>,
    /// Whether a frame was lost after an error.
    needs_key_frame: bool,
}

impl WebmEncoder {
    /// Creates an encoder. `clock` returns the time since any fixed instant. Only VP8 at its automatic speed reads it.
    ///
    /// # Errors
    ///
    /// Fails if an option is not valid, or if there is not enough memory.
    pub fn new(
        options: &EncoderOptions,
        clock: impl FnMut() -> Duration + Clone + Send + 'static,
    ) -> Result<Self, Error> {
        let &EncoderOptions { width, height, .. } = options;
        let create = |content| {
            Ok::<_, Error>(match options.codec {
                Codec::Vp8 => VideoEncoder::Vp8(Box::new(create_vp8(options, content, clock.clone())?)),
                Codec::Vp9 => VideoEncoder::Vp9(Box::new(create_vp9(options, content)?)),
            })
        };
        let encoder = create(Content::Colors)?;
        let alpha = match options.transparency {
            None => None,
            Some(transparency) => Some(AlphaEncoder {
                encoder: create(Content::Alpha(options.alpha_quantizer.unwrap_or(ALPHA_QUANTIZER)))?,
                picture: YuvPicture::new(width, height)?,
                flat: (transparency == Transparency::FlatColors).then(Vec::new),
            }),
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
            video.has_alpha = alpha.is_some();
        }
        if alpha.is_some() {
            track.max_block_addition_id = ALPHA_ID;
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
            alpha,
            muxer: muxer.map_err(Error::failed("start the recording"))?,
            track,
            is_live: options.is_live,
            end: 0,
            last_key_frame: None,
            needs_key_frame: false,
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
        self.convert(pixels, format)?;

        let needs_key_frame = self.needs_key_frame
            || self
                .last_key_frame
                .map_or(true, |last| timestamp - last >= KEY_FRAME_INTERVAL);
        let packet = self.encoder.encode(&self.picture, start, duration, needs_key_frame)?;
        let Some((data, is_keyframe)) = packet else {
            // Its alpha is not needed.
            self.end = end;
            return Ok(false);
        };
        let mut additions = Vec::new();
        if let Some(AlphaEncoder { encoder, picture, .. }) = &mut self.alpha {
            // Without its alpha, the frame is lost, and the next ones need it.
            self.needs_key_frame = true;
            // Key frames come together. Otherwise, there would be no transparency after a seek.
            let alpha = encoder.encode(picture, start, duration, is_keyframe)?;
            let (data, _) = alpha.ok_or(Error::Unsupported("the encoder dropped the transparency"))?;
            additions.push(BlockAddition {
                id: ALPHA_ID,
                data: data.to_vec(),
            });
        }
        self.needs_key_frame = false;
        self.end = end;
        if is_keyframe {
            self.last_key_frame = Some(timestamp);
        }
        let mut packet = Packet::new(Frame {
            track: self.track,
            timestamp_ns: timestamp.saturating_mul(NANOSECONDS_PER_MILLISECOND),
            is_keyframe,
            discard_padding_ns: None,
            data,
        });
        packet.additions = &additions;
        self.muxer
            .write_packet(packet)
            .map_err(Error::failed("write the picture"))?;
        Ok(true)
    }

    /// Prepares the colors and the alpha.
    fn convert(&mut self, pixels: &[u8], format: PixelFormat) -> Result<(), Error> {
        let Some(AlphaEncoder { picture, flat, .. }) = &mut self.alpha else {
            return self.picture.set(pixels, format);
        };
        // This checks the size.
        picture.set_to_alpha(pixels)?;
        let Some(flat) = flat else {
            return self.picture.set(pixels, format);
        };
        flat.clear();
        flat.try_reserve_exact(pixels.len())
            .map_err(|_| Error::InvalidArgument("the picture is too large"))?;
        flat.extend_from_slice(pixels);
        flatten_hidden(flat, picture.size.width);
        self.picture.set(flat, format)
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

/// What an encoder gets.
#[derive(Debug, Clone, Copy)]
enum Content {
    Colors,
    /// With its quantizer. It is constant, and frames are not dropped, because blocks and late edges are more visible than in
    /// the colors.
    Alpha(u8),
}

fn create_vp8(
    options: &EncoderOptions,
    content: Content,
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
    if let Content::Alpha(quantizer) = content {
        (config.min_quantizer, config.max_quantizer) = (quantizer, quantizer);
        config.drop_frame_threshold = 0;
    }
    xmf_vp8::Encoder::with_clock(config, clock).map_err(Error::failed("create the encoder"))
}

fn create_vp9(options: &EncoderOptions, content: Content) -> Result<xmf_vp9::Encoder, Error> {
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
    if let Content::Alpha(quantizer) = content {
        (config.min_quantizer, config.max_quantizer) = (quantizer, quantizer);
        config.drop_frame_threshold = 0;
    }
    xmf_vp9::Encoder::new(config).map_err(Error::failed("create the encoder"))
}

fn bitrate(options: &EncoderOptions) -> u32 {
    options
        .bitrate
        .unwrap_or_else(|| default_bitrate(options.width, options.height))
}
