//! Files without loss.

use xmf_webp::{encode_lossless, Compression, Decoder, EncodeError, LosslessLevel};

use crate::pictures::{draw, STYLES};

/// Levels with different methods.
const LEVELS: [u8; 6] = [0, 1, 4, 6, 8, 9];

fn level(level: u8) -> LosslessLevel {
    LosslessLevel::new(level).expect("the level is valid")
}

#[test]
fn pixels_do_not_change() {
    for (style, seed) in STYLES.into_iter().zip(1..) {
        for (width, height) in [(1, 1), (1, 40), (70, 1), (3, 5), (133, 87)] {
            let pixels = draw(style, width, height, seed);
            for value in LEVELS {
                let name = format!("{style:?} {width}x{height}, level {value}");
                let file = encode_lossless(&pixels, width as usize * 4, width, height, level(value)).expect(&name);
                let decoder = Decoder::new(&file).expect(&name);
                assert_eq!((decoder.width(), decoder.height()), (width, height), "{name}");
                assert_eq!(decoder.compression(), Compression::Lossless);
                assert_eq!(
                    decoder.has_alpha(),
                    pixels.chunks(4).any(|pixel| pixel[3] < 255),
                    "{name}"
                );
                let mut result = vec![0; pixels.len()];
                decoder.decode(&mut result, width as usize * 4).expect(&name);
                assert!(result == pixels, "{name}");
            }
        }
    }
}

#[test]
fn higher_levels_do_not_give_larger_files() {
    for (style, seed) in STYLES.into_iter().zip(1..) {
        let pixels = draw(style, 200, 150, seed);
        let len = |value: u8| {
            let file = encode_lossless(&pixels, 800, 200, 150, level(value));
            file.expect("the picture is valid").len()
        };
        // Each level only tries what is often better.
        let (fastest, default, smallest) = (len(0), len(6), len(9));
        assert!(
            smallest <= default + default / 50 && default <= fastest + 20,
            "{style:?}: {fastest}, {default}, {smallest}"
        );
    }
}

#[test]
fn bytes_between_rows_are_ignored() {
    let (width, height) = (50, 30);
    let pixels = draw(STYLES[10], width, height, 7);
    let expected = encode_lossless(&pixels, 200, width, height, LosslessLevel::default());
    let mut padded = Vec::new();
    for row in pixels.chunks(200) {
        padded.extend(row);
        padded.extend([0x5a; 7]);
    }
    // Nothing is needed after the last row.
    padded.truncate(padded.len() - 7);
    assert_eq!(
        encode_lossless(&padded, 207, width, height, LosslessLevel::default()),
        expected
    );
    for (len, stride) in [(padded.len() - 1, 207), (padded.len(), 199), (padded.len(), usize::MAX)] {
        assert_eq!(
            encode_lossless(&padded[..len], stride, width, height, LosslessLevel::default()),
            Err(EncodeError::BufferTooShort)
        );
    }
}

#[test]
fn invalid_sizes_are_errors() {
    let pixels = vec![0; 16384 * 4];
    for (width, height) in [(0, 1), (1, 0), (16384, 1), (1, 16384), (u32::MAX, u32::MAX)] {
        assert_eq!(
            encode_lossless(&pixels, 16384 * 4, width, height, LosslessLevel::FASTEST),
            Err(EncodeError::InvalidSize)
        );
    }
    assert!(encode_lossless(&pixels, 16383 * 4, 16383, 1, LosslessLevel::FASTEST).is_ok());
    assert_eq!(LosslessLevel::new(10), None);
}
