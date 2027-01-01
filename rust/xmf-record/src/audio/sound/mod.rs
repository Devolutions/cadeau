//! Puts sound at its time, and encodes it.

use std::collections::VecDeque;

use xmf_opus::{Application, Bitrate, Channels, Encoder, RateControl, SampleRate, StreamHeader, MAX_PACKET_BYTES};
use xmf_webm::{CodecId, Track};

use super::resampler::{Resampler, OUTPUT_RATE};
use super::{AudioConfig, AudioFormat, SoundPacket};

/// Samples of each channel in a packet: 20 ms.
const PACKET_LEN: usize = 960;
const PACKET_NS: u64 = 20_000_000;

const SAMPLES_PER_MS: f64 = 48.0;
const SAMPLES_PER_SECOND: f64 = 48_000.0;

/// Difference with the clock that is corrected at once, in samples: 200 ms.
const MAX_DIFFERENCE: f64 = 200.0 * SAMPLES_PER_MS;

/// The same for the average over a second: 40 ms. The times of a device are not steady, so a single one says little.
const MAX_AVERAGE_DIFFERENCE: f64 = 40.0 * SAMPLES_PER_MS;

/// Average difference that is left as it is: 5 ms.
const IGNORED_DIFFERENCE: f64 = 5.0 * SAMPLES_PER_MS;

/// Highest change of speed, which nobody can hear.
const MAX_STRETCH: f64 = 0.0005;

/// The change of speed would remove the difference in this time, in samples: 10 seconds.
const CORRECTION_TIME: f64 = 10.0 * SAMPLES_PER_SECOND;

/// Silence that is longer than a second is not encoded.
const MAX_ENCODED_SILENCE: f64 = SAMPLES_PER_SECOND;

/// Longest silence that fills a gap: one hour. The packets of a longer gap are missing.
const MAX_SILENCE: f64 = 3600.0 * SAMPLES_PER_SECOND;

/// Samples to read at once.
const BLOCK_LEN: usize = 4800;

/// Makes a continuous sound from the samples of a device, and encodes it.
///
/// The number of samples is the clock. The times that come with the samples correct it: slowly when they are close, by
/// changing the speed, or else at once with silence or by dropping samples.
pub(crate) struct SoundEncoder {
    config: AudioConfig,
    encoder: Encoder,
    resampler: Resampler,
    /// Samples at 48 kHz for the next packet.
    samples: Vec<f32>,
    /// Number of the next packet. The first one is at the start of the recording.
    next_packet: u64,
    /// Whether the next samples continue the previous ones.
    is_continuous: bool,
    /// Average time between the end of the previous samples and the start of the next ones, in samples at 48 kHz.
    difference: f64,
    packets: VecDeque<SoundPacket>,
    input: Vec<f32>,
}

impl SoundEncoder {
    /// Returns `None` in a build without Opus.
    #[allow(clippy::unnecessary_wraps)] // It is then another type.
    pub(crate) fn new(config: AudioConfig) -> Option<Self> {
        Some(Self {
            encoder: new_encoder(config),
            resampler: Resampler::new(config.format.rate(), config.format.channels()),
            samples: Vec::new(),
            next_packet: 0,
            is_continuous: false,
            difference: 0.0,
            packets: VecDeque::new(),
            input: Vec::new(),
            config,
        })
    }

    pub(crate) fn format(&self) -> AudioFormat {
        self.config.format
    }

    /// Returns the track for the packets.
    pub(crate) fn track(&self) -> Track {
        let header = self.header();
        let mut track = Track::audio(CodecId::Opus, 48_000.0, self.config.format.channels().into());
        track.codec_private = Some(header.to_bytes().to_vec());
        track.codec_delay_ns = header.codec_delay_ns();
        track.seek_pre_roll_ns = StreamHeader::SEEK_PRE_ROLL_NS;
        track
    }

    fn header(&self) -> StreamHeader {
        let channels = channels(self.config.format);
        let mut header = StreamHeader::new(SampleRate::Hz48000, channels, self.encoder.lookahead());
        header.input_rate = self.config.format.rate();
        header
    }

    /// Takes the next packet.
    pub(crate) fn pop_packet(&mut self) -> Option<SoundPacket> {
        self.packets.pop_front()
    }

    /// Returns the time of the next packet, even if it does not exist yet.
    pub(crate) fn next_timestamp_ns(&self) -> u64 {
        self.packets.front().map_or_else(
            || self.next_packet.saturating_mul(PACKET_NS),
            |packet| packet.timestamp_ns,
        )
    }

    /// Returns the end of the sound, in milliseconds since the start of the recording.
    pub(crate) fn end_ms(&self) -> i64 {
        #[allow(clippy::cast_possible_truncation)] // It saturates.
        let end = (self.position() / SAMPLES_PER_MS).ceil() as i64;
        end
    }

