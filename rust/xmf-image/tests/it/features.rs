//! The formats whose features are off.

use std::fs;

use xmf_image::{Image, ImageError, ImageFormat, ImageView};

use crate::files::TempDir;

/// The formats that can be saved without a loss, in this build.
pub(crate) fn lossless_formats() -> impl Iterator<Item = ImageFormat> {
    let webp = cfg!(feature = "webp").then_some(ImageFormat::WebP);
    [ImageFormat::Png, ImageFormat::Bmp].into_iter().chain(webp)
}

#[test]
fn missing_formats_are_errors() {
    let dir = TempDir::new("features");
    let view = ImageView::new(&[1, 2, 3, 4], 1, 1, 4).expect("valid view");
    for (is_there, format, name) in [
        (cfg!(feature = "webp"), ImageFormat::WebP, "a.webp"),
        (cfg!(feature = "jpeg"), ImageFormat::Jpeg, "a.jpg"),
        (cfg!(feature = "avif"), ImageFormat::Avif, "a.avif"),
    ] {
        let is_missing = |error: &ImageError| {
            matches!(error, ImageError::Unsupported { format: other, feature } if *other == format
                && *feature == "the format is not in this build")
        };
        let error = Image::decode(b"other data", format).expect_err("not an image");
        assert_eq!(is_missing(&error), !is_there, "{name}: {error}");

        assert_eq!(format.can_be_saved(), is_there, "{name}");
        if !is_there {
            let error = view.encode(format).expect_err("missing");
            assert!(is_missing(&error), "{name}: {error}");
            // A file that was there stays the same.
            let path = dir.path().join(name);
            fs::write(&path, b"before").expect("written");
            let error = view.save_file(&path).expect_err("missing");
            assert!(is_missing(&error), "{name}: {error}");
            assert_eq!(fs::read(&path).expect("file"), b"before", "{name}");
        }
    }
}
