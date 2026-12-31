//! Tests with streams in AV1, VP9 and VP8, from the crates of these codecs.

use std::io::Cursor;

use xmf_bitstream::{av1, vp8, vp9};
use xmf_mp4::{Codec, Colour, Dimensions, Frame, MovieHeader, MuxError, Muxer, Recording, VideoTrack};

use crate::boxes::File;
use crate::outputs::Pipe;
use crate::streams::MS;

struct Stream {
    codec: Codec,
    size: Dimensions,
    /// Type of the sample entry, and of the box in it.
    entry: [&'static str; 2],
    packets: Vec<Vec<u8>>,
}

impl Stream {
    fn new(codec: Codec, entry: [&'static str; 2], file: &[u8]) -> Self {
        let side = |start| u16::from_le_bytes([file[start], file[start + 1]]).into();
        let mut packets = Vec::new();
        let mut rest = &file[32..];
        while !rest.is_empty() {
            let len = u32::from_le_bytes(rest[..4].try_into().expect("4 bytes")) as usize;
            packets.push(rest[12..][..len].to_vec());
            rest = &rest[12 + len..];
        }
        Self {
            codec,
            size: Dimensions::new(side(12), side(14)),
            entry,
            packets,
        }
    }

    fn is_keyframe(&self, packet: &[u8]) -> bool {
        match self.codec {
            Codec::Av1 => av1::Packet::parse(packet).expect("a valid packet").is_key_frame(),
            Codec::Vp9 => vp9::KeyFrame::parse(packet).is_some(),
            _ => vp8::key_frame_size(packet).is_some(),
        }
    }

    fn header(&self) -> MovieHeader {
        MovieHeader::new(VideoTrack::new(self.codec))
    }

    /// Times are 40 ms apart.
    fn write<W: std::io::Write>(&self, muxer: &mut Muxer<W>) {
        for (time_ns, packet) in (0..).step_by(40_000_000).zip(&self.packets) {
            let frame = Frame::video(time_ns, self.is_keyframe(packet), packet);
            muxer.write_frame(frame).expect("write frame");
        }
    }
}

fn streams() -> [Stream; 6] {
    const AV1: [&str; 2] = ["av01", "av1C"];
    const VP9: [&str; 2] = ["vp09", "vpcC"];
    const VP8: [&str; 2] = ["vp08", "vpcC"];
    [
        Stream::new(
            Codec::Av1,
            AV1,
            include_bytes!("../../../xmf-av1/tests/data/screen.ivf"),
        ),
        Stream::new(
            Codec::Av1,
            AV1,
            include_bytes!("../../../xmf-av1/tests/data/i444-10bit.ivf"),
        ),
        // With hidden frames.
        Stream::new(
            Codec::Av1,
            AV1,
            include_bytes!("../../../xmf-av1/tests/data/compound.ivf"),
        ),
        Stream::new(
            Codec::Vp9,
            VP9,
            include_bytes!("../../../xmf-vp9/tests/data/cadeau.ivf"),
        ),
        Stream::new(
            Codec::Vp9,
            VP9,
            include_bytes!("../../../xmf-vp9/tests/data/i422-10bit.ivf"),
        ),
        Stream::new(
            Codec::Vp8,
            VP8,
            include_bytes!("../../../xmf-vp8/tests/data/cadeau.ivf"),
        ),
    ]
}

fn check(stream: &Stream, file: Vec<u8>, name: &str) {
    let recording = Recording::parse(Cursor::new(file)).expect("a valid file");
    assert_eq!(recording.codec(), stream.codec, "{name}");
    assert_eq!(recording.dimensions(), stream.size, "{name}");
    assert_eq!(recording.frame_count() as usize, stream.packets.len(), "{name}");
    let mut frames = recording.into_frames();
    for (time_ns, packet) in (0..).step_by(40_000_000).zip(&stream.packets) {
        let frame = frames.next_frame().expect("a valid frame").expect("a frame");
        assert_eq!(
            (frame.timestamp_ns, frame.is_keyframe),
            (time_ns, stream.is_keyframe(packet))
        );
        // Only the temporal delimiter of AV1 is not kept.
        let expected = packet.strip_prefix(&[0x12, 0]).filter(|_| stream.codec == Codec::Av1);
        assert!(frame.data == expected.unwrap_or(packet), "{name}");
    }
    assert!(frames.next_frame().expect("no error").is_none());
}

#[test]
fn frames_are_the_same_after_a_file() {
    for (number, stream) in streams().iter().enumerate() {
        let name = format!("stream {number}");
        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), stream.header()).expect("create muxer");
        stream.write(&mut muxer);
        let end_ns = stream.packets.len() as u64 * 40 * MS;
        let file = muxer.finalize_at(end_ns).expect("finalize").into_inner();
        check(stream, file.clone(), &name);

