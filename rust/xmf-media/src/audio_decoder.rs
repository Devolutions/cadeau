use core::fmt;

#[cfg(feature = "opus")]
use xmf_opus::Sample as OpusSample;
#[cfg(feature = "vorbis")]
use xmf_vorbis::Sample as VorbisSample;
use xmf_webm::CodecId;

#[cfg(not(feature = "vorbis"))]
use crate::absent::{AbsentDecoder as VorbisDecoder, Sample as VorbisSample};
#[cfg(not(feature = "opus"))]
use crate::absent::{AbsentDecoder as OpusDecoder, Sample as OpusSample};
#[cfg(feature = "opus")]
use crate::opus_decoder::OpusDecoder;
#[cfg(feature = "vorbis")]
use crate::vorbis_decoder::VorbisDecoder;
use crate::DecodeError;

/// Codecs of sound. Each has a feature, without which [`AudioDecoder::new`] fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AudioCodec {
    /// Opus, with one or two channels.
    Opus,
    /// Vorbis, with up to 8 channels.
    Vorbis,
}

impl AudioCodec {
    /// Returns the codec of a WebM track, or `None` if it is another one.
    #[must_use]
    pub fn from_webm(codec: &CodecId) -> Option<Self> {
        match codec {
            CodecId::Opus => Some(Self::Opus),
            CodecId::Vorbis => Some(Self::Vorbis),
            _ => None,
        }
    }
}

impl fmt::Display for AudioCodec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Opus => "Opus",
            Self::Vorbis => "Vorbis",
        })
    }
}

/// Decoded sound of a packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Sound {
    /// Number of samples of each channel. There can be none at the start of a track.
    pub len: usize,
    /// Time of the first sample in nanoseconds.
    pub start_ns: u64,
}

/// Types of samples that all the decoders give: `f32` and `i16`.
#[cfg_attr(
    not(any(feature = "opus", feature = "vorbis")),
    allow(clippy::trait_duplication_in_bounds)
)]
pub trait AudioSample: OpusSample + VorbisSample {}

impl AudioSample for f32 {}
impl AudioSample for i16 {}

#[derive(Debug)]
enum Codec {
    Opus(Box<OpusDecoder>),
    Vorbis(Box<VorbisDecoder>),
}

/// Decodes the packets of a sound track. The sound keeps its rate and its channels.
///
/// # Examples
///
/// ```no_run
/// use std::fs::File;
///
/// use xmf_media::{AudioCodec, AudioDecoder};
/// use xmf_webm::Reader;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let mut file = Reader::new(File::open("recording.webm")?)?;
/// let tracks = &file.header().tracks;
/// let sound = tracks.iter().enumerate().find_map(|(i, track)| Some((i, track, AudioCodec::from_webm(&track.codec_id)?)));
/// let (index, track, codec) = sound.ok_or("no sound")?;
/// let number = file.header().track_number(index);
/// let codec_private = track.codec_private.as_deref().unwrap_or_default();
/// let mut decoder = AudioDecoder::new(codec, codec_private, track.codec_delay_ns)?;
/// let mut samples = vec![0i16; decoder.max_packet_len() * decoder.channels()];
/// while let Some(packet) = file.next_frame()? {
///     let frame = packet.frame;
///     if Some(frame.track) == number {
///         let padding = frame.discard_padding_ns.unwrap_or(0);
///         let sound = decoder.decode(frame.data, frame.timestamp_ns, padding, &mut samples)?;
///         println!("{} samples at {} ns", sound.len, sound.start_ns);
///     }
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct AudioDecoder {
    codec: Codec,
}

impl AudioDecoder {
    /// Creates a decoder from the private data of the track and its delay. Opus uses the delay of the private data instead.
    ///
    /// # Errors
    ///
    /// Fails when the private data is damaged, when it asks for too many channels or too much memory, and when the feature of the
    /// codec is off.
    pub fn new(codec: AudioCodec, codec_private: &[u8], codec_delay_ns: u64) -> Result<Self, DecodeError> {
        let codec = match codec {
            AudioCodec::Opus => Codec::Opus(Box::new(OpusDecoder::from_track(codec_private)?)),
            AudioCodec::Vorbis => Codec::Vorbis(Box::new(VorbisDecoder::new(codec_private, codec_delay_ns)?)),
        };
        Ok(Self { codec })
    }

    /// Samples per second. This is always 48000 for Opus.
    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        match &self.codec {
            Codec::Opus(_) => 48_000,
            Codec::Vorbis(decoder) => decoder.sample_rate(),
        }
    }

    /// Number of channels. With more than two, they are in the order of `xmf_vorbis::Decoder::channels`.
    #[must_use]
    pub fn channels(&self) -> usize {
        match &self.codec {
            Codec::Opus(decoder) => decoder.channels(),
            Codec::Vorbis(decoder) => decoder.channels(),
        }
    }

    /// The most samples that a packet can have, for each channel.
    #[must_use]
    pub fn max_packet_len(&self) -> usize {
        match &self.codec {
            Codec::Opus(_) => OpusDecoder::MAX_PACKET_LEN,
            Codec::Vorbis(decoder) => decoder.max_packet_len(),
        }
    }

    /// Decodes a packet to the start of `out`, where the samples of the channels alternate. The packets must come in order.
    ///
    /// This removes the delay of the encoder, and `discard_padding_ns` from the end, as WebM tells. There must be room for the
    /// whole packet, even if some of it is removed.
    ///
    /// # Errors
    ///
    /// Fails when the packet cannot be decoded, and when `out` is too small. The next packets can be decoded.
    pub fn decode<S: AudioSample>(
        &mut self,
        packet: &[u8],
        time_ns: u64,
        discard_padding_ns: i64,
        out: &mut [S],
    ) -> Result<Sound, DecodeError> {
        match &mut self.codec {
            Codec::Opus(decoder) => decoder.decode(packet, time_ns, discard_padding_ns, out),
            Codec::Vorbis(decoder) => decoder.decode(packet, time_ns, discard_padding_ns, out),
        }
    }

    /// Forgets the previous packets, before one from another place of the file.
    pub fn reset(&mut self) {
        match &mut self.codec {
            Codec::Opus(decoder) => decoder.reset(),
            Codec::Vorbis(decoder) => decoder.reset(),
        }
    }
}
