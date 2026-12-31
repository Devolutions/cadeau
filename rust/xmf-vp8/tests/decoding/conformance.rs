//! Compares the frames with those of libvpx, from their MD5.

use md5::{Digest, Md5};
use xmf_vp8::{DecodeError, Decoder, DecoderConfig};

use crate::craft;
use crate::media::{expected_md5s, fixture, frame_md5, hex, Random, FIXTURES};

#[test]
fn fixtures_decode_like_libvpx() {
    for name in FIXTURES {
        let mut decoder = Decoder::new(DecoderConfig::default());
        let mut md5s = Vec::new();
        for (index, packet) in fixture(name).iter().enumerate() {
            assert_eq!(decoder.decode(packet), Ok(()), "{name}, packet {index}");
            md5s.extend(decoder.next_frame().map(frame_md5));
        }
        assert_eq!(md5s, expected_md5s(name), "{name}");
    }
}

#[test]
fn crafted_streams_decode_like_libvpx() {
    for (seed, expected) in (0..).zip(expected_md5s("crafted")) {
        let mut decoder = Decoder::new(DecoderConfig::default());
        let mut md5 = Md5::new();
        for packet in craft::stream(&mut Random::new(seed), 64) {
            assert_eq!(decoder.decode(&packet), Ok(()), "seed {seed}");
            if let Some(frame) = decoder.next_frame() {
                frame
                    .planes()
                    .iter()
                    .flat_map(|plane| plane.rows())
                    .for_each(|row| md5.update(row));
            }
        }
        assert_eq!(hex(md5), expected, "seed {seed}");
    }
}

#[test]
fn hidden_frames_are_not_returned() {
    let mut decoder = Decoder::new(DecoderConfig::default());
    let mut hidden = 0;
    for packet in fixture("altref") {
        decoder.decode(&packet).expect("the packet is valid");
        // The bit of the frame header that says if the frame is shown.
        let is_shown = packet[0] >> 4 & 1 == 1;
        assert!(decoder.last_frame().is_none(), "the frame was not returned yet");
        let frame = decoder.next_frame().map(frame_md5);
        assert_eq!(frame.is_some(), is_shown);
        assert!(decoder.next_frame().is_none());
        assert_eq!(decoder.last_frame().map(frame_md5), frame);
        hidden += usize::from(!is_shown);
    }
    assert_eq!(hidden, 2);
    assert_eq!(decoder.decode(&[]), Err(DecodeError::EmptyPacket));
    assert!(decoder.last_frame().is_none());
}

#[test]
fn chroma_size_is_rounded_up() {
    let mut decoder = Decoder::new(DecoderConfig::default());
    decoder.decode(&fixture("partitions")[0]).expect("the packet is valid");
    let frame = decoder.next_frame().expect("the frame is shown");
    assert_eq!((frame.width(), frame.height()), (131, 85));
    let sizes = frame.planes().map(|plane| (plane.width(), plane.height()));
    assert_eq!(sizes, [(131, 85), (66, 43), (66, 43)]);
    for plane in frame.planes() {
        assert_eq!(
            plane.rows().len(),
            usize::try_from(plane.height()).expect("small height")
        );
        assert!(plane.rows().all(|row| u32::try_from(row.len()) == Ok(plane.width())));
    }
}
