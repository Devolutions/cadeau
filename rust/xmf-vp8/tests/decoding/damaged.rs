//! Damaged packets give errors, never panics, and the decoder continues with the next ones.

use xmf_vp8::{DecodeError, Decoder, DecoderConfig};

use crate::craft;
use crate::media::{damage, fixture, frame_md5, short_key_frames, Random, FIXTURES};

fn decoder() -> Decoder {
    Decoder::new(DecoderConfig::default())
}

#[test]
fn empty_packet_is_an_error_without_effect() {
    let packets = fixture("cadeau");
    let mut decoder = decoder();
    decoder.decode(&packets[0]).expect("the packet is valid");
    assert!(decoder.next_frame().is_some());
    assert_eq!(decoder.decode(&[]), Err(DecodeError::EmptyPacket));
    assert!(decoder.next_frame().is_none());
    assert_eq!(decoder.decode(&packets[1]), Ok(()));
}

#[test]
fn frame_is_returned_once() {
    let mut decoder = decoder();
    assert!(decoder.next_frame().is_none());
    decoder.decode(&fixture("cadeau")[0]).expect("the packet is valid");
    assert!(decoder.next_frame().is_some());
    assert!(decoder.next_frame().is_none());
}

#[test]
fn stream_must_start_with_a_key_frame() {
    let packets = fixture("cadeau");
    let mut decoder = decoder();
    assert_eq!(decoder.decode(&packets[1]), Err(DecodeError::KeyFrameRequired));
    assert_eq!(decoder.decode(&packets[0]), Ok(()));
    assert_eq!(decoder.decode(&packets[1]), Ok(()));
}

#[test]
fn incomplete_first_key_frame_is_an_error() {
    let packets = fixture("cadeau");
    let mut decoder = decoder();
    let truncated = &packets[0][..packets[0].len() / 2];
    assert!(matches!(decoder.decode(truncated), Err(DecodeError::Corrupt(_))));
    assert!(decoder.next_frame().is_none());
    assert_eq!(decoder.decode(&packets[1]), Err(DecodeError::KeyFrameRequired));
    // Later ones are accepted, as with libvpx.
    assert_eq!(decoder.decode(&packets[0]), Ok(()));
    assert_eq!(decoder.decode(truncated), Ok(()));
}

#[test]
fn decoding_continues_after_an_error() {
    let packets = fixture("cadeau");
    let mut decoder = decoder();
    decoder.decode(&packets[0]).expect("the packet is valid");
    let expected = decoder.next_frame().map(frame_md5);
    // Too short for a frame header.
    assert!(matches!(decoder.decode(&packets[1][..2]), Err(DecodeError::Corrupt(_))));
    assert_eq!(decoder.decode(&packets[2]), Ok(()));
    assert!(decoder.next_frame().is_some());

    assert_eq!(decoder.decode(&packets[0]), Ok(()));
    assert_eq!(decoder.next_frame().map(frame_md5), expected);
}

#[test]
fn invalid_key_frame_headers_are_errors() {
    let packet = &fixture("cadeau")[0];
    let mut without_start_code = packet.clone();
    without_start_code[3] = 0;
    assert!(matches!(
        decoder().decode(&without_start_code),
        Err(DecodeError::Unsupported(_))
    ));
    let mut without_width = packet.clone();
    without_width[6..8].fill(0);
    assert!(matches!(decoder().decode(&without_width), Err(DecodeError::Corrupt(_))));
}

#[test]
fn key_frames_that_end_in_their_header_are_errors() {
    let first = &fixture("cadeau")[0];
    for packet in short_key_frames().filter(|packet| packet.len() < 10) {
        assert_eq!(
            decoder().decode(&packet),
            Err(DecodeError::KeyFrameRequired),
            "{packet:?}"
        );

        let mut decoder = decoder();
        decoder.decode(first).expect("the packet is valid");
        let has_wrong_start_code = packet.len() > 6 && packet[3] != 0x9d;
        let result = decoder.decode(&packet);
        match result {
            Err(DecodeError::Unsupported(_)) => assert!(has_wrong_start_code, "{packet:?}"),
            Err(DecodeError::Corrupt(_)) => assert!(!has_wrong_start_code, "{packet:?}"),
            _ => panic!("{packet:?}: {result:?}"),
        }
    }
}

#[test]
fn frames_above_the_limit_are_refused() {
    let packets = fixture("cadeau");
    let decoder = |max_frame_pixels| {
        Decoder::new(DecoderConfig {
            max_frame_pixels,
            ..DecoderConfig::default()
        })
    };
    assert_eq!(decoder(176 * 144).decode(&packets[0]), Ok(()));
    let mut small = decoder(176 * 144 - 1);
    let error = DecodeError::FrameTooLarge {
        width: 176,
        height: 144,
    };
    assert_eq!(small.decode(&packets[0]), Err(error));
    assert_eq!(small.decode(&packets[1]), Err(DecodeError::KeyFrameRequired));

    // The largest size, after a frame that was accepted.
    let mut packet = packets[0].clone();
    packet[6..10].fill(0xff);
    let mut decoder = Decoder::new(DecoderConfig::default());
    decoder.decode(&packets[0]).expect("the packet is valid");
    let error = DecodeError::FrameTooLarge {
        width: 16383,
        height: 16383,
    };
    assert_eq!(decoder.decode(&packet), Err(error));
    assert_eq!(decoder.decode(&packets[1]), Err(DecodeError::KeyFrameRequired));
    assert_eq!(decoder.decode(&packets[0]), Ok(()));
}

/// Small limit, because damage can change the size of the frames and large ones are slow in debug builds.
fn decode_all(packets: &[Vec<u8>]) {
    let mut decoder = Decoder::new(DecoderConfig {
        max_frame_pixels: 512 * 512,
        ..DecoderConfig::default()
    });
    for packet in packets {
        // Whether there is an error does not matter here.
        let _ = decoder.decode(packet);
        let _ = decoder.next_frame().map(frame_md5);
    }
}

#[test]
fn damaged_streams_do_not_panic() {
    let streams = FIXTURES.map(fixture);
    for seed in 0..100 {
        let mut random = Random::new(seed);
        let mut packets = streams[random.below(streams.len())].clone();
        damage(&mut packets, &mut random);
        decode_all(&packets);
    }
}

#[test]
fn damaged_crafted_streams_do_not_panic() {
    for seed in 0..400 {
        let mut random = Random::new(seed);
        let mut packets = craft::stream(&mut random, 48);
        damage(&mut packets, &mut random);
        decode_all(&packets);
    }
}

#[test]
fn random_packets_do_not_panic() {
    let key_frame = &fixture("cadeau")[0];
    for seed in 0..400 {
        let mut random = Random::new(seed);
        let mut packet: Vec<u8> = (0..=random.below(2000)).map(|_| random.byte()).collect();
        // Half of the packets start with a valid frame header.
        if random.one_in(2) {
            let len = packet.len().min(10);
            packet[..len].copy_from_slice(&key_frame[..len]);
        }
        decode_all(&[key_frame.clone(), packet.clone(), packet]);
    }
}
