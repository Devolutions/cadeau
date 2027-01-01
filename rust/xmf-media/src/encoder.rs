use core::fmt;
use core::time::Duration;
use std::error;

use xmf_mp4::FramePacker;
use xmf_webm::{Av1Config, CodecId, Dimensions, Track, Vp9Config};

use xmf_color::Range;

use crate::codec::H264_ID;
use crate::{Chroma, Colors, EncoderInput, VideoCodec};

/// Settings of a [`VideoEncoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderSettings {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// In kbit/s.
    pub bitrate: u32,
    /// Highest number of frames per second.
    pub frame_rate: u32,
    /// From 1 to 10. Without [`max_quantizer`](Self::max_quantizer), VP9 and AV1 have a higher one for a lower quality.
    pub quality: u32,
    /// Whether the caller asks for all the key frames that seeking needs.
    pub has_timed_key_frames: bool,
    /// Format of the colors. Only VP9 has [`Chroma::I444`].
    pub chroma: Chroma,
    /// Colors of the pictures, which the encoder writes in the stream and does not convert. VP8 cannot write them.
    ///
    /// Without a range, it is the full one.
    pub colors: Colors,
    /// Worst quality that the encoder may use to keep the bitrate, or `None` for the usual one. A lower number is a better quality.
    /// It goes to 63 for VP8 and VP9, from 1 to 255 for AV1, and to 51 for H.264, which does not go below 12.
    pub max_quantizer: Option<u8>,
    /// Whether the pictures come from a screen now. VP8 is then faster when the computer is slow, so its packets are not always the
    /// same.
    pub is_live: bool,
    /// Number of threads, or `None` for the usual one: up to 4 for AV1, and one for the others. VP9 and H.264 always have one.
    ///
    /// The packets of AV1 depend on it, unless [`tile_threads`](Self::tile_threads) is set. Those of VP8 do not.
    pub threads: Option<u32>,
    /// Cuts the pictures of AV1 for this number of threads, and not for [`threads`](Self::threads). The packets are then the same with
    /// any number of them. The other codecs ignore it.
    pub tile_threads: Option<u32>,
}

/// Encoded picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncodedPicture<'a> {
    /// Data for the decoder.
    pub data: &'a [u8],
    /// Whether decoding can start here.
    pub is_key_frame: bool,
}

/// Error returned when a picture cannot be encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum EncodeError {
    /// The codec has no such pictures, or does not support the settings.
    Unsupported(&'static str),
    /// The encoder cannot use a time so far from the first picture.
    TimeOutOfRange,
    /// There is not enough memory.
    OutOfMemory,
    /// The encoder failed or left out the picture, or the picture is not for it.
    Failed,
}

impl EncodeError {
    pub(crate) const TOO_MANY_BITS: Self = Self::Unsupported("more than 8 bits for each color");
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(reason) => write!(f, "these pictures cannot be encoded: {reason}"),
            Self::TimeOutOfRange => f.write_str("the time of the picture is too far from the first one"),
            Self::OutOfMemory => f.write_str("there is not enough memory for the encoder"),
            Self::Failed => f.write_str("the picture cannot be encoded"),
        }
    }
}

impl error::Error for EncodeError {}

/// Returns the bitrate for a quality, in kbit/s, from 32 to 2048.
///
/// It is proportional to the quality, which goes from 1 to 10, to the frame rate, up to 30, and to the number of pixels.
#[must_use]
pub fn screen_bitrate(width: u32, height: u32, frame_rate: u32, quality: u32) -> u32 {
    const MIN_QUALITY: u32 = 1;
    const MAX_QUALITY: u32 = 10;
    const MIN_FRAME_RATE: u32 = 1;
    const MAX_FRAME_RATE: u32 = 30;
    const MIN_BITRATE: f64 = 32.0;
    const MAX_BITRATE: f64 = 2048.0;
    const BITS_PER_KBIT: f64 = 1024.0;
    /// Pixels per bit at the best quality.
    const PIXELS_PER_BIT: f64 = 18.75;

    let bitrate = f64::from(quality.clamp(MIN_QUALITY, MAX_QUALITY))
        * f64::from(width)
        * f64::from(height)
        * f64::from(frame_rate.clamp(MIN_FRAME_RATE, MAX_FRAME_RATE))
        / f64::from(MAX_QUALITY)
        / BITS_PER_KBIT
        / PIXELS_PER_BIT;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // It is in the range.
    let bitrate = bitrate.clamp(MIN_BITRATE, MAX_BITRATE) as u32;
    bitrate
}

