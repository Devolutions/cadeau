//! Tests of the frames whose first partition is too large. Most of them lower the limit, so that the frames can be small.

use crate::common::modes::MbMode;
use crate::encoder::bitstream::MAX_FIRST_PARTITION_LEN;
use crate::encoder::mode_decision::AllowedModes;
use crate::encoder::{EncodeError, Encoder, EncoderConfig, FrameFlags, Image, ImagePlane, ScreenContent, Speed};
use crate::{Decoder, DecoderConfig};

const FRAMES: u32 = 5;

fn new_encoder(config: &EncoderConfig, max_first_partition_len: usize) -> Encoder {
    let mut encoder = Encoder::new(config.clone()).expect("the settings are valid");
    encoder.frame_encoder.max_first_partition_len = max_first_partition_len;
    encoder
}

/// Settings of small frames.
fn configs() -> [EncoderConfig; 4] {
    [
        (4, ScreenContent::Off),
        (8, ScreenContent::On),
        (12, ScreenContent::LimitOvershoot),
        (16, ScreenContent::Off),
    ]
    .map(|(speed, screen_content)| {
        let mut config = EncoderConfig::new(320, 192);
        config.speed = Speed::Fixed(speed);
        config.screen_content = screen_content;
        config.bitrate = 20_000;
        config
    })
}

/// A number that depends on a position.
fn noise(x: usize, y: usize, seed: u32) -> u8 {
    let mut hash = (y as u32 * 0x1_0001 + x as u32).wrapping_mul(0x9e37_79b1) ^ seed.wrapping_mul(0x85eb_ca77);
    hash = (hash ^ hash >> 15).wrapping_mul(0xc2b2_ae3d);
    (hash >> 24) as u8
}

/// Noise, whose lower half moves a little and stays similar.
fn small_sample((x, y): (usize, usize), height: usize, plane: u32, time: u32) -> u8 {
    if y < height / 2 {
        noise(x, y, plane + time * 8)
    } else {
        noise(x + time as usize * 3, y, plane)
    }
}

/// Encodes a picture made of samples, which depend on the position, the height of the plane, the plane and the time.
/// Returns the packet, or `None` if it was dropped.
fn encode(
    encoder: &mut Encoder,
    time: u32,
    sample: impl Fn((usize, usize), usize, u32, u32) -> u8,
) -> Result<Option<Vec<u8>>, EncodeError> {
    encode_with_flags(encoder, time, sample, FrameFlags::default())
}

fn encode_with_flags(
    encoder: &mut Encoder,
    time: u32,
    sample: impl Fn((usize, usize), usize, u32, u32) -> u8,
    flags: FrameFlags,
) -> Result<Option<Vec<u8>>, EncodeError> {
    let (width, height) = (encoder.config().width, encoder.config().height);
    let planes = [0, 1, 1].map(|shift| {
        (
            (width as usize).div_ceil(1 << shift),
            (height as usize).div_ceil(1 << shift),
        )
    });
    let sample = &sample;
    let samples = [0, 1, 2].map(|p| {
        let (width, height) = planes[p];
        (0..height)
            .flat_map(|y| (0..width).map(move |x| sample((x, y), height, p as u32, time)))
            .collect::<Vec<u8>>()
    });
    let image_planes = [0, 1, 2].map(|p| ImagePlane {
        data: &samples[p],
        stride: planes[p].0,
    });
    let image = Image::new(width, height, image_planes)?;
    let packet = encoder.encode(&image, time.into(), 1, flags)?;
    Ok(packet.map(|packet| packet.data.to_vec()))
}

fn first_partition_len(packet: &[u8]) -> usize {
    (u32::from_le_bytes([packet[0], packet[1], packet[2], 0]) >> 5) as usize
}

