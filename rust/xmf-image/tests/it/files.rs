use std::path::{Path, PathBuf};
use std::{env, fs, process};

use xmf_image::{DecodeOptions, EncodeOptions, Image, ImageError, ImageFormat, ImageView, PixelBuffer};

use crate::features::lossless_formats;
use crate::generator::Random;

/// A directory removed when dropped.
pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("xmf-image-{name}-{}", process::id()));
        fs::create_dir_all(&path).expect("temporary directory");
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sample() -> ImageView<'static> {
    ImageView::new(&[1, 2, 3, 4, 5, 6, 7, 8], 2, 1, 8).expect("valid view")
}

#[test]
fn extension_gives_the_format() {
    for (path, expected) in [
        ("a.png", ImageFormat::Png),
        ("a.PNG", ImageFormat::Png),
        ("dir.bmp/a.b.Png", ImageFormat::Png),
        (".png", ImageFormat::Png),
        ("a.bmp", ImageFormat::Bmp),
        ("a.BMP", ImageFormat::Bmp),
        ("a.webp", ImageFormat::WebP),
        ("a.WebP", ImageFormat::WebP),
        ("a.jpg", ImageFormat::Jpeg),
        ("a.JPEG", ImageFormat::Jpeg),
        ("a.avif", ImageFormat::Avif),
        ("a.AVIF", ImageFormat::Avif),
    ] {
        assert_eq!(ImageFormat::from_path(path).ok(), Some(expected), "{path}");
    }

    for path in ["", "png", "a.", "a.gif", "a.png.txt", "a.png/b", "..", "a.pngx"] {
        let error = ImageFormat::from_path(path).expect_err("unknown");
        assert!(matches!(error, ImageError::UnknownExtension), "{path}: {error:?}");
    }
}

#[test]
fn files_are_saved_and_loaded() {
    let dir = TempDir::new("files");
    // Not ASCII, which the native implementation does not support when saving a PNG file on Windows.
    for format in lossless_formats() {
        let (name, signature) = match format {
            ImageFormat::Png => ("é世.png", &b"\x89PNG"[..]),
            ImageFormat::Bmp => ("é世.bmp", &b"BM"[..]),
            _ => ("é世.webp", &b"RIFF"[..]),
        };
        let path = dir.path().join(name);
        sample().save_file(&path).expect("saved");
        assert!(fs::read(&path).expect("file").starts_with(signature), "{name}");

        let image = Image::load_file(&path).expect("loaded");
        assert_eq!(image.data(), [1, 2, 3, 4, 5, 6, 7, 8], "{name}");

        let copy = dir.path().join(format!("copy of {name}"));
        image.save_file(&copy).expect("saved");
        assert_eq!(Image::load_file(&copy).expect("loaded"), image, "{name}");
    }
}

#[test]
fn files_have_the_same_content_as_encoded_images() {
    let dir = TempDir::new("content");
    let mut random = Random::new(5);
    // The last ones take several writes and reads.
    for (width, height) in [(3, 2), (100, 81), (100, 82), (600, 500)] {
        for step in [width * 4, width * 4 + 12] {
            let pixels = random.bytes(ImageView::required_len(width, height, step).expect("valid dimensions"));
            let view = ImageView::new(&pixels, width, height, step).expect("valid view");

            for format in lossless_formats() {
                let context = format!("{format} {width}x{height} step {step}");
                let path = dir.path().join("image");
                view.save_file_with(&path, format, &EncodeOptions::default())
                    .expect("saved");
                let encoded = view.encode(format).expect("encoded");
                assert!(fs::read(&path).expect("file") == encoded, "{context}");

                let image = Image::load_file_with(&path, format, &DecodeOptions::default()).expect("loaded");
                assert!(image == Image::decode(&encoded, format).expect("decoded"), "{context}");
            }
        }
    }
}

#[test]
fn files_are_loaded_into_the_memory_of_the_caller() {
    struct Pixels(Box<[u8]>);

    impl PixelBuffer for Pixels {
        fn allocate(len: usize) -> Option<Self> {
            Some(Self(vec![0; len].into()))
        }

        fn prefix_mut(&mut self, len: usize) -> &mut [u8] {
            &mut self.0[..len]
        }
    }

    let dir = TempDir::new("memory");
    for format in lossless_formats() {
        let path = dir.path().join("image");
        sample()
            .save_file_with(&path, format, &EncodeOptions::default())
            .expect("saved");

        let image = Image::<Pixels>::load_file_into(&path, format, &DecodeOptions::default()).expect("loaded");
        assert_eq!((image.width(), image.height(), image.step()), (2, 1, 8), "{format}");
        assert_eq!(*image.into_data().0, [1, 2, 3, 4, 5, 6, 7, 8], "{format}");
    }
}

#[test]
fn format_can_differ_from_the_extension() {
    let path_dir = TempDir::new("format");
    let path = path_dir.path().join("image.png");
    sample()
        .save_file_with(&path, ImageFormat::Bmp, &EncodeOptions::default())
        .expect("saved");

    Image::load_file_with(&path, ImageFormat::Bmp, &DecodeOptions::default()).expect("BMP");
    let error = Image::load_file(&path).expect_err("not a PNG");
    assert!(matches!(error, ImageError::Malformed { .. }), "{error:?}");
}

#[test]
fn file_errors_are_reported() {
    let dir = TempDir::new("errors");

    let error = Image::load_file(dir.path().join("missing.png")).expect_err("missing file");
    assert!(matches!(error, ImageError::Io(_)), "{error:?}");

    let error = sample()
        .save_file(dir.path().join("missing").join("a.png"))
        .expect_err("missing directory");
    assert!(matches!(error, ImageError::Io(_)), "{error:?}");

    let unknown = dir.path().join("a.gif");
    let error = sample().save_file(&unknown).expect_err("unknown extension");
    assert!(matches!(error, ImageError::UnknownExtension), "{error:?}");
    assert!(!unknown.exists());
}
