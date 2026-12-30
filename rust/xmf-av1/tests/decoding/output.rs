//! What the decoder returns for valid packets.

use xmf_av1::{ChromaFormat, ColorRange, Decoder};

use crate::media::{decoder, fixture, frame_md5};

/// Decodes a packet, and returns the MD5 of its frame if there is one.
fn decode(decoder: &mut Decoder, packet: &[u8]) -> Option<String> {
    decoder.decode(packet).expect("the packet is valid");
    decoder.next_frame().map(frame_md5)
}

#[test]
fn frame_describes_its_planes() {
    let cases = [
        ("compound", (130, 98), 8, ChromaFormat::I420, (65, 49)),
        ("tiles", (300, 140), 8, ChromaFormat::I420, (150, 70)),
        ("monochrome", (66, 50), 8, ChromaFormat::Monochrome, (0, 0)),
        ("i420-10bit-grain", (130, 98), 10, ChromaFormat::I420, (65, 49)),
        ("i444", (128, 96), 8, ChromaFormat::I444, (128, 96)),
        ("i444-10bit", (66, 50), 10, ChromaFormat::I444, (66, 50)),
    ];
    for (name, luma, bit_depth, chroma_format, chroma) in cases {
        let mut decoder = decoder(1);
        decoder.decode(&fixture(name)[0]).expect("the packet is valid");
        let frame = decoder.next_frame().expect("the frame is shown");
        assert_eq!((frame.width(), frame.height()), luma, "{name}");
        assert_eq!((frame.render_width(), frame.render_height()), luma, "{name}");
        assert_eq!(frame.bit_depth(), bit_depth, "{name}");
        assert_eq!(frame.chroma_format(), chroma_format, "{name}");
        assert_eq!(frame.color_range(), ColorRange::Studio, "{name}");
        assert_eq!(frame.matrix_coefficients(), 2, "{name}");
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
fn frame_is_returned_once() {
    let mut decoder = decoder(1);
    assert!(decoder.next_frame().is_none());
    decoder.decode(&fixture("screen")[0]).expect("the packet is valid");
    assert!(decoder.next_frame().is_some());
    assert!(decoder.next_frame().is_none());
}

#[test]
fn clones_share_the_samples() {
    let mut decoder = decoder(1);
    let packets = fixture("tiles");
    decoder.decode(&packets[0]).expect("the packet is valid");
    let shared = decoder.next_frame().expect("the frame is shown");
    let frame = shared.clone();
    for (plane, cloned) in shared.planes().iter().zip(frame.planes()) {
        assert_eq!(plane.data().as_ptr(), cloned.data().as_ptr());
    }
    // The next frames do not change it.
    let md5 = frame_md5(&frame);
    for packet in &packets[1..] {
        decoder.decode(packet).expect("the packet is valid");
    }
    assert_eq!(frame_md5(&frame), md5);
}

#[test]
fn frame_size_and_format_can_change() {
    let mut shared = decoder(4);
    for name in ["screen", "tiles", "i444", "i420-10bit-grain", "monochrome", "screen"] {
        let mut fresh = decoder(1);
        for (index, packet) in fixture(name).iter().enumerate() {
            let expected = decode(&mut fresh, packet);
            assert_eq!(decode(&mut shared, packet), expected, "{name}, packet {index}");
        }
    }
}
