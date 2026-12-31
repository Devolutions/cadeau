//! Codecs of the recorder.

use core::time::Duration;

use crate::picture::{Chroma, Picture};

/// Codec of a recording. It also chooses the format of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Codec {
    #[default]
    Vp8,
    Vp9,
    Av1,
    H264,
}

impl Codec {
    /// Returns the codec for a value of `XmfRecorderCodec`, or `None` if this library cannot encode with it.
    pub(crate) fn from_c(codec: u32) -> Option<Self> {
        match codec {
            0 => Some(Self::Vp8),
            1 => Some(Self::Vp9),
            2 => Some(Self::Av1),
            3 => Some(Self::H264),
            _ => None,
        }
    }

    /// Whether the file can also have sound, events and tags, and be encrypted.
    pub(crate) fn supports_extras(self) -> bool {
        self != Self::H264
    }

    /// Whether an odd size would lose its last column or row.
    pub(crate) fn needs_even_size(self) -> bool {
        self == Self::H264
    }

    /// Whether each pixel can have its own color.
    pub(crate) fn supports_444(self) -> bool {
        self == Self::Vp9
    }

    /// Longest duration of a frame, in milliseconds. MP4 players support a little more than 6 hours.
    pub(crate) fn max_duration(self) -> Option<u64> {
        (self == Self::H264).then_some(5 * 3_600_000)
    }
}

/// Settings of an encoder. Its timestamps are in milliseconds.
#[derive(Debug, Clone, Copy)]
pub(crate) struct EncoderSettings {
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// In kbit/s.
    pub(crate) bitrate: u32,
    /// Highest number of frames per second.
    pub(crate) frame_rate: u32,
    /// From 1 to 10.
    pub(crate) quality: u32,
    /// Whether the recorder asks for all the key frames that seeking needs.
    pub(crate) has_timed_key_frames: bool,
}

/// An encoded frame.
pub(crate) struct Packet<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) timestamp: i64,
    pub(crate) is_key_frame: bool,
}

pub(crate) enum EncodeError {
    /// The encoder cannot use a time so far from the first frame.
    TimeOutOfRange,
    Failed,
}

/// Encodes the pictures of a recording.
pub(crate) trait FrameEncoder: Send {
    /// Encodes a picture. Returns `None` if the encoder dropped it.
    ///
    /// `duration` is not zero.
    fn encode(
        &mut self,
        picture: &Picture,
        timestamp: i64,
        duration: u64,
        force_key_frame: bool,
    ) -> Result<Option<Packet<'_>>, EncodeError>;
}

/// Creates an encoder for 4:2:0 pictures. Returns `None` if the codec does not support the size, or if there is not enough
/// memory.
pub(crate) fn create_encoder(codec: Codec, settings: EncoderSettings) -> Option<Box<dyn FrameEncoder>> {
    create_encoder_with_chroma(codec, settings, Chroma::I420)
}

/// Does the same as [`create_encoder`] for pictures of another format. Returns `None` if the codec does not support it.
pub(crate) fn create_encoder_with_chroma(
    codec: Codec,
    settings: EncoderSettings,
    chroma: Chroma,
) -> Option<Box<dyn FrameEncoder>> {
    if chroma == Chroma::I444 && !codec.supports_444() {
        return None;
    }
    Some(match codec {
        Codec::Vp8 => Box::new(vp8(settings)?),
        Codec::Vp9 => Box::new(vp9(settings, chroma)?),
        Codec::Av1 => Box::new(Av1Encoder::new(settings)?),
        Codec::H264 => Box::new(h264(settings)?),
    })
}

fn vp8(settings: EncoderSettings) -> Option<xmf_vp8::Encoder> {
    let mut config = xmf_vp8::EncoderConfig::new(settings.width, settings.height);
    config.timebase = xmf_vp8::Timebase {
        numerator: 1,
        denominator: 1000,
    };
    config.bitrate = settings.bitrate;
    if settings.has_timed_key_frames {
        // The default is 128 frames, which is only 4 seconds at the highest frame rate. VP9 has this value too.
        config.max_key_frame_interval = 9999;
    }
    xmf_vp8::Encoder::new(config).ok()
}

