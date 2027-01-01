//! Reads recordings of all the codecs. `xmf-ffi` has more tests, through its C interface.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::cast_possible_truncation)]

mod recordings;

use std::io::Cursor;

use recordings::{codecs, level, recording, TempFile, HEIGHT, KEY_FRAMES, PICTURES, STEP_NS, WIDTH};
use xmf_color::Range;
use xmf_media::{
    Colors, Container, DecodeError, Error, MaxSize, Picture, Preview, PreviewMode, VideoCodec, VideoDecoder, VideoFile,
};
use xmf_webm::{CodecId, Colour, Dimensions, Encryption, FrameCipher, Muxer, ParseError, Track};

fn is_level(pixels: &[u8], index: u8) -> bool {
    pixels
        .chunks_exact(4)
        .all(|pixel| pixel[3] == 255 && pixel[..3].iter().all(|value| value.abs_diff(level(index)) <= 3))
}

#[test]
fn all_the_pictures_are_decoded() {
    for codec in codecs() {
        let file = TempFile::with(&format!("all-{codec}"), &recording(codec));
        let mut file = VideoFile::open(&file.0).unwrap();
        assert_eq!(file.track().codec, codec);
        let mut decoder = VideoDecoder::new(codec, 2);
        decoder.set_colors(file.track().colors);
        let mut pixels = vec![0; (WIDTH * HEIGHT * 4) as usize];
        let mut check = |picture: Picture<'_>, index: u8| {
            assert_eq!((picture.width, picture.height), (WIDTH, HEIGHT));
            assert_eq!(picture.time_ns, u64::from(index) * STEP_NS, "{codec}");
            assert_eq!(picture.colors.range, Some(Range::Full), "{codec}");
            picture.to_bgra(&mut pixels, WIDTH as usize * 4).unwrap();
            assert!(is_level(&pixels, index), "{codec}, picture {index}");
        };
        let mut index = 0;
        while let Some(packet) = file.next_packet().unwrap() {
            decoder.decode(packet.data, packet.time_ns).unwrap();
            assert!(decoder.picture().is_none(), "it was not taken yet");
            while let Some(picture) = decoder.next_picture() {
                check(picture, index);
                // It stays the same until the decoder changes.
                assert!(decoder.next_picture().is_none());
                check(decoder.picture().unwrap(), index);
                index += 1;
            }
        }
        assert_eq!(index, PICTURES);
        decoder.reset().unwrap();
        assert!(decoder.picture().is_none());
        assert_eq!(decoder.decode(&[], 0), Err(DecodeError::EmptyPacket));
    }
}

/// Stands for AES, which is not in this crate.
struct Xor(u8);

impl FrameCipher for Xor {
    fn apply(&mut self, iv: [u8; 8], data: &mut [u8]) {
        data.iter_mut().for_each(|byte| *byte ^= self.0 ^ iv[7]);
    }
}

fn encrypted_recording(codec: VideoCodec) -> Vec<u8> {
    let packets = recordings::encode(codec);
    let (mut header, track) = recordings::webm_header(codec, &packets[0].data);
    header.tracks[0].encryption = Some(Encryption::new(*b"the id"));
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    muxer.set_cipher(Xor(0x5A), 7).unwrap();
    for packet in &packets {
        muxer.write_frame(recordings::frame(track, packet)).unwrap();
    }
    muxer.finalize().unwrap().into_inner()
}

#[test]
fn encrypted_recordings_need_their_key() {
    for codec in codecs().filter(|codec| *codec != VideoCodec::H264) {
        let file = TempFile::with(&format!("encrypted-{codec}"), &encrypted_recording(codec));
        let result = Preview::open(&file.0);
        assert!(
            matches!(result, Err(Error::Webm(ParseError::Encoded { .. }))),
            "{codec}"
        );

        let mut preview = Preview::open_with_cipher(&file.0, Xor(0x5A)).unwrap();
        assert_eq!(preview.file().key_id(), Some(&b"the id"[..]));
        for index in [3, 12, 7] {
            let time_ns = u64::from(index) * STEP_NS;
            let picture = preview
                .picture(time_ns, PreviewMode::Exact, MaxSize::default())
                .unwrap();
            assert_eq!(picture.time_ns, time_ns);
            assert!(is_level(picture.data, index), "{codec}, picture {index}");
        }

        let mut preview = Preview::open_with_cipher(&file.0, Xor(0x11)).unwrap();
        for _ in 0..2 {
            let result = preview.first_picture(MaxSize::default()).map(|_| ());
            assert!(
                matches!(result, Err(Error::Webm(ParseError::WrongKey { .. }))),
                "{codec}"
            );
        }
    }
}

#[test]
fn a_key_is_not_used_for_other_files() {
    for codec in codecs() {
        let file = TempFile::with(&format!("useless-key-{codec}"), &recording(codec));
        let mut preview = Preview::open_with_cipher(&file.0, Xor(0x5A)).unwrap();
        assert_eq!(preview.file().key_id(), None);
        let picture = preview.first_picture(MaxSize::default()).unwrap();
        assert!(is_level(picture.data, 0), "{codec}");
    }
}

