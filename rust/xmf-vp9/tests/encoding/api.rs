//! Behavior of the encoder that does not depend on libvpx.

use xmf_vp9::{
    ChromaFormat, ColorRange, ColorSpace, ConfigError, Decoder, DecoderConfig, EncodeError, Encoder, EncoderConfig,
    FrameFlags, Image, ImagePlane, References, Speed, Timebase,
};

use crate::picture::Picture;
use crate::scene;

const WIDTH: u32 = 80;
const HEIGHT: u32 = 50;

fn encoder(change: impl FnOnce(&mut EncoderConfig)) -> Encoder {
    let mut config = EncoderConfig::new(WIDTH, HEIGHT);
    config.speed = Speed::Six;
    change(&mut config);
    Encoder::new(config).expect("the settings are valid")
}

fn picture(time: usize) -> Picture {
    Picture::new(WIDTH, HEIGHT, time)
}

#[test]
fn decoded_frames_look_like_the_source() {
    for speed in [Speed::Four, Speed::Six, Speed::Nine] {
        let mut encoder = encoder(|config| {
            (config.speed, config.bitrate, config.max_quantizer) = (speed, 5000, 10);
        });
        let mut decoder = Decoder::new(DecoderConfig::default());
        for time in 0..12 {
            let source = picture(time);
            let timestamp = i64::try_from(time).expect("small");
            let packet = encoder
                .encode(&source.as_image(), timestamp, 1, FrameFlags::default())
                .expect("the image is valid")
                .expect("frames are not dropped");
            assert_eq!((packet.timestamp, packet.duration), (timestamp, 1));
            assert_eq!(packet.is_key_frame, time == 0);
            decoder.decode(packet.data).expect("the packet is valid");
            let frame = decoder.next_frame().expect("the frame is shown");
            assert_eq!((frame.width(), frame.height()), (WIDTH, HEIGHT));

            let planes = frame.planes();
            let samples = planes.iter().flat_map(|plane| plane.rows()).flatten();
            let sum: u32 = samples
                .zip(source.samples())
                .map(|(&a, &b)| u32::from(a.abs_diff(b)).pow(2))
                .sum();
            let error = f64::from(sum) / f64::from(WIDTH * HEIGHT * 3 / 2);
            assert!(error < 12.0, "{speed:?}, frame {time}: {error}");
        }
    }
}

/// The players need them, but the samples do not depend on them.
#[test]
fn colors_are_written_in_key_frames() {
    let source = picture(0);
    let encode = |color_space, color_range| {
        let mut encoder = encoder(|config| (config.color_space, config.color_range) = (color_space, color_range));
        let packet = encoder.encode(&source.as_image(), 0, 1, FrameFlags::default());
        let packet = packet.expect("the image is valid").expect("frames are not dropped");
        let mut decoder = Decoder::new(DecoderConfig::default());
        decoder.decode(packet.data).expect("the packet is valid");
        let frame = decoder.next_frame().expect("the frame is shown");
        assert_eq!((frame.color_space(), frame.color_range()), (color_space, color_range));
        packet.data.to_vec()
    };
    let default = encode(ColorSpace::Unknown, ColorRange::Studio);
    for color_space in [ColorSpace::Bt601, ColorSpace::Bt709, ColorSpace::Bt2020] {
        for color_range in [ColorRange::Studio, ColorRange::Full] {
            let packet = encode(color_space, color_range);
            assert_eq!(packet.len(), default.len());
            let changed: Vec<_> = (0..packet.len()).filter(|&i| packet[i] != default[i]).collect();
            assert_eq!(changed, [4]);
        }
    }
}

#[test]
fn full_color_is_kept() {
    for speed in [Speed::Four, Speed::Six, Speed::Nine] {
        let mut encoder = encoder(|config| {
            config.chroma_format = ChromaFormat::I444;
            (config.speed, config.bitrate, config.max_quantizer) = (speed, 5000, 0);
        });
        let mut decoder = Decoder::new(DecoderConfig::default());
        for time in 0..4 {
            let source = Picture::colored(WIDTH, HEIGHT, time);
            let timestamp = i64::try_from(time).expect("small");
            let packet = encoder.encode(&source.as_image(), timestamp, 1, FrameFlags::default());
            let packet = packet.expect("the image is valid").expect("frames are not dropped");
            decoder.decode(packet.data).expect("the packet is valid");
            let frame = decoder.next_frame().expect("the frame is shown");
            assert_eq!(frame.chroma_format(), ChromaFormat::I444);
            let planes = frame.planes();
            let samples = planes.iter().flat_map(|plane| plane.rows()).flatten();
            assert!(samples.eq(source.samples()), "{speed:?}, frame {time}");
        }
    }
}

