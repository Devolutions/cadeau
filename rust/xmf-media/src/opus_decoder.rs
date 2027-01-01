use xmf_opus::{Channels, Decoder, Sample, SampleRate, StreamHeader};

use crate::sound_clock::SoundClock;
use crate::{DecodeError, Sound};

/// Decodes the packets of an Opus track, and converts the sound to any rate and channels of Opus.
///
/// [`AudioDecoder`](crate::AudioDecoder) is for any codec, without conversion.
#[derive(Debug)]
pub struct OpusDecoder {
    decoder: Decoder,
    channels: usize,
    clock: SoundClock,
}

impl OpusDecoder {
    /// Samples of the longest packet for each channel, 120 ms at 48 kHz. No packet needs more room.
    pub const MAX_PACKET_LEN: usize = 5760;

    /// Creates a decoder. The header comes from the private data of the track. Without `channels`, the sound has those of the
    /// header, or two if there is no header.
    #[must_use]
    pub fn new(header: Option<StreamHeader>, rate: SampleRate, channels: Option<Channels>) -> Self {
        let channels = channels
            .or_else(|| header.map(|header| header.channels))
            .unwrap_or(Channels::Stereo);
        let mut decoder = Decoder::new(rate, channels);
        decoder.set_gain(header.map_or(0, |header| header.gain));
        Self {
            decoder,
            channels: channels.count(),
            clock: SoundClock::new(
                u64::try_from(rate.hertz()).unwrap_or(u64::MAX),
                header.map_or(0, |header| header.codec_delay_ns()),
            ),
        }
    }

    /// Creates a decoder that converts nothing, from the private data of a track.
    pub(crate) fn from_track(codec_private: &[u8]) -> Result<Self, DecodeError> {
        let header = StreamHeader::parse(codec_private).ok_or(DecodeError::Damaged("invalid Opus header"))?;
        Ok(Self::new(Some(header), SampleRate::Hz48000, None))
    }

    /// Number of channels of the decoded sound.
    #[must_use]
    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Decodes a packet. See [`AudioDecoder::decode`](crate::AudioDecoder::decode).
    ///
    /// # Errors
    ///
    /// Fails when the packet cannot be decoded, and when `out` is too small. The next packets can be decoded.
    pub fn decode<S: Sample>(
        &mut self,
        packet: &[u8],
        time_ns: u64,
        discard_padding_ns: i64,
        out: &mut [S],
    ) -> Result<Sound, DecodeError> {
        if packet.is_empty() {
            // For the crate, this is a lost packet.
            return Err(DecodeError::EmptyPacket);
        }
        let len = self.decoder.decode(packet, out).map_err(|error| match error {
            xmf_opus::DecodeError::BufferTooSmall => DecodeError::BufferTooSmall,
            _ => {
                self.clock.forget();
                DecodeError::Damaged("invalid Opus packet")
            }
        })?;
        Ok(self.clock.trim(out, self.channels, len, time_ns, discard_padding_ns))
    }

    /// Forgets the previous packets, before one from another place of the file.
    pub fn reset(&mut self) {
        self.decoder.reset();
        self.clock.forget();
    }
}
