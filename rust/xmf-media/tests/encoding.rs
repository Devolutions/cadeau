//! Tests of the encoders, and of the pictures that they take.

#![allow(clippy::unwrap_used)] // Tests can panic.

use xmf_bitstream as _;
use xmf_color::{Plane, Size};
use xmf_media::{Chroma, EncoderInput, EncoderSettings, VideoCodec, VideoDecoder, VideoEncoder};
use {
    xmf_av1 as _, xmf_h264 as _, xmf_mp4 as _, xmf_opus as _, xmf_vorbis as _, xmf_vp8 as _, xmf_vp9 as _,
    xmf_webm as _,
};

/// The codecs of this build.
fn codecs() -> impl Iterator<Item = VideoCodec> {
    let codecs = [VideoCodec::Vp8, VideoCodec::Vp9, VideoCodec::Av1, VideoCodec::H264];
    codecs.into_iter().filter(|codec| codec.is_supported())
}

fn settings(width: u32, height: u32) -> EncoderSettings {
    EncoderSettings {
        bitrate: 1000,
        has_timed_key_frames: true,
        ..EncoderSettings::screen(width, height, 10, 5)
    }
}

/// Checks the pictures that are ready, and counts them.
fn check_pictures(decoder: &mut VideoDecoder, luma: u8) -> usize {
    let mut count = 0;
    while let Some(picture) = decoder.next_picture() {
        assert_eq!((picture.width, picture.height), (64, 48));
        assert!(picture.planes[0].data[0].abs_diff(luma) < 4);
        count += 1;
    }
    count
}

#[test]
fn every_codec_encodes_a_picture_that_can_be_decoded() {
    let size = Size { width: 64, height: 48 };
    let frame = [40, 120, 200, 255].repeat(size.width * size.height);
    let mut input = EncoderInput::new(size).unwrap();
    assert!(input.update_all(
        Plane {
            data: &frame,
            stride: size.width * 4
        },
        size
    ));
    for codec in codecs() {
        let mut encoder = VideoEncoder::new(codec, settings(64, 48)).unwrap();
        let mut decoder = VideoDecoder::new(codec, 1);
        let mut count = 0;
        for index in 0..3u32 {
            let time = i64::from(index) * 100;
            let packet = encoder.encode(&input, time, 100, index == 2).unwrap().unwrap();
            assert_eq!(packet.is_key_frame, index != 1, "{codec:?}");
            decoder.decode(packet.data, u64::from(index)).unwrap();
            count += check_pictures(&mut decoder, input.planes()[0].0[0]);
        }
        decoder.flush();
        count += check_pictures(&mut decoder, input.planes()[0].0[0]);
        assert_eq!(count, 3, "{codec:?}");
    }
}

#[test]
fn an_encoder_refuses_a_picture_of_another_size() {
    let input = EncoderInput::new(Size { width: 32, height: 48 }).unwrap();
    for codec in codecs() {
        let mut encoder = VideoEncoder::new(codec, settings(64, 48)).unwrap();
        assert!(encoder.encode(&input, 0, 100, false).is_err(), "{codec:?}");
    }
}

#[test]
fn only_vp9_has_the_color_of_each_pixel() {
    for codec in codecs() {
        let mut settings = settings(64, 48);
        settings.chroma = Chroma::I444;
        assert_eq!(
            VideoEncoder::new(codec, settings).is_ok(),
            codec == VideoCodec::Vp9,
            "{codec:?}"
        );
    }
}
