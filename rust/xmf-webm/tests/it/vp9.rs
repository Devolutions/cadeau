//! Tests of the codec private data of VP9.

use std::io::Cursor;

use xmf_webm::{Dimensions, Frame, Muxer, SegmentHeader, Track, Vp9Config};

use crate::ebml::{File, CODEC_ID, CODEC_PRIVATE, PIXEL_HEIGHT, PIXEL_WIDTH, TRACKS, TRACK_ENTRY, VIDEO};

/// Starts of the first packets of small streams made with libvpx.
const YUV420: [u8; 11] = [0x82, 0x49, 0x83, 0x42, 0, 0x27, 0xF0, 0x16, 0x76, 0x06, 0x38];
const YUV444: [u8; 11] = [0xA2, 0x49, 0x83, 0x42, 0, 0x0E, 0xFE, 0x08, 0x6E, 0xC0, 0xC7];
const YUV420_10_BITS: [u8; 11] = [0x92, 0x49, 0x83, 0x42, 0, 0x27, 0xF8, 0x16, 0x7B, 0x03, 0x1C];
const YUV422_12_BITS: [u8; 11] = [0xB1, 0x24, 0xC1, 0xA1, 0x42, 0, 0x9F, 0x80, 0x63, 0xB0, 0x31];
const YUV440: [u8; 11] = [0xA2, 0x49, 0x83, 0x42, 0x04, 0x02, 0x7E, 0x01, 0x8E, 0xC0, 0xC7];
const RGB: [u8; 11] = [0xA2, 0x49, 0x83, 0x42, 0xE0, 0xEF, 0xF0, 0x86, 0xF6, 0x06, 0x38];

/// The values are those that FFmpeg writes in MP4 files, except for 4:4:0 which it cannot describe.
#[test]
fn private_data_describes_the_stream() {
    for (packet, size, rate, expected) in [
        (YUV420, (640, 360), 30.0, &[1, 1, 0, 2, 1, 21, 3, 1, 8, 4, 1, 1][..]),
        (YUV444, (1920, 1080), 30.0, &[1, 1, 1, 2, 1, 40, 3, 1, 8, 4, 1, 3]),
        (
            YUV420_10_BITS,
            (1280, 720),
            10.0,
            &[1, 1, 2, 2, 1, 31, 3, 1, 10, 4, 1, 1],
        ),
        (
            YUV422_12_BITS,
            (320, 200),
            25.0,
            &[1, 1, 3, 2, 1, 11, 3, 1, 12, 4, 1, 2],
        ),
        (YUV440, (320, 200), 25.0, &[1, 1, 1, 2, 1, 11, 3, 1, 8]),
        (RGB, (3840, 2160), 30.0, &[1, 1, 1, 2, 1, 50, 3, 1, 8, 4, 1, 3]),
    ] {
        let config = Vp9Config::from_packet(&packet).expect("config");
        assert_eq!(config.size(), Dimensions::new(size.0, size.1));
        assert_eq!(config.with_frame_rate(rate).codec_private(), expected, "{size:?}");
    }
}

#[test]
fn the_level_depends_on_the_frame_rate() {
    let config = Vp9Config::from_packet(&YUV444).expect("config");
    assert_eq!(config.codec_private(), [1, 1, 1, 3, 1, 8, 4, 1, 3]);
    let level = |rate| match *config.clone().with_frame_rate(rate).codec_private() {
        [1, 1, 1, 2, 1, level, 3, ..] => Some(level),
        _ => None,
    };
    assert_eq!(level(0.0), Some(40));
    assert_eq!(level(60.0), Some(41));
    assert_eq!(level(120.0), Some(50));
    assert_eq!(level(1e4), None);
    assert_eq!(level(f64::NAN), None);
}

#[test]
fn other_packets_are_refused() {
    for len in 0..9 {
        assert_eq!(Vp9Config::from_packet(&YUV420[..len]), None, "{len} bytes");
    }
    let changed = |index: usize, value| {
        let mut packet = YUV420;
        packet[index] = value;
        Vp9Config::from_packet(&packet)
    };
    assert!(changed(0, 0x82).is_some());
    assert_eq!(changed(0, 0x86), None, "inter frame");
    assert_eq!(changed(0, 0x8A), None, "frame that was decoded before");
    assert_eq!(changed(0, 0x42), None, "no frame marker");
    assert_eq!(changed(2, 0x82), None, "no sync code");
    assert_eq!(changed(4, 0xE0), None, "RGB with 4:2:0");
}

#[test]
fn the_track_has_the_private_data() {
    let config = Vp9Config::from_packet(&YUV420).expect("config");
    let mut header = SegmentHeader::new("tests");
    let track = header.add_track(Track::vp9(&config)).expect("add track");
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).expect("create muxer");
    muxer
        .write_frame(Frame {
            track,
            timestamp_ns: 0,
            is_keyframe: true,
            discard_padding_ns: None,
            data: &YUV420,
        })
        .expect("write frame");
    let file = File::read(muxer.finalize().expect("finalize").into_inner());
    assert_eq!(file.payloads(&[TRACKS, TRACK_ENTRY, CODEC_ID]), [b"V_VP9"]);
    assert_eq!(
        file.payloads(&[TRACKS, TRACK_ENTRY, CODEC_PRIVATE]),
        [config.codec_private()]
    );
    assert_eq!(file.uints(&[TRACKS, TRACK_ENTRY, VIDEO, PIXEL_WIDTH]), [640]);
    assert_eq!(file.uints(&[TRACKS, TRACK_ENTRY, VIDEO, PIXEL_HEIGHT]), [360]);
}
