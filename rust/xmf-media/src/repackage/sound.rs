//! How long the packets of each codec last, which Matroska files only tell to the millisecond.

use xmf_bitstream::{aac, ac3, alac, dts, flac, mlp, mpeg_audio, Sound};
use xmf_mp4::file::CodecName;

/// Tells when the packets of a sound are played, in samples.
///
/// The times of the file are rounded, so the samples are counted as long as they agree with the times.
#[derive(Debug)]
pub(super) struct SoundClock {
    length: Length,
    rate: u32,
    /// How far the times of the file can be from the right ones, in samples.
    tolerance: i64,
    /// Time of the last packet in the file, and when its samples end.
    last: Option<(i64, i64)>,
}

/// What tells how long a packet lasts.
#[derive(Debug)]
enum Length {
    /// All the packets last as long.
    Fixed(u32),
    /// Each packet tells it.
    Packet(fn(&[u8]) -> Option<u32>),
    Alac(alac::Config),
    Flac(flac::StreamInfo),
    /// This is the size of a sample in all the channels.
    Bytes(u32),
    Unknown,
}

impl SoundClock {
    /// `precision_ns` is the unit of the times of the file.
    pub(super) fn new(codec: CodecName, config: Option<&[u8]>, channels: u32, rate: u32, precision_ns: u64) -> Self {
        let config = config.unwrap_or_default();
        let bytes = |bits: u32| channels.checked_mul(bits / 8).filter(|len| *len > 0);
        let length = match codec {
            CodecName::Aac => Some(Length::Fixed(
                aac::Config::parse(config).map_or(1024, |config| config.samples),
            )),
            CodecName::TrueHd => mlp::sound(rate).map(|sound| Length::Fixed(sound.samples)),
            CodecName::Alac => alac::Config::parse(config).map(Length::Alac),
            CodecName::Flac => flac::StreamInfo::parse(config).map(Length::Flac),
            CodecName::Pcm(format) => bytes(format.bits).map(Length::Bytes),
            CodecName::MuLaw | CodecName::ALaw => bytes(8).map(Length::Bytes),
            CodecName::Opus => Some(Length::Packet(opus_samples)),
            CodecName::Mp3 | CodecName::Mp2 => Some(Length::Packet(|packet| {
                mpeg_audio::Header::parse(packet).map(|header| header.sound.samples)
            })),
            CodecName::Ac3 | CodecName::Eac3 => Some(Length::Packet(|packet| samples_of(ac3::sound(packet)))),
            CodecName::Dts => Some(Length::Packet(|packet| samples_of(dts::sound(packet)))),
            _ => None,
        };
        Self {
            length: length.unwrap_or(Length::Unknown),
            rate,
            tolerance: to_samples(i64::try_from(precision_ns).unwrap_or(i64::MAX), rate).saturating_add(1),
            last: None,
        }
    }

    /// Returns when a packet is played, and how long if it is known. Both are in samples. `time_ns` is its time in the file.
    pub(super) fn next(&mut self, time_ns: i64, packet: &[u8]) -> (i64, Option<u32>) {
        let samples = self.samples(packet);
        let in_file = to_samples(time_ns, self.rate);
        let time = match self.last {
            // The packets of a block all have the time of the first one.
            Some((time, end)) if time == in_file || (in_file - end).abs() <= self.tolerance => end,
            Some((_, end)) if samples.is_none() => in_file.max(end),
            Some((time, _)) => in_file.max(time),
            None => in_file,
        };
        self.last = Some((in_file, time.saturating_add(samples.unwrap_or(0).into())));
        (time, samples)
    }

    fn samples(&self, packet: &[u8]) -> Option<u32> {
        let samples = match &self.length {
            Length::Fixed(samples) => Some(*samples),
            Length::Packet(samples) => samples(packet),
            Length::Alac(config) => Some(config.sound(packet).samples),
            Length::Flac(info) => samples_of(info.sound(packet)),
            Length::Bytes(len) => u32::try_from(packet.len()).ok().map(|packet| packet / len),
            Length::Unknown => None,
        };
        samples.filter(|samples| *samples > 0)
    }
}

fn samples_of(sound: Option<Sound>) -> Option<u32> {
    sound.map(|sound| sound.samples)
}

/// Converts nanoseconds to samples.
pub(super) fn to_samples(time_ns: i64, rate: u32) -> i64 {
    super::rescale(time_ns, 1_000_000_000, rate)
}

