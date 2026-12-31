//! Reading and writing messages.

use crate::server::region;
use xmf_rdp::{Codec, Message, ParseError, Region, WriteError};

/// Two regions and a stream of 3 bytes, made by hand.
const VIEW: [u8; 27] = [
    2,
    0,
    0,
    0, // Number of regions.
    16,
    0,
    32,
    0,
    48,
    0,
    64,
    0, // Left, top, right, bottom.
    0,
    1,
    0,
    0,
    16,
    1,
    16,
    0, //
    22,
    100, // Quantizer and quality.
    0x80 | 40,
    7, // Also progressive.
    1,
    2,
    3, // The picture.
];

fn regions() -> [Region; 2] {
    let first = Region {
        quantizer: 22,
        quality: 100,
        ..region(16, 32, 32, 32)
    };
    let second = Region {
        quantizer: 40,
        is_progressive: true,
        quality: 7,
        ..region(256, 0, 16, 16)
    };
    [first, second]
}

fn with_field(field: u32, views: &[&[u8]]) -> Vec<u8> {
    let mut message = field.to_le_bytes().to_vec();
    message.extend(views.concat());
    message
}

#[test]
fn avc420_has_one_view() {
    let Message::Main(view) = Message::parse(Codec::Avc420, &VIEW).unwrap() else {
        panic!("there is no auxiliary view");
    };
    assert_eq!(view.regions().len(), 2);
    assert!(view.regions().eq(regions()));
    assert_eq!(view.stream(), [1, 2, 3]);

    let mut written = vec![9];
    Message::write_main(Codec::Avc420, &regions(), &[1, 2, 3], &mut written).unwrap();
    assert_eq!(written[0], 9);
    assert_eq!(written[1..], VIEW);
}

#[test]
fn avc444_tells_which_views_there_are() {
    let len = u32::try_from(VIEW.len()).unwrap();
    let empty = [0; 4];
    for codec in [Codec::Avc444, Codec::Avc444V2] {
        let mut both = Vec::new();
        Message::write_both(codec, (&regions(), &[1, 2, 3]), (&[], &[]), &mut both).unwrap();
        assert_eq!(both, with_field(len, &[&VIEW, &empty]));
        let Message::Both { main, auxiliary } = Message::parse(codec, &both).unwrap() else {
            panic!("there are two views");
        };
        assert!(main.regions().eq(regions()));
        assert_eq!((auxiliary.regions().len(), auxiliary.stream().len()), (0, 0));

        let mut written = Vec::new();
        Message::write_main(codec, &regions(), &[1, 2, 3], &mut written).unwrap();
        assert_eq!(written, with_field(1 << 30 | len, &[&VIEW]));
        assert!(matches!(Message::parse(codec, &written), Ok(Message::Main(view)) if view == main));

        let mut written = Vec::new();
        Message::write_auxiliary(codec, &regions(), &[1, 2, 3], &mut written).unwrap();
        assert_eq!(written, with_field(2 << 30, &[&VIEW]));
        assert!(matches!(Message::parse(codec, &written), Ok(Message::Auxiliary(view)) if view == main));

        // Servers also write the size of the auxiliary view.
        let message = with_field(2 << 30 | len, &[&VIEW]);
        assert!(matches!(Message::parse(codec, &message), Ok(Message::Auxiliary(view)) if view == main));
    }
}

#[test]
fn damaged_messages_are_refused() {
    let len = u32::try_from(VIEW.len()).unwrap();
    let whole = with_field(len, &[&VIEW, &VIEW]);
    assert!(Message::parse(Codec::Avc444, &whole).is_ok());
    // The size of the regions. The pictures are not checked, so they can be shorter.
    let header = VIEW.len() - 3;
    for end in 0..header {
        assert_eq!(Message::parse(Codec::Avc420, &VIEW[..end]), Err(ParseError::Truncated));
    }
    for end in 0..4 + VIEW.len() + header {
        assert_eq!(Message::parse(Codec::Avc444, &whole[..end]), Err(ParseError::Truncated));
    }
    let message = with_field(3 << 30, &[&VIEW]);
    assert_eq!(Message::parse(Codec::Avc444, &message), Err(ParseError::InvalidViews));
    assert_eq!(Message::parse(Codec::Avc420, &[0xFF; 100]), Err(ParseError::Truncated));

    for edge in [4, 6] {
        let mut inverted = VIEW;
        inverted[edge] = 200;
        assert_eq!(
            Message::parse(Codec::Avc420, &inverted),
            Err(ParseError::InvertedRegion)
        );
    }
}

#[test]
fn impossible_regions_are_not_written() {
    let good = region(0, 0, 65_535, 16);
    let bad = [
        region(1, 0, 65_535, 16),
        region(0, 65_536, 0, 0),
        region(usize::MAX, 0, 16, 16),
        Region { quantizer: 64, ..good },
        Region { quality: 101, ..good },
    ];
    let mut output = vec![9];
    Message::write_main(Codec::Avc444, &[good], &[], &mut output).unwrap();
    let len = output.len();
    for region in bad {
        let error = WriteError::InvalidRegion { region };
        let regions = [good, region];
        let view = (&regions[..], &[][..]);
        for codec in [Codec::Avc420, Codec::Avc444] {
            assert_eq!(Message::write_main(codec, view.0, view.1, &mut output), Err(error));
        }
        let written = Message::write_both(Codec::Avc444, (&[], &[]), view, &mut output);
        assert_eq!(written, Err(error));
        assert_eq!(output.len(), len);
    }
    let written = Message::write_auxiliary(Codec::Avc420, &[], &[], &mut output);
    assert_eq!(written, Err(WriteError::NoAuxiliaryView));
}

#[test]
fn codecs_have_the_numbers_of_the_protocol() {
    for codec in [Codec::Avc420, Codec::Avc444, Codec::Avc444V2] {
        assert_eq!(Codec::from_id(codec.id()), Some(codec));
    }
    assert_eq!(Codec::from_id(0x0003), None);
}
