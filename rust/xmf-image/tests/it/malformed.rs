//! Corrupt PNG files must be rejected or decoded, but never cause a panic or a large allocation.

use std::time::{Duration, Instant};

use xmf_image::{DecodeOptions, Image, ImageError, ImageFormat};

use crate::generator::{read_chunks, write_png, zlib_stored, Chunk, Color, Random, Spec, COLORS_AND_DEPTHS};

fn decode(file: &[u8]) -> Result<Image, ImageError> {
    Image::decode(file, ImageFormat::Png)
}

/// Decodes a corrupt file, and checks that the result is consistent if there is one.
fn decode_corrupt(file: &[u8]) {
    let mut options = DecodeOptions::default();
    options.max_decoded_bytes = 1 << 20;

    if let Ok(image) = Image::decode_with(file, ImageFormat::Png, &options) {
        assert_eq!(image.data().len(), image.step() as usize * image.height() as usize);
        assert!(image.data().len() <= options.max_decoded_bytes);
    }
}

fn samples(random: &mut Random) -> Vec<Vec<u8>> {
    let mut files = Vec::new();
    for (color, depth) in COLORS_AND_DEPTHS {
        for interlaced in [false, true] {
            let spec = Spec {
                width: 9,
                height: 5,
                color,
                depth,
                interlaced,
                transparency: true,
                srgb: true,
            };
            files.push(spec.generate(random).file);
        }
    }
    files
}

fn rgba_header(width: u32, height: u32) -> Chunk {
    let mut data = [width.to_be_bytes(), height.to_be_bytes()].concat();
    data.extend_from_slice(&[8, 6, 0, 0, 0]);
    Chunk::new(b"IHDR", data)
}

#[test]
fn truncated_files_are_rejected() {
    for file in samples(&mut Random::new(4)) {
        // Only the checksum of the last chunk may be missing. libpng also accepts files without this chunk.
        for len in 0..file.len() - 4 {
            let error = decode(&file[..len]).expect_err("truncated");
            assert!(matches!(error, ImageError::Malformed { .. }), "{len}: {error:?}");
        }
    }
}

#[test]
fn corrupt_bytes_do_not_panic() {
    let mut random = Random::new(5);
    for file in samples(&mut random) {
        for index in 0..file.len() {
            for mask in [0x01, 0x80, 0xFF] {
                let mut file = file.clone();
                file[index] ^= mask;
                decode_corrupt(&file);
            }
        }
    }
}

/// The checksums are valid, so that the corrupt values are not rejected early.
#[test]
fn corrupt_chunks_do_not_panic() {
    let mut random = Random::new(6);
    for file in samples(&mut random) {
        let chunks = read_chunks(&file);

        for index in 0..chunks.len() {
            let mut missing = chunks.clone();
            missing.remove(index);
            decode_corrupt(&write_png(&missing));

            let mut repeated = chunks.clone();
            repeated.insert(index, chunks[index].clone());
            decode_corrupt(&write_png(&repeated));

            let mut swapped = chunks.clone();
            swapped.swap(index, 1);
            decode_corrupt(&write_png(&swapped));

            for len in 0..chunks[index].data.len() {
                let mut shorter = chunks.clone();
                shorter[index].data.truncate(len);
                decode_corrupt(&write_png(&shorter));
            }
        }

        for _ in 0..1000 {
            let mut corrupt = chunks.clone();
            for _ in 0..=random.below(3) {
                let index = random.below(u32::try_from(corrupt.len()).expect("few chunks")) as usize;
                let data = &mut corrupt[index].data;
                if let Some(len) = u32::try_from(data.len()).ok().filter(|&len| len != 0) {
                    data[random.below(len) as usize] = random.bytes(1)[0];
                }
            }
            decode_corrupt(&write_png(&corrupt));
        }
    }
}

#[test]
fn huge_dimensions_are_rejected() {
    for (width, height) in [
        (0x7FFF_FFFF, 0x7FFF_FFFF),
        (u32::MAX, u32::MAX),
        (0x3FFF_FFFF, 1),
        (1, 0x7FFF_FFFF),
        (20_000, 20_000),
        (0, 1),
        (1, 0),
    ] {
        let file = write_png(&[
            rgba_header(width, height),
            Chunk::new(b"IDAT", zlib_stored(&[0; 5])),
            Chunk::new(b"IEND", Vec::new()),
        ]);
        let error = decode(&file).expect_err("invalid dimensions");
        assert!(
            matches!(
                error,
                ImageError::LimitExceeded | ImageError::InvalidDimensions { .. } | ImageError::Malformed { .. }
            ),
            "{width}x{height}: {error:?}"
        );
    }
}

/// Clearing the memory of all these images, 1 GiB each, takes a minute.
#[test]
fn images_without_pixels_are_rejected_quickly() {
    let start = Instant::now();
    for interlaced in [0, 1] {
        let file = write_png(&[
            Chunk::new(b"IHDR", vec![0, 0, 0x40, 0, 0, 0, 0x40, 0, 1, 0, 0, 0, interlaced]),
            Chunk::new(b"IDAT", zlib_stored(&[])),
            Chunk::new(b"IEND", Vec::new()),
        ]);
        for _ in 0..40 {
            decode(&file).expect_err("no pixels");
        }
    }
    assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
}

#[test]
fn missing_rows_are_rejected() {
    let file = |rows: usize| {
        write_png(&[
            rgba_header(2, 3),
            Chunk::new(b"IDAT", zlib_stored(&vec![0; rows * 9])),
            Chunk::new(b"IEND", Vec::new()),
        ])
    };
    decode(&file(3)).expect("complete");
    for rows in 0..3 {
        decode(&file(rows)).expect_err("missing rows");
    }
}

#[test]
fn wrong_checksums_are_rejected() {
    let spec = Spec {
        width: 4,
        height: 4,
        color: Color::Rgba,
        depth: 8,
        interlaced: false,
        transparency: false,
        srgb: false,
    };
    let file = spec.generate(&mut Random::new(7)).file;

    let mut bad_crc = file.clone();
    let crc_of_header = 8 + 8 + 13;
    bad_crc[crc_of_header] ^= 1;
    decode(&bad_crc).expect_err("wrong CRC-32");

    let mut chunks = read_chunks(&file);
    let pixels = chunks.iter_mut().find(|chunk| &chunk.kind == b"IDAT").expect("pixels");
    *pixels.data.last_mut().expect("not empty") ^= 1;
    decode(&write_png(&chunks)).expect_err("wrong Adler-32");
}

#[test]
fn invalid_palettes_are_rejected() {
    let file = |palette_len: usize| {
        write_png(&[
            Chunk::new(b"IHDR", vec![0, 0, 0, 1, 0, 0, 0, 1, 8, 3, 0, 0, 0]),
            Chunk::new(b"PLTE", vec![7; palette_len]),
            Chunk::new(b"IDAT", zlib_stored(&[0, 0])),
            Chunk::new(b"IEND", Vec::new()),
        ])
    };
    for len in [3, 6, 768] {
        assert_eq!(decode(&file(len)).expect("valid palette").data(), [7, 7, 7, 255]);
    }
    for len in [0, 1, 2, 4, 767, 769, 771, 3000] {
        let error = decode(&file(len)).expect_err("invalid palette");
        assert!(matches!(error, ImageError::Malformed { .. }), "{len}: {error:?}");
    }
}
