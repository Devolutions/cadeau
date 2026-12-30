//! The packets of the encoder for the sounds of `tests/data`.

use std::fmt::Write;
use std::path::Path;

use md5::{Digest, Md5};
use xmf_opus::{
    packet_len, Application, Bandwidth, Bitrate, Channels, Decoder, EncodeError, Encoder, EncoderSettings,
    ErrorCorrection, RateControl, SampleRate, Signal, MAX_PACKET_BYTES,
};

use crate::media::{read_packets, MAX_PACKET_LEN};
use crate::reference::Reference;

struct Case {
    sound: &'static str,
    rate: SampleRate,
    channels: Channels,
    application: Application,
    /// The duration of the packets, in units of 2.5 ms.
    parts: usize,
    settings: EncoderSettings,
}

fn cases() -> Vec<Case> {
    use Application::{Audio, LowDelay, Voice};
    use Channels::{Mono, Stereo};
    use SampleRate::{Hz12000, Hz16000, Hz24000, Hz48000, Hz8000};

    let base = EncoderSettings::default;
    let at = |rate| EncoderSettings {
        bitrate: Bitrate::BitsPerSecond(rate),
        ..base()
    };
    let case = |sound, rate, channels, application, parts, settings| Case {
        sound,
        rate,
        channels,
        application,
        parts,
        settings,
    };
    let constant = RateControl::Constant;
    let variable = RateControl::Variable;
    vec![
        case("music", Hz48000, Stereo, Audio, 8, base()),
        case("music", Hz48000, Stereo, Audio, 8, at(48_000)),
        case(
            "music",
            Hz48000,
            Mono,
            Audio,
            4,
            EncoderSettings {
                complexity: 10,
                rate_control: variable,
                ..at(64_000)
            },
        ),
        case(
            "music",
            Hz48000,
            Stereo,
            LowDelay,
            1,
            EncoderSettings {
                rate_control: constant,
                ..at(128_000)
            },
        ),
        case(
            "music",
            Hz24000,
            Stereo,
            LowDelay,
            2,
            EncoderSettings {
                complexity: 3,
                independent: true,
                no_phase_inversion: true,
                ..at(96_000)
            },
        ),
        case(
            "music",
            Hz48000,
            Stereo,
            Audio,
            48,
            EncoderSettings {
                complexity: 0,
                bitrate: Bitrate::Max,
                ..base()
            },
        ),
        case("voice", Hz48000, Mono, Voice, 8, at(32_000)),
        case(
            "voice",
            Hz16000,
            Mono,
            Voice,
            8,
            EncoderSettings {
                error_correction: ErrorCorrection::On,
                loss_percent: 10,
                ..at(24_000)
            },
        ),
        case(
            "voice",
            Hz8000,
            Mono,
            Voice,
            24,
            EncoderSettings {
                complexity: 10,
                rate_control: constant,
                ..at(8_000)
            },
        ),
        case(
            "voice",
            Hz12000,
            Mono,
            Audio,
            4,
            EncoderSettings {
                complexity: 1,
                ..at(16_000)
            },
        ),
        case(
            "voice",
            Hz48000,
            Mono,
            Voice,
            32,
            EncoderSettings {
                bandwidth: Some(Bandwidth::SuperWide),
                signal: Signal::Voice,
                rate_control: constant,
                ..at(28_000)
            },
        ),
        case("voice-stereo", Hz48000, Stereo, Voice, 8, at(40_000)),
        case(
            "voice-stereo",
            Hz24000,
            Stereo,
            Audio,
            16,
            EncoderSettings {
                dtx: true,
                max_bandwidth: Bandwidth::Wide,
                ..at(20_000)
            },
        ),
        case("changes", Hz48000, Stereo, Audio, 8, at(36_000)),
        case(
            "changes",
            Hz48000,
            Stereo,
            Voice,
            8,
            EncoderSettings {
                complexity: 5,
                dtx: true,
                rate_control: variable,
                ..at(30_000)
            },
        ),
    ]
}

/// The sound of a test stream, as it is in the packets.
fn sound(case: &Case) -> Vec<i16> {
    let mut decoder = Decoder::new(case.rate, case.channels);
    let mut out = vec![0; MAX_PACKET_LEN * case.channels.count()];
    read_packets(&Path::new("tests/data").join(case.sound).with_extension("bit"))
        .iter()
        .flat_map(|packet| {
            let len = decoder.decode(&packet.data, &mut out).expect("valid packet");
            out[..len * case.channels.count()].to_vec()
        })
        .collect()
}

/// `encode` gives a packet for some samples.
fn checksum(case: &Case, mut encode: impl FnMut(&[i16]) -> Vec<u8>) -> String {
    let mut hash = Md5::new();
    let len = case.rate.hertz() / 400 * case.parts * case.channels.count();
    for samples in sound(case).chunks_exact(len) {
        let packet = encode(samples);
        hash.update((packet.len() as u32).to_le_bytes());
        hash.update(packet);
    }
    format!("{:x}", hash.finalize())
}

fn checksums(mut checksum: impl FnMut(&Case) -> String) -> String {
    let mut out = String::new();
    for (i, case) in cases().iter().enumerate() {
        writeln!(out, "{} {i} {}", checksum(case), case.sound).expect("a string");
    }
    out
}