/// Checks that the decoder has the same picture as the encoder, which predicts the next frames from it.
fn check_decoded(decoder: &mut Decoder, encoder: &Encoder, packet: &[u8]) {
    decoder.decode(packet).expect("the packet is valid");
    let frame = decoder.next_frame().expect("the frame is shown");
    let expected = encoder.frame_encoder.last_frame();
    for (plane, expected) in frame.planes().iter().zip(&expected.planes) {
        for (y, row) in plane.rows().enumerate() {
            assert!(row == &expected.data[expected.at(0, y)..][..row.len()], "row {y}");
        }
    }
}

#[test]
fn frames_with_large_partitions_use_fewer_modes() {
    // The key frames need 1446 bytes, 911 without 4x4 modes and 902 with the cheapest mode. For the inter frames, this is
    // about 840 to 1070 without a limit, and up to about 820 with the cheapest mode.
    for (key_limit, inter_limit) in [(1445, 1000), (911, 848), (905, 830)] {
        let mut smaller_frames = [0; 2];
        for config in configs() {
            let mut unlimited = new_encoder(&config, usize::MAX);
            let mut encoder = new_encoder(&config, 0);
            let mut decoder = Decoder::new(DecoderConfig::default());
            for time in 0..FRAMES {
                let limit = if time == 0 { key_limit } else { inter_limit };
                encoder.frame_encoder.max_first_partition_len = limit;
                let packet = encode(&mut encoder, time, small_sample).expect("the cheapest modes are enough");
                let expected = encode(&mut unlimited, time, small_sample).expect("there is no limit");
                if expected.is_some_and(|packet| first_partition_len(&packet) > limit) {
                    smaller_frames[usize::from(time > 0)] += 1;
                }
                if let Some(packet) = packet {
                    assert!(first_partition_len(&packet) <= limit);
                    check_decoded(&mut decoder, &encoder, &packet);
                }
            }
        }
        // Key frames, then inter frames.
        assert!(smaller_frames[0] == 4 && smaller_frames[1] > 0, "{smaller_frames:?}");
    }
}

#[test]
fn attempts_only_use_the_allowed_modes() {
    let is_cheapest = |mode| matches!(mode, MbMode::Dc | MbMode::ZeroMv);
    for config in configs() {
        let (mut block_mbs, mut other_mbs) = (0, 0);
        for allowed_modes in [
            &[AllowedModes::All],
            &[AllowedModes::WholeMacroblocks],
            &[AllowedModes::Cheapest],
        ] {
            let mut encoder = new_encoder(&config, usize::MAX);
            encoder.frame_encoder.attempts = allowed_modes;
            for time in 0..FRAMES {
                encode(&mut encoder, time, small_sample).expect("there is no limit");
                let modes = || encoder.frame_encoder.modes();
                let blocks = modes().filter(|&mode| mode == MbMode::Blocks).count();
                match allowed_modes {
                    [AllowedModes::All] => block_mbs += blocks,
                    [AllowedModes::WholeMacroblocks] => {
                        assert_eq!(blocks, 0);
                        other_mbs += modes().filter(|&mode| !is_cheapest(mode)).count();
                    }
                    [AllowedModes::Cheapest] => assert!(modes().all(is_cheapest)),
                }
            }
        }
        assert!(block_mbs > 0 && other_mbs > 0, "{config:?}");
    }
}

