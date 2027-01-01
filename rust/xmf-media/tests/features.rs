//! What the codecs give when their feature is off. With all the features, this only checks that they are there.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used, clippy::cast_possible_truncation)]

#[allow(dead_code)] // Only a part of it is needed here.
mod recordings;

use std::fs;
use std::io::Cursor;
use std::ops::ControlFlow;

use recordings::{encode, recording, webm_header, TempFile};
use xmf_media::{
    AudioCodec, AudioDecoder, Converter, ConverterSettings, DecodeError, EncodeError, Error, PictureChecker, Preview,
    Redactor, RewriteError, VideoCodec, VideoDecoder, VideoFile,
};
use xmf_webm::{CodecId, Frame, Muxer, Track};

const OPTIONAL: [(VideoCodec, bool); 2] = [
    (VideoCodec::Av1, cfg!(feature = "av1")),
    (VideoCodec::H264, cfg!(feature = "h264")),
];

#[test]
fn features_give_the_supported_codecs() {
    assert!(VideoCodec::Vp8.is_supported() && VideoCodec::Vp9.is_supported());
    for (codec, is_there) in OPTIONAL {
        assert_eq!(codec.is_supported(), is_there, "{codec}");
    }
}

#[test]
fn missing_video_codecs_are_errors() {
    for (codec, _) in OPTIONAL.into_iter().filter(|(_, is_there)| !is_there) {
        let packets = encode(codec);
        let mut decoder = VideoDecoder::new(codec, 1);
        let result = decoder.decode(&packets[0].data, 0);
        assert!(
            matches!(result, Err(DecodeError::Unsupported(_))),
            "{codec}: {result:?}"
        );
        assert!(decoder.next_picture().is_none());
        decoder.flush();
        assert!(decoder.next_picture().is_none());

        // The file itself can be read, but not its pictures.
        let input = TempFile::with(&format!("missing-{codec}"), &recording(codec));
        let mut file = VideoFile::open(&input.0).unwrap();
        assert_eq!(file.next_packet().unwrap().unwrap().data, packets[0].data);
        assert!(
            matches!(Preview::open(&input.0), Err(Error::UnsupportedCodec)),
            "{codec}"
        );
        let output = TempFile::with(&format!("missing-{codec}-out"), b"old");
        let result = Converter::open(&input.0).map(|mut converter| {
            converter.run(&output.0, ConverterSettings::new(VideoCodec::Vp8), |_| {
                ControlFlow::Continue(())
            })
        });
        assert!(
            matches!(
                result,
                Err(Error::UnsupportedCodec) | Ok(Err(RewriteError::Input(Error::UnsupportedCodec)))
            ),
            "{codec}: {result:?}"
        );

        // Nor can another recording become one of them.
        let input = TempFile::with(&format!("missing-{codec}-vp8"), &recording(VideoCodec::Vp8));
        let mut converter = Converter::open(&input.0).unwrap();
        let result = converter.run(&output.0, ConverterSettings::new(codec), |_| ControlFlow::Continue(()));
        assert!(
            matches!(result, Err(RewriteError::Encode(EncodeError::Unsupported(_)))),
            "{codec}: {result:?}"
        );
        assert_eq!(fs::read(&output.0).unwrap(), b"old", "{codec}");
    }
}

#[test]
fn files_with_missing_codecs_are_not_damaged() {
    let input = TempFile::with("not-damaged", &recording(VideoCodec::Av1));
    let output = TempFile::new("not-damaged-out");
    let mut checker = PictureChecker::new();
    let problems = xmf_webm::repair_file_and_check_pictures(&input.0, &output.0, None, |track, packet| {
        checker.is_right(track, &packet)
    });
    assert_eq!(problems.unwrap(), []);
}

#[test]
fn missing_sound_codecs_are_errors() {
    for (codec, is_there) in [
        (AudioCodec::Opus, cfg!(feature = "opus")),
        (AudioCodec::Vorbis, cfg!(feature = "vorbis")),
    ] {
        let result = AudioDecoder::new(codec, b"other data", 0);
        let is_missing = matches!(result, Err(DecodeError::Unsupported("the codec is not in this build")));
        assert_eq!(is_missing, !is_there, "{codec:?}: {result:?}");
    }
}

#[test]
fn sound_is_never_left_when_it_cannot_be_silent() {
    let packets = encode(VideoCodec::Vp8);
    let (mut header, video) = webm_header(VideoCodec::Vp8, &packets[0].data);
    header.add_track(Track::audio(CodecId::Opus, 48_000.0, 2)).unwrap();
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    for packet in &packets {
        let frame = Frame {
            track: video,
            timestamp_ns: packet.time_ns,
            is_keyframe: packet.is_key_frame,
            discard_padding_ns: None,
            data: &packet.data,
        };
        muxer.write_frame(frame).unwrap();
    }
    let input = TempFile::with("cannot-be-silent", &muxer.finalize().unwrap().into_inner());
    let result = Redactor::open(&input.0).unwrap().silence_sound(0..u64::MAX);
    assert_eq!(result.is_ok(), cfg!(feature = "opus"), "{result:?}");
}
