//! Behavior of the encoder that does not depend on libvpx.

use xmf_vp8::{
    encode_key_frame, ConfigError, Decoder, DecoderConfig, EncodeError, Encoder, EncoderConfig, FrameFlags, Image,
    ImagePlane, RateControlMode, References, Speed, Timebase,
};

use crate::sequence::{Picture, Sequence};

/// The pictures of a sequence that has regular timestamps, and settings of the same size.
fn pictures() -> (EncoderConfig, Vec<Picture>) {
    let sequence = Sequence::new(2);
    let mut config = EncoderConfig::new(sequence.config.width, sequence.config.height);
    config.speed = Speed::Fixed(4);
    let pictures = sequence.steps.into_iter().map(|step| step.picture).collect();
    (config, pictures)
}

/// Mean of the squared differences between the luma of two pictures.
fn luma_error(frame: &xmf_vp8::Frame, picture: &Picture) -> f64 {
    let rows = frame.planes()[0].rows().zip(picture.planes[0].chunks(picture.width));
    let sum: u32 = rows
        .flat_map(|(a, b)| a.iter().zip(b))
        .map(|(&a, &b)| u32::from(a.abs_diff(b)).pow(2))
        .sum();
    f64::from(sum) / f64::from(frame.width() * frame.height())
}

#[test]
fn decoded_frames_look_like_the_source() {
    let (mut config, pictures) = pictures();
    config.bitrate = 2000;
    config.max_quantizer = 20;
    let mut encoder = Encoder::new(config).expect("the settings are valid");
    let mut decoder = Decoder::new(DecoderConfig::default());
    for (timestamp, picture) in (0..).zip(&pictures) {
        let image = picture.as_image().expect("the planes are complete");
        let packet = encoder
            .encode(&image, timestamp, 1, FrameFlags::default())
            .expect("the image is valid")
            .expect("frames are not dropped");
        assert_eq!((packet.timestamp, packet.duration), (timestamp, 1));
        assert_eq!(packet.is_key_frame, timestamp == 0);
        decoder.decode(packet.data).expect("the packet is valid");
        let error = luma_error(decoder.next_frame().expect("the frame is shown"), picture);
        assert!(error < 30.0, "frame {timestamp}: {error}");
    }
}

#[test]
fn single_pictures_are_key_frames() {
    let (_, pictures) = pictures();
    let mut errors = Vec::new();
    for q_index in [0, 1, 40, 80, 127] {
        let image = pictures[0].as_image().expect("the planes are complete");
        let packet = encode_key_frame(&image, q_index).expect("the picture is valid");
        let mut decoder = Decoder::new(DecoderConfig::default());
        decoder.decode(&packet).expect("the packet is valid");
        errors.push(luma_error(
            decoder.next_frame().expect("the frame is shown"),
            &pictures[0],
        ));
    }
    assert!(errors[0] < 1.0, "{errors:?}");
    assert!(errors.windows(2).all(|errors| errors[0] < errors[1]), "{errors:?}");
}

#[test]
fn single_pictures_that_are_not_valid_give_errors() {
    let image = |data, width| {
        let plane = ImagePlane { data, stride: 16384 };
        Image::new(width, 1, [plane; 3]).expect("the planes are complete")
    };
    let samples = vec![128; 16384];
    assert_eq!(
        encode_key_frame(&image(&samples, 16384), 0),
        Err(EncodeError::WrongSize)
    );
    assert_eq!(
        encode_key_frame(&image(&samples, 1), 128),
        Err(EncodeError::QuantizerOutOfRange)
    );
    assert!(encode_key_frame(&image(&samples, 1), 127).is_ok());
    assert!(encode_key_frame(&image(&samples, 16383), 127).is_ok());
}

#[test]
fn automatic_speed_works_with_the_real_clock() {
    let (mut config, pictures) = pictures();
    config.speed = Speed::Automatic(0);
    let mut encoder = Encoder::new(config).expect("the settings are valid");
    for (timestamp, picture) in (0..).zip(&pictures) {
        let image = picture.as_image().expect("the planes are complete");
        let packet = encoder.encode(&image, timestamp, 1, FrameFlags::default());
        assert!(packet.expect("the image is valid").is_some());
    }
}

#[test]
fn key_frames_can_be_forced() {
    let (config, pictures) = pictures();
    let mut encoder = Encoder::new(config).expect("the settings are valid");
    let mut flags = FrameFlags::default();
    for (timestamp, picture) in (0..).zip(&pictures) {
        flags.force_key_frame = timestamp == 7;
        let image = picture.as_image().expect("the planes are complete");
        let packet = encoder.encode(&image, timestamp, 1, flags).expect("the image is valid");
        let is_key_frame = packet.expect("frames are not dropped").is_key_frame;
        assert_eq!(is_key_frame, timestamp == 0 || timestamp == 7);
    }
}

