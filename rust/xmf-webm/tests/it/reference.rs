//! Compares the results with the native implementation, which uses libwebm.
//!
//! These tests do nothing unless `XMF_REFERENCE_LIBRARY` is the path of a native XMF library. The same directory must then
//! contain `sample1-reference.webm`, a recording made by that library.

use std::ffi::{c_char, c_int, c_void, CString};
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::{env, fs};

use libloading::Library;
use xmf_webm::{
    remux_file, CodecId, Colour, Dimensions, Frame, Muxer, Recording, RemuxError, SegmentHeader, Track, TrackNumber,
};

use crate::ebml::{
    element, raw_element, File, ReadFrame, DATE_UTC, DURATION, INFO, PIXEL_HEIGHT, PIXEL_WIDTH, SEEK, SEEK_HEAD,
    SIMPLE_TAG, TAG, TAG_STRING, TRACKS, TRACK_ENTRY, TRACK_UID, VIDEO,
};
use crate::files::{
    self, audio_track, block, cluster, comparable_recordings, video_recording, video_track, TempDir, KEYFRAME,
};

const LIBRARY_VARIABLE: &str = "XMF_REFERENCE_LIBRARY";
const RECORDING_NAME: &str = "sample1-reference.webm";

/// Codes returned by `XmfWebMMuxer_Remux`.
const SUCCESS: c_int = 0;
const OPEN_ERROR: c_int = -1001;
const PARSE_ERROR: c_int = -1002;
const MUX_ERROR: c_int = -1003;

const RECORDER_FRAME_SIZE: u32 = 64;

struct Reference(Library);

/// Where the reference recorder writes.
#[derive(Debug, Clone, Copy)]
enum RecorderOutput {
    File,
    /// Buffer that does not support seeking.
    Live,
}

impl Reference {
    /// Returns `None` if the tests must be skipped.
    fn open() -> Option<Self> {
        let path = library_path()?;
        // SAFETY: The variable is set by the developer to a trusted library.
        let library = unsafe { Library::new(&path) };
        Some(Self(library.unwrap_or_else(|error| panic!("load {path:?}: {error}"))))
    }

    /// Returns a pointer to a function.
    ///
    /// # Safety
    ///
    /// `T` must be the type of the function.
    unsafe fn function<T: Copy>(&self, name: &str) -> T {
        // SAFETY: Same precondition.
        let symbol = unsafe { self.0.get::<T>(name.as_bytes()) };
        *symbol.unwrap_or_else(|error| panic!("{name}: {error}"))
    }

    /// Returns the remuxed file, or the error code.
    fn remux(&self, directory: &TempDir, input: &[u8]) -> Result<Vec<u8>, c_int> {
        let (input_path, output_path) = (directory.join("input.webm"), directory.join("output.webm"));
        fs::write(&input_path, input).expect("write input");
        match self.remux_paths(&input_path, &output_path) {
            SUCCESS => Ok(fs::read(&output_path).expect("read output")),
            code => Err(code),
        }
    }

    fn remux_paths(&self, input: &Path, output: &Path) -> c_int {
        // SAFETY: The type matches the declaration in `XmfMuxer.h`.
        let new: unsafe extern "C" fn() -> *mut c_void = unsafe { self.function("XmfWebMMuxer_New") };
        // SAFETY: The type matches the declaration in `XmfMuxer.h`.
        let remux: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> c_int =
            unsafe { self.function("XmfWebMMuxer_Remux") };
        // SAFETY: The type matches the declaration in `XmfMuxer.h`.
        let free: unsafe extern "C" fn(*mut c_void) = unsafe { self.function("XmfWebMMuxer_Free") };

        let (c_input, c_output) = (c_path(input), c_path(output));
        // SAFETY: There are no preconditions.
        let muxer = unsafe { new() };
        // SAFETY: The muxer is alive, and the paths are null-terminated.
        let code = unsafe { remux(muxer, c_input.as_ptr(), c_output.as_ptr()) };
        // SAFETY: The muxer is not used anymore.
        unsafe { free(muxer) };
        code
    }

