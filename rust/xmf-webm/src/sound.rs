//! How long the packets of the sounds last that only Matroska files have.

use xmf_bitstream::{aac, ac3, alac, dts, flac, mlp, mpeg_audio, Sound};

use crate::header::{CodecId, Track, TrackSettings};

const NS_PER_SECOND: u64 = 1_000_000_000;

/// What tells the duration of a packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SoundFormat {
    /// All the packets have the same.
    Fixed(Sound),
    /// Each tone has the same number of bytes.
    Bytes {
        sample_rate: u32,
        tone_len: u32,
    },
    MpegAudio,
    Ac3,
    Dts,
    Flac(flac::StreamInfo),
    Alac(alac::Config),
    WavPack {
        sample_rate: u32,
    },
}

impl SoundFormat {
    /// Returns the format of a track, or `None` if its packets do not tell their duration, or if this crate does not know it.
    pub(crate) fn new(track: &Track) -> Option<Self> {
        let (TrackSettings::Audio(settings), CodecId::Other(codec_id)) = (&track.settings, &track.codec_id) else {
            return None;
        };
        let private_data = track.codec_private.as_deref().unwrap_or_default();
        // The conversion never fails, and a wrong number gives 0.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let sample_rate = settings.sampling_frequency.round() as u32;
        let fixed = |samples| (sample_rate > 0).then_some(Self::Fixed(Sound { sample_rate, samples }));
        match codec_id.as_slice() {
            b"A_AAC" => match aac::Config::parse(private_data) {
                Some(config) => Some(Self::Fixed(config.sound())),
                None => fixed(1_024),
            },
            // Older files have the settings in the name.
            id if id.starts_with(b"A_AAC/") => fixed(1_024),
            b"A_MPEG/L1" | b"A_MPEG/L2" | b"A_MPEG/L3" => Some(Self::MpegAudio),
            b"A_EAC3" => Some(Self::Ac3),
            id if id.starts_with(b"A_AC3") => Some(Self::Ac3),
            id if id.starts_with(b"A_DTS") => Some(Self::Dts),
            b"A_TRUEHD" | b"A_MLP" => mlp::sound(sample_rate).map(Self::Fixed),
            b"A_FLAC" => flac::StreamInfo::parse(private_data).map(Self::Flac),
            b"A_ALAC" => alac::Config::parse(private_data).map(Self::Alac),
            b"A_PCM/INT/LIT" | b"A_PCM/INT/BIG" | b"A_PCM/FLOAT/IEEE" => {
                let sample_len = settings.bit_depth.unwrap_or(16).div_ceil(8);
                Self::bytes(sample_rate, sample_len.saturating_mul(settings.channels))
            }
            b"A_MS/ACM" => Self::from_windows(private_data),
            b"A_WAVPACK4" => (sample_rate > 0).then_some(Self::WavPack { sample_rate }),
            // `A_TTA1` is not here: its last packet is shorter than the others, and does not tell it.
            _ => None,
        }
    }

    fn bytes(sample_rate: u32, tone_len: u32) -> Option<Self> {
        (sample_rate > 0 && tone_len > 0).then_some(Self::Bytes { sample_rate, tone_len })
    }

    /// Reads the settings that Windows uses for sound (`WAVEFORMATEX`).
    fn from_windows(format: &[u8]) -> Option<Self> {
        const PCM: u16 = 1;
        const FLOAT: u16 = 3;
        const A_LAW: u16 = 6;
        const MU_LAW: u16 = 7;
        const MPEG: u16 = 0x50;
        const MP3: u16 = 0x55;
        const AC3: u16 = 0x2000;
        const DTS: u16 = 0x2001;

        let &[c0, c1, _, _, r0, r1, r2, r3, _, _, _, _, a0, a1, ..] = format else {
            return None;
        };
        match u16::from_le_bytes([c0, c1]) {
            PCM | FLOAT | A_LAW | MU_LAW => {
                let tone_len = u16::from_le_bytes([a0, a1]);
                Self::bytes(u32::from_le_bytes([r0, r1, r2, r3]), tone_len.into())
            }
            MPEG | MP3 => Some(Self::MpegAudio),
            AC3 => Some(Self::Ac3),
            DTS => Some(Self::Dts),
            _ => None,
        }
    }

