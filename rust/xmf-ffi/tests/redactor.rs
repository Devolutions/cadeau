//! Hides parts of recordings through the C interface. `xmf-media` has the tests of the files.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::undocumented_unsafe_blocks)] // The pointers all come from live variables of the same test.
#![allow(clippy::multiple_unsafe_ops_per_block)]

use core::ffi::{c_int, c_void};
use core::ptr;
use std::ffi::CString;
use std::path::PathBuf;
use std::{env, fs, process};

use xmf_ffi::*;

const CODECS: [u32; 4] = [0, 1, 2, 3];
const SIZE: (u32, u32) = (128, 96);
const MS: u64 = 1_000_000;

const ERROR_OPEN: c_int = -1001;
const ERROR_ARGUMENT: c_int = -1006;
#[cfg(feature = "encryption")]
const ERROR_ENCODED: c_int = -1011;
const ERROR_NOTHING: c_int = -1012;
const ERROR_CANCELLED: c_int = -1020;

struct TempFile(PathBuf);

impl TempFile {
    fn new(name: &str) -> Self {
        Self(env::temp_dir().join(format!("xmf-ffi-redactor-{}-{name}", process::id())))
    }

    fn text(&self) -> CString {
        CString::new(self.0.to_str().unwrap()).unwrap()
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Records 3 seconds of a light screen, with an event after 1 second, and a tag.
fn record(name: &str, codec: u32) -> TempFile {
    let (width, height) = SIZE;
    let file = TempFile::new(name);
    unsafe {
        let recorder = XmfRecorder_New();
        assert!(XmfRecorder_SetCodec(recorder, codec));
        XmfRecorder_SetFrameSize(recorder, width, height);
        XmfRecorder_SetFrameRate(recorder, 10);
        XmfRecorder_SetFileName(recorder, file.text().as_ptr());
        XmfRecorder_SetEventsEnabled(recorder, true);
        assert!(XmfRecorder_SetTag(recorder, c"USER".as_ptr(), c"somebody".as_ptr()));
        XmfRecorder_SetCurrentTime(recorder, 1000);
        assert!(XmfRecorder_Init(recorder));
        for index in 0..30u8 {
            XmfRecorder_SetCurrentTime(recorder, 1000 + u64::from(index) * 100);
            let pixels = vec![200 + index; (width * height * 4) as usize];
            XmfRecorder_UpdateFrame(recorder, pixels.as_ptr(), 0, 0, width, height, width * 4);
            if index == 10 {
                assert!(XmfRecorder_AddEvent(
                    recorder,
                    c"test".as_ptr(),
                    c"secret text".as_ptr(),
                    2000
                ));
            }
        }
        XmfRecorder_Uninit(recorder);
        XmfRecorder_Free(recorder);
    }
    file
}

struct Redactor(*mut XmfRedactor);

impl Redactor {
    fn open(path: &TempFile) -> Result<Self, c_int> {
        let mut error = 1;
        let redactor = unsafe { XmfRedactor_Open(path.text().as_ptr(), &mut error) };
        assert_eq!(redactor.is_null(), error != 0);
        if redactor.is_null() {
            Err(error)
        } else {
            Ok(Self(redactor))
        }
    }

    fn add(&self, area: &XmfRedactArea) -> c_int {
        unsafe { XmfRedactor_AddArea(self.0, area) }
    }

    fn remaining_texts(&self) -> u64 {
        unsafe { XmfRedactor_GetRemainingTexts(self.0) }
    }

    /// Runs with a function that receives the parts that are done, from 0 to 1, and returns whether to go on.
    fn run(&self, path: &TempFile, mut progress: impl FnMut(f64) -> bool) -> c_int {
        let mut progress: &mut dyn FnMut(f64) -> bool = &mut progress;
        let context = ptr::from_mut(&mut progress).cast();
        unsafe { XmfRedactor_Run(self.0, path.text().as_ptr(), Some(report), context) }
    }
}

impl Drop for Redactor {
    fn drop(&mut self) {
        unsafe { XmfRedactor_Close(self.0) };
    }
}

unsafe extern "C" fn report(context: *mut c_void, done: u64, total: u64) -> bool {
    assert!(done <= total && total > 0);
    let progress = unsafe { &mut *context.cast::<&mut dyn FnMut(f64) -> bool>() };
    #[allow(clippy::cast_precision_loss)]
    progress(done as f64 / total as f64)
}

/// An area of 64x48 from 1 to 1.5 seconds.
fn area() -> XmfRedactArea {
    XmfRedactArea {
        struct_size: u32::try_from(size_of::<XmfRedactArea>()).unwrap(),
        x: 32,
        y: 16,
        width: 64,
        height: 48,
        start: 1000 * MS,
        end: 1500 * MS,
        ..XmfRedactArea::default()
    }
}

/// Returns the blue of a pixel at a time.
fn blue_at(path: &TempFile, time: u64, (x, y): (usize, usize)) -> u8 {
    unsafe {
        let mut error = 0;
        let preview = XmfPreview_Open(path.text().as_ptr(), &mut error);
        assert_eq!(error, 0);
        let mut picture = XmfPreviewPicture {
            struct_size: u32::try_from(size_of::<XmfPreviewPicture>()).unwrap(),
            width: 0,
            height: 0,
            step: 0,
            time: 0,
            data: ptr::null(),
        };
        // What the screen shows at this time.
        assert_eq!(XmfPreview_GetPicture(preview, time, 1, 0, 0, &mut picture), 0);
        assert_eq!((picture.width, picture.height), SIZE);
        let blue = *picture.data.add(y * picture.step as usize + x * 4);
        XmfPreview_Close(preview);
        blue
    }
}

fn contains(path: &TempFile, text: &[u8]) -> bool {
    fs::read(&path.0)
        .unwrap()
        .windows(text.len())
        .any(|bytes| bytes == text)
}

#[test]
#[cfg_attr(not(all(feature = "av1", feature = "h264")), ignore = "needs AV1 and H.264")]
fn areas_and_texts_are_hidden() {
    for codec in CODECS {
        let input = record(&format!("{codec}"), codec);
        let output = TempFile::new(&format!("{codec}-out"));
        let redactor = Redactor::open(&input).unwrap();
        assert_eq!(redactor.add(&area()), 0);
        let mut parts = Vec::new();
        let result = redactor.run(&output, |part| {
            parts.push(part);
            true
        });
        assert_eq!(result, 0, "{codec}");
        assert_eq!((parts[0], parts[parts.len() - 1]), (0.0, 1.0));
        assert_eq!(unsafe { XmfRedactor_GetLostPictures(redactor.0) }, 0);

        let inside = (64, 40);
        assert!(blue_at(&input, 1200 * MS, inside) > 180);
        assert!(blue_at(&output, 1200 * MS, inside) < 20, "{codec}");
        assert!(blue_at(&output, 1200 * MS, (8, 8)) > 180);
        assert!(blue_at(&output, 500 * MS, inside) > 180);
        assert!(blue_at(&output, 2000 * MS, inside) > 180);

        assert_eq!(redactor.remaining_texts(), 1, "{codec}");
        assert!(contains(&output, b"secret text") && contains(&output, b"somebody"));
        assert_eq!(unsafe { XmfRedactor_RemoveTexts(redactor.0, 1000 * MS, 1500 * MS) }, 0);
        unsafe { XmfRedactor_RemoveTags(redactor.0) };
        // It also works without a function.
        let path = output.text();
        let result = unsafe { XmfRedactor_Run(redactor.0, path.as_ptr(), None, ptr::null_mut()) };
        assert_eq!(result, 0);
        assert_eq!(redactor.remaining_texts(), 0, "{codec}");
        assert!(!contains(&output, b"secret text") && !contains(&output, b"somebody"));
    }
}

#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn other_styles_and_silence() {
    let input = record("styles", 1);
    // The screen has one level, so blurred areas and squares have it too.
    for style in [1, 2] {
        let output = TempFile::new(&format!("styles-out-{style}"));
        let redactor = Redactor::open(&input).unwrap();
        assert_eq!(redactor.add(&XmfRedactArea { style, ..area() }), 0);
        assert_eq!(redactor.run(&output, |_| true), 0);
        assert!(blue_at(&output, 1200 * MS, (64, 40)) > 180);
    }

    let input = TempFile::new("sound");
    unsafe {
        let recorder = XmfRecorder_New();
        assert!(XmfRecorder_SetCodec(recorder, 0));
        assert!(XmfRecorder_SetAudioFormat(recorder, 1, 48_000, 1));
        XmfRecorder_SetFrameSize(recorder, SIZE.0, SIZE.1);
        XmfRecorder_SetFrameRate(recorder, 10);
        XmfRecorder_SetFileName(recorder, input.text().as_ptr());
        XmfRecorder_SetCurrentTime(recorder, 1000);
        assert!(XmfRecorder_Init(recorder));
        let pixels = vec![200u8; (SIZE.0 * SIZE.1 * 4) as usize];
        // Noise, which needs many bytes.
        let samples: Vec<i16> = (0..4800i32)
            .map(|index| i16::try_from(index * index * 31 % 20_011 - 10_000).unwrap())
            .collect();
        for index in 0..20 {
            let time = 1000 + index * 100;
            XmfRecorder_SetCurrentTime(recorder, time);
            XmfRecorder_UpdateFrame(recorder, pixels.as_ptr(), 0, 0, SIZE.0, SIZE.1, SIZE.0 * 4);
            assert!(XmfRecorder_UpdateAudio(recorder, samples.as_ptr().cast(), 4800, time));
        }
        XmfRecorder_Uninit(recorder);
        XmfRecorder_Free(recorder);
    }
    let output = TempFile::new("sound-out");
    let redactor = Redactor::open(&input).unwrap();
    assert_eq!(unsafe { XmfRedactor_SilenceSound(redactor.0, 0, u64::MAX) }, 0);
    assert_eq!(redactor.run(&output, |_| true), 0);
    let size = |path: &TempFile| fs::metadata(&path.0).unwrap().len();
    assert!(
        size(&output) < size(&input) / 2,
        "{} of {}",
        size(&output),
        size(&input)
    );
}

#[test]
fn cancelling_is_an_error() {
    let input = record("cancel", 0);
    let output = TempFile::new("cancel-out");
    let redactor = Redactor::open(&input).unwrap();
    assert_eq!(redactor.add(&area()), 0);
    // The second one is during the check.
    for last in [0.0, 0.9] {
        assert_eq!(redactor.run(&output, |part| part < last), ERROR_CANCELLED);
        assert!(!output.0.exists());
    }
}

#[test]
fn wrong_arguments_are_refused() {
    let input = record("arguments", 1);
    let output = TempFile::new("arguments-out");
    unsafe {
        let null = ptr::null_mut();
        assert!(XmfRedactor_Open(ptr::null(), ptr::null_mut()).is_null());
        let mut error = 0;
        assert!(XmfRedactor_Open(ptr::null(), &mut error).is_null());
        assert_eq!(error, ERROR_ARGUMENT);
        XmfRedactor_Close(null);
        assert_eq!(XmfRedactor_AddArea(null, &area()), ERROR_ARGUMENT);
        assert_eq!(XmfRedactor_RemoveTexts(null, 0, 1), ERROR_ARGUMENT);
        assert_eq!(XmfRedactor_SilenceSound(null, 0, 1), ERROR_ARGUMENT);
        XmfRedactor_RemoveTags(null);
        XmfRedactor_DropTransparency(null);
        XmfRedactor_DropTracks(null);
        assert_eq!(XmfRedactor_GetRemainingTexts(null), 0);
        assert_eq!(XmfRedactor_GetLostPictures(null), 0);
        let path = output.text();
        assert_eq!(XmfRedactor_Run(null, path.as_ptr(), None, null.cast()), ERROR_ARGUMENT);
    }

    let redactor = Redactor::open(&input).unwrap();
    assert_eq!(redactor.run(&output, |_| true), ERROR_NOTHING);
    let right = area();
    let wrong = [
        XmfRedactArea {
            struct_size: 0,
            ..right
        },
        XmfRedactArea {
            struct_size: right.struct_size - 1,
            ..right
        },
        XmfRedactArea { style: 3, ..right },
        XmfRedactArea { width: 0, ..right },
        XmfRedactArea { x: 65, ..right },
        XmfRedactArea { y: u32::MAX, ..right },
        XmfRedactArea {
            picture_width: 128,
            ..right
        },
        XmfRedactArea {
            picture_height: 96,
            ..right
        },
        XmfRedactArea {
            picture_width: 64,
            picture_height: 48,
            ..right
        },
        XmfRedactArea {
            end: right.start,
            ..right
        },
        XmfRedactArea {
            start: 60_000 * MS,
            end: u64::MAX,
            ..right
        },
    ];
    for wrong in wrong {
        assert_eq!(redactor.add(&wrong), ERROR_ARGUMENT, "{wrong:?}");
    }
    unsafe {
        assert_eq!(XmfRedactor_AddArea(redactor.0, ptr::null()), ERROR_ARGUMENT);
        assert_eq!(XmfRedactor_RemoveTexts(redactor.0, 5, 5), ERROR_ARGUMENT);
        assert_eq!(XmfRedactor_SilenceSound(redactor.0, 5, 5), ERROR_ARGUMENT);
        assert_eq!(
            XmfRedactor_SilenceSound(redactor.0, 60_000 * MS, u64::MAX),
            ERROR_ARGUMENT
        );
    }
    // None of them was added.
    assert_eq!(redactor.run(&output, |_| true), ERROR_NOTHING);

    assert_eq!(
        redactor.add(&XmfRedactArea {
            picture_width: 128,
            picture_height: 96,
            end: u64::MAX,
            ..right
        }),
        0
    );
    unsafe {
        assert_eq!(
            XmfRedactor_Run(redactor.0, ptr::null(), None, ptr::null_mut()),
            ERROR_ARGUMENT
        );
    }
    assert_eq!(redactor.run(&input, |_| true), ERROR_OPEN);
    assert_eq!(redactor.run(&TempFile::new("no/folder"), |_| true), ERROR_OPEN);
    assert!(!output.0.exists());
    assert_eq!(redactor.run(&output, |_| true), 0);
    assert_eq!(Redactor::open(&TempFile::new("missing")).err(), Some(ERROR_OPEN));
}

#[cfg(feature = "encryption")]
#[test]
fn encrypted_recordings_are_refused() {
    let input = record("encrypted", 0);
    let output = TempFile::new("encrypted-out");
    let key = [7; 16];
    let result = unsafe {
        XmfWebM_ChangeKey(
            input.text().as_ptr(),
            output.text().as_ptr(),
            ptr::null(),
            key.as_ptr(),
            key.as_ptr(),
            16,
        )
    };
    assert_eq!(result, 0);
    assert_eq!(Redactor::open(&output).err(), Some(ERROR_ENCODED));
}
