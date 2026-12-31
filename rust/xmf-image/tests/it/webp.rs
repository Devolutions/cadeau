//! WebP files. The tests of `xmf-webp` check the pixels.

use xmf_image::{
    DecodeOptions, EncodeOptions, Image, ImageError, ImageFormat, ImageView, LosslessLevel, LossyQuality,
    WebPCompression,
};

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

#[test]
fn compression_can_be_chosen() {
    let original = Image::decode(LOSSY, ImageFormat::WebP).expect("valid file");
    let encode = |compression| {
        let mut options = EncodeOptions::default();
        options.webp_compression = compression;
        let encoded = original.as_view().encode_with(ImageFormat::WebP, &options);
        encoded.expect("encoded")
    };

    let default = original.as_view().encode(ImageFormat::WebP).expect("encoded");
    assert!(default == encode(WebPCompression::Lossless(LosslessLevel::default())));
    let mut lengths = vec![default.len()];
    for level in [LosslessLevel::FASTEST, LosslessLevel::SMALLEST] {
        let encoded = encode(WebPCompression::Lossless(level));
        assert!(Image::decode(&encoded, ImageFormat::WebP).expect("decoded") == original);
        lengths.push(encoded.len());
    }
    for quality in [LossyQuality::LOWEST, LossyQuality::default()] {
        let encoded = encode(WebPCompression::Lossy(quality));
        let image = Image::decode(&encoded, ImageFormat::WebP).expect("decoded");
        assert_eq!((image.width(), image.height()), (83, 61));
        assert!(image != original);
        assert!(lengths.iter().all(|&len| encoded.len() < len));
    }
}

#[test]
fn images_that_are_too_large_for_the_format_are_not_saved() {
    let pixels = vec![0; 16384 * 4];
    let view = ImageView::new(&pixels, 16384, 1, 16384 * 4).expect("valid view");
    let error = view.encode(ImageFormat::WebP).expect_err("too wide");
    assert!(matches!(error, ImageError::Unsupported { .. }), "{error:?}");
    assert!(view.encode(ImageFormat::Png).is_ok());
}