/// `PORTING.md` has the measurements behind these settings.
fn vp9(settings: EncoderSettings, chroma: Chroma) -> Option<xmf_vp9::Encoder> {
    let mut config = xmf_vp9::EncoderConfig::new(settings.width, settings.height);
    config.timebase = xmf_vp9::Timebase {
        numerator: 1,
        denominator: 1000,
    };
    config.bitrate = settings.bitrate;
    config.speed = xmf_vp9::Speed::Six;
    config.chroma_format = vp9_chroma(chroma);
    config.tile_columns_log2 = 0;
    // The container also has them, but FFmpeg only uses those of the stream.
    config.color_space = xmf_vp9::ColorSpace::Bt709;
    config.color_range = xmf_vp9::ColorRange::Full;
    // The rate control keeps the bitrate constant. After a change of the whole screen, it would leave the text blurred for
    // seconds, although the frames before took less than their share. This limit lets such frames exceed the bitrate.
    let quality = u8::try_from(settings.quality).unwrap_or(u8::MAX).min(10);
    config.max_quantizer = 50 - 2 * quality;
    xmf_vp9::Encoder::new(config).ok()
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

struct Av1Encoder {
    encoder: xmf_av1::Encoder,
    /// The last frame.
    data: Vec<u8>,
}

impl Av1Encoder {
    fn new(settings: EncoderSettings) -> Option<Self> {
        let mut config = xmf_av1::EncoderConfig::new(settings.width, settings.height);
        config.bitrate = settings.bitrate;
        // Half of the processors stay free. Only frames with many changes use the threads.
        let processors = std::thread::available_parallelism().map_or(1, usize::from);
        config.threads = (processors / 2).clamp(1, 4);
        // BT.709 and full range. The container also has them, but some players only use those of the stream.
        config.matrix_coefficients = 1;
        config.is_full_range = true;
        Some(Self {
            encoder: xmf_av1::Encoder::new(config).ok()?,
            data: Vec::new(),
        })
    }
}

impl FrameEncoder for Av1Encoder {
    fn encode(
        &mut self,
        picture: &Picture,
        timestamp: i64,
        duration: u64,
        force_key_frame: bool,
    ) -> Result<Option<Packet<'_>>, EncodeError> {
        let time = checked_time(timestamp, duration)?;
        let planes = picture
            .planes()
            .map(|(data, stride)| xmf_av1::ImagePlane { data, stride });
        let packet = xmf_av1::Image::new(picture.width(), picture.height(), planes)
            .and_then(|image| self.encoder.encode(&image, time, force_key_frame))
            .map_err(|_| EncodeError::Failed)?;
        self.data = packet.data;
        Ok(Some(Packet {
            data: &self.data,
            timestamp,
            is_key_frame: packet.is_key,
        }))
    }
}

fn h264(settings: EncoderSettings) -> Option<xmf_h264::Encoder> {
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
    config.color = Some(xmf_h264::ColorDescription {
        full_range: true,
        primaries: 1,
        transfer: 13,
        matrix: 1,
    });
    config.repeat_edges = true;
    xmf_h264::Encoder::new(config).ok()
}

impl FrameEncoder for xmf_h264::Encoder {
    fn encode(
        &mut self,
        picture: &Picture,
        timestamp: i64,
        duration: u64,
        force_key_frame: bool,
    ) -> Result<Option<Packet<'_>>, EncodeError> {
        checked_time(timestamp, duration)?;
        let planes = picture
            .planes()
            .map(|(data, stride)| xmf_h264::ImagePlane { data, stride });
        let image = xmf_h264::Image::new(picture.width(), picture.height(), planes).map_err(|_| EncodeError::Failed)?;
        let mut flags = xmf_h264::FrameFlags::default();
        flags.force_key_frame = force_key_frame;
        let packet = self.encode(&image, timestamp, flags).map_err(|_| EncodeError::Failed)?;
        Ok(packet.map(|packet| Packet {
            data: packet.data,
            timestamp,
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
                picture: &Picture,
                timestamp: i64,
                duration: u64,
                force_key_frame: bool,
            ) -> Result<Option<Packet<'_>>, EncodeError> {
                let convert = |error| match error {
                    $codec::EncodeError::TimeOutOfRange => EncodeError::TimeOutOfRange,
                    _ => EncodeError::Failed,
                };
                checked_time(timestamp, duration)?;
                let planes = picture.planes();
                let planes = planes.map(|(data, stride)| $codec::ImagePlane { data, stride });
                let image = $new_image(picture, planes).map_err(convert)?;
                let mut flags = $codec::FrameFlags::default();
                flags.force_key_frame = force_key_frame;
                let packet = self.encode(&image, timestamp, duration, flags).map_err(convert)?;
                Ok(packet.map(|packet| Packet {
                    data: packet.data,
                    timestamp: packet.timestamp,
                    is_key_frame: packet.is_key_frame,
                }))
            }
        }
    };
}

impl_frame_encoder!(xmf_vp8, |picture: &Picture, planes| {
    xmf_vp8::Image::new(picture.width(), picture.height(), planes)
});
impl_frame_encoder!(xmf_vp9, |picture: &Picture, planes| {
    let chroma = vp9_chroma(picture.chroma());
    xmf_vp9::Image::with_chroma_format(picture.width(), picture.height(), chroma, planes)
});