    /// Records a grey square that gets lighter at each of `times_ms`.
    fn record(&self, directory: &TempDir, output: RecorderOutput, times_ms: &[u64]) -> Vec<u8> {
        // SAFETY: The type matches the declaration in `XmfRecorder.h`.
        let new: unsafe extern "C" fn() -> *mut c_void = unsafe { self.function("XmfRecorder_New") };
        // SAFETY: The type matches the declaration in `XmfRecorder.h`.
        let free: unsafe extern "C" fn(*mut c_void) = unsafe { self.function("XmfRecorder_Free") };
        // SAFETY: The type matches the declaration in `XmfRecorder.h`.
        let init: unsafe extern "C" fn(*mut c_void) -> bool = unsafe { self.function("XmfRecorder_Init") };
        // SAFETY: The type matches the declaration in `XmfRecorder.h`.
        let uninit: unsafe extern "C" fn(*mut c_void) = unsafe { self.function("XmfRecorder_Uninit") };
        // SAFETY: The type matches the declaration in `XmfRecorder.h`.
        let set_frame_size: unsafe extern "C" fn(*mut c_void, u32, u32) =
            unsafe { self.function("XmfRecorder_SetFrameSize") };
        // SAFETY: The type matches the declaration in `XmfRecorder.h`.
        let set_frame_rate: unsafe extern "C" fn(*mut c_void, u32) =
            unsafe { self.function("XmfRecorder_SetFrameRate") };
        // SAFETY: The type matches the declaration in `XmfRecorder.h`.
        let set_current_time: unsafe extern "C" fn(*mut c_void, u64) =
            unsafe { self.function("XmfRecorder_SetCurrentTime") };
        // SAFETY: The type matches the declaration in `XmfRecorder.h`.
        let set_file_name: unsafe extern "C" fn(*mut c_void, *const c_char) =
            unsafe { self.function("XmfRecorder_SetFileName") };
        // SAFETY: The type matches the declaration in `XmfRecorder.h`.
        let set_buffer: unsafe extern "C" fn(*mut c_void, *mut c_void) =
            unsafe { self.function("XmfRecorder_SetBipBuffer") };
        // SAFETY: The type matches the declaration in `XmfRecorder.h`.
        let update_frame: unsafe extern "C" fn(*mut c_void, *const u8, u32, u32, u32, u32, u32) =
            unsafe { self.function("XmfRecorder_UpdateFrame") };
        // SAFETY: The type matches the declaration in `XmfBipBuffer.h`.
        let new_buffer: unsafe extern "C" fn(usize) -> *mut c_void = unsafe { self.function("XmfBipBuffer_New") };
        // SAFETY: The type matches the declaration in `XmfBipBuffer.h`.
        let free_buffer: unsafe extern "C" fn(*mut c_void) = unsafe { self.function("XmfBipBuffer_Free") };
        // SAFETY: The type matches the declaration in `XmfBipBuffer.h`.
        let read_buffer: unsafe extern "C" fn(*mut c_void, *mut u8, usize) -> c_int =
            unsafe { self.function("XmfBipBuffer_Read") };

        let path = directory.join("recorded.webm");
        let c_file_name = c_path(&path);
        // SAFETY: There are no preconditions.
        let buffer = unsafe { new_buffer(4096) };
        // SAFETY: There are no preconditions.
        let recorder = unsafe { new() };
        match output {
            // SAFETY: The recorder is alive, and the path is null-terminated.
            RecorderOutput::File => unsafe { set_file_name(recorder, c_file_name.as_ptr()) },
            // SAFETY: The recorder is alive, and so is the buffer until the recorder is freed.
            RecorderOutput::Live => unsafe { set_buffer(recorder, buffer) },
        }
        // SAFETY: The recorder is alive.
        unsafe { set_frame_size(recorder, RECORDER_FRAME_SIZE, RECORDER_FRAME_SIZE) };
        // SAFETY: The recorder is alive.
        unsafe { set_frame_rate(recorder, 1) };
        // SAFETY: The recorder is alive.
        unsafe { set_current_time(recorder, 0) };
        // SAFETY: The recorder is alive.
        assert!(unsafe { init(recorder) });

        let mut live_output = Vec::new();
        let mut read_live_output = || loop {
            let mut chunk = [0; 1000];
            // SAFETY: The buffer is alive, and the chunk is writable.
            let len = unsafe { read_buffer(buffer, chunk.as_mut_ptr(), chunk.len()) };
            match usize::try_from(len) {
                Ok(len @ 1..) => live_output.extend_from_slice(&chunk[..len]),
                _ => break,
            }
        };

        let step = RECORDER_FRAME_SIZE * 4;
        let mut pixels = vec![0u8; (step * RECORDER_FRAME_SIZE) as usize];
        for time in times_ms {
            pixels.iter_mut().for_each(|value| *value = value.wrapping_add(7));
            // SAFETY: The recorder is alive.
            unsafe { set_current_time(recorder, *time) };
            // SAFETY: The recorder is alive, and the pixels have the size of the frame.
            unsafe {
                update_frame(
                    recorder,
                    pixels.as_ptr(),
                    0,
                    0,
                    RECORDER_FRAME_SIZE,
                    RECORDER_FRAME_SIZE,
                    step,
                );
            }
            read_live_output();
        }
        // SAFETY: The recorder is alive.
        unsafe { uninit(recorder) };
        read_live_output();
        // SAFETY: The recorder is not used anymore.
        unsafe { free(recorder) };
        // SAFETY: The buffer is not used anymore.
        unsafe { free_buffer(buffer) };

        match output {
            RecorderOutput::File => fs::read(path).expect("read recording"),
            RecorderOutput::Live => live_output,
        }
    }
}