/// Returns the WebM track for a codec and its first encoded picture, whose colors are those of the settings of the encoder.
///
/// Returns `None` for H.264, which is in MP4 files, and for an AV1 picture without a sequence header.
#[must_use]
pub fn webm_track(codec: VideoCodec, size: Dimensions, first_picture: &[u8], colors: Colors) -> Option<Track> {
    let mut track = match codec {
        VideoCodec::Vp8 => Track::video(CodecId::Vp8, size),
        VideoCodec::Vp9 => match Vp9Config::from_packet(first_picture) {
            Some(config) => Track::vp9(&config),
            None => Track::video(CodecId::Vp9, size),
        },
        VideoCodec::Av1 => Track::av1(&Av1Config::from_packet(first_picture)?),
        VideoCodec::H264 => return None,
    };
    if let Some(video) = track.video_settings_mut() {
        video.colour = colors.to_webm();
    }
    Some(track)
}

/// Returns the track of a Matroska file for a video, which can also be H.264. `first_picture` is its first packet, from the encoder.
pub(crate) fn matroska_track(
    codec: VideoCodec,
    size: Dimensions,
    first_picture: &[u8],
    colors: Colors,
) -> Option<Track> {
    if codec != VideoCodec::H264 {
        return webm_track(codec, size, first_picture, colors);
    }
    let config = FramePacker::new().pack(first_picture, true, &mut Vec::new()).ok()??;
    let mut track = Track::video(CodecId::Other(H264_ID.to_vec()), size);
    track.codec_private = Some(config);
    if let Some(video) = track.video_settings_mut() {
        video.colour = colors.to_webm();
    }
    Some(track)
}

/// Picture for a [`FrameEncoder`], with 8 bits.
#[derive(Clone, Copy)]
pub(crate) struct Frame<'a> {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) chroma: Chroma,
    /// Y, U and V, with the distance between their rows.
    pub(crate) planes: [(&'a [u8], usize); 3],
}

trait FrameEncoder: Send {
    /// Encodes a picture. Returns `None` if the encoder dropped it.
    ///
    /// `duration` is not zero.
    fn encode(
        &mut self,
        picture: &Frame<'_>,
        timestamp: i64,
        duration: u64,
        force_key_frame: bool,
    ) -> Result<Option<EncodedPicture<'_>>, EncodeError>;
}

/// Encodes pictures of one size, with settings for screens.
///
/// Its times are in milliseconds.
pub struct VideoEncoder(Box<dyn FrameEncoder>);

impl fmt::Debug for VideoEncoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VideoEncoder").finish_non_exhaustive()
    }
}

impl VideoEncoder {
    /// Creates an encoder.
    ///
    /// # Errors
    ///
    /// Fails when the codec [is not supported](VideoCodec::is_supported) or does not support the settings, or without enough memory.
    pub fn new(codec: VideoCodec, settings: EncoderSettings) -> Result<Self, EncodeError> {
        Self::with_clock(codec, settings, None)
    }

    /// Creates an encoder with the clock that VP8 uses for [live](EncoderSettings::is_live) pictures, which gives the time since any
    /// origin. Without one, it is the clock of Rust. In a browser, there is none: VP8 then always has its best quality.
    ///
    /// # Errors
    ///
    /// Fails like [`new`](Self::new).
    pub fn with_clock(
        codec: VideoCodec,
        settings: EncoderSettings,
        clock: Option<fn() -> Duration>,
    ) -> Result<Self, EncodeError> {
        if settings.chroma == Chroma::I444 && codec != VideoCodec::Vp9 {
            return Err(EncodeError::Unsupported("only VP9 has the color of each pixel"));
        }
        Ok(Self(match codec {
            VideoCodec::Vp8 => Box::new(vp8(settings, clock)?),
            VideoCodec::Vp9 => Box::new(vp9(settings)?),
            #[cfg(feature = "av1")]
            VideoCodec::Av1 => Box::new(Av1Encoder::new(settings)?),
            #[cfg(feature = "h264")]
            VideoCodec::H264 => Box::new(h264(settings)?),
            #[cfg(not(all(feature = "av1", feature = "h264")))]
            _ => return Err(EncodeError::Unsupported("the codec is not in this build")),
        }))
    }

