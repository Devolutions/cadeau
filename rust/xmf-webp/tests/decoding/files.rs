//! Whole files, and what they become when their container changes.

use md5::{Digest, Md5};
use xmf_webp::{DecodeError, Decoder};

use crate::media::{self, Random, FILES};

fn md5(data: &[u8]) -> String {
    format!("{:x}", Md5::digest(data))
}

/// A chunk with its header and its padding.
fn chunk(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut chunk = name.to_vec();
    chunk.extend(u32::try_from(data.len()).expect("a short chunk").to_le_bytes());
    chunk.extend(data);
    chunk.resize(chunk.len().next_multiple_of(2), 0);
    chunk
}

fn riff(chunks: &[Vec<u8>]) -> Vec<u8> {
    let chunks = chunks.concat();
    chunk(b"RIFF", &[b"WEBP", &chunks[..]].concat())
}

fn u24(value: u32) -> [u8; 3] {
    let [a, b, c, _] = value.to_le_bytes();
    [a, b, c]
}

/// The header of an extended file.
fn extended(flags: u8, width: u32, height: u32) -> Vec<u8> {
    chunk(
        b"VP8X",
        &[&[flags, 0, 0, 0][..], &u24(width - 1), &u24(height - 1)].concat(),
    )
}

/// A frame of an animation.
fn frame(x: u32, y: u32, width: u32, height: u32, chunks: &[u8]) -> Vec<u8> {
    let header = [x / 2, y / 2, width - 1, height - 1, 100].map(u24).concat();
    chunk(b"ANMF", &[&header, &[0][..], chunks].concat())
}

#[test]
fn pictures_are_those_of_libwebp() {
    for file in &FILES {
        let decoder = Decoder::new(file.data).expect(file.name);
        assert_eq!((decoder.width(), decoder.height()), (83, 61), "{}", file.name);
        assert_eq!(decoder.compression(), file.compression, "{}", file.name);
        assert_eq!(decoder.has_alpha(), file.has_alpha, "{}", file.name);
        assert!(!decoder.is_animated());
        let (_, _, pixels) = media::decode(file.data).expect(file.name);
        assert_eq!(md5(&pixels), file.md5, "{}", file.name);
        assert_eq!(pixels.chunks_exact(4).any(|pixel| pixel[3] < 255), file.has_alpha);
    }
}

#[test]
fn bytes_between_rows_are_kept() {
    for file in &FILES {
        let (width, _, expected) = media::decode(file.data).expect(file.name);
        let row_len = width as usize * 4;
        let stride = row_len + 3;
        let decoder = Decoder::new(file.data).expect(file.name);
        // Nothing is needed after the last row.
        let mut pixels = vec![0xa5; stride * 60 + row_len];
        decoder.decode(&mut pixels, stride).expect(file.name);
        for (row, expected) in pixels.chunks(stride).zip(expected.chunks(row_len)) {
            assert_eq!(&row[..row_len], expected);
            assert!(row[row_len..].iter().all(|&byte| byte == 0xa5));
        }

        let too_short = pixels.len() - 1;
        assert_eq!(
            decoder.decode(&mut pixels[..too_short], stride),
            Err(DecodeError::BufferTooShort)
        );
        assert_eq!(
            decoder.decode(&mut pixels, row_len - 1),
            Err(DecodeError::BufferTooShort)
        );
        assert_eq!(
            decoder.decode(&mut pixels, usize::MAX),
            Err(DecodeError::BufferTooShort)
        );
    }
}

#[test]
fn extended_files_have_the_same_pixels() {
    for file in &FILES {
        let chunks = file.chunks();
        let expected = media::decode(file.data);
        let other = [chunk(b"ICCP", &[1, 2, 3]), chunk(b"????", &[])].concat();
        let extended_file = riff(&[
            extended(0x30, 83, 61),
            other.clone(),
            chunks.to_vec(),
            chunk(b"EXIF", &[0; 5]),
        ]);
        assert_eq!(media::decode(&extended_file), expected, "{}", file.name);

        // What is after the end of the file is ignored.
        assert_eq!(media::decode(&[&extended_file, &[1, 2, 3][..]].concat()), expected);

        let other_size = riff(&[extended(0, 82, 61), other, chunks.to_vec()]);
        assert!(matches!(Decoder::new(&other_size), Err(DecodeError::Corrupt(_))));
    }
}