fn library_path() -> Option<PathBuf> {
    env::var_os(LIBRARY_VARIABLE).map(PathBuf::from)
}

fn c_path(path: &Path) -> CString {
    CString::new(path.to_str().expect("UTF-8 path")).expect("path without null")
}

fn recording() -> Option<Vec<u8>> {
    let path = library_path()?.with_file_name(RECORDING_NAME);
    Some(fs::read(&path).unwrap_or_else(|error| panic!("read {path:?}: {error}")))
}

/// Error code of the C API.
fn error_code(error: &RemuxError) -> c_int {
    match error {
        RemuxError::Open(_) => OPEN_ERROR,
        RemuxError::Parse(_) => PARSE_ERROR,
        RemuxError::Mux(_) => MUX_ERROR,
        error => panic!("no code for {error:?}"),
    }
}

/// Remuxes with the track UIDs of `reference`, since they are random.
fn remux_with_uids_of(input: &[u8], reference: &File) -> Vec<u8> {
    let mut recording = Recording::parse(Cursor::new(input)).expect("parse");
    let uids = reference.uints(&[TRACKS, TRACK_ENTRY, TRACK_UID]);
    assert_eq!(recording.header().tracks.len(), uids.len());
    for (track, uid) in recording.header_mut().tracks.iter_mut().zip(uids) {
        track.uid = Some(uid);
    }
    recording.remux(Cursor::new(Vec::new())).expect("remux").into_inner()
}

/// Name of a recording, with the results of the reference and of this crate.
type Difference = (String, c_int, c_int);

/// Remuxes a recording with both implementations.
///
/// Panics when both succeed with different files. Returns the results when only one succeeds, or when the errors differ.
fn compare(reference: &Reference, directory: &TempDir, name: &str, input: &[u8]) -> Option<Difference> {
    let result = Recording::parse(Cursor::new(input))
        .map_err(Into::into)
        .and_then(|recording| recording.remux(Cursor::new(Vec::new())));
    let actual_code = result.as_ref().map_or_else(error_code, |_| SUCCESS);
    let expected_code = match reference.remux(directory, input) {
        Ok(expected) if actual_code == SUCCESS => {
            let expected = File::read(expected);
            let actual = File::read(remux_with_uids_of(input, &expected));
            assert_eq!(actual.root, expected.root, "{name}: structure");
            assert_eq!(actual.frames(), expected.frames(), "{name}: frames");
            assert!(actual.bytes == expected.bytes, "{name}: bytes");
            SUCCESS
        }
        Ok(_) => SUCCESS,
        Err(code) => code,
    };
    (actual_code != expected_code).then(|| (name.to_owned(), expected_code, actual_code))
}

#[test]
fn small_files_are_remuxed_like_the_reference() {
    let Some(reference) = Reference::open() else {
        return;
    };
    let directory = TempDir::new("small_files");
    let differences: Vec<Difference> = comparable_recordings()
        .into_iter()
        .filter_map(|(name, input)| compare(&reference, &directory, name, &input))
        .collect();
    assert_eq!(differences, []);
}

#[test]
fn differences_with_the_reference_are_intended() {
    let Some(reference) = Reference::open() else {
        return;
    };
    let directory = TempDir::new("differences");
    for (name, input, expected_code, actual_code) in different_recordings() {
        let difference = compare(&reference, &directory, name, &input);
        assert_eq!(difference, Some((name.to_owned(), expected_code, actual_code)));
    }
}

