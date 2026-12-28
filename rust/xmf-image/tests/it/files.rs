use std::path::{Path, PathBuf};
use std::{env, fs, process};

use xmf_image::{DecodeOptions, EncodeOptions, Image, ImageError, ImageFormat, ImageView};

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
    ] {
        assert_eq!(ImageFormat::from_path(path).ok(), Some(expected), "{path}");
    }

    for path in ["", "png", "a.", "a.jpg", "a.png.txt", "a.png/b", "..", "a.pngx"] {
        let error = ImageFormat::from_path(path).expect_err("unknown");
        assert!(matches!(error, ImageError::UnknownExtension), "{path}: {error:?}");
    }
}

#[test]
fn files_are_saved_and_loaded() {
    let dir = TempDir::new("files");
    // Not ASCII, which the native implementation does not support when saving a PNG file on Windows.
    for (name, signature) in [("é世.png", &b"\x89PNG"[..]), ("é世.bmp", b"BM")] {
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

    let unknown = dir.path().join("a.jpg");
    let error = sample().save_file(&unknown).expect_err("unknown extension");
    assert!(matches!(error, ImageError::UnknownExtension), "{error:?}");
    assert!(!unknown.exists());
}
