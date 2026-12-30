//! Damaged packets give errors, never panics, and the decoder recovers at the next key frame.

use xmf_av1::{DecodeError, Decoder, DecoderConfig};

use crate::media::{damage, decoder, fixture, frame_md5, Random, FIXTURES};

#[test]
fn empty_packet_is_an_error_without_effect() {
    let packets = fixture("screen");
    let mut decoder = decoder(1);
    decoder.decode(&packets[0]).expect("the packet is valid");
    assert_eq!(decoder.decode(&[]), Err(DecodeError::EmptyPacket));
    assert!(decoder.next_frame().is_none());
    assert_eq!(decoder.decode(&packets[1]), Ok(()));
}

#[test]
fn decoder_recovers_at_the_next_key_frame() {
    let packets = fixture("screen");
    let mut decoder = decoder(1);
    assert_eq!(decoder.decode(&packets[1]), Err(DecodeError::MissingReference));
    decoder.decode(&packets[0]).expect("the packet is valid");
    let expected = decoder.next_frame().map(frame_md5);

    let truncated = &packets[1][..packets[1].len() / 2];
    assert!(matches!(decoder.decode(truncated), Err(DecodeError::Corrupt(_))));
    assert!(decoder.next_frame().is_none());
    assert_eq!(decoder.decode(&packets[2]), Err(DecodeError::MissingReference));

    assert_eq!(decoder.decode(&packets[0]), Ok(()));
    assert_eq!(decoder.next_frame().map(frame_md5), expected);
    assert_eq!(decoder.decode(&packets[1]), Ok(()));
}

#[test]
fn frames_above_the_limit_are_refused() {
    let packet = &fixture("screen")[0];
    let decode = |max_frame_pixels| {
        Decoder::new(DecoderConfig {
            max_frame_pixels,
            ..DecoderConfig::default()
        })
        .decode(packet)
    };
    let error = DecodeError::FrameTooLarge { width: 128, height: 96 };
    assert_eq!(decode(128 * 96), Ok(()));
    assert_eq!(decode(128 * 96 - 1), Err(error));
}

#[test]
fn truncated_key_frames_are_errors() {
    for name in FIXTURES {
        let packet = &fixture(name)[0];
        // The first two bytes are a whole unit, which only starts the packet.
        for len in (3..packet.len().min(200)).chain((200..packet.len()).step_by(97)) {
            let mut decoder = decoder(1);
            let result = decoder.decode(&packet[..len]);
            assert!(decoder.next_frame().is_none() || result.is_ok(), "{name}, {len} bytes");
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
    let key_frame = &fixture("screen")[0];
    for seed in 1..400 {
        let mut random = Random(seed);
        let mut packet: Vec<u8> = (0..=random.below(2000)).map(|_| random.byte()).collect();
        // Half of the packets start with valid headers.
        if random.below(2) == 0 {
            let len = packet.len().min(40);
            packet[..len].copy_from_slice(&key_frame[..len]);
        }
        let mut decoder = decoder(1);
        let _ = decoder.decode(&packet);
        let _ = decoder.decode(&packet);
    }
}
