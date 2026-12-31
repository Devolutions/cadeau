//! Damaged packets give errors, never panics, and the decoder recovers at the next IDR picture.

use xmf_h264::{access_units, DecodeError, Decoder, DecoderConfig};

use crate::media::{decode_packets, fixture, Decoded, Random, FIXTURES};

fn packets(index: usize) -> Vec<Vec<u8>> {
    access_units(&fixture(FIXTURES[index])).map(<[u8]>::to_vec).collect()
}

#[test]
fn empty_packet_is_an_error_without_effect() {
    let packets = packets(0);
    let mut decoder = Decoder::default();
    decoder.decode(&packets[0]).expect("the packet is valid");
    assert_eq!(decoder.decode(&[]), Err(DecodeError::EmptyPacket));
    assert!(decoder.next_frame().is_none());
    assert_eq!(decoder.decode(&packets[1]), Ok(()));
}

#[test]
fn stream_must_start_with_an_idr_picture() {
    let packets = packets(0);
    let mut decoder = Decoder::default();
    assert_eq!(decoder.decode(&packets[1]), Err(DecodeError::KeyFrameRequired));
    assert_eq!(decoder.decode(&packets[0]), Ok(()));
    assert_eq!(decoder.decode(&packets[1]), Ok(()));
}

#[test]
fn decoder_recovers_at_the_next_idr_picture() {
    for (index, stream) in FIXTURES.into_iter().enumerate() {
        let packets = packets(index);
        let mut decoder = Decoder::default();
        decoder.decode(&packets[0]).expect("the packet is valid");
        let first = decoder.next_frame();
        let truncated = &packets[1][..packets[1].len() / 2];
        assert!(matches!(decoder.decode(truncated), Err(DecodeError::Corrupt(_))));
        // If the first frame was waiting for others, it is still shown.
        assert_ne!(first.is_some(), decoder.next_frame().is_some());
        assert!(decoder.next_frame().is_none());
        assert_eq!(decoder.decode(&packets[2]), Err(DecodeError::KeyFrameRequired));
        assert!(decoder.next_frame().is_none());
        assert_eq!(decode_packets(&mut decoder, &packets), Decoded::expected(stream));
    }
}

#[test]
fn frames_above_the_limit_are_refused() {
    let packet = &packets(0)[0];
    let decode = |max_frame_pixels| {
        let config = DecoderConfig {
            max_frame_pixels,
            ..DecoderConfig::default()
        };
        Decoder::new(config).decode(packet)
    };
    let error = DecodeError::FrameTooLarge {
        width: 320,
        height: 192,
    };
    assert_eq!(decode(320 * 192), Ok(()));
    assert_eq!(decode(320 * 192 - 1), Err(error));
}

#[test]
fn truncated_pictures_are_errors() {
    for index in 0..FIXTURES.len() {
        let packet = &packets(index)[0];
        for len in (0..packet.len().min(300)).chain((300..packet.len() * 9 / 10).step_by(251)) {
            let mut decoder = Decoder::default();
            let result = decoder.decode(&packet[..len]);
            decoder.flush();
            // Without any slice, there is no error.
            assert!(result.is_err() || len < 60, "{len} bytes");
            assert!(decoder.next_frame().is_none(), "{len} bytes");
        }
    }
}

#[test]
fn damaged_streams_do_not_panic() {
    let streams = [0, 1, 2, 3].map(packets);
    for seed in 1..100 {
        let mut random = Random(seed);
        let mut packets = streams[random.below(streams.len())][..3].to_vec();
        for _ in 0..=random.below(4) {
            let index = random.below(packets.len());
            let packet = &mut packets[index];
            let at = match random.below(2) {
                0 => random.below(packet.len().min(60)), // In the headers.
                _ => random.below(packet.len()),
            };
            match random.below(5) {
                0..=1 => packet[at] ^= 1 << random.below(8),
                2 => packet[at] = random.byte(),
                3 => packet.insert(at, random.byte()),
                _ => drop(packet.remove(at)),
            }
        }
        let _ = decode_packets(&mut Decoder::default(), &packets);
    }
}

#[test]
fn random_packets_do_not_panic() {
    let first = &packets(0)[0];
    for seed in 1..400 {
        let mut random = Random(seed);
        let mut packet: Vec<u8> = (0..=random.below(2000)).map(|_| random.byte()).collect();
        // Half of the packets start with valid parameter sets.
        if random.below(2) == 0 {
            let len = packet.len().min(40);
            packet[..len].copy_from_slice(&first[..len]);
        }
        let mut decoder = Decoder::default();
        let _ = decoder.decode(&packet);
        let _ = decoder.decode(&packet);
        let _ = decoder.configure(&packet);
        let _ = decoder.decode(&packet);
    }
}
