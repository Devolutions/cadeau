//! Sound in a WebM file: the header, the delay, the padding, and seeking.

use std::io::Cursor;

use xmf_opus::{Application, Channels, Decoder, Encoder, SampleRate, StreamHeader, MAX_PACKET_BYTES};
use xmf_webm::{CodecId, Frame, Muxer, Reader, SegmentHeader, Track, TrackSettings};

const FRAME: usize = 960;
const FRAME_NS: u64 = 20_000_000;
const NS_PER_SECOND: u64 = 1_000_000_000;

/// Three seconds, and a part of a packet.
const SAMPLES: usize = 3 * 48_000 + 624;

fn to_ns(samples: usize) -> u64 {
    samples as u64 * NS_PER_SECOND / 48_000
}

fn to_samples(ns: u64) -> usize {
    ((ns * 48_000 + NS_PER_SECOND / 2) / NS_PER_SECOND) as usize
}

/// Two notes that change every quarter of a second.
fn sound() -> Vec<f32> {
    let note = |n: usize, frequency: f32| (n as f32 * frequency * std::f32::consts::TAU / 48_000.0).sin();
    (0..SAMPLES)
        .map(|n| {
            let pitch = 300.0 + 70.0 * (n / 12_000 % 5) as f32;
            0.3 * note(n % 12_000, pitch) + 0.2 * note(n % 12_000, 2.5 * pitch)
        })
        .collect()
}

fn write_file(sound: &[f32]) -> Vec<u8> {
    let mut encoder = Encoder::new(SampleRate::Hz48000, Channels::Mono, Application::Audio);
    let opus = StreamHeader::new(SampleRate::Hz48000, Channels::Mono, encoder.lookahead());

    let mut track = Track::audio(CodecId::Opus, 48_000.0, 1);
    track.codec_private = Some(opus.to_bytes().to_vec());
    track.codec_delay_ns = opus.codec_delay_ns();
    track.seek_pre_roll_ns = StreamHeader::SEEK_PRE_ROLL_NS;
    let mut header = SegmentHeader::new("test");
    let track = header.add_track(track).expect("a valid track");
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).expect("a valid header");

    // The last samples only leave the encoder after as many others.
    let len = sound.len() + encoder.lookahead();
    let count = len.div_ceil(FRAME);
    let padding = count * FRAME - len;
    let mut input = sound.to_vec();
    input.resize(count * FRAME, 0.0);

    let mut packet = [0; MAX_PACKET_BYTES];
    let mut timestamp_ns = 0;
    for (index, samples) in input.chunks_exact(FRAME).enumerate() {
        let len = encoder.encode(samples, &mut packet).expect("a packet");
        let is_last = index + 1 == count;
        muxer
            .write_frame(Frame {
                track,
                timestamp_ns,
                is_keyframe: true,
                discard_padding_ns: is_last.then_some(to_ns(padding) as i64),
                data: &packet[..len],
            })
            .expect("a written frame");
        timestamp_ns += FRAME_NS;
    }
    muxer.finalize().expect("a complete file").into_inner()
}

/// Plays a file as RFC 7845 and WebM ask, from a time that starts a packet. Returns the sample of the sound that comes
/// first, and the samples.
fn play(file: &[u8], start_ns: u64) -> (usize, Vec<f32>) {
    let mut reader = Reader::new(Cursor::new(file)).expect("a valid file");
    let track = &reader.header().tracks[0];
    assert!(matches!(track.settings, TrackSettings::Audio(_)));
    let opus = track
        .codec_private
        .as_deref()
        .and_then(StreamHeader::parse)
        .expect("the header of Opus");
    assert_eq!(track.codec_delay_ns, opus.codec_delay_ns());
    let pre_roll_ns = track.seek_pre_roll_ns;

    let mut decoder = Decoder::new(SampleRate::Hz48000, opus.channels);
    let mut output = Vec::new();
    let mut samples = [0.0f32; 5760];
    while let Some(packet) = reader.next_frame().expect("a valid frame") {
        let frame = packet.frame;
        if frame.timestamp_ns + pre_roll_ns < start_ns {
            continue;
        }
        let len = decoder.decode(frame.data, &mut samples).expect("a valid packet");
        if frame.timestamp_ns < start_ns {
            continue;
        }
        let padding = frame.discard_padding_ns.unwrap_or(0).unsigned_abs();
        output.extend_from_slice(&samples[..len - to_samples(padding)]);
    }
    // The first packets have the delay of the encoder.
    let pre_skip = usize::from(opus.pre_skip);
    match to_samples(start_ns).checked_sub(pre_skip) {
        Some(first) => (first, output),
        None => (0, output.split_off(pre_skip)),
    }
}

/// The power of the sound over the one of the difference, in decibels.
fn signal_to_noise(expected: &[f32], actual: &[f32]) -> f32 {
    assert_eq!(expected.len(), actual.len());
    let signal: f32 = expected.iter().map(|x| x * x).sum();
    let noise: f32 = expected.iter().zip(actual).map(|(x, y)| (x - y) * (x - y)).sum();
    10.0 * (signal / noise).log10()
}

#[test]
fn whole_file() {
    let sound = sound();
    let (first, output) = play(&write_file(&sound), 0);
    assert_eq!((first, output.len()), (0, SAMPLES));
    let ratio = signal_to_noise(&sound, &output);
    assert!(ratio > 15.0, "{ratio} dB");
    // One sample of delay must be visible.
    let late = signal_to_noise(&sound[..SAMPLES - 1], &output[1..]);
    assert!(late < ratio - 1.0, "{late} dB, {ratio} dB");
}

#[test]
fn seeking() {
    let sound = sound();
    let file = write_file(&sound);
    let (_, whole) = play(&file, 0);
    for start in [50, 77, 120] {
        let (first, output) = play(&file, start * FRAME_NS);
        assert_eq!(first + output.len(), SAMPLES);
        // The decoder needs a little longer than the pre-roll to have the same state. The sound is good meanwhile.
        let (sound, whole) = (&sound[first..], &whole[first..]);
        let ratio = signal_to_noise(&sound[..4800], &output[..4800]);
        assert!(ratio > 20.0, "{ratio} dB");
        let later = signal_to_noise(&whole[4800..], &output[4800..]);
        assert!(later > 60.0, "{later} dB");
    }
}
