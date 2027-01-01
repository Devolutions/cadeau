use xmf_image::{EncodeOptions, Image, ImageError, ImageFormat, ImageView, PngCompression};

use crate::features::lossless_formats;
use crate::generator::Random;

/// Returns random pixels, including the alpha and the padding. The last row has no padding.
fn random_pixels(random: &mut Random, width: u32, height: u32, step: u32) -> Vec<u8> {
    random.bytes(ImageView::required_len(width, height, step).expect("valid dimensions"))
}

fn without_padding(view: ImageView<'_>, pixels: &[u8]) -> Vec<u8> {
    pixels
        .chunks(view.step() as usize)
        .flat_map(|row| &row[..view.width() as usize * 4])
        .copied()
        .collect()
}

#[test]
fn pixels_are_preserved() {
    let mut random = Random::new(3);

    for format in lossless_formats() {
        for (width, height) in [(1, 1), (1, 7), (7, 1), (3, 5), (64, 33), (257, 100)] {
            for padding in [0, 1, 4, 64, 1000] {
                let step = width * 4 + padding;
                let pixels = random_pixels(&mut random, width, height, step);
                let view = ImageView::new(&pixels, width, height, step).expect("valid view");

                let encoded = view.encode(format).expect("encoded");
                let image = Image::decode(&encoded, format).expect("decoded");

                let context = format!("{format} {width}x{height} step {step}");
                assert_eq!((image.width(), image.height()), (width, height), "{context}");
                assert_eq!(image.step(), width * 4, "{context}");
                assert!(image.data() == without_padding(view, &pixels), "{context}");
            }
        }
    }
}

#[test]
fn every_png_compression_is_lossless() {
    let (width, height) = (200, 150);
    // Compressible, unlike random pixels, and with every alpha value.
    let pixels: Vec<u8> = (0..height)
        .flat_map(|y: u32| (0..width).flat_map(move |x: u32| [x, y, x / 16 * 16, x + y].map(|v| v.to_le_bytes()[0])))
        .collect();
    let view = ImageView::new(&pixels, width, height, width * 4).expect("valid view");

    for compression in [PngCompression::Fast, PngCompression::Balanced, PngCompression::High] {
        let mut options = EncodeOptions::default();
        options.png_compression = compression;

        let encoded = view.encode_with(ImageFormat::Png, &options).expect("encoded");
        assert!(encoded.len() < pixels.len() / 2, "{compression:?}: {}", encoded.len());

        let image = Image::decode(&encoded, ImageFormat::Png).expect("decoded");
        assert!(image.data() == pixels, "{compression:?}");
    }
}

#[test]
fn invalid_views_are_rejected() {
    let pixels = [0; 64];
    let new = |width, height, step| ImageView::new(&pixels, width, height, step).map(|_| ());

    for (width, height) in [(0, 1), (1, 0), (0, 0), (1 << 30, 1), (u32::MAX, u32::MAX)] {
        let error = new(width, height, u32::MAX).expect_err("invalid dimensions");
        assert!(matches!(error, ImageError::InvalidDimensions { .. }), "{error:?}");
    }

    for step in [0, 1, 15] {
        let error = new(4, 2, step).expect_err("invalid step");
        assert!(
            matches!(error, ImageError::StepTooSmall { minimum: 16, .. }),
            "{error:?}"
        );
    }

    // Exactly 64 bytes, as the padding of the last row is not needed.
    new(4, 3, 24).expect("long enough");
    let error = new(4, 3, 25).expect_err("too short");
    assert!(
        matches!(error, ImageError::BufferTooShort { len: 64, required: 66 }),
        "{error:?}"
    );

    let error = new((1 << 30) - 1, u32::MAX, u32::MAX).expect_err("too short");
    assert!(
        matches!(error, ImageError::BufferTooShort { .. } | ImageError::LimitExceeded),
        "{error:?}"
    );
}

#[test]
fn images_can_be_edited_and_saved_again() {
    let view = ImageView::new(&[1, 2, 3, 4], 1, 1, 4).expect("valid view");
    let mut image = Image::decode(&view.encode(ImageFormat::Bmp).expect("encoded"), ImageFormat::Bmp).expect("decoded");

    image.data_mut()[3] = 9;

    let encoded = image.as_view().encode(ImageFormat::Png).expect("encoded");
    let image = Image::decode(&encoded, ImageFormat::Png).expect("decoded");
    assert_eq!(image.into_data(), [1, 2, 3, 9]);
}
