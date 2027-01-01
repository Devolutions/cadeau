//! Makes, checks and changes signed recordings as C code does.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::cast_possible_truncation)]
#![allow(clippy::multiple_unsafe_ops_per_block)]
#![cfg_attr(not(feature = "signatures"), allow(dead_code, unused_imports))]
#![allow(clippy::undocumented_unsafe_blocks)] // The pointers all come from live variables of the same test.

use core::mem::size_of;
use core::ptr;
use std::ffi::CString;
use std::path::PathBuf;
use std::{env, fs, io, process};

use xmf_ffi::*;
use xmf_webm::{check_event_list, EventListCheck, Reader};

const ERROR_OPEN: i32 = -1001;
const ERROR_INVALID_FILE: i32 = -1002;
const ERROR_ARGUMENT: i32 = -1006;
const ERROR_UNSUPPORTED: i32 = -1018;
const ERROR_SIGNATURE: i32 = -1022;

const KEY: [u8; 32] = *b"key that nobody else must have !";
const EVENT: &[u8] = b"an event that must not change";
const TRACK_NAME: &[u8] = b"Cadeau signatures";

const VP8: u32 = 0;
const VP9: u32 = 1;
const AV1: u32 = 2;
const H264: u32 = 3;

const SECOND: u64 = 1_000_000_000;

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("xmf-ffi-signature-{name}-{}", process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self, name: &str) -> CString {
        CString::new(self.0.join(name).to_str().unwrap()).unwrap()
    }

    fn exists(&self, name: &str) -> bool {
        self.0.join(name).exists()
    }

    fn read(&self, name: &str) -> Vec<u8> {
        fs::read(self.0.join(name)).unwrap()
    }

    fn write(&self, name: &str, data: &[u8]) -> CString {
        fs::write(self.0.join(name), data).unwrap();
        self.path(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Recorder(*mut XmfRecorder);

impl Recorder {
    fn new(codec: u32) -> Self {
        let recorder = XmfRecorder_New();
        unsafe {
            XmfRecorder_SetFrameSize(recorder, 64, 48);
            XmfRecorder_SetFrameRate(recorder, 10);
            assert!(XmfRecorder_SetCodec(recorder, codec));
            XmfRecorder_SetCurrentTime(recorder, 1);
        }
        Self(recorder)
    }

    fn set_key(&self, key: Option<&[u8; 32]>) -> bool {
        unsafe { XmfRecorder_SetSigningKey(self.0, key.map_or(ptr::null(), |key| key.as_ptr())) }
    }

    fn start(&self, path: &CString) -> bool {
        unsafe {
            XmfRecorder_SetFileName(self.0, path.as_ptr());
            XmfRecorder_Init(self.0)
        }
    }

    fn frame(&self, time: u64) {
        let pixels: Vec<u8> = (0..64 * 48 * 4u64)
            .map(|position| (position.wrapping_mul(time / 100 + 7) >> 3) as u8)
            .collect();
        unsafe {
            XmfRecorder_SetCurrentTime(self.0, 1 + time);
            XmfRecorder_UpdateFrame(self.0, pixels.as_ptr(), 0, 0, 64, 48, 64 * 4);
        }
    }

    fn stop(&self) {
        unsafe {
            XmfRecorder_Uninit(self.0);
            assert_eq!(XmfRecorder_GetError(self.0), 0);
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        unsafe { XmfRecorder_Free(self.0) }
    }
}

/// Records 25 seconds of pictures, with sound that stops after one second if it is enabled, and an event.
fn record(recorder: &Recorder) {
    for index in 0..50 {
        recorder.frame(index * 500);
        let samples: Vec<i16> = (0..24_000u64).map(|x| ((x * x * index) % 9001) as i16).collect();
        if index < 2 {
            let time = 1 + index * 500;
            unsafe { XmfRecorder_UpdateAudio(recorder.0, samples.as_ptr().cast(), 24_000, time) };
        }
        if index == 5 {
            let text = CString::new(EVENT).unwrap();
            assert!(unsafe { XmfRecorder_AddEvent(recorder.0, c"command".as_ptr(), text.as_ptr(), 2_501) });
        }
    }
}

fn enable_events_and_tag(recorder: &Recorder) {
    unsafe {
        XmfRecorder_SetEventsEnabled(recorder.0, true);
        assert!(XmfRecorder_SetTag(
            recorder.0,
            c"SESSION_ID".as_ptr(),
            c"a session".as_ptr()
        ));
    }
}

fn public_key() -> [u8; 32] {
    let mut key = [0; 32];
    assert_eq!(unsafe { XmfWebM_GetPublicKey(KEY.as_ptr(), key.as_mut_ptr()) }, 0);
    key
}

/// Returns the result, whether there is the end, and the time that is proven.
fn check_with(path: &CString, key: &[u8; 32]) -> (i32, u32, u64) {
    let mut info = XmfWebMSignatureInfo {
        struct_size: size_of::<XmfWebMSignatureInfo>() as u32,
        has_end: 77,
        time: 77,
    };
    let result = unsafe { XmfWebM_CheckSignature(path.as_ptr(), key.as_ptr(), &mut info) };
    assert_eq!(info.struct_size, 16);
    // The structure is optional.
    let same = unsafe { XmfWebM_CheckSignature(path.as_ptr(), key.as_ptr(), ptr::null_mut()) };
    assert_eq!(result, same);
    (result, info.has_end, info.time)
}

fn check(path: &CString) -> (i32, u32, u64) {
    check_with(path, &public_key())
}

fn find(data: &[u8], part: &[u8]) -> Option<usize> {
    data.windows(part.len()).position(|window| window == part)
}

#[cfg(feature = "signatures")]
#[test]
#[cfg_attr(not(all(feature = "av1", feature = "opus")), ignore = "needs AV1 and Opus")]
fn signed_recordings_are_proven() {
    let directory = TempDir::new("proven");
    for codec in [VP8, VP9, AV1] {
        for is_encrypted in [false, cfg!(feature = "encryption")] {
            let context = format!("codec {codec}, encrypted: {is_encrypted}");
            let recorder = Recorder::new(codec);
            enable_events_and_tag(&recorder);
            if codec == VP9 && is_encrypted {
                // Only once, since this takes time.
                assert!(unsafe { XmfRecorder_SetAudioFormat(recorder.0, 1, 48_000, 1) });
            }
            if is_encrypted {
                assert!(unsafe { XmfRecorder_SetEncryptionKey(recorder.0, [5; 16].as_ptr(), b"id".as_ptr(), 2) });
            }
            assert!(recorder.set_key(Some(&KEY)));
            let path = directory.path("a.webm");
            assert!(recorder.start(&path));
            record(&recorder);
            recorder.stop();

            let (result, has_end, time) = check(&path);
            assert_eq!((result, has_end), (0, 1), "{context}");
            assert!((24 * SECOND..26 * SECOND).contains(&time), "{context}: {time}");
            let mut other = public_key();
            other[3] ^= 1;
            assert_eq!(check_with(&path, &other), (ERROR_SIGNATURE, 0, 0), "{context}");

            let file = directory.read("a.webm");
            assert!(find(&file, &KEY).is_none() && find(&file, &public_key()).is_none());
            assert!(find(&file, TRACK_NAME).is_some());
            assert_eq!(find(&file, EVENT).is_none(), is_encrypted, "{context}");

            // The tag is always proven, and the event when it can be seen.
            for part in [b"a session", EVENT] {
                let Some(position) = find(&file, part) else {
                    continue;
                };
                let mut changed = file.clone();
                changed[position] ^= 1;
                let changed = directory.write("changed.webm", &changed);
                assert_eq!(check(&changed), (ERROR_SIGNATURE, 0, 0), "{context}");
            }
            // The list at the end has the event again. Only the second one is changed here.
            assert_eq!(check_event_list(io::Cursor::new(&file)).unwrap(), EventListCheck::Right);
            let range = Reader::new(io::Cursor::new(&file)).unwrap().event_list_range().unwrap();
            let end = usize::try_from(range.unwrap().end).unwrap();
            let mut changed = file.clone();
            // The last byte of the text: the size and the mark follow.
            changed[end - 22] ^= 1;
            let changed = directory.write("changed.webm", &changed);
            let (result, _, changed_time) = check(&changed);
            assert_eq!((result, changed_time), (ERROR_SIGNATURE, time), "{context}");

            // The last picture is after the last signature but one.
            let mut changed = file.clone();
            let position = file.windows(10).rposition(|bytes| bytes == b" signature").unwrap() - 400;
            changed[position] ^= 1;
            let (result, has_end, time) = check(&directory.write("changed.webm", &changed));
            assert_eq!((result, has_end), (ERROR_SIGNATURE, 0), "{context}");
            assert!((20 * SECOND..21 * SECOND).contains(&time), "{context}: {time}");
        }
    }
}

#[cfg(feature = "signatures")]
#[test]
fn the_end_of_a_recording_can_be_missing() {
    let directory = TempDir::new("end");
    let recorder = Recorder::new(VP9);
    enable_events_and_tag(&recorder);
    assert!(recorder.set_key(Some(&KEY)));
    assert!(recorder.start(&directory.path("a.webm")));
    record(&recorder);
    recorder.stop();
    let file = directory.read("a.webm");
    // There are signatures at 10 and 20 seconds, and at the end.
    let signatures: Vec<usize> = (0..file.len())
        .filter(|position| file[*position..].starts_with(b" signature="))
        .collect();
    assert_eq!(signatures.len(), 3);
    // Each one takes about 230 bytes, as the header tells.
    let end = signatures[2] + 11 + 128;
    let start = find(&file[signatures[1] + 200..], b"version=1").unwrap() + signatures[1] + 200;
    assert!((200..240).contains(&(end - start)), "{}", end - start);

    for (len, seconds) in [
        (signatures[0], None),
        (signatures[1], Some(10)),
        (signatures[2], Some(20)),
    ] {
        let cut = directory.write("cut.webm", &file[..len]);
        let (result, has_end, time) = check(&cut);
        let Some(seconds) = seconds else {
            // Nothing is signed yet.
            assert_eq!((result, has_end, time), (ERROR_SIGNATURE, 0, 0));
            continue;
        };
        assert_eq!((result, has_end), (0, 0));
        assert!((seconds * SECOND..(seconds + 1) * SECOND).contains(&time), "{time}");

        // The repair keeps what is proven.
        let repaired = directory.path("repaired.webm");
        let problems =
            unsafe { XmfWebM_RepairFile(cut.as_ptr(), repaired.as_ptr(), ptr::null(), 0, ptr::null_mut(), 0) };
        assert!(problems >= 0, "{problems}");
        assert_eq!(check(&repaired), (0, 0, time));
    }
}

#[cfg(feature = "signatures")]
#[test]
fn live_streams_are_signed() {
    let directory = TempDir::new("live");
    let recorder = Recorder::new(VP8);
    assert!(recorder.set_key(Some(&KEY)));
    let buffer = XmfBipBuffer_New(1 << 20);
    let mut stream = Vec::new();
    let mut read = || {
        let mut data = vec![0; 1 << 20];
        let size = unsafe { XmfBipBuffer_Read(buffer, data.as_mut_ptr(), data.len()) };
        stream.extend_from_slice(&data[..usize::try_from(size).unwrap()]);
        stream.clone()
    };
    unsafe {
        XmfRecorder_SetBipBuffer(recorder.0, buffer);
        assert!(XmfRecorder_Init(recorder.0));
    }
    for index in 0..30 {
        recorder.frame(index * 500);
    }
    let so_far = directory.write("so far.webm", &read());
    recorder.stop();
    let whole = directory.write("whole.webm", &read());
    unsafe {
        XmfRecorder_SetBipBuffer(recorder.0, ptr::null_mut());
        XmfBipBuffer_Free(buffer);
    }
    let (result, has_end, time) = check(&so_far);
    assert_eq!((result, has_end), (0, 0));
    assert!((10 * SECOND..11 * SECOND).contains(&time), "{time}");
    let (result, has_end, time) = check(&whole);
    assert_eq!((result, has_end), (0, 1));
    assert!((14 * SECOND..15 * SECOND).contains(&time), "{time}");
}

/// A copy is not what was signed.
#[cfg(feature = "signatures")]
#[test]
fn copies_have_no_signature() {
    let directory = TempDir::new("copies");
    let (path, copy) = (directory.path("a.webm"), directory.path("b.webm"));
    let recorder = Recorder::new(VP9);
    enable_events_and_tag(&recorder);
    assert!(recorder.set_key(Some(&KEY)));
    assert!(recorder.start(&path));
    record(&recorder);
    recorder.stop();
    let is_unsigned = || {
        assert_eq!(check(&copy), (ERROR_SIGNATURE, 0, 0));
        let file = directory.read("b.webm");
        assert!(find(&file, TRACK_NAME).is_none() && find(&file, b" signature=").is_none());
        assert!(find(&file, EVENT).is_some());
    };
    let (input, output) = (path.as_ptr(), copy.as_ptr());
    unsafe {
        assert_eq!(XmfWebM_CutFile(input, output, 0, 0, ptr::null_mut()), 0);
        is_unsigned();
        let inputs = [input, input];
        let result = XmfWebM_JoinFiles(inputs.as_ptr(), 2, output, ptr::null_mut(), ptr::null_mut());
        assert_eq!(result, 0);
        is_unsigned();
        assert!(XmfWebM_ShortenFile(input, output, SECOND, 0, ptr::null_mut(), 0) >= 0);
        is_unsigned();
        let mut left_out = 77;
        assert_eq!(XmfWebM_ConvertContainer(input, output, 1, 0, &mut left_out), 0);
        assert_eq!(left_out, 0);
        is_unsigned();

        let mut error = 1;
        let converter = XmfConverter_Open(input, &mut error);
        assert_eq!(error, 0);
        assert!(XmfConverter_SetCodec(converter, VP8));
        assert_eq!(XmfConverter_Run(converter, output, None, ptr::null_mut()), 0);
        XmfConverter_Close(converter);
        is_unsigned();

        let redactor = XmfRedactor_Open(input, &mut error);
        assert_eq!(error, 0);
        let area = XmfRedactArea {
            struct_size: size_of::<XmfRedactArea>() as u32,
            width: 8,
            height: 8,
            end: 11 * SECOND,
            ..XmfRedactArea::default()
        };
        assert_eq!(XmfRedactor_AddArea(redactor, &area), 0);
        assert_eq!(XmfRedactor_Run(redactor, output, None, ptr::null_mut()), 0);
        XmfRedactor_Close(redactor);
        is_unsigned();
        #[cfg(feature = "encryption")]
        {
            let result = XmfWebM_ChangeKey(input, output, ptr::null(), [5; 16].as_ptr(), b"id".as_ptr(), 2);
            assert_eq!(result, 0);
            assert_eq!(check(&copy), (ERROR_SIGNATURE, 0, 0));
            assert!(find(&directory.read("b.webm"), TRACK_NAME).is_none());
        }
    }
    // The original one did not change.
    assert_eq!(check(&path).0, 0);
}

/// The signatures are neither events nor a text that the copy loses.
#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn mp4_copies_ignore_the_signatures() {
    let directory = TempDir::new("losses");
    let path = directory.path("a.webm");
    let recorder = Recorder::new(VP8);
    recorder.set_key(Some(&KEY));
    let is_signed = recorder.start(&path);
    recorder.frame(0);
    recorder.stop();
    assert_eq!(is_signed, cfg!(feature = "signatures"));
    if is_signed {
        let mut error = 1;
        unsafe {
            let converter = XmfConverter_Open(path.as_ptr(), &mut error);
            assert_eq!(error, 0);
            assert!(XmfConverter_SetCodec(converter, H264));
            assert_eq!(XmfConverter_GetLosses(converter, ptr::null()), 0);
            let copy = directory.path("a.mp4");
            assert_eq!(XmfConverter_Run(converter, copy.as_ptr(), None, ptr::null_mut()), 0);
            XmfConverter_Close(converter);
            assert!(find(&directory.read("a.mp4"), b"signature=").is_none());
            let reader = XmfMp4Reader_Open(copy.as_ptr(), &mut error);
            assert_eq!((error, XmfMp4Reader_GetTrackCount(reader)), (0, 1));
            XmfMp4Reader_Close(reader);
        }
    }
}

#[test]
fn nothing_is_recorded_when_the_key_is_not_accepted() {
    let directory = TempDir::new("refused");
    let path = directory.path("a.webm");
    let recorder = Recorder::new(VP8);
    assert!(!unsafe { XmfRecorder_SetSigningKey(ptr::null_mut(), KEY.as_ptr()) });
    assert_eq!(recorder.set_key(Some(&KEY)), cfg!(feature = "signatures"));
    // The application did not look at the result.
    assert_eq!(recorder.start(&path), cfg!(feature = "signatures"));
    recorder.frame(0);
    recorder.stop();
    assert_eq!(directory.exists("a.webm"), cfg!(feature = "signatures"));

    assert!(recorder.set_key(None));
    assert!(recorder.start(&path));
    recorder.frame(0);
    // This is for the next one.
    recorder.set_key(Some(&KEY));
    recorder.frame(500);
    recorder.stop();
    assert!(find(&directory.read("a.webm"), TRACK_NAME).is_none());
}

#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn mp4_files_are_never_signed() {
    let directory = TempDir::new("mp4");
    let recorder = Recorder::new(H264);
    recorder.set_key(Some(&KEY));
    assert!(!recorder.start(&directory.path("a.mp4")));
    recorder.frame(0);
    assert!(!directory.exists("a.mp4"));
    assert!(recorder.set_key(None));
    assert!(recorder.start(&directory.path("a.mp4")));
}

#[test]
fn wrong_arguments_are_refused() {
    let directory = TempDir::new("arguments");
    let path = directory.write("a.webm", b"not a recording");
    let missing = directory.path("b.webm");
    let supported = |code| {
        if cfg!(feature = "signatures") {
            code
        } else {
            ERROR_UNSUPPORTED
        }
    };
    let mut key = [0; 32];
    let mut info = XmfWebMSignatureInfo {
        struct_size: 16,
        has_end: 77,
        time: 77,
    };
    unsafe {
        assert_eq!(XmfWebM_GetPublicKey(ptr::null(), key.as_mut_ptr()), ERROR_ARGUMENT);
        assert_eq!(XmfWebM_GetPublicKey(KEY.as_ptr(), ptr::null_mut()), ERROR_ARGUMENT);
        assert_eq!(XmfWebM_GetPublicKey(KEY.as_ptr(), key.as_mut_ptr()), supported(0));

        let result = XmfWebM_CheckSignature(ptr::null(), KEY.as_ptr(), &mut info);
        assert_eq!((result, info.has_end, info.time), (ERROR_ARGUMENT, 0, 0));
        let result = XmfWebM_CheckSignature(path.as_ptr(), ptr::null(), &mut info);
        assert_eq!(result, ERROR_ARGUMENT);
        let result = XmfWebM_CheckSignature(path.as_ptr(), KEY.as_ptr(), &mut info);
        assert_eq!(result, supported(ERROR_INVALID_FILE));
        let result = XmfWebM_CheckSignature(missing.as_ptr(), KEY.as_ptr(), &mut info);
        assert_eq!(result, supported(ERROR_OPEN));
        (info.struct_size, info.time) = (8, 77);
        let result = XmfWebM_CheckSignature(path.as_ptr(), KEY.as_ptr(), &mut info);
        assert_eq!((result, info.time), (ERROR_ARGUMENT, 77));
    }
}

/// From RFC 8032, 7.1.
#[cfg(feature = "signatures")]
#[test]
fn the_public_key_is_the_usual_one() {
    let bytes = |text: &str| -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&text[index..index + 2], 16).unwrap())
            .collect()
    };
    let key = bytes("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60");
    let expected = bytes("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a");
    let mut public_key = [0; 32];
    assert_eq!(
        unsafe { XmfWebM_GetPublicKey(key.as_ptr(), public_key.as_mut_ptr()) },
        0
    );
    assert_eq!(public_key[..], expected);
}