    /// Encodes a picture. Returns `None` if the encoder dropped it.
    ///
    /// `duration` must not be zero.
    ///
    /// # Errors
    ///
    /// Fails when the picture does not have the size and the format of the encoder, and when the time is too far.
    pub fn encode(
        &mut self,
        picture: &EncoderInput,
        timestamp: i64,
        duration: u64,
        force_key_frame: bool,
    ) -> Result<Option<EncodedPicture<'_>>, EncodeError> {
        self.encode_frame(&picture.frame(), timestamp, duration, force_key_frame)
    }

    pub(crate) fn encode_frame(
        &mut self,
        frame: &Frame<'_>,
        timestamp: i64,
        duration: u64,
        force_key_frame: bool,
    ) -> Result<Option<EncodedPicture<'_>>, EncodeError> {
        self.0.encode(frame, timestamp, duration, force_key_frame)
    }
}

const BAD_SETTINGS: EncodeError = EncodeError::Unsupported("the size or another setting is out of range");
const BAD_COLORS: EncodeError = EncodeError::Unsupported("the codec cannot tell these colors");

fn vp8(settings: EncoderSettings, clock: Option<fn() -> Duration>) -> Result<xmf_vp8::Encoder, EncodeError> {
    let mut config = xmf_vp8::EncoderConfig::new(settings.width, settings.height);
    config.timebase = xmf_vp8::Timebase {
        numerator: 1,
        denominator: 1000,
    };
    config.bitrate = settings.bitrate;
    config.threads = settings.threads.unwrap_or(1);
    if settings.has_timed_key_frames {
        // The default is 128 frames, which is only 4 seconds at the highest frame rate. VP9 has this value too.
        config.max_key_frame_interval = 9999;
    }
    if let Some(quantizer) = settings.max_quantizer {
        config.max_quantizer = quantizer;
        config.min_quantizer = config.min_quantizer.min(quantizer);
    }
    if !settings.is_live {
        // The best quality that it has.
        config.speed = xmf_vp8::Speed::Fixed(4);
    }
    let encoder = match clock {
        Some(clock) => xmf_vp8::Encoder::with_clock(config, clock),
        None => xmf_vp8::Encoder::new(config),
    };
    encoder.map_err(|error| match error {
        xmf_vp8::ConfigError::OutOfMemory => EncodeError::OutOfMemory,
        _ => BAD_SETTINGS,
    })
}

/// `PORTING.md` of `xmf-ffi` has the measurements behind these settings.
fn vp9(settings: EncoderSettings) -> Result<xmf_vp9::Encoder, EncodeError> {
    let mut config = xmf_vp9::EncoderConfig::new(settings.width, settings.height);
    config.timebase = xmf_vp9::Timebase {
        numerator: 1,
        denominator: 1000,
    };
    config.bitrate = settings.bitrate;
    config.speed = xmf_vp9::Speed::Six;
    config.chroma_format = vp9_chroma(settings.chroma);
    config.tile_columns_log2 = 0;
    // The container also has them, but FFmpeg only uses those of the stream.
    config.color_space = match settings.colors.matrix {
        1 => xmf_vp9::ColorSpace::Bt709,
        Colors::UNKNOWN_MATRIX => xmf_vp9::ColorSpace::Unknown,
        5 => xmf_vp9::ColorSpace::Bt601,
        6 => xmf_vp9::ColorSpace::Smpte170,
        7 => xmf_vp9::ColorSpace::Smpte240,
        9 => xmf_vp9::ColorSpace::Bt2020,
        _ => return Err(BAD_COLORS),
    };
    config.color_range = if is_full_range(settings.colors) {
        xmf_vp9::ColorRange::Full
    } else {
        xmf_vp9::ColorRange::Studio
    };
    // The rate control keeps the bitrate constant. After a change of the whole screen, it would leave the text blurred for
    // seconds, although the frames before took less than their share. This limit lets such frames exceed the bitrate.
    config.max_quantizer = settings
        .max_quantizer
        .unwrap_or_else(|| usual_max_quantizer(settings.quality));
    xmf_vp9::Encoder::new(config).map_err(|error| match error {
        xmf_vp9::ConfigError::OutOfMemory => EncodeError::OutOfMemory,
        _ => BAD_SETTINGS,
    })
}