#[test]
fn key_frames_are_automatic() {
    let (mut config, pictures) = pictures();
    config.max_key_frame_interval = 10;
    let mut encoder = Encoder::new(config).expect("the settings are valid");
    for (timestamp, picture) in (0..).zip(&pictures) {
        let image = picture.as_image().expect("the planes are complete");
        let packet = encoder.encode(&image, timestamp, 1, FrameFlags::default());
        let packet = packet.expect("the image is valid").expect("frames are not dropped");
        assert_eq!(packet.is_key_frame, timestamp % 10 == 0, "frame {timestamp}");
    }
}

#[test]
fn frames_are_dropped_when_the_bitrate_is_too_low() {
    let (mut config, pictures) = pictures();
    config.rate_control = RateControlMode::Cbr;
    config.bitrate = 1;
    config.drop_frame_threshold = 60;
    let mut encoder = Encoder::new(config).expect("the settings are valid");
    let mut dropped = 0;
    for (timestamp, picture) in (0..).zip(&pictures) {
        let image = picture.as_image().expect("the planes are complete");
        let packet = encoder.encode(&image, timestamp, 1, FrameFlags::default());
        dropped += usize::from(packet.expect("the image is valid").is_none());
    }
    assert!(dropped > 0);
}

#[test]
fn all_frames_are_dropped_without_a_bitrate() {
    let (mut config, pictures) = pictures();
    config.bitrate = 0;
    let mut encoder = Encoder::new(config).expect("the settings are valid");
    let mut flags = FrameFlags::default();
    flags.force_key_frame = true;
    for (timestamp, picture) in (0..).zip(&pictures) {
        let image = picture.as_image().expect("the planes are complete");
        let packet = encoder.encode(&image, timestamp, 1, flags);
        assert!(packet.expect("nothing is checked").is_none());
    }
}

/// Changes valid settings.
type Change = fn(&mut EncoderConfig);

#[test]
fn settings_out_of_range_are_refused() {
    let change = |change: Change| {
        let mut config = EncoderConfig::new(16, 16);
        change(&mut config);
        Encoder::new(config).map(drop)
    };
    assert_eq!(change(|_| {}), Ok(()));
    let cases: [(Change, &str); 11] = [
        (|config| config.width = 0, "size"),
        (|config| config.height = 16384, "size"),
        (
            |config| {
                config.timebase = Timebase {
                    numerator: 0,
                    denominator: 1,
                }
            },
            "timebase",
        ),
        (
            |config| {
                config.timebase = Timebase {
                    numerator: 1,
                    denominator: 0,
                }
            },
            "timebase",
        ),
        (|config| config.max_quantizer = 64, "quantizer range"),
        (
            |config| (config.min_quantizer, config.max_quantizer) = (11, 10),
            "quantizer range",
        ),
        (|config| config.drop_frame_threshold = 101, "drop frame threshold"),
        (|config| config.speed = Speed::Automatic(17), "speed"),
        (|config| config.speed = Speed::Fixed(3), "speed"),
        (|config| config.speed = Speed::Fixed(17), "speed"),
        (|config| config.timebase.numerator = 1_000_000_001, "timebase"),
    ];
    for (index, (case, setting)) in cases.into_iter().enumerate() {
        assert_eq!(change(case), Err(ConfigError::OutOfRange(setting)), "case {index}");
    }
}

#[test]
fn small_planes_are_refused() {
    let image = |width: u32, height: u32, luma: (usize, usize), chroma: (usize, usize)| {
        let samples = [0; 64];
        let plane = |(len, stride): (usize, usize)| ImagePlane {
            data: &samples[..len],
            stride,
        };
        Image::new(width, height, [plane(luma), plane(chroma), plane(chroma)]).map(drop)
    };
    assert_eq!(image(3, 3, (9, 3), (4, 2)), Ok(()));
    // The last row can be shorter than the stride.
    assert_eq!(image(3, 3, (11, 4), (5, 3)), Ok(()));
    let too_small = Err(EncodeError::PlaneTooSmall);
    assert_eq!(image(3, 3, (8, 3), (4, 2)), too_small);
    assert_eq!(image(3, 3, (9, 3), (3, 2)), too_small);
    assert_eq!(image(3, 3, (9, 2), (4, 2)), too_small);
    assert_eq!(image(0, 3, (9, 3), (4, 2)), too_small);
    assert_eq!(image(3, 0, (9, 3), (4, 2)), too_small);
    assert_eq!(image(3, u32::MAX, (9, 9), (4, 2)), too_small);
}