#[test]
fn previews_are_at_the_right_time() {
    for codec in codecs() {
        let file = TempFile::with(&format!("preview-{codec}"), &recording(codec));
        let mut preview = Preview::open(&file.0).unwrap();
        for index in [7, 8, 3, 19, 0] {
            for (mode, expected) in [
                (PreviewMode::Exact, index),
                (PreviewMode::KeyFrame, index / KEY_FRAMES * KEY_FRAMES),
            ] {
                let time_ns = u64::from(index) * STEP_NS + STEP_NS / 2;
                let picture = preview.picture(time_ns, mode, MaxSize::default()).unwrap();
                assert_eq!(picture.time_ns, u64::from(expected) * STEP_NS, "{codec}");
                assert_eq!(
                    (picture.width, picture.height, picture.step),
                    (WIDTH, HEIGHT, WIDTH * 4)
                );
                assert!(is_level(picture.data, expected), "{codec}, picture {expected}");
            }
        }
        let picture = preview.picture(u64::MAX, PreviewMode::Exact, MaxSize::default());
        assert_eq!(picture.unwrap().time_ns, u64::from(PICTURES - 1) * STEP_NS);

        let mut size = |width, height| {
            let picture = preview
                .picture(0, PreviewMode::Exact, MaxSize { width, height })
                .unwrap();
            assert_eq!(picture.data.len() as u32, picture.step * picture.height);
            (picture.width, picture.height)
        };
        assert_eq!(size(Some(80), None), (80, 48));
        assert_eq!(size(None, Some(24)), (40, 24));
        assert_eq!(size(Some(10_000), Some(10_000)), (WIDTH, HEIGHT));
        assert_eq!(size(Some(0), None), (1, 1));
    }
}

#[test]
fn key_frames_with_the_same_time_are_different() {
    for codec in codecs().filter(|codec| *codec != VideoCodec::H264) {
        let mut data = recording(codec);
        // The last cluster, which starts with picture 15, gets the time of the first one.
        let time = [0xE7, 0x82, 0x0B, 0xB8];
        let position = data.windows(4).position(|bytes| bytes == time).unwrap();
        data[position + 2..position + 4].fill(0);
        let file = TempFile::with(&format!("same-time-{codec}"), &data);
        let mut preview = Preview::open(&file.0).unwrap();
        let max = MaxSize::default();
        let picture = preview.picture(0, PreviewMode::KeyFrame, max).unwrap();
        assert!(is_level(picture.data, 0), "{codec}");
        let picture = preview.picture(17 * STEP_NS, PreviewMode::Exact, max).unwrap();
        assert_eq!(picture.time_ns, 4 * STEP_NS, "{codec}");
        assert!(is_level(picture.data, 19), "{codec}");
    }
}

#[test]
fn pictures_can_follow_each_other() {
    let max = MaxSize::default();
    let file = TempFile::with("next", &recording(VideoCodec::Vp9));
    let mut preview = Preview::open(&file.0).unwrap();
    assert!(matches!(preview.last_picture(max), Err(Error::NoVideo)));
    let end_ns = preview.end_ns().unwrap();
    assert!(end_ns >= u64::from(PICTURES - 1) * STEP_NS);
    // A new key frame, or the exact picture when the key frame was the last one.
    for (asked, expected) in [(2, 0), (2, 2), (4, 4), (8, 5), (9, 9), (19, 15)] {
        let time_ns = asked * STEP_NS;
        assert_eq!(preview.next_picture(time_ns, max).unwrap().time_ns, expected * STEP_NS);
        let small = MaxSize {
            width: Some(10),
            height: None,
        };
        let again = preview.last_picture(small).unwrap();
        assert_eq!((again.width, again.height, again.time_ns), (10, 6, expected * STEP_NS));
    }
    preview.reset();
    assert!(matches!(preview.last_picture(max), Err(Error::NoVideo)));
}

#[test]
fn a_file_is_not_another_one() {
    let file = TempFile::with("other-in", &recording(VideoCodec::Vp8));
    let other = TempFile::with("other-out", b"old");
    let link = TempFile::new("other-link");
    std::fs::hard_link(&file.0, &link.0).unwrap();
    let video = VideoFile::open(&file.0).unwrap();
    for path in [&file.0, &link.0] {
        assert!(matches!(video.check_is_other(path), Err(Error::Open(_))));
    }
    video.check_is_other(&other.0).unwrap();
    video.check_is_other(other.0.with_extension("none")).unwrap();
    assert_eq!(std::fs::read(&other.0).unwrap(), b"old");
}

#[test]
fn the_content_tells_the_container() {
    let detect = |data: &[u8]| Container::detect(&mut Cursor::new(data));
    assert_eq!(detect(&recording(VideoCodec::Vp8)).unwrap(), Container::WebM);
    assert_eq!(detect(&recording(VideoCodec::H264)).unwrap(), Container::Mp4);
    // QuickTime files had no type at first.
    assert_eq!(detect(b"\0\0\0\x08wide\0\0\0\x08mdat").unwrap(), Container::Mp4);
    assert!(matches!(detect(b"moov"), Err(Error::TooShort)));
    assert!(matches!(detect(b"RIFF    WAVE"), Err(Error::UnknownFormat)));
    assert!(matches!(detect(b""), Err(Error::TooShort)));
    assert!(matches!(VideoFile::open("does not exist"), Err(Error::Open(_))));
}

#[test]
fn colors_of_a_file() {
    let colors = |matrix, range| {
        let mut track = Track::video(CodecId::Vp8, Dimensions::new(2, 2));
        let mut colour = Colour::default();
        (colour.matrix_coefficients, colour.range) = (matrix, range);
        let video = track.video_settings_mut().unwrap();
        assert_eq!(Colors::from_webm(video), None);
        video.colour = Some(colour);
        Colors::from_webm(video)
    };
    let new = |matrix, range| Some(Colors { matrix, range });
    assert_eq!(colors(Some(9), Some(1)), new(9, Some(Range::Studio)));
    assert_eq!(colors(Some(1), Some(2)), new(1, Some(Range::Full)));
    assert_eq!(colors(None, Some(3)), new(2, None));
    assert_eq!(colors(Some(0), Some(2)), new(0, Some(Range::Full)));
    assert_eq!(colors(Some(0), None), None);
}
