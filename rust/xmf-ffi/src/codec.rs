//! Codecs of the recorder.

use crate::picture::Picture;

/// Codec of a recording. It also chooses the format of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Codec {
    #[default]
    Vp8,
    Vp9,
}

impl Codec {
    /// Returns the codec for a value of `XmfRecorderCodec`, or `None` if this library cannot encode with it.
    pub(crate) fn from_c(codec: u32) -> Option<Self> {
        match codec {
            0 => Some(Self::Vp8),
            1 => Some(Self::Vp9),
            _ => None,
        }
    }
}

/// Settings of an encoder. Its timestamps are in milliseconds.
#[derive(Debug, Clone, Copy)]
pub(crate) struct EncoderSettings {
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// In kbit/s.
    pub(crate) bitrate: u32,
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

/// Creates an encoder. Returns `None` if the codec does not support the size, or if there is not enough memory.
pub(crate) fn create_encoder(codec: Codec, settings: EncoderSettings) -> Option<Box<dyn FrameEncoder>> {
    Some(match codec {
        Codec::Vp8 => Box::new(vp8(settings)?),
        Codec::Vp9 => Box::new(vp9(settings)?),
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
fn vp9(settings: EncoderSettings) -> Option<xmf_vp9::Encoder> {
    let mut config = xmf_vp9::EncoderConfig::new(settings.width, settings.height);
    config.timebase = xmf_vp9::Timebase {
        numerator: 1,
        denominator: 1000,
    };
    config.bitrate = settings.bitrate;
    config.speed = xmf_vp9::Speed::Six;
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

/// Implements [`FrameEncoder`] for the encoder of a crate. Both crates have the same interface with other types.
macro_rules! impl_frame_encoder {
    ($codec:ident) => {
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
                let planes = picture.planes();
                let planes = planes.map(|(data, stride)| $codec::ImagePlane { data, stride });
                let image = $codec::Image::new(picture.width(), picture.height(), planes).map_err(convert)?;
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

impl_frame_encoder!(xmf_vp8);
impl_frame_encoder!(xmf_vp9);