#[test]
fn other_chroma_formats_are_refused() {
    for format in [ChromaFormat::I422, ChromaFormat::I440] {
        let mut config = EncoderConfig::new(16, 16);
        config.chroma_format = format;
        let result = Encoder::new(config).map(drop);
        assert_eq!(result, Err(ConfigError::UnsupportedChromaFormat(format)));
    }
    let mut encoder = encoder(|config| config.chroma_format = ChromaFormat::I444);
    let mut encode = |picture: &Picture| {
        let packet = encoder.encode(&picture.as_image(), 0, 1, FrameFlags::default());
        packet.map(|packet| packet.is_some())
    };
    assert_eq!(encode(&picture(0)), Err(EncodeError::WrongChromaFormat));
    assert_eq!(encode(&Picture::colored(WIDTH, HEIGHT, 0)), Ok(true));
}

/// The frames must not depend on the number of threads of the decoder.
#[test]
fn frames_with_several_tile_columns_can_be_decoded() {
    let (width, height) = (1100, 40);
    let mut config = EncoderConfig::new(width, height);
    (config.speed, config.bitrate) = (Speed::Nine, 3000);
    let mut encoder = Encoder::new(config).expect("the settings are valid");
    let mut decoders = [1, 4].map(|threads| {
        Decoder::new(DecoderConfig {
            threads,
            ..DecoderConfig::default()
        })
    });
    for time in 0..4 {
        let source = Picture::new(width, height, time);
        let timestamp = i64::try_from(time).expect("small");
        let packet = encoder.encode(&source.as_image(), timestamp, 1, FrameFlags::default());
        let packet = packet.expect("the image is valid").expect("frames are not dropped");
        let frames = decoders.each_mut().map(|decoder| {
            decoder.decode(packet.data).expect("the packet is valid");
            decoder.next_frame().expect("the frame is shown").clone()
        });
        assert!(frames[0] == frames[1], "frame {time}");
    }
}

#[test]
fn flags_choose_the_updated_references() {
    let mut encoder = encoder(|_| {});
    let mut encode = |time: usize, flags: FrameFlags| {
        let packet = encoder.encode(&picture(time).as_image(), i64::try_from(time).expect("small"), 1, flags);
        let packet = packet.expect("the image is valid").expect("frames are not dropped");
        (packet.is_key_frame, packet.updated_references)
    };
    let none = References::default();
    let all = References {
        last: true,
        golden: true,
        alt_ref: true,
    };
    assert_eq!(encode(0, FrameFlags::default()), (true, all));

    let mut flags = FrameFlags::default();
    flags.kept_references = all;
    assert_eq!(encode(1, flags), (false, none));

    flags = FrameFlags::default();
    flags.update_golden = true;
    flags.kept_references = References { last: true, ..none };
    assert_eq!(encode(2, flags), (false, References { last: false, ..all }));

    flags = FrameFlags::default();
    flags.force_key_frame = true;
    flags.kept_references = all;
    assert_eq!(encode(3, flags), (true, all));
}

