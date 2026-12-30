//! Checks that the decoder gives the pictures that the encoder keeps as references.

use super::{ColorDescription, Complexity, Content, Encoder, EncoderConfig, EntropyCoding, FrameFlags, RateControl};
use crate::{Decoder, Image, ImagePlane};

#[path = "../../tests/encoding/sequence.rs"]
mod sequence;

use sequence::{picture, Scene};

const COLOR: ColorDescription = ColorDescription {
    full_range: true,
    primaries: 1,
    transfer: 13,
    matrix: 6,
};

/// Encodes a scene, and compares the decoded frames with those of the encoder.
fn check(config: &EncoderConfig, scene: Scene, frames: usize) {
    let mut encoder = Encoder::new(config.clone()).expect("valid settings");
    let mut decoder = Decoder::default();
    let size = [config.width as usize, config.height as usize];
    for index in 0..frames {
        let planes = picture(scene, size, index);
        let strides = [size[0], size[0].div_ceil(2), size[0].div_ceil(2)];
        let samples = [&planes.luma, &planes.chroma[0], &planes.chroma[1]];
        let planes = [0, 1, 2].map(|p| ImagePlane {
            data: samples[p],
            stride: strides[p],
        });
        let image = Image::new(config.width, config.height, planes).expect("valid image");
        let packet = encoder.encode(&image, 40 * index as i64, FrameFlags::default());
        let Some(packet) = packet.expect("the frame is not too large") else {
            continue;
        };
        decoder.decode(packet.data).expect("the packet is valid");
        let frame = decoder.next_frame().expect("there is no delay");
        assert_eq!((frame.width(), frame.height()), (config.width & !1, config.height & !1));
        let color = frame.color();
        let color = (color.full_range, color.primaries, color.transfer, color.matrix);
        assert_eq!(color, (COLOR.full_range, COLOR.primaries, COLOR.transfer, COLOR.matrix));

        let last = encoder.store.last();
        let [_, kept] = encoder.store.with_reference(last);
        for (kept, plane) in kept.decoded.planes.iter().zip(frame.planes()) {
            for (y, row) in plane.rows().enumerate() {
                assert_eq!(
                    &kept.samples()[kept.position(0, y)..][..row.len()],
                    row,
                    "{scene:?}, frame {index}, row {y}"
                );
            }
        }
    }
}

fn check_all(content: Content, change: impl Fn(&mut EncoderConfig)) {
    for complexity in [Complexity::Low, Complexity::Medium, Complexity::High] {
        let mut config = EncoderConfig::new(176, 144);
        config.content = content;
        config.complexity = complexity;
        config.color = Some(COLOR);
        change(&mut config);
        for scene in [Scene::Desktop, Scene::Movie, Scene::Noise, Scene::Still] {
            check(&config, scene, 30);
        }
    }
}

#[test]
fn camera() {
    check_all(Content::Camera, |config| config.bitrate = 300_000);
}

#[test]
fn camera_with_cabac() {
    check_all(Content::Camera, |config| {
        config.bitrate = 300_000;
        config.entropy_coding = EntropyCoding::Cabac;
        (config.width, config.height) = (131, 99);
    });
}

#[test]
fn screen() {
    check_all(Content::Screen, |config| {
        config.rate_control = RateControl::Constant;
        config.quantizer = 18;
        config.slices = 3;
    });
}

#[test]
fn screen_with_long_term_references() {
    check_all(Content::Screen, |config| {
        config.bitrate = 300_000;
        config.rate_control = RateControl::Bitrate;
        config.skip_frames = true;
        config.long_term_references = true;
        config.entropy_coding = EntropyCoding::Cabac;
        config.key_frame_interval = 25;
        (config.slices, config.threads) = (4, 2);
    });
}
