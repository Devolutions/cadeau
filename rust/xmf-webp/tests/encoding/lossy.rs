//! Files with loss.

use xmf_webp::{encode_lossy, Compression, Decoder, EncodeError, LossyQuality};

use crate::pictures::{draw, Style, STYLES};

fn quality(quality: u8) -> LossyQuality {
    LossyQuality::new(quality).expect("the quality is valid")
}

/// Mean of the squared differences between the visible components.
fn error(a: &[u8], b: &[u8]) -> f64 {
    let (mut sum, mut count) = (0, 0u32);
    for (a, b) in a.chunks(4).zip(b.chunks(4)).filter(|(a, _)| a[3] > 0) {
        sum += (0..3).map(|i| u64::from(a[i].abs_diff(b[i])).pow(2)).sum::<u64>();
        count += 3;
    }
    sum as f64 / f64::from(count.max(1))
}

#[test]
fn pictures_look_the_same() {
    for (style, seed) in STYLES.into_iter().zip(1..) {
        for (width, height) in [(1, 1), (1, 40), (70, 1), (3, 5), (16, 16), (133, 87)] {
            let pixels = draw(style, width, height, seed);
            let is_opaque = pixels.chunks(4).all(|pixel| pixel[3] == 255);
            for value in [0, 40, 75, 100] {
                let name = format!("{style:?} {width}x{height}, quality {value}");
                let file = encode_lossy(&pixels, width as usize * 4, width, height, quality(value)).expect(&name);
                let decoder = Decoder::new(&file).expect(&name);
                assert_eq!((decoder.width(), decoder.height()), (width, height), "{name}");
                assert_eq!(decoder.compression(), Compression::Lossy);
                assert_eq!(decoder.has_alpha(), !is_opaque, "{name}");
                let mut result = vec![0; pixels.len()];
                decoder.decode(&mut result, width as usize * 4).expect(&name);
                let alphas = |pixels: &[u8]| pixels.chunks(4).map(|pixel| pixel[3]).collect::<Vec<_>>();
                assert!(alphas(&result) == alphas(&pixels), "{name}");
                // Small details lose their color in the other pictures, because there is less chroma than luma.
                if value >= 75 && matches!(style, Style::Plain | Style::Gradient(1) | Style::Text) {
                    let error = error(&result, &pixels);
                    assert!(error < 25.0, "{name}: {error}");
                }
            }
        }
    }
}

#[test]
fn higher_qualities_give_larger_files_with_smaller_errors() {
    let (width, height) = (200, 150);
    for style in [Style::Text, Style::Gradient(20), Style::Windows(40)] {
        let pixels = draw(style, width, height, 3);
        let results = [10, 50, 75, 90, 100].map(|value| {
            let file = encode_lossy(&pixels, 800, width, height, quality(value)).expect("the picture is valid");
            let mut result = vec![0; pixels.len()];
            let decoder = Decoder::new(&file).expect("the file is valid");
            decoder.decode(&mut result, 800).expect("the file is valid");
            (file.len(), error(&result, &pixels))
        });
        for pair in results.windows(2) {
            assert!(pair[0].0 < pair[1].0 && pair[0].1 > pair[1].1, "{style:?}: {results:?}");
        }
    }
}

#[test]
fn colors_that_cannot_be_seen_take_no_space() {
    let (width, height) = (160, 160);
    let mut noise = draw(Style::Gradient(200), width, height, 1);
    let len = |pixels: &[u8]| {
        let file = encode_lossy(pixels, 640, width, height, LossyQuality::default());
        file.expect("the picture is valid").len()
    };
    let opaque_len = len(&noise);
    for pixel in noise.chunks_mut(4) {
        pixel[3] = 0;
    }
    assert!(len(&noise) * 50 < opaque_len);
}

#[test]
fn bytes_between_rows_are_ignored() {
    let (width, height) = (51, 31);
    let pixels = draw(Style::Mixed, width, height, 7);
    let expected = encode_lossy(&pixels, 204, width, height, LossyQuality::default());
    let mut padded = Vec::new();
    for row in pixels.chunks(204) {
        padded.extend(row);
        padded.extend([0x5a; 7]);
    }
    // Nothing is needed after the last row.
    padded.truncate(padded.len() - 7);
    assert_eq!(
        encode_lossy(&padded, 211, width, height, LossyQuality::default()),
        expected
    );
    assert_eq!(
        encode_lossy(&padded[1..], 211, width, height, LossyQuality::default()),
        Err(EncodeError::BufferTooShort)
    );
}

#[test]
fn sizes_have_limits() {
    let pixels = vec![0xff; 16384 * 4];
    for (width, height) in [(0, 1), (1, 0), (16384, 1), (1, 16384), (u32::MAX, u32::MAX)] {
        assert_eq!(
            encode_lossy(&pixels, 16384 * 4, width, height, LossyQuality::LOWEST),
            Err(EncodeError::InvalidSize)
        );
    }
    assert!(encode_lossy(&pixels, 16383 * 4, 16383, 1, LossyQuality::HIGHEST).is_ok());
    assert!(encode_lossy(&pixels, 4, 1, 16383, LossyQuality::HIGHEST).is_ok());
    assert_eq!(LossyQuality::new(101), None);
}