    /// Position of the next input sample in the sound, in samples at 48 kHz.
    fn position(&self) -> f64 {
        let len = self.samples.len() / self.channel_count();
        self.next_packet as f64 * PACKET_LEN as f64 + len as f64 + self.resampler.delay()
    }

    fn channel_count(&self) -> usize {
        usize::from(self.config.format.channels())
    }

    /// Adds samples whose first one is at `time`, in milliseconds since the start of the recording.
    ///
    /// `on_packets` can take the packets several times meanwhile, so that they do not use too much memory.
    pub(crate) fn push(&mut self, samples: &[u8], time: i64, mut on_packets: impl FnMut(&mut Self)) {
        let format = self.config.format;
        let len = samples.len() / format.frame_len();
        let ratio = self.resampler.ratio();
        let difference = time as f64 * SAMPLES_PER_MS - self.position();

        if self.is_continuous {
            let seconds = len as f64 / f64::from(format.rate());
            self.difference += (difference - self.difference) * (1.0 - (-seconds).exp());
            self.is_continuous = difference.abs() <= MAX_DIFFERENCE && self.difference.abs() <= MAX_AVERAGE_DIFFERENCE;
        }
        let mut dropped = 0;
        if !self.is_continuous {
            if difference > 0.0 {
                self.add_silence(difference);
            } else {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // It saturates.
                let overlap = (-difference * ratio).round() as usize;
                if overlap >= len {
                    return;
                }
                dropped = overlap;
            }
            self.is_continuous = true;
            self.difference = 0.0;
        }

        let excess = self.difference - self.difference.clamp(-IGNORED_DIFFERENCE, IGNORED_DIFFERENCE);
        let stretch = (excess / CORRECTION_TIME).clamp(-MAX_STRETCH, MAX_STRETCH);
        self.resampler.set_stretch(stretch);

        for block in samples[dropped * format.frame_len()..].chunks(BLOCK_LEN * format.frame_len()) {
            self.input.clear();
            format.read(block, &mut self.input);
            self.resampler.process(&self.input, &mut self.samples);
            self.encode_samples();
            on_packets(self);
        }
    }

    /// Fills the sound with silence up to `time`, in milliseconds since the start of the recording, if it is not there
    /// yet. The samples that come later for the same time are lost.
    pub(crate) fn fill_until(&mut self, time: i64) {
        let missing = time as f64 * SAMPLES_PER_MS - self.position();
        if missing >= PACKET_LEN as f64 {
            self.add_silence(missing);
            self.is_continuous = false;
        }
    }

    /// Completes the last packet. If the sound ends before `end`, in milliseconds, silence follows.
    pub(crate) fn finish(&mut self, end: i64) {
        let missing = end as f64 * SAMPLES_PER_MS - self.position();
        if missing > 0.0 {
            self.add_silence(missing);
        }
        let start = self.next_packet as f64 * PACKET_LEN as f64;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // It is short.
        let len = (self.position() - start).round() as usize;
        // The last samples only leave the filter and the encoder after others.
        let memory = self.resampler.memory() * self.channel_count();
        self.resampler.process(&vec![0.0; memory], &mut self.samples);
        let len = len + self.encoder.lookahead();
        let packet_count = len / PACKET_LEN + usize::from(len % PACKET_LEN != 0);
        let padding = packet_count * PACKET_LEN - len;
        self.samples
            .resize(packet_count * PACKET_LEN * self.channel_count(), 0.0);
        self.encode_samples();
        if let Some(packet) = self.packets.back_mut() {
            let padding_ns = i64::try_from(padding).unwrap_or(0) * 1_000_000_000 / i64::from(OUTPUT_RATE);
            packet.discard_padding_ns = Some(padding_ns).filter(|padding| *padding != 0);
        }
    }