/// Returns the largest quantizer of VP9 for a quality from 1 to 10.
fn usual_max_quantizer(quality: u32) -> u8 {
    50 - 2 * u8::try_from(quality).unwrap_or(u8::MAX).min(10)
}

fn is_full_range(colors: Colors) -> bool {
    colors.range != Some(Range::Studio)
}

fn vp9_chroma(chroma: Chroma) -> xmf_vp9::ChromaFormat {
    match chroma {
        Chroma::I420 => xmf_vp9::ChromaFormat::I420,
        Chroma::I444 => xmf_vp9::ChromaFormat::I444,
    }
}

/// Returns the start of a frame, or an error if its end is too far for the output, which has nanoseconds.
fn checked_time(timestamp: i64, duration: u64) -> Result<Duration, EncodeError> {
    const MAX_TIME: u64 = i64::MAX as u64 / 1_000_000;
    let start = u64::try_from(timestamp).map_err(|_| EncodeError::TimeOutOfRange)?;
    match start.checked_add(duration) {
        Some(end) if end <= MAX_TIME => Ok(Duration::from_millis(start)),
        _ => Err(EncodeError::TimeOutOfRange),
    }
}

#[cfg(feature = "av1")]
struct Av1Encoder {
    encoder: xmf_av1::Encoder,
    /// The last frame.
    data: Vec<u8>,
}

#[cfg(feature = "av1")]
impl Av1Encoder {
    fn new(settings: EncoderSettings) -> Result<Self, EncodeError> {
        let mut config = xmf_av1::EncoderConfig::new(settings.width, settings.height);
        config.bitrate = settings.bitrate;
        // Only frames with many changes use the threads.
        let count = |threads| usize::try_from(threads).unwrap_or(usize::MAX);
        config.tile_threads = settings.tile_threads.map(count);
        config.threads = match settings.threads {
            Some(threads) => count(threads),
            None => {
                // Half of the processors stay free.
                let processors = std::thread::available_parallelism().map_or(1, usize::from);
                (processors / 2).clamp(1, 4)
            }
        };
        // The container also has them, but some players only use those of the stream.
        config.matrix_coefficients = match u8::try_from(settings.colors.matrix) {
            Ok(matrix) if matrix != 0 => matrix,
            _ => return Err(BAD_COLORS),
        };
        config.is_full_range = is_full_range(settings.colors);
        // The same limit as for VP9, whose steps are 4 times larger here. Recordings of screens are as small with it, but a film
        // that goes on for a long time exceeds the bitrate instead of becoming blurred.
        config.max_quantizer = settings
            .max_quantizer
            .unwrap_or_else(|| 4 * usual_max_quantizer(settings.quality));
        Ok(Self {
            encoder: xmf_av1::Encoder::new(config).map_err(|error| match error {
                xmf_av1::ConfigError::OutOfMemory => EncodeError::OutOfMemory,
                _ => BAD_SETTINGS,
            })?,
            data: Vec::new(),
        })
    }
}

#[cfg(feature = "av1")]
impl FrameEncoder for Av1Encoder {
    fn encode(
        &mut self,
        picture: &Frame<'_>,
        timestamp: i64,
        duration: u64,
        force_key_frame: bool,
    ) -> Result<Option<EncodedPicture<'_>>, EncodeError> {
        let time = checked_time(timestamp, duration)?;
        let planes = picture
            .planes
            .map(|(data, stride)| xmf_av1::ImagePlane { data, stride });
        let packet = xmf_av1::Image::new(picture.width, picture.height, planes)
            .and_then(|image| self.encoder.encode(&image, time, force_key_frame))
            .map_err(|_| EncodeError::Failed)?;
        self.data = packet.data;
        Ok(Some(EncodedPicture {
            data: &self.data,
            is_key_frame: packet.is_key,
        }))
    }
}

