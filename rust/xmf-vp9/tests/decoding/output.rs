//! What the decoder returns for valid packets.

use xmf_vp9::{ChromaFormat, ColorRange, ColorSpace, Decoder};

use crate::media::{decoder, fixture, frame_md5};

/// Joins frames into a superframe, with 2 bytes per size in the index.
fn superframe(frames: &[&[u8]]) -> Vec<u8> {
    let count = u8::try_from(frames.len()).expect("at most 8 frames");
    let marker = 0b1100_1000 | (count - 1);
    let mut packet = frames.concat();
    packet.push(marker);
    for frame in frames {
        let size = u16::try_from(frame.len()).expect("small frame");
        packet.extend(size.to_le_bytes());
    }
    packet.push(marker);
    packet
}

/// A copy of a profile 0 frame, with its `show_frame` bit cleared.
fn hidden(frame: &[u8]) -> Vec<u8> {
    let mut frame = frame.to_vec();
    frame[0] &= !0b10;
    frame
}

/// A profile 0 frame that shows reference `slot` again.
fn show_existing(slot: u8) -> Vec<u8> {
    vec![0b1000_1000 | slot]
}

/// Decodes a packet, and returns the MD5 of its frame if there is one.
fn decode(decoder: &mut Decoder, packet: &[u8]) -> Option<String> {
    decoder.decode(packet).expect("the packet is valid");
    decoder.next_frame().map(frame_md5)
}

#[test]
fn frame_describes_its_planes() {
    let cases = [
        ("cadeau", (176, 144), 8, ChromaFormat::I420, (88, 72)),
        ("cadeau-tiles", (1088, 130), 8, ChromaFormat::I420, (544, 65)),
        ("i440", (66, 50), 8, ChromaFormat::I440, (66, 25)),
        ("i444", (66, 50), 8, ChromaFormat::I444, (66, 50)),
        ("i420-12bit", (66, 50), 12, ChromaFormat::I420, (33, 25)),
        ("i422-10bit", (66, 50), 10, ChromaFormat::I422, (33, 50)),
    ];
    for (name, luma, bit_depth, chroma_format, chroma) in cases {
        let mut decoder = decoder(1);
        decoder.decode(&fixture(name)[0]).expect("the packet is valid");
        let frame = decoder.next_frame().expect("the frame is shown");
        assert_eq!((frame.width(), frame.height()), luma, "{name}");
        assert_eq!((frame.render_width(), frame.render_height()), luma, "{name}");
        assert_eq!(frame.bit_depth(), bit_depth, "{name}");
        assert_eq!(frame.chroma_format(), chroma_format, "{name}");
        for (plane, (width, height)) in frame.planes().iter().zip([luma, chroma, chroma]) {
            assert_eq!((plane.width(), plane.height()), (width, height), "{name}");
            let row_len = usize::try_from(width).expect("small width") * if bit_depth == 8 { 1 } else { 2 };
            let height = usize::try_from(height).expect("small height");
            assert!(plane.stride() >= row_len, "{name}");
            assert_eq!(plane.data().len(), plane.stride() * height, "{name}");
            assert_eq!(plane.rows().len(), height, "{name}");
            assert!(plane.rows().all(|row| row.len() == row_len), "{name}");
        }
    }
}

#[test]
fn colors_are_those_of_the_stream() {
    let mut packet = fixture("cadeau")[0].clone();
    let mut decoder = decoder(1);
    let mut colors = |packet: &[u8]| {
        decoder.decode(packet).expect("the packet is valid");
        let frame = decoder.next_frame().expect("the frame is shown");
        (frame.color_space(), frame.color_range())
    };
    // XmfVpxEncoder does not write the colors. They are only in the WebM file.
    assert_eq!(colors(&packet), (ColorSpace::Unknown, ColorRange::Studio));

    // The color space has 3 bits and the range 1 bit, after the sync code.
    packet[4] = (2 << 5) | (1 << 4) | (packet[4] & 0x0f);
    assert_eq!(colors(&packet), (ColorSpace::Bt709, ColorRange::Full));
}

#[test]
fn frame_is_returned_once() {
    let mut decoder = decoder(1);
    assert!(decoder.next_frame().is_none());
    decoder.decode(&fixture("cadeau")[0]).expect("the packet is valid");
    assert!(decoder.next_frame().is_some());
    assert!(decoder.next_frame().is_none());
}

#[test]
fn superframe_gives_its_last_frame() {
    let packets = fixture("cadeau");
    let mut one_by_one = decoder(1);
    let expected: Vec<_> = packets.iter().map(|packet| decode(&mut one_by_one, packet)).collect();

    let mut decoder = decoder(1);
    let packet = superframe(&[&packets[0], &packets[1], &packets[2]]);
    assert_eq!(decode(&mut decoder, &packet), expected[2]);
    assert!(decoder.next_frame().is_none());
    assert_eq!(decode(&mut decoder, &packets[3]), expected[3]);
}

#[test]
fn frames_can_follow_each_other_without_an_index() {
    let packets = fixture("cadeau");
    let mut one_by_one = decoder(1);
    let expected: Vec<_> = packets.iter().map(|packet| decode(&mut one_by_one, packet)).collect();

    let mut decoder = decoder(1);
    decode(&mut decoder, &packets[0]);
    // Two frames to show again, with padding between them.
    let slot_0 = decode(&mut decoder, &show_existing(0));
    let packet = [show_existing(7), vec![0, 0, 0], show_existing(0)].concat();
    assert_eq!(decode(&mut decoder, &packet), slot_0);
    assert_eq!(decode(&mut decoder, &packets[1]), expected[1]);
}

#[test]
fn hidden_frame_can_be_shown_later() {
    let key_frame = &fixture("cadeau")[0];
    let expected = decode(&mut decoder(1), key_frame);
    assert!(expected.is_some());

    let mut decoder = decoder(1);
    assert_eq!(decode(&mut decoder, &hidden(key_frame)), None);
    // A key frame goes to all the slots.
    for slot in 0..8 {
        assert_eq!(decode(&mut decoder, &show_existing(slot)), expected, "slot {slot}");
    }

    // A superframe that ends with a hidden frame gives nothing.
    let packet = superframe(&[key_frame, &hidden(key_frame)]);
    assert_eq!(decode(&mut decoder, &packet), None);
}

#[test]
fn clones_share_the_samples() {
    for threads in [1, 4] {
        let mut decoder = decoder(threads);
        decoder
            .decode(&fixture("cadeau-tiles")[0])
            .expect("the packet is valid");
        let frame = decoder.next_frame().expect("the frame is shown");
        let clone = frame.clone();
        for (plane, cloned) in frame.planes().iter().zip(clone.planes()) {
            assert_eq!(plane.data().as_ptr(), cloned.data().as_ptr(), "{threads} threads");
        }
    }
}

#[test]
fn frame_size_and_format_can_change() {
    let names = ["cadeau", "cadeau-tiles", "i444", "i420-12bit", "cadeau", "i422-10bit"];
    let mut shared = decoder(4);
    for name in names {
        let mut fresh = decoder(1);
        for (index, packet) in fixture(name).iter().enumerate() {
            let expected = decode(&mut fresh, packet);
            assert_eq!(decode(&mut shared, packet), expected, "{name}, packet {index}");
        }
    }
}
