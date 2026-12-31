use xmf_vorbis::{Decoder, HeaderError, Sample};

use crate::sound_clock::SoundClock;
use crate::{DecodeError, Sound};

/// Decodes the packets of a Vorbis track.
#[derive(Debug)]
pub(crate) struct VorbisDecoder {
    decoder: Decoder,
    clock: SoundClock,
}

impl VorbisDecoder {
    pub(crate) fn new(codec_private: &[u8], codec_delay_ns: u64) -> Result<Self, DecodeError> {
        let decoder = Decoder::new(codec_private).map_err(|error| match error {
            HeaderError::TooManyChannels => DecodeError::Unsupported("more than 8 channels"),
            HeaderError::TooLarge => DecodeError::HeadersTooLarge,
            _ => DecodeError::Damaged("invalid Vorbis headers"),
        })?;
        Ok(Self {
            clock: SoundClock::new(decoder.sample_rate().into(), codec_delay_ns),
            decoder,
        })
    }

    pub(crate) fn sample_rate(&self) -> u32 {
        self.decoder.sample_rate()
    }

    pub(crate) fn channels(&self) -> usize {
        self.decoder.channels()
    }

    pub(crate) fn max_packet_len(&self) -> usize {
        self.decoder.max_packet_len()
    }

    pub(crate) fn decode<S: Sample>(
        &mut self,
        packet: &[u8],
        time_ns: u64,
        discard_padding_ns: i64,
        out: &mut [S],
    ) -> Result<Sound, DecodeError> {
        if packet.is_empty() {
            return Err(DecodeError::EmptyPacket);
        }
        let decoded = self.decoder.nominal_len(packet).and_then(|nominal_len| {
            let len = self.decoder.decode(packet, out)?;
            Ok((nominal_len, len))
        });
        let (nominal_len, len) = decoded.map_err(|error| match error {
            xmf_vorbis::DecodeError::BufferTooSmall => DecodeError::BufferTooSmall,
            _ => {
                // The next packet needs this one. Without it, a part of the sound would come from another place.
                self.reset();
                DecodeError::Damaged("invalid Vorbis packet")
            }
        })?;
        let channels = self.decoder.channels();
        let sound = self.clock.trim(out, channels, len, time_ns, discard_padding_ns);
        if len == 0 {
            // The first packet has no samples. FFmpeg and mkvmerge still count some before the next packet: FFmpeg those that there
            // would be after another block, and mkvmerge a quarter of the block. Other programs count none.
            self.clock.skip(nominal_len);
            let block_len = self.decoder.block_len(packet).unwrap_or(0);
            self.clock.skip_less([block_len / 4, 0]);
        }
        Ok(sound)
    }

    pub(crate) fn reset(&mut self) {
        self.decoder.reset();
        self.clock.forget();
    }
}