#[test]
fn frames_are_dropped_when_the_bitrate_is_too_low() {
    let mut encoder = encoder(|config| (config.bitrate, config.drop_frame_threshold) = (1, 60));
    let mut dropped = 0;
    for time in 0..30 {
        let timestamp = i64::try_from(time).expect("small");
        let packet = encoder.encode(&picture(time).as_image(), timestamp, 1, FrameFlags::default());
        dropped += usize::from(packet.expect("the image is valid").is_none());
    }
    assert!(dropped > 0);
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
    let cases: [(Change, &str); 13] = [
        (|config| config.width = 0, "size"),
        (|config| config.height = 65536, "size"),
        (|config| config.timebase.numerator = 0, "timebase"),
        (|config| config.timebase.denominator = 0, "timebase"),
        (|config| config.timebase.numerator = 1_000_000_001, "timebase"),
        (|config| config.max_quantizer = 64, "quantizer range"),
        (
            |config| (config.min_quantizer, config.max_quantizer) = (11, 10),
            "quantizer range",
        ),
        (|config| config.drop_frame_threshold = 101, "drop frame threshold"),
        (|config| config.color_space = ColorSpace::Srgb, "color space"),
        (|config| config.color_space = ColorSpace::Reserved, "color space"),
        (|config| config.tile_columns_log2 = 7, "tile columns"),
        (|config| config.threads = 0, "threads"),
        (|config| config.threads = 65, "threads"),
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

    // Chroma planes with half the width, half the height, or neither.
    for (format, len) in [
        (ChromaFormat::I422, 6),
        (ChromaFormat::I440, 6),
        (ChromaFormat::I444, 9),
    ] {
        let image = |len: usize| {
            let stride = if format == ChromaFormat::I422 { 2 } else { 3 };
            let [luma, chroma] = [(9, 3), (len, stride)].map(|(len, stride)| ImagePlane {
                data: &[0; 9][..len],
                stride,
            });
            Image::with_chroma_format(3, 3, format, [luma, chroma, chroma]).map(drop)
        };
        assert_eq!(image(len), Ok(()), "{format:?}");
        assert_eq!(image(len - 1), too_small, "{format:?}");
    }
}

/// The packets only depend on the visible samples.
#[test]
fn padding_is_ignored() {
    let samples: Vec<u8> = (0..48).collect();
    let mut other = samples.clone();
    for row in other.chunks_mut(8) {
        row[5..].fill(200);
    }
    let encode = |samples: &[u8]| {
        let plane = |data| ImagePlane { data, stride: 8 };
        let planes = [plane(samples), plane(samples), plane(samples)];
        let image = Image::new(5, 6, planes).expect("the planes are complete");
        let mut encoder = Encoder::new(EncoderConfig::new(5, 6)).expect("the settings are valid");
        let packet = encoder.encode(&image, 0, 1, FrameFlags::default());
        packet
            .expect("the image is valid")
            .expect("the first frame is not dropped")
            .data
            .to_vec()
    };
    assert_eq!(encode(&samples), encode(&other));
}

#[test]
fn encoder_is_usable_after_an_error() {
    let mut encoder = encoder(|_| {});
    let picture = picture(0);
    let image = picture.as_image();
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

/// The encoder rounds the times to 100 ns. This does not matter if the unit is longer.
#[test]
fn timestamps_are_kept() {
    for (numerator, denominator, error) in [(1, 1000, 0), (1001, 30000, 0), (1, 90000, 0), (1, 1_000_000_000, 99)] {
        let mut encoder = encoder(|config| config.timebase = Timebase { numerator, denominator });
        for timestamp in [100, 103, 160, 900_001] {
            let packet = encoder.encode(&picture(0).as_image(), timestamp, 3, FrameFlags::default());
            let packet = packet.expect("the image is valid").expect("frames are not dropped");
            assert!(packet.timestamp.abs_diff(timestamp) <= error, "{timestamp}: {packet:?}");
            assert!(packet.duration.abs_diff(3) <= error, "{packet:?}");
        }
    }
}

/// The first timestamp is the origin, and can be anything. The next ones are refused if they are centuries later.
#[test]
fn extreme_timestamps_do_not_panic() {
    const CENTURIES: i64 = 1_000_000_000_000_000;
    let picture = picture(0);
    for first in [i64::MIN, i64::MIN / 2, 0, i64::MAX / 2, i64::MAX - 1] {
        for unit in [1, 1_000_000_000] {
            let mut encoder = encoder(|config| config.timebase.numerator = unit);
            for timestamp in [first, i64::MAX, i64::MIN, CENTURIES, -CENTURIES, first, 0, first] {
                for duration in [1, 1 << 40, u64::MAX, 1] {
                    let result = encoder.encode(&picture.as_image(), timestamp, duration, FrameFlags::default());
                    assert!(matches!(result, Ok(_) | Err(EncodeError::TimeOutOfRange)), "{result:?}");
                }
            }
        }
    }
}

#[test]
fn noise_is_lossless() {
    let (width, height) = (1100, 130);
    for speed in [Speed::Four, Speed::Six, Speed::Nine] {
        for threads in [1, 4] {
            let mut config = EncoderConfig::new(width, height);
            (config.speed, config.threads) = (speed, threads);
            (config.bitrate, config.max_quantizer) = (1_000_000, 0);
            let mut encoder = Encoder::new(config).expect("the settings are valid");
            let mut decoder = Decoder::new(DecoderConfig::default());
            for time in 0..2 {
                let source = Picture::with_content(width, height, time, scene::all_noise);
                let timestamp = i64::try_from(time).expect("small");
                let packet = encoder.encode(&source.as_image(), timestamp, 1, FrameFlags::default());
                let packet = packet.expect("the image is valid").expect("frames are not dropped");
                assert!(packet.data.len() >= source.samples().len());
                decoder.decode(packet.data).expect("the packet is valid");
                let frame = decoder.next_frame().expect("the frame is shown");
                let planes = frame.planes();
                let samples = planes.iter().flat_map(|plane| plane.rows()).flatten();
                assert!(
                    samples.eq(source.samples()),
                    "{speed:?}, {threads} threads, frame {time}"
                );
            }
        }
    }
}
