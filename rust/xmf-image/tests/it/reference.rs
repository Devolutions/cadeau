//! Compares the results with the native implementation.
//!
//! These tests do nothing unless `XMF_REFERENCE_LIBRARY` is the path of a native XMF library.

use std::ffi::{c_char, CString};
use std::path::Path;
use std::{env, fs, ptr, slice};

use libloading::{Library, Symbol};
use xmf_image::{Image, ImageFormat, ImageView};

use crate::files::TempDir;
use crate::generator::{Random, Spec, COLORS_AND_DEPTHS};

const LIBRARY_VARIABLE: &str = "XMF_REFERENCE_LIBRARY";

type LoadFile = unsafe extern "C" fn(*const c_char, *mut *mut u8, *mut u32, *mut u32, *mut u32) -> bool;
type SaveFile = unsafe extern "C" fn(*const c_char, *const u8, u32, u32, u32) -> bool;
type FreeData = unsafe extern "C" fn(*mut u8);

struct Reference(Library);

#[derive(Debug, PartialEq, Eq)]
struct Loaded {
    data: Vec<u8>,
    width: u32,
    height: u32,
    step: u32,
}

impl From<Image> for Loaded {
    fn from(image: Image) -> Self {
        Self {
            width: image.width(),
            height: image.height(),
            step: image.step(),
            data: image.into_data(),
        }
    }
}

impl Reference {
    /// Returns `None` if the tests must be skipped.
    fn open() -> Option<Self> {
        let path = env::var_os(LIBRARY_VARIABLE)?;
        // SAFETY: The variable is set by the developer to a trusted library.
        let library = unsafe { Library::new(&path) };
        Some(Self(library.unwrap_or_else(|error| {
            panic!("{LIBRARY_VARIABLE} is {path:?}: {error}")
        })))
    }

    fn load_file(&self, path: &Path) -> Option<Loaded> {
        // SAFETY: The type matches the declaration in `XmfImage.h`.
        let load_file: Symbol<'_, LoadFile> = unsafe { self.0.get(b"XmfImage_LoadFile") }.expect("load function");
        // SAFETY: The type matches the declaration in `XmfImage.h`.
        let free_data: Symbol<'_, FreeData> = unsafe { self.0.get(b"XmfImage_FreeData") }.expect("free function");

        let path = c_path(path);
        let mut data = ptr::null_mut();
        let (mut width, mut height, mut step) = (0, 0, 0);

        // SAFETY: The path ends with a null character, and the other arguments are valid for writes.
        let is_loaded = unsafe { load_file(path.as_ptr(), &mut data, &mut width, &mut height, &mut step) };
        if !is_loaded {
            return None;
        }

        // SAFETY: The function succeeded, so the buffer holds `height` rows of `step` bytes.
        let copy = unsafe { slice::from_raw_parts(data, height as usize * step as usize) }.to_vec();
        // SAFETY: The buffer was returned by the library, and is not used anymore.
        unsafe { free_data(data) };

        Some(Loaded {
            data: copy,
            width,
            height,
            step,
        })
    }

    fn save_file(&self, path: &Path, view: ImageView<'_>, data: &[u8]) {
        assert_eq!(data.len(), view.step() as usize * view.height() as usize);

        // SAFETY: The type matches the declaration in `XmfImage.h`.
        let save_file: Symbol<'_, SaveFile> = unsafe { self.0.get(b"XmfImage_SaveFile") }.expect("save function");

        let path = c_path(path);
        // SAFETY: The path ends with a null character, and the length of the buffer is checked above.
        let is_saved = unsafe { save_file(path.as_ptr(), data.as_ptr(), view.width(), view.height(), view.step()) };
        assert!(is_saved, "{path:?}");
    }
}

fn c_path(path: &Path) -> CString {
    CString::new(path.to_str().expect("UTF-8 path")).expect("no null character")
}

#[test]
fn png_files_are_decoded_identically() {
    let Some(reference) = Reference::open() else { return };
    let dir = TempDir::new("reference-decoding");
    let path = dir.path().join("image.png");
    let mut random = Random::new(8);

    for (color, depth) in COLORS_AND_DEPTHS {
        for interlaced in [false, true] {
            for transparency in [false, true] {
                for (width, height) in [(1, 1), (5, 3), (9, 9), (70, 41)] {
                    let spec = Spec {
                        width,
                        height,
                        color,
                        depth,
                        interlaced,
                        transparency,
                        // libpng treats 16-bit images as linear without it, and converts them.
                        srgb: true,
                    };
                    fs::write(&path, spec.generate(&mut random).file).expect("written");

                    let expected = reference.load_file(&path).expect("loaded by the reference");
                    let actual = Loaded::from(Image::load_file(&path).expect("loaded"));
                    assert!(actual == expected, "{spec:?}");
                }
            }
        }
    }
}

#[test]
fn files_are_exchanged_with_the_reference() {
    let Some(reference) = Reference::open() else { return };
    let dir = TempDir::new("reference-exchange");
    let mut random = Random::new(9);

    for extension in ["png", "bmp"] {
        let theirs = dir.path().join("theirs").with_extension(extension);
        let ours = dir.path().join("ours").with_extension(extension);

        for (width, height) in [(1, 1), (7, 5), (300, 200)] {
            for padding in [0, 4, 100] {
                let context = format!("{extension} {width}x{height} padding {padding}");
                let step = width * 4 + padding;
                let pixels = random.bytes(step as usize * height as usize);
                let view = ImageView::new(&pixels, width, height, step).expect("valid view");

                reference.save_file(&theirs, view, &pixels);
                view.save_file(&ours).expect("saved");

                // Both implementations agree on both files.
                let from_theirs = Loaded::from(Image::load_file(&theirs).expect("loaded"));
                assert!(reference.load_file(&theirs).as_ref() == Some(&from_theirs), "{context}");
                let from_ours = Loaded::from(Image::load_file(&ours).expect("loaded"));
                assert!(reference.load_file(&ours).as_ref() == Some(&from_ours), "{context}");

                // The pixels are the same, even if the reference keeps the padding of BMP files.
                let packed = |loaded: &Loaded| -> Vec<u8> {
                    let rows = loaded.data.chunks(loaded.step as usize);
                    rows.flat_map(|row| &row[..width as usize * 4]).copied().collect()
                };
                assert!(packed(&from_theirs) == packed(&from_ours), "{context}");

                if extension == "bmp" && padding == 0 {
                    assert!(fs::read(&theirs).ok() == fs::read(&ours).ok(), "{context}");
                }
            }
        }
    }
}

#[test]
fn encoding_uses_the_same_png_chunks() {
    let Some(reference) = Reference::open() else { return };
    let dir = TempDir::new("reference-chunks");
    let path = dir.path().join("image.png");
    let pixels = [1, 2, 3, 4];
    let view = ImageView::new(&pixels, 1, 1, 4).expect("valid view");

    reference.save_file(&path, view, &pixels);
    let theirs = crate::generator::read_chunks(&fs::read(&path).expect("file"));
    let ours = crate::generator::read_chunks(&view.encode(ImageFormat::Png).expect("encoded"));

    let metadata = |chunks: &[crate::generator::Chunk]| -> Vec<([u8; 4], Vec<u8>)> {
        let chunks = chunks.iter().filter(|chunk| &chunk.kind != b"IDAT");
        chunks.map(|chunk| (chunk.kind, chunk.data.clone())).collect()
    };
    assert_eq!(metadata(&ours), metadata(&theirs));
}
