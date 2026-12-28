//! Damaged packets give errors, never panics, and the decoder recovers at the next key frame.

use xmf_vp9::{DecodeError, Decoder, DecoderConfig};

use crate::craft::{inter_frame, key_frame, Prediction, LONGEST_MOTIONS};
use crate::media::{damage, decoder, fixture, frame_md5, Random, FIXTURES};

#[test]
fn empty_packet_is_an_error_without_effect() {
    let packets = fixture("cadeau");
    let mut decoder = decoder(1);
    decoder.decode(&packets[0]).expect("the packet is valid");
    assert_eq!(decoder.decode(&[]), Err(DecodeError::EmptyPacket));
    assert!(decoder.next_frame().is_none());
    assert_eq!(decoder.decode(&packets[1]), Ok(()));
}

#[test]
fn stream_must_start_with_a_key_frame() {
    let packets = fixture("cadeau");
    let mut decoder = decoder(1);
    assert_eq!(decoder.decode(&packets[1]), Err(DecodeError::KeyFrameRequired));
    // Show a frame that does not exist.
    assert_eq!(decoder.decode(&[0b1000_1000]), Err(DecodeError::KeyFrameRequired));
    assert_eq!(decoder.decode(&packets[0]), Ok(()));
    assert_eq!(decoder.decode(&packets[1]), Ok(()));
}

#[test]
fn decoder_recovers_at_the_next_key_frame() {
    let packets = fixture("cadeau");
    let mut decoder = decoder(1);
    decoder.decode(&packets[0]).expect("the packet is valid");
    let expected = decoder.next_frame().map(frame_md5);

    let truncated = &packets[1][..packets[1].len() / 2];
    assert!(matches!(decoder.decode(truncated), Err(DecodeError::Corrupt(_))));
    assert!(decoder.next_frame().is_none());
    assert_eq!(decoder.decode(&packets[2]), Err(DecodeError::KeyFrameRequired));
    // Showing an old frame is accepted but gives nothing, as in libvpx.
    assert_eq!(decoder.decode(&[0b1000_1000]), Ok(()));
    assert!(decoder.next_frame().is_none());

    assert_eq!(decoder.decode(&packets[0]), Ok(()));
    assert_eq!(decoder.next_frame().map(frame_md5), expected);
    assert_eq!(decoder.decode(&packets[1]), Ok(()));
}

#[test]
fn too_long_motion_vectors_are_errors() {
    for prediction in [Prediction::Single, Prediction::Split, Prediction::Compound] {
        for (motion, is_valid) in LONGEST_MOTIONS {
            let mut decoder = decoder(1);
            decoder.decode(&key_frame()).expect("the packet is valid");
            let result = decoder.decode(&inter_frame(prediction, motion));
            if is_valid {
                assert_eq!(result, Ok(()), "{prediction:?}, {motion:?}");
            } else {
                assert!(
                    matches!(result, Err(DecodeError::Corrupt(_))),
                    "{prediction:?}, {motion:?}: {result:?}"
                );
            }
        }
    }
}

#[test]
fn frames_above_the_limit_are_refused() {
    let packet = &fixture("cadeau")[0];
    let decode = |max_frame_pixels| {
        Decoder::new(DecoderConfig {
            max_frame_pixels,
            ..DecoderConfig::default()
        })
        .decode(packet)
    };
    let error = DecodeError::FrameTooLarge {
        width: 176,
        height: 144,
    };
    assert_eq!(decode(176 * 144), Ok(()));
    assert_eq!(decode(176 * 144 - 1), Err(error));

    // The same frame header, with the largest size: 65536 x 65536. It starts after the 3 bytes of the sync code, the
    // color space (3 bits) and the color range (1 bit).
    let mut packet = packet.clone();
    packet[4] |= 0x0f;
    packet[5..8].fill(0xff);
    packet[8] |= 0xf0;
    let error = DecodeError::FrameTooLarge {
        width: 65536,
        height: 65536,
    };
    assert_eq!(decoder(1).decode(&packet), Err(error));
}

#[test]
fn truncated_key_frames_are_errors() {
    for name in FIXTURES {
        let packet = &fixture(name)[0];
        for len in (0..packet.len().min(200)).chain((200..packet.len() * 9 / 10).step_by(97)) {
            let mut decoder = decoder(1);
            assert!(decoder.decode(&packet[..len]).is_err(), "{name}, {len} bytes");
            assert!(decoder.next_frame().is_none(), "{name}, {len} bytes");
        }
    }
}

#[test]
fn damaged_streams_do_not_panic() {
    let streams = FIXTURES.map(fixture);
    for seed in 1..400 {
        let mut random = Random(seed);
        let mut packets = streams[random.below(streams.len())].clone();
        damage(&mut packets, &mut random);
        let mut decoder = decoder(1 + random.below(3));
        for packet in &packets {
            let result = decoder.decode(packet);
            assert!(result.is_ok() || decoder.next_frame().is_none(), "seed {seed}");
        }
    }
}

#[test]
fn random_packets_do_not_panic() {
    let key_frame = &fixture("cadeau")[0];
    for seed in 1..400 {
        let mut random = Random(seed);
        let mut packet: Vec<u8> = (0..=random.below(2000)).map(|_| random.byte()).collect();
        // Half of the packets start with a valid frame header.
        if random.below(2) == 0 {
            let len = packet.len().min(10);
            packet[..len].copy_from_slice(&key_frame[..len]);
        }
        let mut decoder = decoder(1);
        let _ = decoder.decode(&packet);
        let _ = decoder.decode(&packet);
    }
}
