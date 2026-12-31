use std::collections::BTreeMap;

use xmf_opus::{Channels, Decoder, SampleRate, StreamHeader};
use xmf_webm::{CodecId, Packet, Track};

use crate::{ChangeDetector, VideoCodec};

/// Samples of each channel in the longest packet, 120 ms at 48 kHz.
const MAX_PACKET_LEN: usize = 5760;

/// Which sound counts as silence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Silence {
    /// Only digital silence, which is what the recorder writes when it gets no sound.
    #[default]
    Digital,
    /// Also sound below -60 dBFS, for microphones with little noise.
    Quiet,
}

impl Silence {
    /// Returns the largest sample that is silent.
    fn max_sample(self) -> u16 {
        match self {
            // After some sounds, a decoder never gives exactly 0 again.
            Self::Digital => 1,
            // -60 dB of the largest sample.
            Self::Quiet => 32,
        }
    }
}

/// Finds the packets of a WebM file that change the picture, or that can be heard.
///
/// It is for [`shorten_file`](xmf_webm::shorten_file).
#[derive(Debug)]
pub struct ActivityDetector {
    silence: Silence,
    /// For each number of track.
    pictures: BTreeMap<u8, ChangeDetector>,
    sounds: BTreeMap<u8, SoundMeter>,
}

impl ActivityDetector {
    /// Creates a detector for one file.
    #[must_use]
    pub fn new(silence: Silence) -> Self {
        Self {
            silence,
            pictures: BTreeMap::new(),
            sounds: BTreeMap::new(),
        }
    }

    /// Decodes the next packet of a track, and tells whether it changes the picture or can be heard.
    ///
    /// What cannot be decoded is active: other codecs, damaged packets, and pictures with transparency.
    pub fn is_active(&mut self, track: &Track, packet: &Packet<'_>) -> bool {
        let number = packet.frame.track.get();
        if track.codec_id == CodecId::Opus {
            let meter = self.sounds.entry(number).or_insert_with(|| SoundMeter::new(track));
            let peak = meter.peak(packet.frame.data);
            return peak.map_or(true, |peak| peak > self.silence.max_sample());
        }
        // The additions can be the transparency, which is not decoded.
        let Some(codec) = VideoCodec::from_webm(&track.codec_id).filter(|_| packet.additions.is_empty()) else {
            return true;
        };
        let detector = self.pictures.entry(number);
        let detector = detector.or_insert_with(|| ChangeDetector::new(codec));
        detector.is_changed(packet.frame.data)
    }
}

#[derive(Debug)]
struct SoundMeter {
    decoder: Decoder,
    channels: usize,
    samples: Vec<i16>,
}

impl SoundMeter {
    fn new(track: &Track) -> Self {
        let header = track.codec_private.as_deref().and_then(StreamHeader::parse);
        let channels = header.map_or(Channels::Stereo, |header| header.channels);
        let mut decoder = Decoder::new(SampleRate::Hz48000, channels);
        decoder.set_gain(header.map_or(0, |header| header.gain));
        Self {
            decoder,
            channels: channels.count(),
            samples: vec![0; MAX_PACKET_LEN * channels.count()],
        }
    }

    /// Returns the largest sample of a packet, or `None` if it cannot be decoded.
    fn peak(&mut self, packet: &[u8]) -> Option<u16> {
        let len = self.decoder.decode(packet, &mut self.samples).ok()?;
        let samples = self.samples.get(..len * self.channels)?;
        Some(samples.iter().map(|sample| sample.unsigned_abs()).max().unwrap_or(0))
    }
}