/// Recordings with the result of the reference, then of this crate. `PORTING.md` has the reasons.
fn different_recordings() -> Vec<(&'static str, Vec<u8>, c_int, c_int)> {
    let tracks = [video_track(1, &[])];
    let one_cluster = |timecode, blocks: &[Vec<u8>]| files::Recording::new(&tracks, vec![cluster(timecode, blocks)]);
    vec![
        (
            "empty first block",
            one_cluster(0, &[block(1, 0, KEYFRAME, b"")]).encode(),
            MUX_ERROR,
            PARSE_ERROR,
        ),
        (
            "first cluster without a timecode",
            files::Recording::new(&tracks, vec![block(1, 0, KEYFRAME, b"a")]).encode(),
            MUX_ERROR,
            PARSE_ERROR,
        ),
        (
            "tag without a name",
            video_recording()
                .with_tags(&[element(TAG, &element(SIMPLE_TAG, &element(TAG_STRING, b"session")))])
                .encode(),
            MUX_ERROR,
            PARSE_ERROR,
        ),
        (
            "negative timestamp",
            one_cluster(50, &[block(1, -51, KEYFRAME, b"a")]).encode(),
            SUCCESS,
            MUX_ERROR,
        ),
        (
            "long gap with held audio",
            files::Recording::new(
                &[video_track(1, &[]), audio_track(2)],
                vec![
                    cluster(0, &[block(1, 0, KEYFRAME, b"v"), block(2, 10, KEYFRAME, b"a")]),
                    cluster(40_000, &[block(1, 0, KEYFRAME, b"w")]),
                ],
            )
            .encode(),
            MUX_ERROR,
            SUCCESS,
        ),
        (
            "damaged seek head",
            {
                let mut recording = video_recording();
                recording
                    .info
                    .extend(element(SEEK_HEAD, &raw_element(SEEK, &[0x90], &[])));
                recording.encode()
            },
            PARSE_ERROR,
            SUCCESS,
        ),
    ]
}

#[test]
fn files_that_cannot_be_opened_have_the_same_error() {
    let Some(reference) = Reference::open() else {
        return;
    };
    let directory = TempDir::new("open_errors");
    let input = directory.join("valid.webm");
    let content = video_recording().encode();
    fs::write(&input, &content).expect("write input");
    let hard_link = directory.join("hard-link.webm");
    fs::hard_link(&input, &hard_link).expect("create hard link");

    let check = |input: &Path, output: &Path| {
        assert_eq!(reference.remux_paths(input, output), OPEN_ERROR);
        let error = remux_file(input, output).expect_err("open error");
        assert_eq!(error_code(&error), OPEN_ERROR);
    };
    check(&directory.join("missing.webm"), &directory.join("output.webm"));
    check(&input, &directory.join("missing/output.webm"));
    if cfg!(windows) {
        check(&input, &input);
        check(&input, &hard_link);
        let writer = fs::File::options().append(true).open(&input).expect("open for writing");
        check(&input, &directory.join("output.webm"));
        drop(writer);
    }
    assert!(fs::read(&input).expect("read input") == content);
}

#[test]
fn truncated_files_are_remuxed_like_the_reference() {
    let Some(reference) = Reference::open() else {
        return;
    };
    let directory = TempDir::new("truncated_files");
    for recording in [video_recording(), video_recording().live()] {
        let input = recording.encode();
        // Only compare files that have the start of their tracks.
        let start = File::read(input.clone()).segment().children[2].offset;
        let differences: Vec<Difference> = (start..input.len())
            .filter_map(|len| compare(&reference, &directory, &format!("{len} bytes"), &input[..len]))
            .collect();
        // Both fail when the ID of the first cluster is cut, since there are no frames. This crate sees it earlier.
        let expected: Vec<Difference> = (start + 1..start + 4)
            .map(|len| (format!("{len} bytes"), MUX_ERROR, PARSE_ERROR))
            .collect();
        assert_eq!(differences, expected);
    }
}

