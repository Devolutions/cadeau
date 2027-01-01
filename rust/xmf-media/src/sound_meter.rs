use xmf_opus::{Channels, Decoder, SampleRate, StreamHeader};
use xmf_webm::Track;

use crate::OpusDecoder;

/// Tells how loud Opus packets are.
#[derive(Debug)]
pub(crate) struct SoundMeter {
    decoder: Decoder,
    channels: usize,
    samples: Vec<i16>,
}

impl SoundMeter {
    pub(crate) fn new(track: &Track) -> Self {
        let header = track.codec_private.as_deref().and_then(StreamHeader::parse);
        let channels = header.map_or(Channels::Stereo, |header| header.channels);
        let mut decoder = Decoder::new(SampleRate::Hz48000, channels);
        decoder.set_gain(header.map_or(0, |header| header.gain));
        Self {
            decoder,
            channels: channels.count(),
            samples: vec![0; OpusDecoder::MAX_PACKET_LEN * channels.count()],
        }
    }

    /// Returns the largest sample of a packet, or `None` if it cannot be decoded.
    pub(crate) fn peak(&mut self, packet: &[u8]) -> Option<u16> {
        let len = self.decoder.decode(packet, &mut self.samples).ok()?;
        let samples = self.samples.get(..len * self.channels)?;
        Some(samples.iter().map(|sample| sample.unsigned_abs()).max().unwrap_or(0))
    }
}