/// The attempts that fail do not change the result, which is the same as with only the last one.
#[test]
fn attempts_start_from_the_same_state() {
    for config in configs() {
        let mut last_key_frame_len = usize::MAX;
        for (allowed_modes, min_compared_frames) in [
            (&[AllowedModes::WholeMacroblocks], FRAMES),
            (&[AllowedModes::Cheapest], 1),
        ] {
            let mut expected = new_encoder(&config, usize::MAX);
            expected.frame_encoder.attempts = allowed_modes;
            let mut encoder = new_encoder(&config, usize::MAX);
            for time in 0..FRAMES {
                let expected_packet = encode(&mut expected, time, small_sample).expect("there is no limit");
                let len = expected_packet.as_deref().map_or(usize::MAX, first_partition_len);
                if time == 0 {
                    assert!(len < last_key_frame_len, "{len} bytes with {allowed_modes:?}");
                    last_key_frame_len = len;
                }
                encoder.frame_encoder.max_first_partition_len = len;
                let packet = encode(&mut encoder, time, small_sample).expect("the last attempt is small enough");
                if packet != expected_packet {
                    // An attempt with more modes was small enough. What follows cannot be compared.
                    assert!(
                        time >= min_compared_frames,
                        "{config:?}, {allowed_modes:?}, frame {time}"
                    );
                    break;
                }
                assert!(
                    encoder.frame_encoder.checkpoint() == expected.frame_encoder.checkpoint(),
                    "{config:?}, {allowed_modes:?}, frame {time}"
                );
            }
        }
    }
}

#[test]
fn encoder_forgets_the_frames_that_are_too_large() {
    // Each row of macroblocks moves by its own distance, so that the probabilities of the vectors change.
    let sample = |(x, y): (usize, usize), height, plane, time| {
        let row = y * 12 / height;
        noise((x + time as usize * (row * 5 % 13)) / 3, y / 3, plane)
    };
    let mut flags = FrameFlags::default();
    flags.unused_references.golden = true;
    flags.kept_references.last = true;
    for config in configs() {
        let mut expected = new_encoder(&config, MAX_FIRST_PARTITION_LEN);
        let mut encoder = new_encoder(&config, MAX_FIRST_PARTITION_LEN);
        for time in 0..FRAMES {
            let start = encoder.frame_encoder.checkpoint();
            encoder.frame_encoder.max_first_partition_len = 10;
            let result = encode_with_flags(&mut encoder, time, sample, flags);
            assert_eq!(result, Err(EncodeError::TooManyModeBits));
            assert!(encoder.frame_encoder.checkpoint() == start, "{config:?}, frame {time}");
            encoder.frame_encoder.max_first_partition_len = MAX_FIRST_PARTITION_LEN;
            let packet = encode(&mut encoder, time, sample);
            assert!(
                packet == encode(&mut expected, time, sample),
                "{config:?}, frame {time}"
            );
        }
    }
}

#[test]
fn first_partitions_can_have_the_largest_size() {
    for config in configs() {
        let expected = encode(&mut new_encoder(&config, usize::MAX), 0, small_sample)
            .expect("there is no limit")
            .expect("key frames are not dropped");
        let mut encoder = new_encoder(&config, first_partition_len(&expected));
        assert!(encode(&mut encoder, 0, small_sample) == Ok(Some(expected)));
    }
}

/// The same with the real limit.
#[test]
#[cfg_attr(debug_assertions, ignore = "takes minutes without optimizations")]
fn large_frames_of_noise_can_be_decoded() {
    let mut config = EncoderConfig::new(8192, 4352);
    config.speed = Speed::Fixed(4);
    config.bitrate = 100_000;
    // Each 4x4 block has its own color. The last frame is similar to the one before.
    let sample = |(x, y): (usize, usize), _, plane, time: u32| noise(x / 4, y / 4, plane + time.min(1) * 8);
    let mut encoder = new_encoder(&config, MAX_FIRST_PARTITION_LEN);
    let mut unlimited = new_encoder(&config, usize::MAX);
    let mut decoder = Decoder::new(DecoderConfig::default());
    for time in 0..3 {
        let packet = encode(&mut encoder, time, sample)
            .expect("the cheapest modes are enough")
            .expect("frames are not dropped");
        check_decoded(&mut decoder, &encoder, &packet);
        if time == 0 {
            let truncated = encode(&mut unlimited, time, sample).expect("there is no limit");
            assert!(
                truncated.is_some_and(|truncated| truncated != packet),
                "the frame is too simple"
            );
        }
    }
}
