//! Tests of the writer of changed copies.

#![allow(clippy::unwrap_used)] // A panic is how a test fails.

use std::io::Cursor;

use xmf_webm::{
    copy_header, CodecId, CopyWriter, Dimensions, Frame, Muxer, Packet, ParseError, Reader, SegmentHeader, Tag, Track,
    TrackNumber,
};

use crate::encryption::encrypted_file;

const SECOND: u64 = 1_000_000_000;

/// Track, time and data of each frame.
type Content = Vec<(u8, u64, Vec<u8>)>;

fn frame(track: TrackNumber, timestamp_ns: u64, data: &[u8]) -> Frame<'_> {
    Frame {
        track,
        timestamp_ns,
        is_keyframe: true,
        discard_padding_ns: None,
        data,
    }
}

/// Recording with a picture every ten seconds, and sound every second.
fn recording() -> (Vec<u8>, [TrackNumber; 2]) {
    let mut header = SegmentHeader::new("test");
    let video = header
        .add_track(Track::video(CodecId::Vp8, Dimensions::new(64, 48)))
        .unwrap();
    let mut sound = Track::audio(CodecId::Opus, 48_000.0, 1);
    sound.codec_private = Some(b"OpusHead\x01\x01\0\0\x80\xBB\0\0\0\0\0".to_vec());
    let sound = header.add_track(sound).unwrap();
    header.tags.push(Tag::new("NUMBER_OF_FRAMES", "3"));
    header.tags.push(Tag::new("COMMENT", "kept"));
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for second in 0..30 {
        if second % 10 == 0 {
            muxer.write_frame(frame(video, second * SECOND, b"old")).unwrap();
        }
        muxer.write_frame(frame(sound, second * SECOND, b"\x08sound")).unwrap();
    }
    (muxer.finalize().unwrap().into_inner(), [video, sound])
}

fn read(file: Vec<u8>) -> Content {
    let mut reader = Reader::new(Cursor::new(file)).unwrap();
    let mut content = Vec::new();
    while let Some(packet) = reader.next_frame().unwrap() {
        let frame = packet.frame;
        content.push((frame.track.get(), frame.timestamp_ns, frame.data.to_vec()));
    }
    content
}

#[test]
fn late_frames_are_put_in_order() {
    let (file, [video, _]) = recording();
    let mut expected = read(file.clone());
    for (_, _, data) in expected.iter_mut().filter(|frame| frame.0 == video.get()) {
        *data = b"new".to_vec();
    }

    let mut reader = Reader::new(Cursor::new(file)).unwrap();
    let header = copy_header(&mut reader).unwrap();
    assert_eq!(header.tags.len(), 1);
    let mut writer = CopyWriter::new(Cursor::new(Vec::new()), header).unwrap();
    reader.rewind();
    let mut late = None;
    while let Some(packet) = reader.next_frame().unwrap() {
        if packet.frame.track != video {
            writer.write(packet).unwrap();
            continue;
        }
        // Each picture comes with the next one, ten seconds later.
        let time_ns = packet.frame.timestamp_ns;
        if let Some(time_ns) = late.replace(time_ns) {
            writer.write(Packet::new(frame(video, time_ns, b"new"))).unwrap();
        }
        writer.hold_from(late);
    }
    writer.write(Packet::new(frame(video, late.unwrap(), b"new"))).unwrap();
    writer.hold_from(None);
    let copy = writer.finish(30 * SECOND).unwrap().into_inner();
    let duration_ns = Reader::new(Cursor::new(copy.clone())).unwrap().duration_ns();
    assert_eq!(duration_ns, Some(30 * SECOND));
    let copy = read(copy);
    assert!(copy.windows(2).all(|pair| pair[0].1 <= pair[1].1));
    // A late picture comes after the sound of the same time.
    let sorted = |mut content: Content| {
        content.sort_by_key(|frame| (frame.1, frame.0));
        content
    };
    assert_eq!(sorted(copy), sorted(expected));
}

#[test]
fn encrypted_recordings_have_no_header_for_a_copy() {
    let mut reader = Reader::new(Cursor::new(encrypted_file(1, 1))).unwrap();
    let error = copy_header(&mut reader).unwrap_err();
    assert!(matches!(error, ParseError::Encoded { .. }), "{error:?}");
}
