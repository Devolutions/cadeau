//! Behavior of the encoder that does not depend on openh264.

use xmf_h264::{
    ConfigError, Content, Decoder, EncodeError, Encoder, EncoderConfig, FrameFlags, Image, ImagePlane, Packet,
    RateControl,
};

use crate::sequence::{picture, Planes, Scene};

const SIZE: [u32; 2] = [96, 64];

fn new_encoder(change: impl FnOnce(&mut EncoderConfig)) -> Encoder {
    let mut config = EncoderConfig::new(SIZE[0], SIZE[1]);
    change(&mut config);
    Encoder::new(config).expect("valid settings")
}

fn planes(scene: Scene, index: usize) -> Planes {
    picture(scene, SIZE.map(|size| size as usize), index)
}

fn encode<'a>(encoder: &'a mut Encoder, planes: &Planes, index: usize, flags: FrameFlags) -> Option<Packet<'a>> {
    let image = planes.as_image(SIZE[0], SIZE[1]);
    let time = 40 * i64::try_from(index).expect("small index");
    encoder.encode(&image, time, flags).expect("the frame is not too large")
}

fn error(config: EncoderConfig) -> Option<ConfigError> {
    Encoder::new(config).err()
}

#[test]
fn wrong_settings_are_refused() {
    for (width, height) in [
        (0, 0),
        (15, 64),
        (64, 15),
        (u32::MAX, 64),
        (u32::MAX, u32::MAX),
        (8192, 8192),
    ] {
        assert_eq!(error(EncoderConfig::new(width, height)), Some(ConfigError::Size));
    }
    let check = |change: fn(&mut EncoderConfig), expected| {
        let mut config = EncoderConfig::new(SIZE[0], SIZE[1]);
        change(&mut config);
        assert_eq!(error(config), Some(expected));
    };
    check(|config| config.frame_rate = 0.0, ConfigError::FrameRate);
    check(|config| config.frame_rate = f32::NAN, ConfigError::FrameRate);
    check(|config| config.bitrate = 0, ConfigError::Bitrate);
    check(|config| config.bitrate = u32::MAX, ConfigError::Bitrate);
    check(|config| config.max_bitrate = Some(1000), ConfigError::Bitrate);
    check(|config| config.quantizer = 52, ConfigError::Quantizer);
}

#[test]
fn wrong_images_are_refused() {
    let data = [128; 96 * 64];
    let plane = |len: usize, stride| ImagePlane {
        data: &data[..len],
        stride,
    };
    let chroma = plane(48 * 32, 48);
    let new = |luma| Image::new(SIZE[0], SIZE[1], [luma, chroma, chroma]).err();
    assert_eq!(new(plane(96 * 64, 96)), None);
    assert_eq!(new(plane(96 * 64 - 1, 96)), Some(EncodeError::PlaneTooSmall));
    assert_eq!(new(plane(96 * 64, 95)), Some(EncodeError::PlaneTooSmall));
    assert_eq!(new(plane(96 * 64, usize::MAX)), Some(EncodeError::PlaneTooSmall));

    let image = Image::new(48, 32, [plane(48 * 32, 48), plane(24 * 16, 24), plane(24 * 16, 24)]).expect("valid image");
    let result = new_encoder(|_| ()).encode(&image, 0, FrameFlags::default()).err();
    assert_eq!(result, Some(EncodeError::WrongSize));
}

#[test]
fn key_frames_are_written_when_they_are_needed() {
    for content in [Content::Camera, Content::Screen] {
        let mut encoder = new_encoder(|config| {
            config.content = content;
            config.key_frame_interval = 6;
        });
        for index in 0..20 {
            let mut flags = FrameFlags::default();
            flags.force_key_frame = index == 9;
            let is_key = encode(&mut encoder, &planes(Scene::Still, 0), index, flags)
                .expect("frames are not dropped")
                .is_key_frame;
            assert_eq!(is_key, [0, 6, 9, 15].contains(&index), "{content:?}, frame {index}");
        }
    }
}

/// A frame that did not change only has a few bytes.
#[test]
fn still_frames_are_small() {
    let mut encoder = new_encoder(|_| ());
    let planes = planes(Scene::Desktop, 0);
    let sizes: Vec<_> = (0..10)
        .map(|index| {
            let packet = encode(&mut encoder, &planes, index, FrameFlags::default());
            packet.map_or(0, |packet| packet.data.len())
        })
        .collect();
    assert!(
        sizes[0] > 1000 && sizes[1..].iter().all(|&size| size < 100),
        "{sizes:?}"
    );
}

#[test]
fn frames_are_skipped_only_if_it_is_allowed() {
    for skip_frames in [false, true] {
        let mut encoder = new_encoder(|config| {
            config.rate_control = RateControl::Bitrate;
            config.bitrate = 10_000;
            config.max_bitrate = Some(15_000);
            config.skip_frames = skip_frames;
        });
        let count = (0..50)
            .filter(|&index| encode(&mut encoder, &planes(Scene::Noise, index), index, FrameFlags::default()).is_none())
            .count();
        assert_eq!(count > 0, skip_frames, "{count} skipped frames");
    }
}

/// The samples that complete the macroblocks do not change the colors next to them.
#[test]
fn repeated_edges_keep_their_colors() {
    const LEVEL: u8 = 140;
    // The quantizer is high, since the bitrate is low.
    let largest_difference = |[width, height]: [u32; 2], repeat_edges| {
        let mut config = EncoderConfig::new(width, height);
        config.repeat_edges = repeat_edges;
        config.bitrate = 10_000;
        let mut encoder = Encoder::new(config).expect("valid settings");
        let mut decoder = Decoder::default();
        let data = vec![LEVEL; (width * height) as usize];
        let plane = |width: u32| ImagePlane {
            data: &data,
            stride: width as usize,
        };
        let image = Image::new(width, height, [plane(width), plane(width / 2), plane(width / 2)]);
        let packet = encoder.encode(&image.expect("valid image"), 0, FrameFlags::default());
        let packet = packet.expect("valid image").expect("no skipped frame");
        decoder.decode(packet.data).expect("valid packet");
        decoder.flush();
        let frame = decoder.next_frame().expect("a frame");
        assert_eq!((frame.width(), frame.height()), (width, height));
        let samples = frame.planes().map(|plane| plane.rows().collect::<Vec<_>>().concat());
        samples.concat().iter().map(|sample| sample.abs_diff(LEVEL)).max()
    };
    // Only this one has complete macroblocks.
    let expected = largest_difference([144, 96], false);
    for size in [[130, 98], [128, 98], [130, 96]] {
        assert_eq!(largest_difference(size, true), expected, "{size:?}");
        assert!(largest_difference(size, false) > expected, "{size:?}");
    }
}

#[test]
fn times_can_go_back() {
    let mut encoder = new_encoder(|config| config.rate_control = RateControl::Timestamp);
    let mut decoder = Decoder::default();
    let planes = planes(Scene::Desktop, 3);
    for time in [0, 40, 40, -1000, i64::MAX, i64::MAX, 0, i64::MIN, 80] {
        let image = planes.as_image(SIZE[0], SIZE[1]);
        let packet = encoder
            .encode(&image, time, FrameFlags::default())
            .expect("valid image");
        if let Some(packet) = packet {
            decoder.decode(packet.data).expect("valid packet");
        }
    }
}