    /// Adds silence after the last input sample. `len` is in samples at 48 kHz.
    fn add_silence(&mut self, len: f64) {
        let end = self.position() + len;
        self.resampler.set_stretch(0.0);
        if len > MAX_ENCODED_SILENCE {
            // The filter and the encoder must first finish the sound. This is less than a quarter of a second.
            let memory = self.resampler.memory() * self.channel_count();
            self.resampler.process(&vec![0.0; memory], &mut self.samples);
            let packet = PACKET_LEN * self.channel_count();
            let whole_packets = self.samples.len() / packet + 1;
            self.samples.resize((whole_packets + 4) * packet, 0.0);
            self.encode_samples();

            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // It saturates.
            let count = ((end - self.position()) / PACKET_LEN as f64) as u64;
            if len > MAX_SILENCE {
                self.next_packet = self.next_packet.saturating_add(count);
            } else {
                self.add_silent_packets(count);
            }
            // Its state is the one of the decoder after silence.
            self.encoder = new_encoder(self.config);
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // At most a second.
        let len = ((end - self.position()) * self.resampler.ratio()).round() as usize;
        self.input.clear();
        self.input.resize(len * self.channel_count(), 0.0);
        self.resampler.process(&self.input, &mut self.samples);
        self.encode_samples();
    }

    /// Adds packets of silence that are always the same. They are 100 times faster than those of the encoder.
    fn add_silent_packets(&mut self, count: u64) {
        /// Packets of 20 ms in the longest packet of Opus.
        const GROUP: u8 = 6;

        if self.config.has_constant_size {
            // The encoder has just finished the sound.
            let size = self.packets.back().map_or(0, |packet| packet.data.len());
            for _ in 0..count {
                self.add_packet(pad(silent_packet(self.config.format, 1), size), 1);
            }
            return;
        }
        let group = u64::from(GROUP);
        for _ in 0..count / group {
            self.add_packet(silent_packet(self.config.format, GROUP), group);
        }
        for _ in 0..count % group {
            self.add_packet(silent_packet(self.config.format, 1), 1);
        }
    }

    /// Encodes the whole packets.
    fn encode_samples(&mut self) {
        let mut samples = core::mem::take(&mut self.samples);
        let len = PACKET_LEN * self.channel_count();
        let mut packet = [0; MAX_PACKET_BYTES];
        for input in samples.chunks_exact(len) {
            let data = match self.encoder.encode(input, &mut packet) {
                Ok(len) => packet[..len].to_vec(),
                // This would be a bug. The next packets must still have the right time.
                Err(_) => silent_packet(self.config.format, 1),
            };
            self.add_packet(data, 1);
        }
        samples.drain(..samples.len() - samples.len() % len);
        self.samples = samples;
    }

    /// Adds a packet that lasts for `count` times 20 ms.
    fn add_packet(&mut self, data: Vec<u8>, count: u64) {
        self.packets.push_back(SoundPacket {
            data,
            timestamp_ns: self.next_packet.saturating_mul(PACKET_NS),
            discard_padding_ns: None,
        });
        self.next_packet = self.next_packet.saturating_add(count);
    }
}

fn channels(format: AudioFormat) -> Channels {
    if format.channels() == 1 {
        Channels::Mono
    } else {
        Channels::Stereo
    }
}

fn new_encoder(config: AudioConfig) -> Encoder {
    let bit_rate = match config.bit_rate {
        0 => 32_000 * u32::from(config.format.channels()),
        bit_rate => bit_rate,
    };
    let mut encoder = Encoder::new(SampleRate::Hz48000, channels(config.format), Application::Audio);
    let mut settings = encoder.settings().clone();
    settings.bitrate = Bitrate::BitsPerSecond(bit_rate);
    if config.has_constant_size {
        settings.rate_control = RateControl::Constant;
    }
    encoder.set_settings(settings);
    encoder
}

/// Makes a packet of `count` frames of silence, of 20 ms each, for the whole bandwidth.
fn silent_packet(format: AudioFormat, count: u8) -> Vec<u8> {
    /// A frame that only has the flag of silence.
    const FRAME: [u8; 2] = [0xFF, 0xFE];
    /// CELT, 20 ms.
    const CONFIGURATION: u8 = 31 << 3;
    /// Any number of frames, all of the same size.
    const SEVERAL_FRAMES: u8 = 3;

    let mut packet = vec![CONFIGURATION | (format.channels() - 1) << 2];
    if count > 1 {
        packet[0] |= SEVERAL_FRAMES;
        packet.push(count);
    }
    for _ in 0..count {
        packet.extend(FRAME);
    }
    packet
}

/// Makes a packet of one frame longer, without changing its sound.
fn pad(packet: Vec<u8>, size: usize) -> Vec<u8> {
    /// Any number of frames, and padding after them.
    const SEVERAL_FRAMES: u8 = 3;
    const HAS_PADDING: u8 = 1 << 6;
    /// In the length of the padding, this byte is for 254 bytes, and another byte follows.
    const MORE: usize = 255;

    let Some((configuration, frame)) = packet.split_first() else {
        return packet;
    };
    // Two bytes come before the length.
    let Some(rest) = size.checked_sub(frame.len() + 3) else {
        return packet;
    };
    let mut padded = vec![configuration | SEVERAL_FRAMES, HAS_PADDING | 1];
    padded.resize(padded.len() + rest / MORE, u8::MAX);
    #[allow(clippy::cast_possible_truncation)] // It is less than 255.
    padded.push((rest % MORE) as u8);
    padded.extend(frame);
    padded.resize(size, 0);
    padded
}

#[cfg(test)]
mod tests;
