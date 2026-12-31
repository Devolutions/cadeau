//! AVIF files. The tests of `xmf-avif` check the pixels.

use xmf_image::{Image, ImageError, ImageFormat, ImageView};

use crate::files::TempDir;

/// 83x61 pixels, with transparency.
const TRANSPARENT: &[u8] = include_bytes!("../../../xmf-avif/tests/data/i444-alpha.avif");

#[cfg(feature = "avif")]
#[test]
fn files_are_loaded() {
    let dir = TempDir::new("avif");
    let path = dir.path().join("picture.avif");
    std::fs::write(&path, TRANSPARENT).expect("saved");
    let image = Image::load_file(&path).expect("loaded");
    assert_eq!((image.width(), image.height(), image.step()), (83, 61, 83 * 4));

    let decoder = xmf_avif::Decoder::new(TRANSPARENT).expect("valid file");
    let mut expected = vec![0; 83 * 61 * 4];
    decoder.decode(&mut expected, 83 * 4).expect("valid file");
    assert_eq!(image.data(), expected);
}

#[cfg(feature = "avif")]
#[test]
fn damaged_files_are_errors() {
    for file in [&TRANSPARENT[..TRANSPARENT.len() / 2], b"BM", b""] {
        let error = Image::decode(file, ImageFormat::Avif).expect_err("damaged");
        assert!(matches!(
            error,
            ImageError::Malformed {
                format: ImageFormat::Avif,
                ..
            }
        ));
    }
}

/// Keeps only the pixel in the middle of [`TRANSPARENT`].
///
/// Its size is 1x1, without an offset. This takes the place of four properties that the decoder does not need.
#[cfg(feature = "avif")]
fn cropped() -> Vec<u8> {
    let find = |kind: &[u8]| TRANSPARENT.windows(4).position(|name| name == kind).expect("box") - 4;
    let mut file = TRANSPARENT.to_vec();
    let size = [1u32, 1, 1, 1, 0, 1, 0, 1].map(u32::to_be_bytes).concat();
    let crop = [&b"\0\0\0\x28clap"[..], &size, b"\0\0\0\x15free"].concat();
    file[find(b"pixi")..][..crop.len()].copy_from_slice(&crop);
    // Two items with four properties each. The first one is the size.
    let associations = find(b"ipma") + 16;
    file[associations..][..14].copy_from_slice(&[0, 1, 4, 1, 2, 1, 1, 0, 2, 4, 1, 5, 1, 1]);
    file
}

#[cfg(feature = "avif")]
#[test]
fn large_images_are_refused() {
    let mut options = xmf_image::DecodeOptions::default();
    options.max_decoded_bytes = 83 * 61 * 4;
    assert!(Image::decode_with(TRANSPARENT, ImageFormat::Avif, &options).is_ok());

    // One pixel is visible, but all are decoded.
    let cropped = cropped();
    let image = Image::decode_with(&cropped, ImageFormat::Avif, &options).expect("valid file");
    assert_eq!((image.width(), image.height()), (1, 1));

    options.max_decoded_bytes -= 1;
    for file in [TRANSPARENT, &cropped] {
        let error = Image::decode_with(file, ImageFormat::Avif, &options).expect_err("too large");
        assert!(matches!(error, ImageError::LimitExceeded));
    }
}

#[cfg(not(feature = "avif"))]
#[test]
fn files_are_not_supported() {
    let error = Image::decode(TRANSPARENT, ImageFormat::Avif).expect_err("not in this build");
    assert!(matches!(error, ImageError::Unsupported { .. }), "{error:?}");
}

#[test]
fn files_are_not_saved() {
    assert!(!ImageFormat::Avif.can_be_saved());
    let view = ImageView::new(&[1, 2, 3, 4], 1, 1, 4).expect("valid view");
    let dir = TempDir::new("avif-saving");
    let path = dir.path().join("picture.avif");
    for error in [
        view.encode(ImageFormat::Avif).expect_err("not saved"),
        view.save_file(&path).expect_err("not saved"),
    ] {
        assert!(matches!(error, ImageError::Unsupported { .. }), "{error:?}");
    }
    assert!(!path.exists());
}
