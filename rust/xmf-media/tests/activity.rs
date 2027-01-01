//! Finds what changes in recordings.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::cast_possible_truncation)]

#[allow(dead_code)] // Only a part of it is needed here.
mod recordings;

use std::io::Cursor;

use xmf_media::{ActivityDetector, Silence, VideoCodec};
use xmf_opus::{Application, Channels, Encoder, SampleRate, MAX_PACKET_BYTES};
use xmf_webm::{CodecId, Dimensions, Frame, Muxer, Reader, SegmentHeader, Track};

/// Samples of a packet of 20 ms.
const PACKET_LEN: usize = 960;

/// Encodes a second of a tone of 440 Hz.
fn tone(encoder: &mut Encoder, amplitude: f64) -> Vec<Vec<u8>> {
    let samples: Vec<i16> = (0..48_000)
        .map(|index| (f64::from(index) * 440.0 * std::f64::consts::TAU / 48_000.0).sin() * amplitude)
        .map(|sample| sample as i16)
        .collect();
    let packets = samples.chunks_exact(PACKET_LEN).map(|samples| {
        let mut packet = vec![0; MAX_PACKET_BYTES];
        let len = encoder.encode(samples, &mut packet).unwrap();
        packet.truncate(len);
        packet
    });
    packets.collect()
}

/// Returns what is active in a file with a single track.
fn activity(track: Track, packets: &[Vec<u8>], silence: Silence) -> Vec<bool> {
    let mut header = SegmentHeader::new("test");
    let number = header.add_track(track).unwrap();
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for (index, data) in packets.iter().enumerate() {
        let frame = Frame {
            track: number,
            timestamp_ns: index as u64 * 20_000_000,
            is_keyframe: true,
            discard_padding_ns: None,
            data,
        };
        muxer.write_frame(frame).unwrap();
    }
    detect(muxer.finalize().unwrap().into_inner(), silence)
}

fn detect(file: Vec<u8>, silence: Silence) -> Vec<bool> {
    let mut reader = Reader::new(Cursor::new(file)).unwrap();
    let track = reader.header().tracks[0].clone();
    let mut detector = ActivityDetector::new(silence);
    let mut active = Vec::new();
    while let Some(packet) = reader.next_frame().unwrap() {
        active.push(detector.is_active(&track, &packet));
    }
    active
}

#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn sounds_can_be_heard() {
    let mut encoder = Encoder::new(SampleRate::Hz48000, Channels::Mono, Application::Audio);
    // A second of silence, of a sound of about -66 dBFS, and of a loud one.
    let packets: Vec<_> = [0.0, 16.0, 8000.0]
        .into_iter()
        .flat_map(|amplitude| tone(&mut encoder, amplitude))
        .collect();
    let track = || Track::audio(CodecId::Opus, 48_000.0, 1);
    for (silence, expected) in [
        (Silence::Digital, [false, true, true]),
        (Silence::Quiet, [false, false, true]),
    ] {
        let active = activity(track(), &packets, silence);
        for (second, expected) in active.chunks(50).zip(expected) {
            // The first packets still have some of the sound before.
            assert!(
                second[5..].iter().all(|active| *active == expected),
                "{silence:?} {second:?}"
            );
        }
    }
    assert_eq!(
        activity(track(), &[vec![0xFF]], Silence::Quiet),
        [true],
        "it is damaged"
    );
}

#[test]
fn pictures_change() {
    // Each picture has another level.
    let packets = recordings::encode(VideoCodec::Vp8);
    let active = detect(recordings::recording(VideoCodec::Vp8), Silence::Digital);
    assert_eq!(active, vec![true; packets.len()]);

    // The same key frame, again and again.
    let still = vec![packets[0].data.clone(); 5];
    let size = Dimensions::new(recordings::WIDTH, recordings::HEIGHT);
    let active = activity(Track::video(CodecId::Vp8, size), &still, Silence::Digital);
    assert_eq!(active, [true, false, false, false, false]);

    let other = Track::video(CodecId::Other("V_OTHER".into()), size);
    assert_eq!(activity(other, &still, Silence::Digital), [true; 5]);
}