#[test]
fn first_frame_of_animations_is_decoded() {
    for file in &FILES {
        let chunks = file.chunks();
        let (_, _, expected) = media::decode(file.data).expect(file.name);
        let frames = [frame(0, 0, 83, 61, chunks), frame(0, 0, 83, 61, FILES[0].chunks())].concat();
        let animation = riff(&[extended(0x12, 83, 61), chunk(b"ANIM", &[9; 6]), frames]);
        assert!(Decoder::new(&animation).is_ok_and(|decoder| decoder.is_animated()));
        assert_eq!(
            media::decode(&animation),
            Ok((83, 61, expected.clone())),
            "{}",
            file.name
        );

        // The rest of the picture is transparent.
        let animation = riff(&[
            extended(0x02, 100, 70),
            chunk(b"ANIM", &[9; 6]),
            frame(16, 8, 83, 61, chunks),
        ]);
        let (width, height, pixels) = media::decode(&animation).expect(file.name);
        assert_eq!((width, height), (100, 70));
        for (y, row) in pixels.chunks(400).enumerate() {
            let (before, rest) = row.split_at(16 * 4);
            let (inside, after) = rest.split_at(83 * 4);
            assert!(before.iter().chain(after).all(|&byte| byte == 0));
            match y.checked_sub(8).and_then(|y| expected.chunks(83 * 4).nth(y)) {
                Some(expected) => assert_eq!(inside, expected),
                None => assert!(inside.iter().all(|&byte| byte == 0)),
            }
        }

        for (x, y, width) in [(18, 8, 83), (16, 10, 83), (0, 0, 82)] {
            let animation = riff(&[extended(0x02, 100, 70), frame(x, y, width, 61, chunks)]);
            assert!(matches!(Decoder::new(&animation), Err(DecodeError::Corrupt(_))));
        }
    }
}

#[test]
fn truncated_files_are_errors() {
    for file in &FILES {
        for len in 0..file.data.len() {
            assert_eq!(Decoder::new(&file.data[..len]).err(), Some(DecodeError::Truncated));
        }
        // The container is right, but not what is in it.
        let chunks = file.chunks();
        let (name, data) = (&chunks[..4], &chunks[8..]);
        if name == b"ALPH" {
            continue;
        }
        let name = name.try_into().expect("four bytes");
        let expected = media::decode(file.data);
        for len in (0..data.len()).rev().step_by(5) {
            let truncated = media::decode(&riff(&[chunk(name, &data[..len])]));
            // The last bytes can be padding.
            let is_padding = len + 16 > data.len() && truncated == expected;
            assert!(truncated.is_err() || is_padding, "{} {len}", file.name);
        }
    }
}

#[test]
fn other_files_are_refused() {
    assert_eq!(
        Decoder::new(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR").err(),
        Some(DecodeError::NotWebP)
    );
    assert_eq!(
        Decoder::new(b"RIFF\x24\0\0\0WAVEfmt ").err(),
        Some(DecodeError::NotWebP)
    );
    assert_eq!(Decoder::new(&riff(&[])).err(), Some(DecodeError::Truncated));
    let unknown = riff(&[chunk(b"ABCD", &[0; 20])]);
    assert!(matches!(Decoder::new(&unknown), Err(DecodeError::Unsupported(_))));
    let too_long = [&b"RIFF\xff\xff\xff\xffWEBPVP8L"[..], &[0xff; 30]].concat();
    assert!(Decoder::new(&too_long).is_err());
}

/// Such files must be refused without using memory for the picture.
#[test]
fn huge_pictures_without_data_are_errors() {
    // 16384x16384, then no transform, no color cache, and codes that are not complete.
    let lossless = riff(&[chunk(b"VP8L", &[0x2f, 0xff, 0xff, 0xff, 0x0f, 0, 0, 0])]);
    let decoder = Decoder::new(&lossless).expect("the header is valid");
    assert_eq!((decoder.width(), decoder.height()), (16384, 16384));
    let mut pixels = vec![0; 16384 * 16384 * 4];
    assert!(decoder.decode(&mut pixels, 16384 * 4).is_err());

    let lossy = riff(&[chunk(
        b"VP8 ",
        &[0x10, 0, 0, 0x9d, 0x01, 0x2a, 0xff, 0x3f, 0xff, 0x3f, 0, 0],
    )]);
    let decoder = Decoder::new(&lossy).expect("the header is valid");
    assert_eq!((decoder.width(), decoder.height()), (16383, 16383));
    assert!(decoder.decode(&mut pixels, 16384 * 4).is_err());

    assert!(matches!(
        Decoder::new(&riff(&[extended(2, 1 << 24, 1 << 24)])),
        Err(DecodeError::Corrupt(_))
    ));
}

#[test]
fn damaged_files_never_panic() {
    for file in &FILES {
        let mut random = Random::new(3);
        let mut accepted = 0;
        for _ in 0..1000 {
            let damaged = media::damage(file.data, &mut random);
            // Damaged sizes can be large.
            let is_small = |decoder: &Decoder<'_>| decoder.width() * decoder.height() < 1 << 20;
            if Decoder::new(&damaged).is_ok_and(|decoder| is_small(&decoder)) {
                accepted += u32::from(media::decode(&damaged).is_ok());
            }
        }
        assert!(accepted > 50, "{}", file.name);
    }
}