#[cfg(feature = "h264")]
fn h264(settings: EncoderSettings) -> Result<xmf_h264::Encoder, EncodeError> {
    /// The usual one for a screen.
    const MIN_QUANTIZER: u8 = 26;
    /// The encoder would accept a higher one, and use this one.
    const MAX_QUANTIZER: u8 = 51;

    let mut config = xmf_h264::EncoderConfig::new(settings.width, settings.height);
    config.content = xmf_h264::Content::Screen;
    #[allow(clippy::cast_precision_loss)] // It is at most 30.
    let frame_rate = settings.frame_rate as f32;
    config.frame_rate = frame_rate;
    config.bitrate = settings.bitrate.saturating_mul(1000);
    // Text stays readable, and no frame is dropped.
    config.rate_control = xmf_h264::RateControl::Quality;
    config.skip_frames = false;
    config.entropy_coding = xmf_h264::EntropyCoding::Cabac;
    // The container also has them, but some players only use those of the stream.
    let (primaries, transfer) = settings.colors.primaries_and_transfer();
    config.color = Some(xmf_h264::ColorDescription {
        full_range: is_full_range(settings.colors),
        primaries,
        transfer,
        matrix: match u8::try_from(settings.colors.matrix) {
            Ok(matrix) if matrix != 0 => matrix,
            _ => return Err(BAD_COLORS),
        },
    });
    config.repeat_edges = true;
    if let Some(quantizer) = settings.max_quantizer {
        if quantizer > MAX_QUANTIZER {
            return Err(BAD_SETTINGS);
        }
        config.min_quantizer = Some(quantizer.min(MIN_QUANTIZER));
        config.max_quantizer = Some(quantizer);
    }
    xmf_h264::Encoder::new(config).map_err(|error| match error {
        xmf_h264::ConfigError::OutOfMemory => EncodeError::OutOfMemory,
        _ => BAD_SETTINGS,
    })
}

#[cfg(feature = "h264")]
impl FrameEncoder for xmf_h264::Encoder {
    fn encode(
        &mut self,
        picture: &Frame<'_>,
        timestamp: i64,
        duration: u64,
        force_key_frame: bool,
    ) -> Result<Option<EncodedPicture<'_>>, EncodeError> {
        checked_time(timestamp, duration)?;
        let planes = picture
            .planes
            .map(|(data, stride)| xmf_h264::ImagePlane { data, stride });
        let image = xmf_h264::Image::new(picture.width, picture.height, planes).map_err(|_| EncodeError::Failed)?;
        let mut flags = xmf_h264::FrameFlags::default();
        flags.force_key_frame = force_key_frame;
        let packet = self.encode(&image, timestamp, flags).map_err(|_| EncodeError::Failed)?;
        Ok(packet.map(|packet| EncodedPicture {
            data: packet.data,
            is_key_frame: packet.is_key_frame,
        }))
    }
}

/// Implements [`FrameEncoder`] for the encoder of a crate. Both crates have the same interface with other types.
macro_rules! impl_frame_encoder {
    ($codec:ident, $new_image:expr) => {
        impl FrameEncoder for $codec::Encoder {
            fn encode(
                &mut self,
                picture: &Frame<'_>,
                timestamp: i64,
                duration: u64,
                force_key_frame: bool,
            ) -> Result<Option<EncodedPicture<'_>>, EncodeError> {
                let convert = |error| match error {
                    $codec::EncodeError::TimeOutOfRange => EncodeError::TimeOutOfRange,
                    _ => EncodeError::Failed,
                };
                checked_time(timestamp, duration)?;
                let planes = picture.planes;
                let planes = planes.map(|(data, stride)| $codec::ImagePlane { data, stride });
                let image = $new_image(picture, planes).map_err(convert)?;
                let mut flags = $codec::FrameFlags::default();
                flags.force_key_frame = force_key_frame;
                let packet = self.encode(&image, timestamp, duration, flags).map_err(convert)?;
                Ok(packet.map(|packet| EncodedPicture {
                    data: packet.data,
                    is_key_frame: packet.is_key_frame,
                }))
            }
        }
    };
}

impl_frame_encoder!(xmf_vp8, |picture: &Frame<'_>, planes| {
    xmf_vp8::Image::new(picture.width, picture.height, planes)
});
impl_frame_encoder!(xmf_vp9, |picture: &Frame<'_>, planes| {
    let chroma = vp9_chroma(picture.chroma);
    xmf_vp9::Image::with_chroma_format(picture.width, picture.height, chroma, planes)
});
