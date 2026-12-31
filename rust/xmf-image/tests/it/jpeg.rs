//! JPEG files. The tests of `xmf-jpeg` check the pixels.

use xmf_image::{DecodeOptions, EncodeOptions, Image, ImageError, ImageFormat, ImageView, JpegQuality};

use crate::files::TempDir;

/// 83x61 pixels.
const BASELINE: &[u8] = include_bytes!("../../../xmf-jpeg/tests/data/420.jpg");
const PROGRESSIVE: &[u8] = include_bytes!("../../../xmf-jpeg/tests/data/progressive.jpg");

#[test]
fn files_are_loaded() {
    let dir = TempDir::new("jpeg");
    for (file, name) in [(BASELINE, "picture.jpg"), (PROGRESSIVE, "picture.jpeg")] {
        let path = dir.path().join(name);
        std::fs::write(&path, file).expect("saved");
        let image = Image::load_file(&path).expect("loaded");
        assert_eq!((image.width(), image.height(), image.step()), (83, 61, 83 * 4));

        let decoder = xmf_jpeg::Decoder::new(file).expect("valid file");
        let mut expected = vec![0; 83 * 61 * 4];
        decoder.decode(&mut expected, 83 * 4).expect("valid file");
        assert_eq!(image.data(), expected);
    }
}

#[test]
fn damaged_files_are_errors() {
    for file in [BASELINE, PROGRESSIVE] {
        let error = Image::decode(&file[..file.len() / 2], ImageFormat::Jpeg).expect_err("truncated");
        assert!(matches!(
            error,
            ImageError::Malformed {
                format: ImageFormat::Jpeg,
                ..
            }
        ));
    }
    assert!(Image::decode(b"BM", ImageFormat::Jpeg).is_err());
    assert!(Image::decode(b"", ImageFormat::Jpeg).is_err());
}

#[test]
fn large_images_are_refused() {
    let mut options = DecodeOptions::default();
    options.max_decoded_bytes = 83 * 61 * 4;
    assert!(Image::decode_with(BASELINE, ImageFormat::Jpeg, &options).is_ok());
    options.max_decoded_bytes -= 1;
    let error = Image::decode_with(BASELINE, ImageFormat::Jpeg, &options).expect_err("too large");
    assert!(matches!(error, ImageError::LimitExceeded));
}

#[test]
fn quality_can_be_chosen() {
    let original = Image::decode(BASELINE, ImageFormat::Jpeg).expect("valid file");
    let dir = TempDir::new("jpeg-quality");
    let path = dir.path().join("picture.jpg");
    original.save_file(&path).expect("saved");
    let default = std::fs::read(&path).expect("file");

    let mut last_len = 0;
    for quality in [0, 75, 90, 100] {
        let mut options = EncodeOptions::default();
        options.jpeg_quality = JpegQuality::new(quality).expect("valid quality");
        let encoded = original
            .as_view()
            .encode_with(ImageFormat::Jpeg, &options)
            .expect("encoded");
        assert_eq!(encoded == default, quality == 90);
        assert!(encoded.len() > last_len, "{quality}");
        last_len = encoded.len();
        let image = Image::decode(&encoded, ImageFormat::Jpeg).expect("decoded");
        assert_eq!((image.width(), image.height()), (83, 61));
    }
}

#[test]
fn transparency_is_lost() {
    let pixels = [10, 200, 90, 0].repeat(16);
    let view = ImageView::new(&pixels, 4, 4, 16).expect("valid view");
    let encoded = view.encode(ImageFormat::Jpeg).expect("encoded");
    let image = Image::decode(&encoded, ImageFormat::Jpeg).expect("decoded");
    for (pixel, original) in image.data().chunks_exact(4).zip(pixels.chunks_exact(4)) {
        assert_eq!(pixel[3], 255);
        assert!(pixel[..3].iter().zip(original).all(|(a, b)| a.abs_diff(*b) < 4));
    }
}

#[test]
fn images_that_are_too_large_for_the_format_are_not_saved() {
    let pixels = vec![0; 65501 * 4];
    let view = ImageView::new(&pixels, 65501, 1, 65501 * 4).expect("valid view");
    let error = view.encode(ImageFormat::Jpeg).expect_err("too wide");
    assert!(matches!(error, ImageError::Unsupported { .. }), "{error:?}");
}