/// The original copies the placeholder that is there until the recording ends, so the copy lasts 1 ms.
#[test]
fn interrupted_recordings_only_differ_by_their_duration() {
    let Some(reference) = Reference::open() else {
        return;
    };
    let directory = TempDir::new("interrupted");
    let input = crate::remux::interrupted_recording(20);
    let expected = File::read(reference.remux(&directory, &input).expect("remux"));
    let actual = File::read(remux_with_uids_of(&input, &expected));
    assert_eq!(actual.floats(&[INFO, DURATION]), [380.0]);
    assert_eq!(expected.floats(&[INFO, DURATION]), [1.0]);
    let differences = actual
        .bytes
        .iter()
        .zip(&expected.bytes)
        .filter(|(actual, expected)| actual != expected);
    assert!(differences.count() <= 8, "more than the duration");
    assert_eq!(actual.bytes.len(), expected.bytes.len());
}

#[test]
fn a_real_recording_is_remuxed_like_the_reference() {
    let (Some(reference), Some(input)) = (Reference::open(), recording()) else {
        return;
    };
    let directory = TempDir::new("real_recording");
    let differences: Vec<Difference> = (1..=8)
        .map(|eighth| input.len() * eighth / 8)
        .filter_map(|len| compare(&reference, &directory, &format!("{len} bytes"), &input[..len]))
        .collect();
    assert_eq!(differences, []);
}

#[test]
fn a_real_recording_is_muxed_like_the_reference() {
    if let Some(expected) = recording() {
        compare_mux(&File::read(expected), RecorderOutput::File);
    }
}

#[test]
fn new_recordings_are_muxed_like_the_reference() {
    let Some(reference) = Reference::open() else {
        return;
    };
    let directory = TempDir::new("new_recordings");

    // There is a keyframe every 15 frames. The gaps make clusters end by age, and by reach of the block timecodes.
    const CLUSTERS: usize = 5;
    let mut now_ms = 5;
    let mut times_ms = vec![now_ms];
    for index in 1..40 {
        now_ms += match index {
            7 => 29_500,
            22 => 40_000,
            _ => 1001,
        };
        times_ms.push(now_ms);
    }
    for times_ms in [times_ms.as_slice(), &[0], &[0, 1000]] {
        for output in [RecorderOutput::File, RecorderOutput::Live] {
            let expected = File::read(reference.record(&directory, output, times_ms));
            assert!(expected.frames().len() >= times_ms.len());
            assert_eq!(expected.clusters().len(), if times_ms.len() > 2 { CLUSTERS } else { 1 });
            assert_eq!(
                expected.segment().has_unknown_size,
                matches!(output, RecorderOutput::Live)
            );
            compare_mux(&expected, output);
        }
    }
}

/// Muxes the frames of a recording made by the reference, and expects the same file.
fn compare_mux(expected: &File, output: RecorderOutput) {
    const MS: u64 = 1_000_000;

    fn write<W: Write>(mut muxer: Muxer<W>, track: TrackNumber, frames: &[ReadFrame]) -> W {
        for frame in frames {
            let frame = Frame {
                track,
                timestamp_ns: frame.timecode * MS,
                is_keyframe: frame.is_keyframe,
                discard_padding_ns: None,
                data: &frame.data,
            };
            muxer.write_frame(frame).expect("write frame");
        }
        muxer.finalize().expect("finalize")
    }

    let uint = |path: &[u32]| expected.uints(path)[0];
    let dimension = |id| u32::try_from(uint(&[TRACKS, TRACK_ENTRY, VIDEO, id])).expect("dimension");

    let size = Dimensions::new(dimension(PIXEL_WIDTH), dimension(PIXEL_HEIGHT));
    let mut track = Track::video(CodecId::Vp8, size);
    track.uid = Some(uint(&[TRACKS, TRACK_ENTRY, TRACK_UID]));
    track.video_settings_mut().expect("video settings").colour = Some(Colour::full_range_bt709());
    let mut header = SegmentHeader::new("xmf");
    header.date_utc_ns = Some(uint(&[INFO, DATE_UTC]).try_into().expect("date"));
    let video = header.add_track(track).expect("add track");

    let frames = expected.frames();
    let actual = match output {
        RecorderOutput::File => {
            let muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).expect("create muxer");
            write(muxer, video, &frames).into_inner()
        }
        RecorderOutput::Live => write(
            Muxer::new_live(Vec::new(), header).expect("create muxer"),
            video,
            &frames,
        ),
    };
    let actual = File::read(actual);
    assert_eq!(actual.root, expected.root, "structure");
    assert_eq!(actual.frames(), frames, "frames");
    assert!(actual.bytes == expected.bytes, "bytes");
}