/// Each packet also goes to a decoder, which must have the same state at the end.
#[test]
fn same_packets_as_libopus() {
    let ours = checksums(|case| {
        let mut encoder = Encoder::new(case.rate, case.channels, case.application);
        encoder.set_settings(case.settings.clone());
        let mut decoder = Decoder::new(case.rate, case.channels);
        let mut out = vec![0i16; MAX_PACKET_LEN * case.channels.count()];
        checksum(case, |samples| {
            let mut packet = vec![0; MAX_PACKET_BYTES];
            let len = encoder.encode(samples, &mut packet).expect("a packet");
            packet.truncate(len);
            let decoded = decoder.decode(&packet, &mut out).expect("valid packet");
            assert_eq!(decoded * case.channels.count(), samples.len());
            if len > 2 {
                assert_eq!(decoder.final_range(), encoder.final_range());
            }
            packet
        })
    });
    let expected = std::fs::read_to_string("tests/data/encoder.md5").expect("readable file");
    assert_eq!(ours.lines().collect::<Vec<_>>(), expected.lines().collect::<Vec<_>>());
}

/// Shows the content of `encoder.md5`.
#[test]
#[ignore = "needs libopus"]
fn checksums_of_libopus() {
    let reference = Reference::open();
    let theirs = checksums(|case| {
        let mut encoder = reference.encoder(case.rate, case.channels, case.application);
        encoder.set_settings(&case.settings);
        checksum(case, |samples| {
            let mut packet = vec![0; MAX_PACKET_BYTES];
            let len = encoder.encode(samples, &mut packet).expect("a packet");
            packet.truncate(len);
            packet
        })
    });
    println!("{theirs}");
    let expected = std::fs::read_to_string("tests/data/encoder.md5").expect("readable file");
    assert_eq!(theirs.lines().collect::<Vec<_>>(), expected.lines().collect::<Vec<_>>());
}

#[test]
fn wrong_calls() {
    let mut encoder = Encoder::new(SampleRate::Hz48000, Channels::Stereo, Application::Audio);
    let mut packet = [0; MAX_PACKET_BYTES];
    for len in [0, 1, 239, 241, 2 * 360, 2 * 1440, 2 * 5880] {
        assert_eq!(
            encoder.encode(&vec![0.0f32; len], &mut packet),
            Err(EncodeError::InvalidDuration)
        );
    }
    assert_eq!(encoder.encode(&[0i16; 1920], &mut []), Err(EncodeError::BufferTooSmall));
    // Too short for any sound, but the decoder replaces it.
    assert_eq!(encoder.encode(&[0i16; 1920], &mut packet[..1]), Ok(1));
    assert_eq!(packet_len(&packet[..1]), Ok(960));
}

#[test]
fn settings_become_valid() {
    let mut encoder = Encoder::new(SampleRate::Hz48000, Channels::Mono, Application::Audio);
    encoder.set_settings(EncoderSettings {
        bitrate: Bitrate::BitsPerSecond(u32::MAX),
        complexity: 200,
        loss_percent: 200,
        depth: 0,
        ..EncoderSettings::default()
    });
    let settings = encoder.settings();
    assert_eq!(settings.bitrate, Bitrate::BitsPerSecond(750_000));
    assert_eq!(
        (settings.complexity, settings.loss_percent, settings.depth),
        (10, 100, 8)
    );
}

/// The sound comes back after the delay of the codec.
#[test]
fn delay() {
    for application in [Application::Voice, Application::Audio, Application::LowDelay] {
        let mut encoder = Encoder::new(SampleRate::Hz48000, Channels::Mono, application);
        encoder.set_settings(EncoderSettings {
            bitrate: Bitrate::BitsPerSecond(256_000),
            ..EncoderSettings::default()
        });
        let mut decoder = Decoder::new(SampleRate::Hz48000, Channels::Mono);
        let mut samples = vec![0.0f32; 9600];
        samples[5000] = 0.9;
        let mut decoded = Vec::new();
        for samples in samples.chunks_exact(960) {
            let mut packet = [0; MAX_PACKET_BYTES];
            let len = encoder.encode(samples, &mut packet).expect("a packet");
            let mut out = [0.0f32; 960];
            decoder.decode(&packet[..len], &mut out).expect("valid packet");
            decoded.extend(out);
        }
        let loudest = (0..decoded.len())
            .max_by(|&a, &b| decoded[a].abs().total_cmp(&decoded[b].abs()))
            .expect("samples");
        assert_eq!(loudest, 5000 + encoder.lookahead());
    }
}

/// Silence needs one byte for each packet.
#[test]
fn silence_can_be_left_out() {
    let mut encoder = Encoder::new(SampleRate::Hz16000, Channels::Mono, Application::Voice);
    encoder.set_settings(EncoderSettings {
        dtx: true,
        ..EncoderSettings::default()
    });
    let mut packet = [0; MAX_PACKET_BYTES];
    let sizes: Vec<_> = (0..100)
        .map(|_| encoder.encode(&[0i16; 320], &mut packet).expect("a packet"))
        .collect();
    assert!(sizes[..10].iter().all(|&len| len > 1));
    // One packet from time to time
    assert!(sizes.iter().filter(|&&len| len == 1).count() > 80);
}
