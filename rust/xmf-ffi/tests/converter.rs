//! Converts recordings through the C interface. `xmf-media` has the tests of the files.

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
use xmf_webm::{Chapter, CodecId, Muxer, Reader, Tag, TextKind, Track};

const CODECS: [u32; 4] = [0, 1, 2, 3];
const H264: u32 = 3;

const ERROR_OPEN: c_int = -1001;
const ERROR_INVALID_FILE: c_int = -1002;
const ERROR_ARGUMENT: c_int = -1006;
#[cfg(feature = "encryption")]
const ERROR_ENCODED: c_int = -1011;
const ERROR_CANCELLED: c_int = -1020;
const ERROR_UNSUPPORTED: c_int = -1103;

const LOSS_SOUND: u32 = 1;
const LOSS_TEXT: u32 = 2;
const LOSS_CHAPTERS: u32 = 4;
const LOSS_TAGS: u32 = 8;

struct TempFile(PathBuf);

impl TempFile {
    fn new(name: &str) -> Self {
        Self(env::temp_dir().join(format!("xmf-ffi-converter-{}-{name}", process::id())))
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

/// Records 2 seconds, with an event and a tag.
fn record(name: &str, codec: u32, (width, height): (u32, u32)) -> TempFile {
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
        for index in 0..20u8 {
            XmfRecorder_SetCurrentTime(recorder, 1000 + u64::from(index) * 100);
            let pixels = vec![index * 10; (width * height * 4) as usize];
            XmfRecorder_UpdateFrame(recorder, pixels.as_ptr(), 0, 0, width, height, width * 4);
        }
        assert!(XmfRecorder_AddEvent(recorder, c"test".as_ptr(), c"text".as_ptr(), 2000));
        XmfRecorder_Uninit(recorder);
        XmfRecorder_Free(recorder);
    }
    file
}

struct Converter(*mut XmfConverter);

impl Converter {
    fn open(path: &TempFile) -> Result<Self, c_int> {
        let mut error = 1;
        let converter = unsafe { XmfConverter_Open(path.text().as_ptr(), &mut error) };
        assert_eq!(converter.is_null(), error != 0);
        if converter.is_null() {
            Err(error)
        } else {
            Ok(Self(converter))
        }
    }

