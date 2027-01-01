//! Tests of recordings: the packets of the encoder in an MP4 file, then the frames of the decoder.

use std::io::Cursor;

use xmf_h264::{Content, Decoder, DecoderConfig, Encoder, EncoderConfig, EntropyCoding, FrameFlags, Image, ImagePlane};
use xmf_mp4::{Codec, Dimensions, Frame, MovieHeader, Muxer, Recording, VideoTrack};

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use safe_arch as _;
use {bytemuck as _, libloading as _, md5 as _, wide as _, xmf_threads as _, xmf_vp9_avx2 as _}; // Used by the library and by other tests.

/// Number of frames with each size.
const COUNT: u32 = 5;

/// Time of a frame, in milliseconds.
const FRAME_TIME: u32 = 40;

/// Size of the frames, and samples of their planes.
type Samples = ([u32; 2], [Vec<u8>; 3]);

/// A picture with a band that moves with the time.
fn picture([width, height]: [u32; 2], time: u32) -> Samples {
    let plane = |width: u32, height: u32, step: u32| {
        let sample = |x: u32, y: u32| {
            let shift = if y / 32 == 1 { time / 10 } else { 0 };
            let [sample, ..] = ((x + shift) / 16 * step + y / 8 * 5 + (x ^ y) % 16).to_le_bytes();
            sample
        };
        (0..height)
            .flat_map(|y| (0..width).map(move |x| sample(x, y)))
            .collect()
    };
    let planes = [
        plane(width, height, 23),
        plane(width / 2, height / 2, 11),
        plane(width / 2, height / 2, 7),
    ];
    ([width, height], planes)
}

fn decode(decoder: &mut Decoder, packet: &[u8], frames: &mut Vec<Samples>) {
    decoder.decode(packet).expect("valid packet");
    while let Some(frame) = decoder.next_frame() {
        let planes = frame.planes().map(|plane| plane.rows().collect::<Vec<_>>().concat());
        frames.push(([frame.width(), frame.height()], planes));
    }
}

/// Several encoders, one after the other, write to the same file. This is what a recorder does when the size of the
/// screen changes: the parameter sets have the same identifiers, and different contents.
#[test]
fn several_encoders_share_a_recording() {
    let parts = [
        ([320, 240], Content::Screen, EntropyCoding::Cavlc),
        ([640, 360], Content::Screen, EntropyCoding::Cabac),
        ([176, 144], Content::Camera, EntropyCoding::Cavlc),
    ];
    let header = MovieHeader::new(VideoTrack::new(Codec::H264));
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).expect("valid header");
    let mut decoder = Decoder::new(DecoderConfig::default());
    let (mut expected, mut packets) = (Vec::new(), Vec::new());
    // The recording does not start at the time 0.
    let mut time = 500;
    for (size, content, entropy_coding) in parts {
        let mut config = EncoderConfig::new(size[0], size[1]);
        config.content = content;
        config.entropy_coding = entropy_coding;
        config.skip_frames = false;
        let mut encoder = Encoder::new(config).expect("valid settings");
        for index in 0..COUNT {
            let (_, [luma, cb, cr]) = picture(size, time);
            let plane = |data, width: u32| ImagePlane {
                data,
                stride: width as usize,
            };
            let planes = [
                plane(&luma[..], size[0]),
                plane(&cb[..], size[0] / 2),
                plane(&cr[..], size[0] / 2),
            ];
            let image = Image::new(size[0], size[1], planes).expect("valid picture");
            let packet = encoder.encode(&image, time.into(), FrameFlags::default());
            let packet = packet.expect("a frame that fits").expect("no skipped frame");
            assert_eq!(packet.is_key_frame, index == 0);
            let frame = Frame::video(u64::from(time) * 1_000_000, packet.is_key_frame, packet.data);
            muxer.write_frame(frame).expect("valid frame");
            packets.push((u64::from(time) - 500, packet.is_key_frame));
            decode(&mut decoder, packet.data, &mut expected);
            time += FRAME_TIME;
        }
    }
    let file = muxer.finalize().expect("no error of the output").into_inner();
    assert!(file.windows(4).any(|name| name == b"avc3"));

    let sizes: Vec<_> = expected.iter().map(|(size, _)| *size).collect();
    let expected_sizes: Vec<_> = parts.iter().flat_map(|(size, ..)| [*size; COUNT as usize]).collect();
    assert_eq!(sizes, expected_sizes);

    // What a reader finds in the file.
    let recording = Recording::parse(Cursor::new(&file)).expect("valid file");
    assert_eq!(recording.codec(), Codec::H264);
    assert_eq!(recording.dimensions(), Dimensions::new(320, 240));
    let mut frames = recording.into_frames();
    let mut decoder = Decoder::new(DecoderConfig::default());
    let (mut frames_read, mut packets_read) = (Vec::new(), Vec::new());
    while let Some(frame) = frames.next_frame().expect("valid frame") {
        packets_read.push((frame.timestamp_ns / 1_000_000, frame.is_keyframe));
        decode(&mut decoder, frame.data, &mut frames_read);
    }
    assert_eq!(packets_read, packets);
    assert!(frames_read == expected, "other frames");
}