    /// Returns the duration of a packet, or `None` if it is not valid.
    pub(crate) fn duration_ns(&self, packet: &[u8]) -> Option<u64> {
        let sound = match self {
            Self::Fixed(sound) => Some(*sound),
            Self::Bytes { sample_rate, tone_len } => {
                let tones = packet.len() as u64 / u64::from(*tone_len);
                return tones.checked_mul(NS_PER_SECOND).map(|ns| ns / u64::from(*sample_rate));
            }
            Self::MpegAudio => mpeg_audio::Header::parse(packet).map(|header| header.sound),
            Self::Ac3 => ac3::sound(packet),
            Self::Dts => dts::sound(packet),
            Self::Flac(info) => info.sound(packet),
            Self::Alac(config) => Some(config.sound(packet)),
            Self::WavPack { sample_rate } => match packet {
                &[a, b, c, d, ..] => Some(Sound {
                    sample_rate: *sample_rate,
                    samples: u32::from_le_bytes([a, b, c, d]),
                }),
                _ => None,
            },
        };
        sound.map(|sound| sound.duration_ns())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(codec_id: &[u8], bit_depth: u32, private_data: &[u8]) -> Track {
        let mut track = Track::audio(CodecId::Other(codec_id.to_vec()), 48_000.0, 2);
        track.codec_private = Some(private_data.to_vec());
        if let TrackSettings::Audio(settings) = &mut track.settings {
            settings.bit_depth = Some(bit_depth);
        }
        track
    }

    fn duration_us(codec_id: &[u8], bit_depth: u32, private_data: &[u8], packet: &[u8]) -> Option<u64> {
        let format = SoundFormat::new(&track(codec_id, bit_depth, private_data))?;
        format.duration_ns(packet).map(|duration| duration / 1_000)
    }

    #[test]
    fn packets_have_a_duration() {
        let duration = |codec_id: &[u8], private_data: &[u8]| duration_us(codec_id, 16, private_data, &[0; 1_920]);
        assert_eq!(duration(b"A_AAC", &[0x12, 0x10]), Some(23_219));
        assert_eq!(duration(b"A_AAC", &[]), Some(21_333));
        assert_eq!(duration(b"A_AAC/MPEG4/LC", &[]), Some(21_333));
        assert_eq!(duration(b"A_TRUEHD", &[]), Some(833));
        assert_eq!(duration(b"A_PCM/INT/LIT", &[]), Some(10_000));
        assert_eq!(duration(b"A_MPEG/L3", &[]), None);
        assert_eq!(duration(b"A_FLAC", &[]), None);
        assert_eq!(duration(b"A_UNKNOWN", &[]), None);
        assert_eq!(duration_us(b"A_PCM/INT/BIG", 24, &[], &[0; 2_880]), Some(10_000));
        assert_eq!(
            duration_us(b"A_WAVPACK4", 16, &[], &[0xE0, 0x01, 0, 0, 1]),
            Some(10_000)
        );
        assert_eq!(
            duration_us(b"A_MPEG/L3", 16, &[], &[0xFF, 0xFB, 0x94, 0x64]),
            Some(24_000)
        );
    }

    #[test]
    fn formats_of_windows_are_read() {
        // A-law, one channel, 8 kHz.
        let mut format = [6, 0, 1, 0, 0x40, 0x1F, 0, 0, 0x40, 0x1F, 0, 0, 1, 0, 8, 0, 0, 0];
        assert_eq!(duration_us(b"A_MS/ACM", 8, &format, &[0; 160]), Some(20_000));
        assert_eq!(duration_us(b"A_MS/ACM", 8, &format[..13], &[0; 160]), None);
        format[12] = 0;
        assert_eq!(duration_us(b"A_MS/ACM", 8, &format, &[0; 160]), None);
        format[0] = 2;
        assert_eq!(duration_us(b"A_MS/ACM", 8, &format, &[0; 160]), None);
    }

    #[test]
    fn wrong_settings_have_no_duration() {
        let mut wrong = track(b"A_PCM/INT/LIT", 16, &[]);
        for frequency in [0.0, -1.0, f32::NAN] {
            if let TrackSettings::Audio(settings) = &mut wrong.settings {
                settings.sampling_frequency = frequency;
            }
            assert_eq!(SoundFormat::new(&wrong), None);
        }
        assert_eq!(SoundFormat::new(&Track::audio(CodecId::Opus, 48_000.0, 2)), None);
    }
}
