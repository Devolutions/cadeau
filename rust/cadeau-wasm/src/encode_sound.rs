//! Encodes sound, for a stream or for a file that something else writes.

use xmf_opus::{Application, Bitrate, Channels, Encoder, SampleRate, StreamHeader, MAX_PACKET_BYTES};

use crate::Error;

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
