//! Tests of the sounds that only Matroska files have, in complete copies.

use std::io::Cursor;

use xmf_webm::{cut, CodecId, Frame, Muxer, Reader, SegmentHeader, Track};

use crate::ebml::{element, uint, AUDIO, CHANNELS};
use crate::files::{block, cluster, track, Recording as Input, KEYFRAME};

const MS: u64 = 1_000_000;

/// A packet of MP3 at 48 kHz, which lasts 24 ms.
fn mp3(index: u8) -> Vec<u8> {
    vec![0xFF, 0xFB, 0x94, 0x64, index]
}

/// Time in milliseconds, last byte, and sound to drop at the end in milliseconds.
fn read(file: &[u8]) -> (u64, Vec<(u64, u8, i64)>) {
    let mut reader = Reader::new_complete(Cursor::new(file)).expect("the file is valid");
    let mut packets = Vec::new();
    while let Some(packet) = reader.next_frame().expect("the file is valid") {
        let last = *packet.frame.data.last().expect("packets are not empty");
        let padding = packet.frame.discard_padding_ns.unwrap_or(0) / 1_000_000;
        packets.push((packet.frame.timestamp_ns / MS, last, padding));
    }
    (reader.duration_ns().unwrap_or(0) / MS, packets)
}

fn cut_bytes(file: &[u8], start_ms: u64, end_ms: Option<u64>) -> Vec<u8> {
    let mut reader = Reader::new_complete(Cursor::new(file)).expect("the file is valid");
    let output = Cursor::new(Vec::new());
    let (output, _) = cut(&mut reader, start_ms * MS, end_ms.map(|end| end * MS), output).expect("there is sound");
    output.into_inner()
}

#[test]
#[cfg_attr(not(feature = "matroska"), ignore = "needs all of Matroska")]
fn packets_of_a_block_have_their_own_times() {
    let sound = element(AUDIO, &uint(CHANNELS, 1));
    let packets = |first: u8| {
        // Two packets of 5 bytes, then the last one.
        let mut data = vec![2, 5, 5];
        (first..first + 3).for_each(|index| data.extend_from_slice(&mp3(index)));
        data
    };
    let xiph_lacing = 2;
    let laced = |timecode, first| block(1, timecode, KEYFRAME | xiph_lacing, &packets(first));
    let tracks = [track(1, 2, b"A_MPEG/L3", &sound)];
    let file = Input::new(&tracks, vec![cluster(0, &[laced(0, 0), laced(72, 3)])]).encode_as("matroska");

    let expected = vec![(0, 0, 0), (24, 1, 0), (48, 2, 0), (72, 3, 0), (96, 4, 0), (120, 5, 0)];
    assert_eq!(read(&file).1, expected);
    assert_eq!(read(&cut_bytes(&file, 0, None)), (144, expected));
}

#[test]
#[cfg_attr(not(feature = "matroska"), ignore = "needs all of Matroska")]
fn a_cut_has_the_sound_until_its_end() {
    let mut track = Track::audio(CodecId::Other(b"A_MPEG/L3".to_vec()), 48_000.0, 2);
    // Each packet is heard 50 ms after its time.
    track.codec_delay_ns = 50 * MS;
    let mut header = SegmentHeader::new("test");
    let track = header.add_track(track).expect("the track is valid");
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).expect("the header is valid");
    for index in 0..100 {
        let frame = Frame {
            track,
            timestamp_ns: u64::from(index) * 24 * MS,
            is_keyframe: true,
            discard_padding_ns: None,
            data: &mp3(index),
        };
        muxer.write_frame(frame).expect("the packet is valid");
    }
    let file = muxer.finalize().expect("memory has no limit").into_inner();

    // The packet of 1,032 ms is heard from 982 to 1,006 ms.
    let (duration, packets) = read(&cut_bytes(&file, 480, Some(1_000)));
    assert_eq!(packets.first(), Some(&(0, 20, 0)));
    assert_eq!(packets.last(), Some(&(552, 43, 6)));
    assert_eq!(packets.len(), 24);
    assert_eq!(duration, 520);
    // All the packets are there without an end.
    let (_, packets) = read(&cut_bytes(&file, 480, None));
    assert_eq!(packets.last(), Some(&(1_896, 99, 0)));
}
