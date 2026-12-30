//! WebP files. The tests of `xmf-webp` check the pixels.

use xmf_image::{DecodeOptions, Image, ImageError, ImageFormat};

use crate::files::TempDir;

/// 83x61 pixels.
const LOSSY: &[u8] = include_bytes!("../../../xmf-webp/tests/data/lossy-alpha.webp");
const LOSSLESS: &[u8] = include_bytes!("../../../xmf-webp/tests/data/lossless.webp");

#[test]
fn files_are_loaded() {
    let dir = TempDir::new("webp");
    let path = dir.path().join("picture.webp");
    for file in [LOSSY, LOSSLESS] {
        std::fs::write(&path, file).expect("saved");
        let image = Image::load_file(&path).expect("loaded");
        assert_eq!((image.width(), image.height(), image.step()), (83, 61, 83 * 4));

        let decoder = xmf_webp::Decoder::new(file).expect("valid file");
        let mut expected = vec![0; 83 * 61 * 4];
        decoder.decode(&mut expected, 83 * 4).expect("valid file");
        assert_eq!(image.data(), expected);
    }
}

#[test]
fn damaged_files_are_errors() {
    for file in [LOSSY, LOSSLESS] {
        let error = Image::decode(&file[..file.len() / 2], ImageFormat::WebP).expect_err("truncated");
        assert!(matches!(
            error,
            ImageError::Malformed {
                format: ImageFormat::WebP,
                ..
            }
        ));
    }
    assert!(Image::decode(b"BM", ImageFormat::WebP).is_err());
    assert!(Image::decode(b"", ImageFormat::WebP).is_err());
}

#[test]
fn large_images_are_refused() {
    let mut options = DecodeOptions::default();
    options.max_decoded_bytes = 83 * 61 * 4;
    assert!(Image::decode_with(LOSSY, ImageFormat::WebP, &options).is_ok());
    options.max_decoded_bytes -= 1;
    let error = Image::decode_with(LOSSY, ImageFormat::WebP, &options).expect_err("too large");
    assert!(matches!(error, ImageError::LimitExceeded));
}