    /// Runs with a function that receives the parts that are done, from 0 to 1, and returns whether to go on.
    fn run(&self, path: &TempFile, mut progress: impl FnMut(f64) -> bool) -> c_int {
        let mut progress: &mut dyn FnMut(f64) -> bool = &mut progress;
        let context = ptr::from_mut(&mut progress).cast();
        unsafe { XmfConverter_Run(self.0, path.text().as_ptr(), Some(report), context) }
    }
}

impl Drop for Converter {
    fn drop(&mut self) {
        unsafe { XmfConverter_Close(self.0) };
    }
}

unsafe extern "C" fn report(context: *mut c_void, done: u64, total: u64) -> bool {
    assert!(done <= total && total > 0);
    let progress = unsafe { &mut *context.cast::<&mut dyn FnMut(f64) -> bool>() };
    #[allow(clippy::cast_precision_loss)]
    progress(done as f64 / total as f64)
}

/// Returns the number of pictures of a file, and its codec.
fn count(path: &TempFile, codec: u32) -> usize {
    let mut file = xmf_media::VideoFile::open(&path.0).unwrap();
    assert_eq!(file.track().codec as u32, codec);
    let mut count = 0;
    while file.next_packet().unwrap().is_some() {
        count += 1;
    }
    count
}

#[test]
#[cfg_attr(not(all(feature = "av1", feature = "h264")), ignore = "needs AV1 and H.264")]
fn recordings_are_converted() {
    for from in CODECS {
        let input = record(&format!("{from}"), from, (64, 48));
        let converter = Converter::open(&input).unwrap();
        let before = count(&input, from);
        for to in CODECS {
            let output = TempFile::new(&format!("{from}-{to}"));
            unsafe {
                assert!(XmfConverter_SetCodec(converter.0, to));
                assert!(XmfConverter_SetQuality(converter.0, 10));
                assert!(XmfConverter_SetFrameRate(converter.0, 10));
                assert!(XmfConverter_SetKeyFrameInterval(converter.0, 1000));
                assert!(XmfConverter_SetThreads(converter.0, to * 2));
                assert_eq!(XmfConverter_GetLosses(converter.0, ptr::null()), 0);
            }
            let mut parts = Vec::new();
            let result = converter.run(&output, |part| {
                parts.push(part);
                true
            });
            assert_eq!(result, 0, "{from} to {to}");
            assert_eq!((parts[0], parts[parts.len() - 1]), (0.0, 1.0));
            assert_eq!(unsafe { XmfConverter_GetLostPictures(converter.0) }, 0);
            assert_eq!(count(&output, to), before, "{from} to {to}");

            // It also works without a function.
            let path = output.text();
            let result = unsafe { XmfConverter_Run(converter.0, path.as_ptr(), None, ptr::null_mut()) };
            assert_eq!(result, 0);
            assert_eq!(count(&output, to), before);
        }
    }
}

#[test]
#[cfg_attr(not(all(feature = "av1", feature = "h264")), ignore = "needs AV1 and H.264")]
fn losses_are_told() {
    let input = record("losses", 0, (64, 48));
    let mut reader = Reader::new(fs::File::open(&input.0).unwrap()).unwrap();
    let mut header = xmf_webm::copy_header(&mut reader).unwrap();
    header.add_track(Track::audio(CodecId::Vorbis, 44_100.0, 1)).unwrap();
    header.add_track(Track::text(TextKind::Subtitles)).unwrap();
    header.chapters = vec![Chapter::new(0, "start")];
    header.tags.push(Tag::new("USER", "another name"));
    let path = TempFile::new("losses-more");
    let mut muxer = Muxer::new_seekable(fs::File::create(&path.0).unwrap(), header).unwrap();
    while let Some(packet) = reader.next_frame().unwrap() {
        muxer.write_packet(packet).unwrap();
    }
    muxer.finalize().unwrap();
    let converter = Converter::open(&path).unwrap();
    let all = LOSS_SOUND | LOSS_TEXT | LOSS_CHAPTERS | LOSS_TAGS;
    // The name counts, unless a format is set.
    for (codec, format, name, losses) in [
        (H264, 0, None, all),
        (1, 0, None, 0),
        (1, 0, Some(c"new.webm"), 0),
        (1, 0, Some(c"folder.mp4/new"), 0),
        (1, 0, Some(c"new.mp4"), all),
        (2, 0, Some(c"new.M4V"), all),
        (1, 1, Some(c"new.mp4"), 0),
        (1, 2, Some(c"new.webm"), all),
        (1, 2, None, all),
    ] {
        let path = name.map_or(ptr::null(), |name| name.as_ptr());
        unsafe {
            assert!(XmfConverter_SetCodec(converter.0, codec));
            assert!(XmfConverter_SetFormat(converter.0, format));
            assert_eq!(
                XmfConverter_GetLosses(converter.0, path),
                losses,
                "{codec} {format} {name:?}"
            );
        }
    }
}

#[test]
#[cfg_attr(not(all(feature = "av1", feature = "h264")), ignore = "needs AV1 and H.264")]
fn the_name_or_the_option_tells_the_format() {
    let input = record("format", 0, (64, 48));
    let converter = Converter::open(&input).unwrap();
    for codec in CODECS {
        assert!(unsafe { XmfConverter_SetCodec(converter.0, codec) });
        let usual = if codec == H264 { 2 } else { 1 };
        for (name, named) in [("webm", 1), ("mp4", 2), ("mkv", 3), ("other", usual)] {
            let output = TempFile::new(&format!("format-{codec}.{name}"));
            for format in 0..=3 {
                assert!(unsafe { XmfConverter_SetFormat(converter.0, format) });
                let expected = if format == 0 { named } else { format };
                let result = converter.run(&output, |_| true);
                if codec == H264 && expected == 1 {
                    assert_eq!(result, ERROR_ARGUMENT, "{name}, {format}");
                    assert!(!output.0.exists());
                    continue;
                }
                assert_eq!(result, 0, "{codec}, {name}, {format}");
                let start = fs::read(&output.0).unwrap()[4..8].to_vec();
                assert_eq!(start == b"ftyp", expected == 2, "{codec}, {name}, {format}");
                let reader = Reader::new(fs::File::open(&output.0).unwrap());
                let is_matroska = reader.is_ok_and(|reader| reader.is_matroska());
                assert_eq!(is_matroska, expected == 3, "{codec}, {name}, {format}");
                count(&output, codec);
                fs::remove_file(&output.0).unwrap();
            }
        }
    }
}

#[test]
fn cancelling_is_an_error() {
    let input = record("cancel", 0, (64, 48));
    let output = TempFile::new("cancel-out");
    let converter = Converter::open(&input).unwrap();
    for last in [0.0, 1.0] {
        assert_eq!(converter.run(&output, |part| part < last), ERROR_CANCELLED);
        assert!(!output.0.exists());
    }
    assert_eq!(converter.run(&output, |_| true), 0);
    assert!(output.0.exists());
}

#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn wrong_arguments_are_refused() {
    let input = record("arguments", 1, (8, 8));
    let output = TempFile::new("arguments-out");
    unsafe {
        let null = ptr::null_mut();
        assert!(XmfConverter_Open(ptr::null(), ptr::null_mut()).is_null());
        let mut error = 0;
        assert!(XmfConverter_Open(ptr::null(), &mut error).is_null());
        assert_eq!(error, ERROR_ARGUMENT);
        XmfConverter_Close(null);
        assert!(!XmfConverter_SetCodec(null, 0));
        assert!(!XmfConverter_SetFormat(null, 0));
        assert!(!XmfConverter_SetQuality(null, 5));
        assert!(!XmfConverter_SetFrameRate(null, 5));
        assert!(!XmfConverter_SetKeyFrameInterval(null, 5));
        assert!(!XmfConverter_SetThreads(null, 1));
        assert_eq!(XmfConverter_GetLosses(null, ptr::null()), 0);
        assert_eq!(XmfConverter_GetLostPictures(null), 0);
        let path = output.text();
        assert_eq!(XmfConverter_Run(null, path.as_ptr(), None, null.cast()), ERROR_ARGUMENT);

        let converter = Converter::open(&input).unwrap();
        assert!(!XmfConverter_SetCodec(converter.0, 4));
        assert!(!XmfConverter_SetFormat(converter.0, 4));
        assert!(!XmfConverter_SetQuality(converter.0, 0));
        assert!(!XmfConverter_SetQuality(converter.0, 11));
        assert!(!XmfConverter_SetFrameRate(converter.0, 0));
        assert!(!XmfConverter_SetKeyFrameInterval(converter.0, 0));
        assert!(!XmfConverter_SetThreads(converter.0, 9));
        assert!(XmfConverter_SetThreads(converter.0, 8));
        assert!(XmfConverter_SetThreads(converter.0, 0));
        assert_eq!(
            XmfConverter_Run(converter.0, ptr::null(), None, ptr::null_mut()),
            ERROR_ARGUMENT
        );
        assert_eq!(converter.run(&input, |_| true), ERROR_OPEN);
        assert_eq!(converter.run(&TempFile::new("no/folder"), |_| true), ERROR_OPEN);
        // H.264 has no pictures of 8x8.
        assert!(XmfConverter_SetCodec(converter.0, H264));
        assert_eq!(converter.run(&output, |_| true), ERROR_UNSUPPORTED);
        assert!(!output.0.exists());
    }
    assert_eq!(Converter::open(&TempFile::new("missing")).err(), Some(ERROR_OPEN));
    let other = TempFile::new("other");
    fs::write(&other.0, [7; 1000]).unwrap();
    assert_eq!(Converter::open(&other).err(), Some(ERROR_INVALID_FILE));
}

#[cfg(feature = "encryption")]
#[test]
fn encrypted_recordings_are_decrypted_first() {
    let input = record("clear", 0, (64, 48));
    let encrypted = TempFile::new("encrypted");
    let decrypted = TempFile::new("decrypted");
    let key = [7; 16];
    let change = |from: &TempFile, to: &TempFile, old, new, id: &[u8]| unsafe {
        XmfWebM_ChangeKey(
            from.text().as_ptr(),
            to.text().as_ptr(),
            old,
            new,
            id.as_ptr(),
            id.len().try_into().unwrap(),
        )
    };
    assert_eq!(change(&input, &encrypted, ptr::null(), key.as_ptr(), b"id"), 0);
    assert_eq!(Converter::open(&encrypted).err(), Some(ERROR_ENCODED));

    assert_eq!(change(&encrypted, &decrypted, key.as_ptr(), ptr::null(), b""), 0);
    let output = TempFile::new("converted");
    assert_eq!(Converter::open(&decrypted).unwrap().run(&output, |_| true), 0);
}
