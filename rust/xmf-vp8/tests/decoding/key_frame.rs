//! Compares the decoding of a single key frame with the decoder of streams.

use xmf_vp8::{decode_key_frame, DecodeError, Decoder, DecoderConfig};

use crate::craft;
use crate::media::{fixture, Random, FIXTURES};

fn is_key_frame(packet: &[u8]) -> bool {
    packet[0] & 1 == 0
}

/// Decodes a packet both ways, and compares the samples. Returns whether the frame is shown.
fn compare(packet: &[u8]) -> bool {
    let mut planes = [Vec::new(), Vec::new(), Vec::new()];
    let mut next = 0;
    let result = decode_key_frame(packet, &DecoderConfig::default(), |rows| {
        assert_eq!((rows.first, rows.first % 2), (next, 0));
        next += rows.planes[0].height();
        for (plane, rows) in planes.iter_mut().zip(rows.planes) {
            plane.extend(rows.rows().flatten().copied());
        }
    });
    let mut decoder = Decoder::new(DecoderConfig::default());
    let expected = decoder.decode(packet);
    let Some(frame) = decoder.next_frame() else {
        assert!(result.is_err());
        return false;
    };
    assert_eq!(expected, Ok(()));
    if matches!(
        result,
        Err(DecodeError::Corrupt("incomplete modes") | DecodeError::Unsupported("unknown profile"))
    ) {
        // The decoder of streams accepts these, as libvpx does.
        return false;
    }
    assert_eq!(result, Ok(()));
    assert_eq!(next, frame.height());
    for (plane, expected) in planes.iter().zip(frame.planes()) {
        assert!(plane.iter().eq(expected.rows().flatten()));
    }
    true
}

#[test]
fn key_frames_have_the_same_samples() {
    let fixtures = FIXTURES.into_iter().flat_map(fixture);
    let crafted = (0..200).flat_map(|seed| craft::stream(&mut Random::new(seed), if seed % 8 == 0 { 400 } else { 64 }));
    let shown = fixtures
        .chain(crafted)
        .filter(|packet| is_key_frame(packet))
        .filter(|packet| compare(packet))
        .count();
    assert!(shown > 100, "{shown}");
}

#[test]
fn other_packets_give_errors() {
    let packets = fixture("cadeau");
    let config = DecoderConfig::default();
    let decode = |packet: &[u8]| decode_key_frame(packet, &config, |_| {});
    assert_eq!(
        decode(
            packets
                .iter()
                .find(|packet| !is_key_frame(packet))
                .expect("an inter frame")
        ),
        Err(DecodeError::KeyFrameRequired)
    );
    for len in 0..packets[0].len() {
        // The last bytes can be padding.
        assert!(
            decode(&packets[0][..len]).is_err() || len + 4 > packets[0].len(),
            "{len}"
        );
    }
    let limit = DecoderConfig {
        max_frame_pixels: 10,
        ..DecoderConfig::default()
    };
    assert!(matches!(
        decode_key_frame(&packets[0], &limit, |_| {}),
        Err(DecodeError::FrameTooLarge { .. })
    ));
}