#[test]
fn encoder_is_usable_after_an_error() {
    let (config, pictures) = pictures();
    let mut encoder = Encoder::new(config).expect("the settings are valid");
    let image = pictures[0].as_image().expect("the planes are complete");
    let mut encode = |image: &Image<'_>, timestamp: i64, duration: u64, flags: FrameFlags| {
        encoder
            .encode(image, timestamp, duration, flags)
            .map(|packet| packet.is_some())
    };
    let none = FrameFlags::default();
    assert_eq!(encode(&image, 5, 1, none), Ok(true));
    assert_eq!(encode(&image, 6, 0, none), Err(EncodeError::ZeroDuration));
    assert_eq!(encode(&image, i64::MIN, 1, none), Err(EncodeError::TimeOutOfRange));
    assert_eq!(encode(&image, i64::MAX, 1, none), Err(EncodeError::TimeOutOfRange));
    assert_eq!(encode(&image, 6, u64::MAX, none), Err(EncodeError::TimeOutOfRange));

    let mut flags = none;
    flags.update_golden = true;
    flags.kept_references = References {
        golden: true,
        ..References::default()
    };
    assert_eq!(encode(&image, 6, 1, flags), Err(EncodeError::ConflictingFlags));

    let samples = [0];
    let plane = ImagePlane {
        data: &samples,
        stride: 1,
    };
    let other = Image::new(1, 1, [plane; 3]).expect("the planes are complete");
    assert_eq!(encode(&other, 6, 1, none), Err(EncodeError::WrongSize));
    assert_eq!(encode(&image, 6, 1, none), Ok(true));
}

/// In long frames, the best vector can be too long for its type.
#[test]
fn vectors_stay_in_range_in_long_frames() {
    // Size, then thickness of the stripes, which are parallel to the long side.
    for (width, height, thickness) in [(16, 4400, 9), (7072, 16, 8)] {
        let gradient = (0..height).flat_map(|y| (0..width).map(move |x| (x * 7 + y * 3) % 256));
        let gradient = gradient.map(|value| u8::try_from(value).expect("it is below 256"));
        let stripes = (0..height).flat_map(|y| (0..width).map(move |x| if width < height { x } else { y }));
        let stripes = stripes.map(|position| if position / thickness % 2 == 1 { 255 } else { 0 });

        let size = |size| u32::try_from(size).expect("the frame is small");
        let mut config = EncoderConfig::new(size(width), size(height));
        config.bitrate = 100_000;
        (config.min_quantizer, config.max_quantizer) = (0, 0);
        config.speed = Speed::Fixed(9);
        let mut encoder = Encoder::new(config).expect("the settings are valid");
        let mut decoder = Decoder::new(DecoderConfig::default());
        for (timestamp, luma) in (0..).zip([gradient.collect(), stripes.collect()]) {
            let chroma = vec![128; width / 2 * height / 2];
            let picture = Picture {
                width,
                height,
                planes: [luma, chroma.clone(), chroma],
            };
            let image = picture.as_image().expect("the planes are complete");
            let packet = encoder.encode(&image, timestamp, 1, FrameFlags::default());
            let packet = packet.expect("the image is valid").expect("frames are not dropped");
            decoder.decode(packet.data).expect("the packet is valid");
            let error = luma_error(decoder.next_frame().expect("the frame is shown"), &picture);
            assert!(error < 2.0, "{width}x{height}, frame {timestamp}: {error}");
        }
    }
}

#[test]
fn packets_tell_the_updated_references() {
    let (config, pictures) = pictures();
    let mut encoder = Encoder::new(config).expect("the settings are valid");
    let image = pictures[0].as_image().expect("the planes are complete");
    let mut encode = |timestamp: i64, flags: FrameFlags| {
        let packet = encoder.encode(&image, timestamp, 1, flags).expect("the image is valid");
        packet.map(|packet| packet.updated_references)
    };
    let references = |last, golden, alt_ref| References { last, golden, alt_ref };

    // A key frame updates all of them, even if the caller wants to keep some.
    let mut flags = FrameFlags::default();
    flags.kept_references = references(true, true, true);
    assert_eq!(encode(0, flags), Some(references(true, true, true)));
    assert_eq!(encode(1, flags), Some(references(false, false, false)));

    let mut flags = FrameFlags::default();
    flags.kept_references.last = true;
    flags.kept_references.alt_ref = true;
    flags.update_golden = true;
    assert_eq!(encode(2, flags), Some(references(false, true, false)));
}

/// Later timestamps are relative to the first one, and are refused if they are too far from it.
#[test]
fn refused_frames_set_the_origin_of_the_timestamps() {
    let (config, pictures) = pictures();
    let image = pictures[0].as_image().expect("the planes are complete");
    let samples = [0];
    let plane = ImagePlane {
        data: &samples,
        stride: 1,
    };
    let other = Image::new(1, 1, [plane; 3]).expect("the planes are complete");
    let none = FrameFlags::default();
    for (duration, error, is_origin) in [(1, EncodeError::WrongSize, true), (0, EncodeError::ZeroDuration, false)] {
        let mut encoder = Encoder::new(config.clone()).expect("the settings are valid");
        assert_eq!(encoder.encode(&other, 0, duration, none).map(drop), Err(error));
        let result = encoder
            .encode(&image, i64::MAX / 2, 1, none)
            .map(|packet| packet.is_some());
        let expected = if is_origin {
            Err(EncodeError::TimeOutOfRange)
        } else {
            Ok(true)
        };
        assert_eq!(result, expected);
    }
}
