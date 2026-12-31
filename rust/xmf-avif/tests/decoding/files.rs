//! Files of other encoders.

use md5::{Digest, Md5};
use xmf_avif::{DecodeError, Decoder};

use crate::media::{decode, Random, FILES, HEIGHT, RGB, WIDTH};

#[test]
fn pictures_are_right() {
    let (_, _, original) = decode(RGB.data).expect("the original picture");
    for file in &FILES {
        let decoder = Decoder::new(file.data).expect(file.name);
        assert_eq!((decoder.width(), decoder.height()), (WIDTH, HEIGHT), "{}", file.name);
        assert_eq!(decoder.has_alpha(), file.has_alpha, "{}", file.name);
        assert_eq!(decoder.is_animated(), file.name == "animated");
        let (_, _, pixels) = decode(file.data).expect(file.name);
        assert_eq!(pixels.chunks_exact(4).any(|pixel| pixel[3] < 255), file.has_alpha);

        // The colors that are not visible can be anything.
        let mut difference = 0;
        for (pixel, original) in pixels.chunks_exact(4).zip(original.chunks_exact(4)) {
            let colors = pixel[..3].iter().zip(&original[..3]);
            let sum: u32 = colors.map(|(a, b)| u32::from(a.abs_diff(*b))).sum();
            difference += sum * u32::from(pixel[3]) / 255;
        }
        let difference = f64::from(difference) / f64::from(WIDTH * HEIGHT * 3);
        assert!(difference <= file.loss, "{}: {difference}", file.name);
        assert_eq!(format!("{:x}", Md5::digest(&pixels)), file.md5, "{}", file.name);
    }
}

#[test]
fn bytes_between_rows_are_kept() {
    for file in &FILES {
        let (width, height, expected) = decode(file.data).expect(file.name);
        let row_len = width as usize * 4;
        let stride = row_len + 3;
        let decoder = Decoder::new(file.data).expect(file.name);
        // Nothing is needed after the last row.
        let mut pixels = vec![0xa5; stride * (height as usize - 1) + row_len];
        decoder.decode(&mut pixels, stride).expect(file.name);
        for (row, expected) in pixels.chunks(stride).zip(expected.chunks(row_len)) {
            assert_eq!(&row[..row_len], expected);
            assert!(row[row_len..].iter().all(|&byte| byte == 0xa5));
        }

        let too_short = pixels.len() - 1;
        for (len, stride) in [
            (too_short, stride),
            (too_short + 1, row_len - 1),
            (too_short + 1, usize::MAX),
        ] {
            assert_eq!(
                decoder.decode(&mut pixels[..len], stride),
                Err(DecodeError::BufferTooShort)
            );
        }
    }
}

#[test]
fn truncated_files_are_errors() {
    for file in &FILES {
        // The other pictures of an animation are at the end.
        let end = file.data.len() - if file.name == "animated" { 1000 } else { 0 };
        // The boxes come first.
        for len in (0..end.min(300)).chain((300..end).step_by(11)) {
            assert!(decode(&file.data[..len]).is_err(), "{} {len}", file.name);
        }
    }
}

#[test]
fn other_files_are_refused() {
    for file in [
        &b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"[..],
        b"\0\0\0\x14ftypheic\0\0\0\0mif1heic",
        b"\0\0\0\x08moov\0\0\0\0",
    ] {
        assert_eq!(Decoder::new(file).err(), Some(DecodeError::NotAvif));
    }
    assert_eq!(
        Decoder::new(b"\0\0\0\x14ftypavif\0\0\0\0mif1").err(),
        Some(DecodeError::Truncated)
    );
    assert!(matches!(
        Decoder::new(b"\0\0\0\x14ftypavis\0\0\0\0mif1\0\0\0\x08moov"),
        Err(DecodeError::Unsupported(_))
    ));
}

#[test]
fn damaged_files_never_panic() {
    for file in &FILES {
        let mut random = Random::new(3);
        let mut accepted = 0;
        for _ in 0..500 {
            let mut damaged = file.data.to_vec();
            for _ in 0..=random.below(3) {
                damaged[random.below(file.data.len())] ^= 1 << random.below(8);
            }
            // Damaged sizes can be large.
            let is_small = |decoder: &Decoder<'_>| u64::from(decoder.width()) * u64::from(decoder.height()) < 1 << 20;
            if Decoder::new(&damaged).is_ok_and(|decoder| is_small(&decoder)) {
                accepted += u32::from(decode(&damaged).is_ok());
            }
        }
        assert!(accepted > 5, "{}: {accepted}", file.name);
    }
}