        let copy = Recording::parse(Cursor::new(&file)).expect("a valid file");
        assert_eq!(copy.duration_ns(), end_ns);
        check(stream, copy.remux(Vec::new()).expect("a copy"), &name);

        // A live stream, and what an interrupted recording leaves.
        let mut muxer = Muxer::new_live(Pipe::default(), stream.header()).expect("create muxer");
        stream.write(&mut muxer);
        let live = muxer.finalize_at(end_ns).expect("finalize").bytes;
        check(stream, live, &name);
    }
}

#[test]
fn sample_entries_describe_the_codec() {
    for stream in streams() {
        let mut muxer = Muxer::new_live(Pipe::default(), stream.header()).expect("create muxer");
        stream.write(&mut muxer);
        let file = muxer.finalize().expect("finalize").bytes;
        let [entry, config] = stream.entry.map(|kind| {
            let position = file
                .windows(4)
                .position(|bytes| bytes == kind.as_bytes() && !kind.is_empty());
            position.expect("the box is there")
        });
        // For AV1, the first one is a brand of the file.
        assert!(entry < config);
        let len = u32::from_be_bytes(file[config - 4..config].try_into().expect("4 bytes")) as usize;
        let content = &file[config + 4..config - 4 + len];
        if stream.codec == Codec::Av1 {
            let record = av1::Packet::parse(&stream.packets[0]).and_then(|packet| packet.configuration_record());
            assert_eq!(Some(content.to_vec()), record);
        } else {
            assert_eq!((content.len(), &content[..4]), (12, &[1, 0, 0, 0][..]));
        }
        assert_eq!(File::read(file).kinds()[..2], ["ftyp", "moov"]);
    }
}

#[test]
fn colours_are_in_the_file() {
    for stream in streams() {
        let mut header = stream.header();
        header.video.colour = Some(Colour::full_range_bt709());
        let mut muxer = Muxer::new_live(Pipe::default(), header).expect("create muxer");
        stream.write(&mut muxer);
        let mut file = muxer.finalize().expect("finalize").bytes;
        let read = |file: &[u8]| Recording::parse(Cursor::new(file)).expect("a valid file").colour();
        assert_eq!(read(&file), Some(Colour::full_range_bt709()));
        // Other programs only use the box of VP8 and VP9.
        let position = file.windows(4).position(|kind| kind == b"colr").expect("a colr box");
        file[position..position + 4].copy_from_slice(b"free");
        let is_known = stream.codec != Codec::Av1;
        assert_eq!(read(&file), is_known.then(Colour::full_range_bt709));
    }
}

#[test]
fn a_new_size_is_a_new_description_in_a_live_stream() {
    let [first, second, ..] = streams();
    let mut muxer = Muxer::new_live(Pipe::default(), first.header()).expect("create muxer");
    first.write(&mut muxer);
    let start_ns = first.packets.len() as u64 * 40 * MS;
    for (time_ns, packet) in (start_ns..).step_by(40_000_000).zip(&second.packets) {
        let frame = Frame::video(time_ns, second.is_keyframe(packet), packet);
        muxer.write_frame(frame).expect("write frame");
    }
    let file = File::read(muxer.finalize().expect("finalize").bytes);
    assert_eq!(file.all("moov").len(), 2);
}

#[test]
fn invalid_frames_are_refused() {
    for stream in streams() {
        let mut muxer = Muxer::new_live(Pipe::default(), stream.header()).expect("create muxer");
        let key_frame = &stream.packets[0];
        for data in [&key_frame[1..], &key_frame[..1], &[0x12]] {
            let result = muxer.write_frame(Frame::video(0, true, data));
            assert!(matches!(result, Err(MuxError::InvalidFrame(_))), "{:?}", stream.codec);
        }
        // The muxer can still be used.
        stream.write(&mut muxer);
        check(&stream, muxer.finalize().expect("finalize").bytes, "after errors");
    }
}
