use xmf_image::{DecodeOptions, Image, ImageError, ImageFormat};

use crate::generator::{Color, Random, Spec, COLORS_AND_DEPTHS};

#[test]
fn every_color_depth_and_interlacing() {
    let mut random = Random::new(1);

    for (color, depth) in COLORS_AND_DEPTHS {
        for interlaced in [false, true] {
            for transparency in [false, true] {
                // Up to 9 pixels to cover the interlacing passes left empty, and larger to cover several bytes.
                let small = (1..=9).flat_map(|width| (1..=9).map(move |height| (width, height)));
                for (width, height) in small.chain([(33, 21)]) {
                    let spec = Spec {
                        width,
                        height,
                        color,
                        depth,
                        interlaced,
                        transparency,
                        srgb: false,
                    };
                    let generated = spec.generate(&mut random);
                    let image = Image::decode(&generated.file, ImageFormat::Png)
                        .unwrap_or_else(|error| panic!("{spec:?}: {error:?}"));

                    assert_eq!(image.width() as usize, width, "{spec:?}");
                    assert_eq!(image.height() as usize, height, "{spec:?}");
                    assert_eq!(image.step(), image.width() * 4, "{spec:?}");
                    assert!(image.data() == generated.bgra, "wrong pixels: {spec:?}");
                }
            }
        }
    }
}

#[test]
fn limit_applies_to_decoded_pixels() {
    let spec = Spec {
        width: 100,
        height: 50,
        color: Color::Gray,
        depth: 1,
        interlaced: false,
        transparency: false,
        srgb: false,
    };
    let file = spec.generate(&mut Random::new(2)).file;
    let mut options = DecodeOptions::default();

    options.max_decoded_bytes = 100 * 50 * 4;
    assert!(Image::decode_with(&file, ImageFormat::Png, &options).is_ok());

    options.max_decoded_bytes -= 1;
    let error = Image::decode_with(&file, ImageFormat::Png, &options).expect_err("over the limit");
    assert!(matches!(error, ImageError::LimitExceeded), "{error:?}");
}