const AAC_RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000, 7_350,
];

/// Makes the configuration of AAC for the files that do not have one. Their codec ID tells it, such as `A_AAC/MPEG4/LC/SBR`.
pub(super) fn aac_config(codec_id: &str, rate: u32, channels: u32) -> Option<Vec<u8>> {
    let kind = match codec_id
        .strip_prefix("A_AAC/MPEG4/")
        .or_else(|| codec_id.strip_prefix("A_AAC/MPEG2/"))?
    {
        "MAIN" => 1,
        "LC" | "LC/SBR" => 2,
        "SSR" => 3,
        "LTP" => 4,
        _ => return None,
    };
    let rate = AAC_RATES.iter().position(|known| *known == rate)?;
    let channels = match channels {
        1..=6 => channels,
        8 => 7,
        _ => return None,
    };
    let config = kind << 11 | u32::try_from(rate).ok()? << 7 | channels << 3;
    Some(config.to_be_bytes()[2..].to_vec())
}

/// Makes the configuration of Opus for the files that do not have one. More than two channels need it, for their order.
pub(super) fn opus_config(channels: u32, rate: u32, delay_ns: u64) -> Option<Vec<u8>> {
    let channels = u8::try_from(channels)
        .ok()
        .filter(|channels| matches!(channels, 1 | 2))?;
    let delay = u16::try_from((delay_ns.checked_mul(48)? + 500_000) / 1_000_000).ok()?;
    let mut config = b"OpusHead\x01".to_vec();
    config.push(channels);
    config.extend(delay.to_le_bytes());
    config.extend(rate.to_le_bytes());
    config.extend([0; 3]); // Gain and order of the channels.
    Some(config)
}

fn opus_samples(packet: &[u8]) -> Option<u32> {
    let toc = *packet.first()?;
    let config = u32::from(toc >> 3);
    let frame = match config {
        0..=11 => [480, 960, 1920, 2880][config as usize % 4],
        12..=15 => [480, 960][config as usize % 2],
        _ => 120 << (config % 4),
    };
    let count = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => u32::from(packet.get(1)? & 0x3F),
    };
    Some(frame * count).filter(|samples| *samples <= 5760)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // A panic is how a test fails.
mod tests {
    use super::*;

    #[test]
    fn opus_packets_tell_their_length() {
        assert_eq!(opus_samples(&[0xFC, 0]), Some(960));
        assert_eq!(opus_samples(&[3 << 3]), Some(2880));
        assert_eq!(opus_samples(&[0xFF, 6]), Some(5760));
        assert_eq!(opus_samples(&[0xFF, 7]), None);
    }

    #[test]
    fn aac_without_settings_gets_some() {
        assert_eq!(aac_config("A_AAC/MPEG4/LC", 48_000, 2), Some(vec![0x11, 0x90]));
        assert_eq!(aac_config("A_AAC/MPEG2/LC/SBR", 22_050, 1), Some(vec![0x13, 0x88]));
        assert_eq!(aac_config("A_AAC", 48_000, 2), None);
    }

    #[test]
    fn opus_without_settings_gets_some() {
        let head = b"OpusHead\x01\x02\x38\x01\x80\xbb\0\0\0\0\0";
        assert_eq!(opus_config(2, 48_000, 6_500_000).as_deref(), Some(head.as_slice()));
        assert_eq!(opus_config(6, 48_000, 0), None);
        assert_eq!(opus_config(1, 48_000, u64::MAX), None);
    }

    #[test]
    fn rounded_times_become_exact() {
        const MS: u64 = 1_000_000;

        let mut clock = SoundClock::new(CodecName::Aac, Some(&[0x12, 0x10]), 2, 44_100, MS);
        let file_times = [0, 23, 46, 70, 93, 116];
        for (number, time) in (0..).zip(file_times) {
            assert_eq!(clock.next(time * 1_000_000, &[0]), (number * 1024, Some(1024)));
        }
        // Three packets of a block have the same time, then there is a hole.
        for number in 6..9 {
            assert_eq!(clock.next(139_000_000, &[0]).0, number * 1024);
        }
        assert_eq!(clock.next(400_000_000, &[0]).0, 17_640);
        assert_eq!(clock.next(423_000_000, &[0]).0, 18_664);
    }
}
