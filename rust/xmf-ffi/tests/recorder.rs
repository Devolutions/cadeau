//! Records through the C interface, as applications do.
//!
//! The functions come from this crate, or from the native library whose path is in `XMF_LIBRARY`. The ignored tests
//! compare them with the library in `XMF_REFERENCE_LIBRARY`, which has the C recorder.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]

use core::ffi::{c_char, c_int, c_void};
use core::mem::{self, size_of};
use core::{ptr, slice};
use std::ffi::{CStr, CString, OsString};
use std::io::Cursor;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use std::{env, fs, process, thread};

use xmf_ffi::*;
use xmf_opus::StreamHeader;
use xmf_webm::{CodecId, Reader, TextKind};

mod events;
mod sound;
mod tags;

/// Declares the functions to call, from this crate or from a native library.
macro_rules! functions {
    (struct $functions:ident; $($field:ident: $name:ident($($arg:ty),*) $(-> $result:ty)?;)*) => {
        #[derive(Clone, Copy)]
        struct $functions {
            $($field: unsafe extern "C" fn($($arg),*) $(-> $result)?,)*
        }

        impl $functions {
            const LINKED: Self = Self { $($field: $name,)* };

            fn load(path: OsString) -> Self {
                // SAFETY: This library has no initialization to worry about.
                let library = unsafe { libloading::Library::new(&path) };
                let library = Box::leak(Box::new(library.unwrap_or_else(|error| panic!("load {path:?}: {error}"))));
                Self {
                    // SAFETY: The types are those of the headers of `libxmf`.
                    $($field: *unsafe { library.get(concat!(stringify!($name), "\0").as_bytes()) }.unwrap(),)*
                }
            }
        }
    };
}

functions! {
    struct Functions;
    new: XmfRecorder_New() -> *mut XmfRecorder;
    free: XmfRecorder_Free(*mut XmfRecorder);
    init: XmfRecorder_Init(*mut XmfRecorder) -> bool;
    uninit: XmfRecorder_Uninit(*mut XmfRecorder);
    update_frame: XmfRecorder_UpdateFrame(*mut XmfRecorder, *const u8, u32, u32, u32, u32, u32);
    timeout: XmfRecorder_Timeout(*mut XmfRecorder);
    get_timeout: XmfRecorder_GetTimeout(*mut XmfRecorder) -> u32;
    set_minimum_frame_rate: XmfRecorder_SetMinimumFrameRate(*mut XmfRecorder, u32);
    get_frame_rate: XmfRecorder_GetFrameRate(*mut XmfRecorder) -> u32;
    set_frame_rate: XmfRecorder_SetFrameRate(*mut XmfRecorder, u32);
    set_frame_size: XmfRecorder_SetFrameSize(*mut XmfRecorder, u32, u32);
    set_video_quality: XmfRecorder_SetVideoQuality(*mut XmfRecorder, u32);
    set_current_time: XmfRecorder_SetCurrentTime(*mut XmfRecorder, u64);
    get_current_time: XmfRecorder_GetCurrentTime(*mut XmfRecorder) -> u64;
    set_file_name: XmfRecorder_SetFileName(*mut XmfRecorder, *const c_char);
    set_bip_buffer: XmfRecorder_SetBipBuffer(*mut XmfRecorder, *mut XmfBipBuffer);
    calculate_bit_rate: XmfRecorder_CalculateBitRate(u32, u32, u32, u32) -> u32;
    new_buffer: XmfBipBuffer_New(usize) -> *mut XmfBipBuffer;
    free_buffer: XmfBipBuffer_Free(*mut XmfBipBuffer);
    used_size: XmfBipBuffer_UsedSize(*mut XmfBipBuffer) -> usize;
    read_buffer: XmfBipBuffer_Read(*mut XmfBipBuffer, *mut u8, usize) -> c_int;
    new_muxer: XmfWebMMuxer_New() -> *mut XmfWebMMuxer;
    free_muxer: XmfWebMMuxer_Free(*mut XmfWebMMuxer);
    remux: XmfWebMMuxer_Remux(*mut XmfWebMMuxer, *const c_char, *const c_char) -> c_int;
}

// What the reference library does not have.
functions! {
    struct NewFunctions;
    set_codec: XmfRecorder_SetCodec(*mut XmfRecorder, u32) -> bool;
    set_chroma_format: XmfRecorder_SetChromaFormat(*mut XmfRecorder, u32) -> bool;
    set_key_frame_interval: XmfRecorder_SetKeyFrameInterval(*mut XmfRecorder, u32);
    set_max_frame_interval: XmfRecorder_SetMaxFrameInterval(*mut XmfRecorder, u32);
    set_cues_first: XmfRecorder_SetCuesFirst(*mut XmfRecorder, bool);
    set_resize_mode: XmfRecorder_SetResizeMode(*mut XmfRecorder, u32) -> bool;
    set_audio_format: XmfRecorder_SetAudioFormat(*mut XmfRecorder, u32, u32, u32) -> bool;
    set_audio_bit_rate: XmfRecorder_SetAudioBitRate(*mut XmfRecorder, u32);
    update_audio: XmfRecorder_UpdateAudio(*mut XmfRecorder, *const c_void, u32, u64) -> bool;
    set_events_enabled: XmfRecorder_SetEventsEnabled(*mut XmfRecorder, bool);
    set_tag: XmfRecorder_SetTag(*mut XmfRecorder, *const c_char, *const c_char) -> bool;
    remux_ex: XmfWebMMuxer_RemuxEx(*mut XmfWebMMuxer, *const c_char, *const c_char, u32) -> c_int;
    add_event: XmfRecorder_AddEvent(*mut XmfRecorder, *const c_char, *const c_char, u64) -> bool;
    get_error: XmfRecorder_GetError(*mut XmfRecorder) -> u32;
}

fn tested_new() -> NewFunctions {
    env::var_os("XMF_LIBRARY").map_or(NewFunctions::LINKED, NewFunctions::load)
}

/// The functions to test.
fn tested() -> Functions {
    env::var_os("XMF_LIBRARY").map_or(Functions::LINKED, Functions::load)
}

fn reference() -> Functions {
    Functions::load(env::var_os("XMF_REFERENCE_LIBRARY").expect("XMF_REFERENCE_LIBRARY is not set"))
}

struct Recorder {
    functions: Functions,
    ptr: *mut XmfRecorder,
}

impl Recorder {
    fn new(functions: Functions) -> Self {
        // SAFETY: There are no preconditions.
        let ptr = unsafe { (functions.new)() };
        assert!(!ptr.is_null());
        Self { functions, ptr }
    }

    /// Changes a setting that the recorder can refuse.
    fn choose(&self, function: unsafe extern "C" fn(*mut XmfRecorder, u32) -> bool, value: u32) -> bool {
        // SAFETY: The recorder is valid, and only this thread uses it.
        unsafe { function(self.ptr, value) }
    }

    /// Calls a function that only needs the recorder.
    fn call<T>(&self, function: unsafe extern "C" fn(*mut XmfRecorder) -> T) -> T {
        // SAFETY: The recorder is valid, and only this thread uses it.
        unsafe { function(self.ptr) }
    }

    /// Calls a function that also needs a value.
    fn set<T>(&self, function: unsafe extern "C" fn(*mut XmfRecorder, T), value: T) {
        // SAFETY: The recorder is valid, and only this thread uses it.
        unsafe { function(self.ptr, value) }
    }

    fn init(&self) -> bool {
        self.call(self.functions.init)
    }

    fn uninit(&self) {
        self.call(self.functions.uninit);
    }

    fn flush(&self) {
        self.call(self.functions.timeout);
    }

    fn timeout(&self) -> u32 {
        self.call(self.functions.get_timeout)
    }

    fn set_time(&self, time: u64) {
        self.set(self.functions.set_current_time, time);
    }

    fn time(&self) -> u64 {
        self.call(self.functions.get_current_time)
    }

    fn set_size(&self, width: u32, height: u32) {
        // SAFETY: The recorder is valid, and only this thread uses it.
        unsafe { (self.functions.set_frame_size)(self.ptr, width, height) }
    }

    fn set_file(&self, path: &Path) {
        self.set(self.functions.set_file_name, c_path(path).as_ptr());
    }

    /// Gives a frame, whose size must be the one of the recorder.
    fn update(&self, frame: &Bgra) {
        assert_eq!(frame.data.len(), frame.width as usize * frame.height as usize * 4);
        self.update_raw(frame.data.as_ptr(), frame.width * 4);
    }

    fn update_raw(&self, data: *const u8, step: u32) {
        // SAFETY: The recorder is valid, and `data` has a whole frame, or cannot be read with this step.
        unsafe { (self.functions.update_frame)(self.ptr, data, 0, 0, 0, 0, step) }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.call(self.functions.free);
    }
}

struct Buffer {
    functions: Functions,
    ptr: *mut XmfBipBuffer,
}

impl Buffer {
    fn new(functions: Functions) -> Self {
        // SAFETY: There are no preconditions.
        let ptr = unsafe { (functions.new_buffer)(1 << 24) };
        assert!(!ptr.is_null());
        Self { functions, ptr }
    }

    fn read_all(&self) -> Vec<u8> {
        // SAFETY: The buffer is valid.
        let size = unsafe { (self.functions.used_size)(self.ptr) };
        let mut content = vec![0; size];
        let mut len = 0;
        while len < size {
            let rest = &mut content[len..];
            // SAFETY: The buffer is valid, and `rest` is writable for this size.
            let read = unsafe { (self.functions.read_buffer)(self.ptr, rest.as_mut_ptr(), rest.len()) };
            assert!(read > 0);
            len += usize::try_from(read).unwrap();
        }
        content
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: The buffer is valid, and is not used again.
        unsafe { (self.functions.free_buffer)(self.ptr) }
    }
}

fn c_path(path: &Path) -> CString {
    CString::new(path.to_str().unwrap()).unwrap()
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("xmf-recorder-{name}-{}", process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Bgra {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

impl Bgra {
    fn grey(width: u32, height: u32, level: u8) -> Self {
        Self::plain(width, height, [level; 3])
    }

    fn plain(width: u32, height: u32, [blue, green, red]: [u8; 3]) -> Self {
        let pixels = width as usize * height as usize;
        Self {
            width,
            height,
            data: [blue, green, red, 255].repeat(pixels),
        }
    }

    /// Lines of text-like marks on a blue background, and a square that moves with `step`.
    fn desktop(width: u32, height: u32, step: u32) -> Self {
        let mut frame = Self::plain(width, height, [210, 150, 90]);
        let square = (step * 7 % width, step * 3 % height);
        for y in 0..height {
            for x in 0..width {
                let is_mark = y % 12 < 7 && x.wrapping_mul(2_654_435_761).wrapping_add(y / 12 * 977) % 5 < 2;
                let is_square = (square.0..square.0 + 24).contains(&x) && (square.1..square.1 + 24).contains(&y);
                let color = match (is_square, is_mark) {
                    (true, _) => [200, 80, 20],
                    (false, true) => [40, 40, 40],
                    (false, false) => continue,
                };
                let start = (y as usize * width as usize + x as usize) * 4;
                frame.data[start..start + 3].copy_from_slice(&color);
            }
        }
        frame
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Frame {
    /// In milliseconds.
    time: i64,
    is_key: bool,
    data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Picture,
    Sound,
    /// The data has the form that it has in WebM.
    Event,
}

struct Packet {
    kind: Kind,
    time_ns: u64,
    is_key: bool,
    data: Vec<u8>,
    padding_ns: i64,
}

/// The packets of all the tracks of a WebM or MP4 file, which can be cut short.
struct Contents {
    codec: String,
    /// `OpusHead`.
    sound_header: Option<Vec<u8>>,
    has_events: bool,
    /// In milliseconds.
    duration: Option<f64>,
    tags: Vec<(String, String)>,
    packets: Vec<Packet>,
}

impl Contents {
    fn read(data: &[u8]) -> Self {
        if data.get(4..8) == Some(b"ftyp") {
            Self::read_mp4(data)
        } else {
            Self::read_webm(data)
        }
    }

    fn read_webm(data: &[u8]) -> Self {
        let mut reader = Reader::new(Cursor::new(data)).unwrap();
        let header = reader.header();
        let mut contents = Self {
            codec: String::from_utf8(header.tracks[0].codec_id.as_bytes().to_vec()).unwrap(),
            sound_header: None,
            has_events: false,
            duration: reader.duration_ns().map(|duration| duration as f64 / 1e6),
            tags: Vec::new(),
            packets: Vec::new(),
        };
        for tag in &header.tags {
            assert!(tag.targets.is_empty() && tag.level.is_none());
            for tag in &tag.simple_tags {
                let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).unwrap();
                contents.tags.push((text(&tag.name), text(&tag.value)));
            }
        }
        let mut kinds = Vec::new();
        for track in &header.tracks {
            if track.is_text() {
                assert_eq!(track.codec_id, CodecId::WebVtt(TextKind::Metadata));
                assert_eq!(track.name.as_deref(), Some(&b"Events"[..]));
                assert!(!track.is_default);
                contents.has_events = true;
                kinds.push(Kind::Event);
            } else if track.codec_id == CodecId::Opus {
                let head = track.codec_private.clone().unwrap();
                assert_eq!(
                    track.codec_delay_ns,
                    StreamHeader::parse(&head).unwrap().codec_delay_ns()
                );
                contents.sound_header = Some(head);
                kinds.push(Kind::Sound);
            } else {
                kinds.push(Kind::Picture);
            }
        }
        while let Ok(Some(packet)) = reader.next_frame() {
            let frame = packet.frame;
            let kind = kinds[usize::from(frame.track.get()) - 1];
            assert_eq!(packet.duration_ns, (kind == Kind::Event).then_some(1_000_000_000));
            contents.packets.push(Packet {
                kind,
                time_ns: frame.timestamp_ns,
                is_key: frame.is_keyframe,
                data: frame.data.to_vec(),
                padding_ns: frame.discard_padding_ns.unwrap_or(0),
            });
        }
        contents
    }

    fn read_mp4(data: &[u8]) -> Self {
        let recording = xmf_mp4::Recording::parse(Cursor::new(data)).unwrap();
        let mut contents = Self {
            codec: "H264".to_owned(),
            sound_header: recording.audio().map(|audio| audio.codec_private),
            has_events: recording.has_events(),
            duration: Some(recording.duration_ns() as f64 / 1e6),
            tags: recording.tags().to_vec(),
            packets: Vec::new(),
        };
        let mut frames = recording.into_frames();
        while let Ok(Some(frame)) = frames.next_frame() {
            let event = frame
                .event()
                .map(|(kind, text)| format!("{kind}\n\n{text}").into_bytes());
            contents.packets.push(Packet {
                kind: match frame.track {
                    xmf_mp4::Track::Audio => Kind::Sound,
                    xmf_mp4::Track::Events => Kind::Event,
                    _ => Kind::Picture,
                },
                time_ns: frame.timestamp_ns,
                is_key: frame.is_keyframe,
                data: event.unwrap_or_else(|| frame.data.to_vec()),
                padding_ns: frame.discard_padding_ns.try_into().unwrap(),
            });
        }
        contents
    }
}

/// What a WebM file contains.
#[derive(Debug, Default)]
struct Movie {
    codec: String,
    size: (u64, u64),
    /// In milliseconds. Live recordings have none.
    duration: Option<f64>,
    frames: Vec<Frame>,
    /// Times in the cues.
    cue_times: Vec<i64>,
    /// How many frames are before the cues.
    frames_before_cues: usize,
}

impl Movie {
    fn open(path: &Path) -> Self {
        Self::parse(&fs::read(path).unwrap())
    }

    fn parse(data: &[u8]) -> Self {
        if data.get(4..8) == Some(b"ftyp") {
            Self::parse_mp4(data)
        } else {
            Self::parse_webm(data)
        }
    }

    fn parse_mp4(data: &[u8]) -> Self {
        let recording = xmf_mp4::Recording::parse(Cursor::new(data)).unwrap();
        let size = recording.dimensions();
        let mut movie = Self {
            codec: "H264".to_owned(),
            size: (size.width.into(), size.height.into()),
            duration: Some(recording.duration_ns() as f64 / 1e6),
            ..Self::default()
        };
        let mut frames = recording.into_frames();
        frames.set_track_enabled(xmf_mp4::Track::Audio, false);
        frames.set_track_enabled(xmf_mp4::Track::Events, false);
        while let Some(frame) = frames.next_frame().unwrap() {
            movie.frames.push(Frame {
                // WebM files start at 1 ms, but MP4 files start at 0.
                time: i64::try_from(frame.timestamp_ns / 1_000_000).unwrap() + 1,
                is_key: frame.is_keyframe,
                data: frame.data.to_vec(),
            });
        }
        movie
    }

    fn parse_webm(mut data: &[u8]) -> Self {
        const SEGMENT: u64 = 0x1853_8067;
        const INFO: u64 = 0x1549_A966;
        const DURATION: u64 = 0x4489;
        const TRACKS: u64 = 0x1654_AE6B;
        const TRACK_ENTRY: u64 = 0xAE;
        const CODEC_ID: u64 = 0x86;
        const VIDEO: u64 = 0xE0;
        const PIXEL_WIDTH: u64 = 0xB0;
        const PIXEL_HEIGHT: u64 = 0xBA;
        const CLUSTER: u64 = 0x1F43_B675;
        const TIMECODE: u64 = 0xE7;
        const SIMPLE_BLOCK: u64 = 0xA3;
        const CUES: u64 = 0x1C53_BB6B;
        const CUE_POINT: u64 = 0xBB;
        const CUE_TIME: u64 = 0xB3;

        /// Reads an ID with its marker, or a size without it.
        fn number(data: &mut &[u8], keeps_marker: bool) -> u64 {
            let len = data[0].leading_zeros() as usize + 1;
            let first = if keeps_marker {
                data[0]
            } else {
                data[0] & (0xFFu8.checked_shr(u32::try_from(len).unwrap()).unwrap_or(0))
            };
            let value = data[1..len]
                .iter()
                .fold(u64::from(first), |value, byte| value << 8 | u64::from(*byte));
            *data = &data[len..];
            value
        }

        let mut movie = Self::default();
        let mut cluster_time = 0;
        while !data.is_empty() {
            let id = number(&mut data, true);
            let size = number(&mut data, false);
            if [SEGMENT, INFO, TRACKS, TRACK_ENTRY, VIDEO, CLUSTER, CUES, CUE_POINT].contains(&id) {
                continue; // Read its content. The size can be unknown.
            }
            let (content, rest) = data.split_at(usize::try_from(size).unwrap());
            data = rest;
            let integer = || content.iter().fold(0, |value, byte| value << 8 | u64::from(*byte));
            match id {
                DURATION => {
                    movie.duration = Some(match content.len() {
                        4 => f64::from(f32::from_be_bytes(content.try_into().unwrap())),
                        _ => f64::from_be_bytes(content.try_into().unwrap()),
                    });
                }
                CODEC_ID => movie.codec = String::from_utf8(content.to_vec()).unwrap(),
                PIXEL_WIDTH => movie.size.0 = integer(),
                PIXEL_HEIGHT => movie.size.1 = integer(),
                CUE_TIME => {
                    movie.cue_times.push(i64::try_from(integer()).unwrap());
                    movie.frames_before_cues = movie.frames.len();
                }
                TIMECODE => cluster_time = i64::try_from(integer()).unwrap(),
                SIMPLE_BLOCK => movie.frames.push(Frame {
                    time: cluster_time + i64::from(i16::from_be_bytes([content[1], content[2]])),
                    is_key: content[3] & 0x80 != 0,
                    data: content[4..].to_vec(),
                }),
                _ => {}
            }
        }
        movie
    }

    fn times(&self) -> Vec<i64> {
        self.frames.iter().map(|frame| frame.time).collect()
    }

    /// Removes the copy of the first picture, which live streams of MP4 have.
    fn remove_second(&mut self) {
        assert_eq!(self.frames.remove(1).time, 2);
    }

    fn key_times(&self) -> Vec<i64> {
        let keys = self.frames.iter().filter(|frame| frame.is_key);
        keys.map(|frame| frame.time).collect()
    }

    /// Decodes all the frames, which must have the size of the header.
    fn decode(&self) -> Vec<Picture> {
        let pictures = self.decode_any_size();
        assert!(pictures.iter().all(|picture| picture.size() == self.size));
        pictures
    }

    fn decode_any_size(&self) -> Vec<Picture> {
        macro_rules! decode {
            ($codec:ident) => {{
                let mut decoder = $codec::Decoder::new($codec::DecoderConfig::default());
                let decode = |frame: &Frame| {
                    decoder.decode(&frame.data).unwrap();
                    let picture = decoder.next_frame().unwrap();
                    Picture(
                        picture
                            .planes()
                            .map(|plane| plane.rows().map(<[u8]>::to_vec).collect()),
                    )
                };
                self.frames.iter().map(decode).collect()
            }};
        }
        match self.codec.as_str() {
            "V_VP8" => decode!(xmf_vp8),
            "V_VP9" => decode!(xmf_vp9),
            "V_AV1" => decode!(xmf_av1),
            "H264" => decode!(xmf_h264),
            codec => panic!("{codec}"),
        }
    }

    /// Returns the luma of a pixel in each decoded frame.
    fn levels(&self, x: usize, y: usize) -> Vec<u8> {
        self.decode().iter().map(|picture| picture.color(x, y)[0]).collect()
    }
}

/// Rows of the Y, U and V planes.
struct Picture([Vec<Vec<u8>>; 3]);

impl Picture {
    fn size(&self) -> (u64, u64) {
        let luma = &self.0[0];
        (luma[0].len() as u64, luma.len() as u64)
    }

    /// Returns the Y, U and V samples of a pixel.
    fn color(&self, x: usize, y: usize) -> [u8; 3] {
        let [luma, u, v] = &self.0;
        let scale = if u.len() == luma.len() { 1 } else { 2 };
        [luma[y][x], u[y / scale][x / scale], v[y / scale][x / scale]]
    }

    /// Returns the mean difference between the samples, for each plane.
    fn differences(&self, other: &Self) -> [f64; 3] {
        [0, 1, 2].map(|plane| {
            let (a, b) = (self.0[plane].concat(), other.0[plane].concat());
            assert_eq!(a.len(), b.len());
            let sum: u64 = a.iter().zip(&b).map(|(a, b)| u64::from(a.abs_diff(*b))).sum();
            sum as f64 / a.len() as f64
        })
    }
}

#[track_caller]
fn assert_levels(actual: &[u8], expected: &[u8]) {
    let is_close = |(a, b): (&u8, &u8)| a.abs_diff(*b) <= 6;
    assert!(
        actual.len() == expected.len() && actual.iter().zip(expected).all(is_close),
        "{actual:?} instead of {expected:?}"
    );
}

/// A recorder with 10 frames per second, whose time is 1000.
fn recorder(functions: Functions, path: &Path, width: u32, height: u32) -> Recorder {
    let recorder = Recorder::new(functions);
    recorder.set(functions.set_frame_rate, 10);
    recorder.set_size(width, height);
    recorder.set_file(path);
    recorder.set_time(1000);
    recorder
}

fn remux(functions: Functions, input: &CStr, output: &CStr) -> c_int {
    // SAFETY: There are no preconditions.
    let muxer = unsafe { (functions.new_muxer)() };
    // SAFETY: The muxer and the strings are valid.
    let result = unsafe { (functions.remux)(muxer, input.as_ptr(), output.as_ptr()) };
    // SAFETY: The muxer is not used again.
    unsafe { (functions.free_muxer)(muxer) };
    result
}

#[test]
fn settings_have_defaults_and_limits() {
    let functions = tested();
    let recorder = Recorder::new(functions);
    let frame_rate = || recorder.call(functions.get_frame_rate);
    assert_eq!(frame_rate(), 24);
    for (value, expected) in [(0, 1), (1, 1), (12, 12), (30, 30), (31, 30), (u32::MAX, 30)] {
        recorder.set(functions.set_frame_rate, value);
        assert_eq!(frame_rate(), expected);
    }
    assert_eq!(recorder.timeout(), 0);
    recorder.flush();
    assert_eq!(recorder.timeout(), 0);
    recorder.uninit();
}

#[test]
fn bitrate_depends_on_pixels_and_quality() {
    let functions = tested();
    let bitrate = |width, height, rate, quality| {
        // SAFETY: There are no preconditions.
        unsafe { (functions.calculate_bit_rate)(width, height, rate, quality) }
    };
    for (arguments, expected) in [
        ((640, 480, 10, 5), 80),
        ((1280, 720, 10, 5), 240),
        ((1366, 768, 24, 5), 655),
        ((1920, 1080, 24, 5), 1296),
        ((1920, 1080, 30, 10), 2048),
        ((320, 200, 1, 1), 32),
        ((1280, 720, 0, 0), 32),
        ((1024, 768, 100, 100), 1228),
        ((0, 0, 24, 5), 32),
        ((u32::MAX, u32::MAX, u32::MAX, u32::MAX), 2048),
    ] {
        let (width, height, rate, quality) = arguments;
        assert_eq!(bitrate(width, height, rate, quality), expected, "{arguments:?}");
    }
}

/// The frames are encoded when the next one arrives, or when the application asks for it.
#[test]
fn frames_last_until_the_next_one() {
    let functions = tested();
    let directory = TempDir::new("times");
    let path = directory.join("a.webm");
    let buffer = Buffer::new(functions);
    for use_buffer in [false, true] {
        let recorder = recorder(functions, &path, 64, 48);
        if use_buffer {
            recorder.set(functions.set_bip_buffer, buffer.ptr);
        }
        assert!(recorder.init());
        assert!(recorder.init());
        let update = |time, level| {
            recorder.set_time(time);
            recorder.update(&Bgra::grey(64, 48, level));
        };
        update(1000, 20);
        update(1050, 60); // Waits for the next one.
        update(1100, 100); // It has lasted for 100 ms, which is the shortest duration at this frame rate.
        update(1150, 140); // Replaces the previous one, which was too short.
        recorder.set_time(1170);
        recorder.flush();
        recorder.flush();
        update(1500, 180);
        recorder.uninit();

        let movie = if use_buffer {
            Movie::parse(&buffer.read_all())
        } else {
            Movie::open(&path)
        };
        assert_eq!(movie.size, (64, 48));
        assert_eq!(movie.times(), [1, 100, 200, 270]);
        assert_eq!(movie.key_times(), [1]);
        assert_levels(&movie.levels(10, 10), &[20, 60, 140, 180]);
        assert_eq!(movie.duration, (!use_buffer).then_some(270.0));
        fs::remove_file(&path).map_or_else(|_| assert!(use_buffer), |()| assert!(!use_buffer));
    }
}

#[test]
fn timeout_follows_the_minimum_frame_rate() {
    let functions = tested();
    let directory = TempDir::new("timeout");
    let recorder = recorder(functions, &directory.join("a.webm"), 32, 32);
    let timeout_at = |time| {
        recorder.set_time(time);
        recorder.timeout()
    };
    assert_eq!(timeout_at(1000), 0);
    recorder.update(&Bgra::grey(32, 32, 0));
    // The lowest frame rate is 5 by default.
    assert_eq!([1000, 1001, 1199, 1200, 9999].map(timeout_at), [200, 199, 1, 0, 0]);
    assert_eq!(timeout_at(900), 300);
    recorder.set(functions.set_minimum_frame_rate, 0);
    assert_eq!(timeout_at(1000), 1000);
    recorder.set(functions.set_minimum_frame_rate, 99);
    assert_eq!(timeout_at(1000), 33);
    recorder.set_time(1100);
    recorder.flush();
    assert_eq!(timeout_at(1100), 33);
    recorder.uninit();
    assert_eq!(timeout_at(1100), 0);
}

/// The last frame is not lost, even if its duration is unknown.
#[test]
fn clock_can_stop_or_go_backward() {
    let functions = tested();
    let directory = TempDir::new("clock");
    for (second, last) in [(1000, 1000), (400, 700), (1000, 1450)] {
        let path = directory.join("a.webm");
        let recorder = recorder(functions, &path, 32, 32);
        recorder.update(&Bgra::grey(32, 32, 50));
        recorder.set_time(second);
        recorder.update(&Bgra::grey(32, 32, 150));
        recorder.flush();
        recorder.set_time(last);
        drop(recorder);
        let movie = Movie::open(&path);
        assert_eq!(movie.times(), [1, 100], "{second} {last}");
        assert_levels(&movie.levels(10, 10), &[50, 150]);
    }
}

/// The encoder cannot use a time so far from the start, but the frames must not be lost.
#[test]
#[cfg_attr(not(all(feature = "av1", feature = "h264")), ignore = "needs AV1 and H.264")]
fn clock_can_jump_very_far() {
    const JUMP: u64 = 10_000_000_000_000;
    let functions = tested();
    let directory = TempDir::new("jump");
    let path = directory.join("a.webm");
    let codecs: &[u32] = if env::var_os("XMF_LIBRARY").is_some() {
        &[0]
    } else {
        &[0, 1, 2, 3]
    };
    for (&codec, jump) in codecs
        .iter()
        .flat_map(|codec| [(codec, JUMP), (codec, u64::MAX - 10_000)])
    {
        let recorder = recorder(functions, &path, 32, 32);
        if codec != 0 {
            // SAFETY: The recorder is valid, and only this thread uses it.
            assert!(unsafe { (tested_new().set_codec)(recorder.ptr, codec) });
        }
        for (time, level) in [
            (1000, 20),
            (1100, 60),
            (jump, 100),
            (jump + 200, 140),
            (jump + 400, 180),
        ] {
            recorder.set_time(time);
            recorder.update(&Bgra::grey(32, 32, level));
        }
        recorder.set_time(jump + 500);
        drop(recorder);
        let movie = Movie::open(&path);
        assert_levels(&movie.levels(10, 10), &[20, 60, 100, 140, 180]);
        // In MP4, the pictures have the times of the clock.
        let times = if codec == H264 {
            [1, 101, 201, 302, 502]
        } else {
            [1, 100, 101, 301, 501]
        };
        assert_eq!(movie.times(), times, "codec {codec}");

        // The jump can also be at the end.
        let recorder = self::recorder(functions, &path, 32, 32);
        recorder.update(&Bgra::grey(32, 32, 20));
        recorder.update(&Bgra::grey(32, 32, 60));
        recorder.set_time(jump);
        drop(recorder);
        assert_levels(&Movie::open(&path).levels(10, 10), &[20, 60]);
    }
}

#[test]
fn key_frames_are_regular() {
    let functions = tested();
    let directory = TempDir::new("key-frames");
    let path = directory.join("a.webm");
    let recorder = recorder(functions, &path, 32, 32);
    recorder.set(functions.set_frame_rate, 2);
    for i in 0..=65u8 {
        recorder.set_time(1000 + u64::from(i) * 500);
        recorder.update(&Bgra::grey(32, 32, 100 + i % 2));
    }
    drop(recorder);
    let movie = Movie::open(&path);
    assert_eq!(movie.frames.len(), 66);
    assert_eq!(movie.key_times(), [1, 15_500, 30_500]);
}

#[test]
#[cfg_attr(not(feature = "av1"), ignore = "needs AV1")]
fn codec_can_change() {
    let functions = tested();
    let set_codec = tested_new().set_codec;
    let directory = TempDir::new("codec");
    let path = directory.join("a.webm");
    let buffer = Buffer::new(functions);
    let recorder = recorder(functions, &path, 322, 181);
    // SAFETY: The recorder is valid, and only this thread uses it.
    let set_codec = |codec| unsafe { set_codec(recorder.ptr, codec) };
    let record = |next| {
        let frames: Vec<_> = (0..8).map(|i| Bgra::desktop(322, 181, i)).collect();
        for (time, frame) in (1000..).step_by(100).zip(&frames) {
            recorder.set_time(time);
            recorder.update(frame);
            // Too late for this recording.
            assert!(set_codec(next));
        }
        recorder.set_time(1800);
        recorder.uninit();
    };

    let [vp8, vp9, av1] = [1, 2, 2].map(|next| {
        record(next);
        Movie::open(&path)
    });
    assert_eq!([&*vp8.codec, &*vp9.codec, &*av1.codec], ["V_VP8", "V_VP9", "V_AV1"]);
    for movie in [&vp9, &av1] {
        assert_eq!(movie.times(), vp8.times());
        assert_eq!(movie.key_times(), [1]);
        assert_eq!((movie.size, movie.duration), (vp8.size, vp8.duration));
        for (a, b) in movie.decode().iter().zip(vp8.decode()) {
            let differences = a.differences(&b);
            assert!(
                differences.iter().all(|&difference| difference < 8.0),
                "{differences:?}"
            );
        }
    }

    // The stream itself has the colors, for the players that ignore those of the container.
    let mut decoder = xmf_vp9::Decoder::new(xmf_vp9::DecoderConfig::default());
    decoder.decode(&vp9.frames[0].data).unwrap();
    let frame = decoder.next_frame().unwrap();
    assert_eq!(frame.color_space(), xmf_vp9::ColorSpace::Bt709);
    assert_eq!(frame.color_range(), xmf_vp9::ColorRange::Full);
    let mut decoder = xmf_av1::Decoder::new(xmf_av1::DecoderConfig::default());
    decoder.decode(&av1.frames[0].data).unwrap();
    let frame = decoder.next_frame().unwrap();
    assert_eq!(
        (frame.matrix_coefficients(), frame.color_range()),
        (1, xmf_av1::ColorRange::Full)
    );

    // The codecs that are not available change nothing.
    for codec in [4, 5, u32::MAX] {
        assert!(!set_codec(codec), "{codec}");
    }
    recorder.set(functions.set_bip_buffer, buffer.ptr);
    for (movie, next) in [(&av1, 1), (&vp9, 1)] {
        record(next);
        let live = Movie::parse(&buffer.read_all());
        assert_eq!(live.codec, movie.codec);
        assert_eq!((&live.frames, live.duration), (&movie.frames, None));
    }

    recorder.set(functions.set_bip_buffer, ptr::null_mut());
    assert!(set_codec(0));
    recorder.update(&Bgra::grey(322, 181, 0));
    recorder.uninit();
    assert_eq!(Movie::open(&path).codec, "V_VP8");
}

/// The value of `XMF_RECORDER_CODEC_H264`.
const H264: u32 = 3;

fn h264_recorder(path: &Path, width: u32, height: u32) -> Recorder {
    let recorder = recorder(tested(), path, width, height);
    // SAFETY: The recorder is valid, and only this thread uses it.
    assert!(unsafe { (tested_new().set_codec)(recorder.ptr, H264) });
    recorder
}

#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn h264_is_in_mp4_files() {
    let directory = TempDir::new("h264");
    let path = directory.join("a.mp4");
    let recorder = h264_recorder(&path, 322, 181);
    let frames: Vec<_> = (0..8).map(|i| Bgra::desktop(322, 181, i)).collect();
    let record = || {
        for (time, frame) in (1000..).step_by(100).zip(&frames) {
            recorder.set_time(time);
            recorder.update(frame);
        }
        recorder.set_time(1800);
        recorder.uninit();
    };
    record();
    let recording = xmf_mp4::Recording::parse(fs::File::open(&path).unwrap()).unwrap();
    let now = SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs();
    let age = i64::try_from(now).unwrap() - 978_307_200 - recording.date_utc_ns().unwrap() / 1_000_000_000;
    assert!((0..600).contains(&age), "{age}");
    let file = Movie::open(&path);
    assert_eq!((&*file.codec, file.size), ("H264", (322, 182))); // The last row is there twice.
    assert_eq!(file.times(), [1, 101, 201, 301, 401, 501, 601, 701]);
    assert_eq!(file.duration, Some(800.0));
    for (picture, frame) in file.decode().iter().zip(&frames) {
        let expected = &frame.data[4 * (10 * 322 + 10)..][..3];
        let luma = 0.0722 * f64::from(expected[0]) + 0.7152 * f64::from(expected[1]) + 0.2126 * f64::from(expected[2]);
        assert!((f64::from(picture.color(10, 10)[0]) - luma).abs() < 12.0);
    }

    // The stream itself has the colors, for the players that ignore those of the container.
    let mut decoder = xmf_h264::Decoder::new(xmf_h264::DecoderConfig::default());
    decoder.decode(&file.frames[0].data).unwrap();
    let color = decoder.next_frame().unwrap().color();
    assert!(color.full_range && color.matrix == 1);

    let buffer = Buffer::new(tested());
    recorder.set(recorder.functions.set_bip_buffer, buffer.ptr);
    record();
    let mut live = Movie::parse(&buffer.read_all());
    assert_eq!(live.size, file.size);
    assert_eq!(live.frames[0], file.frames[0]);
    live.remove_second();
    assert_eq!(live.times(), file.times());
}

/// A server must see that the recording works, even if the screen never changes.
#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn the_first_h264_picture_is_sent_at_once() {
    let directory = TempDir::new("first");
    let recorder = h264_recorder(&directory.join("a.mp4"), 32, 32);
    let buffer = Buffer::new(tested());
    recorder.set(recorder.functions.set_bip_buffer, buffer.ptr);
    recorder.update(&Bgra::grey(32, 32, 20));
    let mut stream = buffer.read_all();
    assert_levels(&Movie::parse(&stream).levels(9, 9), &[20]);

    // A new picture waits for 200 ms at most, if the application calls when it must.
    recorder.set_time(5000);
    recorder.update(&Bgra::grey(32, 32, 60));
    recorder.set_time(5200);
    recorder.flush();
    stream.extend(buffer.read_all());
    let movie = Movie::parse(&stream);
    assert_eq!(movie.times(), [1, 2, 4001]);
    assert_levels(&movie.levels(9, 9), &[20, 20, 60]);
}

/// Pictures that come after a long still one are not shown too early.
#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn h264_pictures_have_the_times_of_the_clock() {
    let directory = TempDir::new("h264-times");
    let path = directory.join("a.mp4");
    let recorder = h264_recorder(&path, 32, 32);
    recorder.update(&Bgra::grey(32, 32, 20));
    recorder.set_time(1100);
    recorder.uninit();
    let movie = Movie::open(&path);
    assert_eq!((movie.times(), movie.duration), (vec![1], Some(100.0)));

    recorder.set_time(2000);
    for (time, level) in [(2000, 20), (9000, 60), (9050, 100), (9300, 140)] {
        recorder.set_time(time);
        recorder.update(&Bgra::grey(32, 32, level));
    }
    recorder.set_time(9400);
    recorder.uninit();
    let movie = Movie::open(&path);
    // The third one comes too soon after the second one, so it is shown later.
    assert_eq!(
        (movie.times(), movie.duration),
        (vec![1, 7001, 7101, 7301], Some(7400.0))
    );
    assert_levels(&movie.levels(9, 9), &[20, 60, 100, 140]);
}

/// Players of MP4 only support frames of a few hours.
#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn h264_pictures_can_stay_for_days() {
    const HOUR: u64 = 3_600_000;
    let directory = TempDir::new("days");
    let path = directory.join("a.mp4");
    for (hours, count) in [(6, 2), (14, 3), (24, 5), (41 * 24, 197)] {
        let recorder = h264_recorder(&path, 32, 32);
        recorder.update(&Bgra::grey(32, 32, 20));
        recorder.set_time(1100);
        recorder.update(&Bgra::grey(32, 32, 60));
        recorder.set_time(1100 + hours * HOUR);
        recorder.update(&Bgra::grey(32, 32, 100));
        recorder.set_time(1200 + hours * HOUR);
        drop(recorder);
        let movie = Movie::open(&path);
        let (first, others) = movie.levels(9, 9).split_first().map(|(a, b)| (*a, b.to_vec())).unwrap();
        let (last, still) = others.split_last().unwrap();
        assert_levels(&[first, *last], &[20, 100]);
        assert_eq!(still.len(), count, "{hours} hours");
        assert_levels(still, &vec![60; count]);
        let end = i64::try_from(101 + hours * HOUR).unwrap();
        assert_eq!((movie.times()[1], *movie.times().last().unwrap()), (101, end));
    }
}

/// The times no longer have 32 bits of milliseconds after 49 days.
#[test]
#[cfg_attr(not(all(feature = "av1", feature = "h264")), ignore = "needs AV1 and H.264")]
fn recordings_can_last_for_months() {
    /// Below the 5 hours after which H.264 repeats a picture.
    const STEP: u64 = 2 * 3_600_000;
    const PER_DAY: u64 = 12;
    const COUNT: u64 = 60 * PER_DAY;
    const NS_PER_MS: u64 = 1_000_000;
    let directory = TempDir::new("months");
    let level = |index: u64| 40 + u8::try_from(index * 37 % 160).unwrap();
    // In WebM, the first picture lasts for 100 ms, and all the others start when the one before was encoded.
    let shown_at = |codec, time_ms: u64| match codec {
        H264 => level(time_ms / STEP),
        _ => level(((time_ms - 100) / STEP).max(1)),
    };

    for codec in [0, 1, 2, H264] {
        let path = directory.join(if codec == H264 { "a.mp4" } else { "a.webm" });
        let recorder = recorder(tested(), &path, 32, 32);
        // SAFETY: The recorder is valid, and only this thread uses it.
        assert!(unsafe { (tested_new().set_codec)(recorder.ptr, codec) });
        recorder.set(tested_new().set_key_frame_interval, 24 * 3_600_000);
        let record = |mut on_picture: Box<dyn FnMut(u64) + '_>| {
            for index in 0..=COUNT {
                recorder.set_time(1000 + index * STEP);
                recorder.update(&Bgra::grey(32, 32, level(index)));
                on_picture(index);
            }
            recorder.uninit();
        };
        record(Box::new(|_| {}));

        let movie = Movie::open(&path);
        let end = i64::try_from(COUNT * STEP + if codec == H264 { 1 } else { 100 }).unwrap();
        assert_eq!(movie.frames.len() as u64, COUNT + 1, "codec {codec}");
        assert_eq!(movie.times().last(), Some(&end), "codec {codec}");
        assert!(movie
            .key_times()
            .windows(2)
            .all(|pair| pair[1] - pair[0] <= 24 * 3_600_000));

        // SAFETY: The path is a null-terminated string, and the other pointers are writable.
        let preview = unsafe { XmfPreview_Open(c_path(&path).as_ptr(), ptr::null_mut()) };
        for time in [
            STEP / 2,
            30 * PER_DAY * STEP + 5000,
            50 * PER_DAY * STEP - 5000,
            COUNT * STEP - STEP / 2,
        ] {
            // SAFETY: A structure of numbers and pointers can be null.
            let mut picture: XmfPreviewPicture = unsafe { mem::zeroed() };
            picture.struct_size = u32::try_from(size_of::<XmfPreviewPicture>()).unwrap();
            // SAFETY: The preview is valid, and so is the structure.
            let result = unsafe { XmfPreview_GetPicture(preview, time * NS_PER_MS, 1, 0, 0, &mut picture) };
            assert_eq!(result, 0);
            // SAFETY: The picture has at least one pixel until the next call.
            assert_levels(&[unsafe { *picture.data }], &[shown_at(codec, time)]);
        }
        // SAFETY: Nothing uses it any more.
        unsafe { XmfPreview_Close(preview) };
        if codec == H264 {
            continue;
        }

        // Cutting after 55 days.
        let cut = directory.join("b.webm");
        let start = 55 * PER_DAY * STEP + 1000;
        let mut real_start = 0;
        // SAFETY: The paths are null-terminated strings, and the time is writable.
        let result = unsafe {
            let (input, output) = (c_path(&path), c_path(&cut));
            XmfWebM_CutFile(input.as_ptr(), output.as_ptr(), start * NS_PER_MS, 0, &mut real_start)
        };
        assert_eq!(result, 0);
        assert!((start - 25 * 3_600_000..=start).contains(&(real_start / NS_PER_MS)));
        let part = Movie::open(&cut);
        assert_eq!(
            part.levels(9, 9)[..],
            movie.levels(9, 9)[movie.frames.len() - part.frames.len()..]
        );

        // A viewer who comes after 55 days.
        let buffer = Buffer::new(tested());
        recorder.set(recorder.functions.set_bip_buffer, buffer.ptr);
        recorder.set_time(1000);
        let stream = XmfLiveStream_New(0);
        let mut late = Vec::new();
        record(Box::new(|index| {
            let piece = buffer.read_all();
            // SAFETY: The stream is valid, and the piece is readable.
            assert_eq!(unsafe { XmfLiveStream_Write(stream, piece.as_ptr(), piece.len()) }, 0);
            if index == 55 * PER_DAY {
                let (mut data, mut size, mut time) = (ptr::null(), 0, 0);
                // SAFETY: The stream is valid, and the pointers are writable.
                let result = unsafe { XmfLiveStream_GetStart(stream, &mut data, &mut size, &mut time) };
                assert_eq!(result, 1);
                assert!((54 * PER_DAY * STEP..=55 * PER_DAY * STEP).contains(&(time / NS_PER_MS)));
                // SAFETY: The data has this size until the next write.
                late.extend_from_slice(unsafe { slice::from_raw_parts(data, size) });
            } else if !late.is_empty() {
                late.extend(piece);
            }
        }));
        late.extend(buffer.read_all());
        // SAFETY: Nothing uses it any more.
        unsafe { XmfLiveStream_Free(stream) };
        let late = Movie::parse(&late);
        let first = movie.frames.len() - late.frames.len();
        assert_eq!(late.times(), movie.times()[first..], "codec {codec}");
        assert_levels(&late.levels(9, 9), &movie.levels(9, 9)[first..]);
    }
}

#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn h264_recordings_have_an_even_size() {
    let directory = TempDir::new("even");
    let path = directory.join("a.mp4");
    let recorder = h264_recorder(&path, 65, 47);
    // The picture has 66 columns, but the recording only has 65. The third frame is too large.
    for (time, width, level) in [(1000, 65, 40), (1100, 65, 90), (1200, 66, 200), (1300, 65, 140)] {
        recorder.set_time(time);
        recorder.set_size(width, 47);
        recorder.update(&Bgra::grey(width, 47, level));
    }
    recorder.set_time(1400);
    drop(recorder);
    let movie = Movie::open(&path);
    assert_eq!(movie.size, (66, 48));
    for (x, y) in [(8, 8), (65, 8), (8, 47), (65, 47)] {
        assert_levels(&movie.levels(x, y), &[40, 90, 140]);
    }
}

#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn h264_files_can_be_read_during_the_recording() {
    let directory = TempDir::new("during");
    let path = directory.join("a.mp4");
    let recorder = h264_recorder(&path, 32, 32);
    for (time, level) in [(1000, 20), (1100, 60), (1200, 100)] {
        recorder.set_time(time);
        recorder.update(&Bgra::grey(32, 32, level));
    }
    recorder.set_time(1300);
    recorder.flush();
    assert_levels(&Movie::open(&path).levels(9, 9), &[20, 60, 100]);
    // Nothing is lost after this.
    recorder.flush();
    recorder.set_time(1400);
    recorder.update(&Bgra::grey(32, 32, 140));
    recorder.set_time(4400); // Long enough to be written without another frame.
    recorder.update(&Bgra::grey(32, 32, 180));
    assert_levels(&Movie::open(&path).levels(9, 9), &[20, 60, 100, 140]);
    drop(recorder);
    let movie = Movie::open(&path);
    assert_levels(&movie.levels(9, 9), &[20, 60, 100, 140, 180]);
}

#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn interrupted_h264_recordings_can_be_repaired() {
    let directory = TempDir::new("repair");
    let path = directory.join("a.mp4");
    let copy_path = directory.join("copy.mp4");
    let remux = || {
        let c_path = |path: &Path| CString::new(path.to_str().unwrap()).unwrap();
        let (input, output) = (c_path(&path), c_path(&copy_path));
        // SAFETY: Both are null-terminated strings.
        unsafe { XmfMp4_Remux(input.as_ptr(), output.as_ptr()) }
    };
    let recorder = h264_recorder(&path, 34, 34);
    let buffer = Buffer::new(tested());
    recorder.set(recorder.functions.set_bip_buffer, buffer.ptr);
    recorder.set_time(1000);
    for (time, level) in [(1000, 20), (1100, 60), (1200, 100), (1300, 140)] {
        recorder.set_time(time);
        recorder.update(&Bgra::grey(34, 34, level));
    }
    recorder.set_time(1400);
    drop(recorder);
    let stream = buffer.read_all();
    let expected = Movie::parse(&stream);

    // A whole stream, and one whose last frame is not complete.
    // The first picture is there twice.
    for (len, count) in [(stream.len(), 5), (stream.len() - 1, 4)] {
        fs::write(&path, &stream[..len]).unwrap();
        assert_eq!(remux(), 0);
        let copy = Movie::open(&copy_path);
        assert_eq!(copy.size, expected.size);
        assert_levels(&copy.levels(33, 33), &[20, 20, 60, 100, 140][..count]);
        // The index comes before the frames.
        let file = fs::read(&copy_path).unwrap();
        let position = |name: &[u8]| file.windows(4).position(|window| window == name).unwrap();
        assert!(position(b"moov") < position(b"mdat"));
    }

    let copy = fs::read(&copy_path).unwrap();
    for invalid in [&b"not a recording"[..], &[], &stream[..stream.len() / 20]] {
        fs::write(&path, invalid).unwrap();
        assert_eq!(remux(), -1002);
        assert!(fs::read(&copy_path).unwrap() == copy, "the output changed");
    }
    fs::remove_file(&path).unwrap();
    assert_eq!(remux(), -1001);
}

#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn h264_needs_a_large_enough_size() {
    let directory = TempDir::new("small");
    let path = directory.join("a.mp4");
    let recorder = h264_recorder(&path, 32, 32);
    assert!(recorder.init());
    recorder.uninit();
    // The smallest size is 16x16, and an odd one is rounded up.
    recorder.set_size(14, 16);
    assert!(!recorder.init());
}

/// Records with a time between key frames, and returns the times of the key frames in the file.
fn key_times_with_interval(
    codec: u32,
    interval: u32,
    frame_rate: u32,
    times: impl IntoIterator<Item = u64>,
) -> Vec<i64> {
    let functions = tested();
    let directory = TempDir::new(&format!("interval-{codec}-{interval}"));
    let path = directory.join("a.webm");
    let recorder = recorder(functions, &path, 32, 32);
    recorder.set(functions.set_frame_rate, frame_rate);
    recorder.set(tested_new().set_key_frame_interval, interval);
    // SAFETY: The recorder is valid, and only this thread uses it.
    assert!(unsafe { (tested_new().set_codec)(recorder.ptr, codec) });
    for (time, level) in times.into_iter().zip([100, 101].into_iter().cycle()) {
        recorder.set_time(1000 + time);
        recorder.update(&Bgra::grey(32, 32, level));
    }
    drop(recorder);
    Movie::open(&path).key_times()
}

#[test]
#[cfg_attr(not(all(feature = "av1", feature = "h264")), ignore = "needs AV1 and H.264")]
fn key_frames_can_depend_on_the_time() {
    let regular = |step: u64| (0..10_000 / step).map(move |i| i * step);
    // In MP4, the pictures have the times of the clock.
    let times = |interval, frame_rate, times: &mut dyn Iterator<Item = u64>| {
        key_times_with_interval(H264, interval, frame_rate, times)
    };
    assert_eq!(times(2000, 10, &mut regular(100)), [1, 2001, 4001, 6001, 8001]);
    assert_eq!(times(2000, 10, &mut regular(300)), [1, 1801, 3601, 5401, 7201, 9001]);
    assert_eq!(times(9000, 30, &mut regular(40)), [1, 9001]);
    let late = [0, 500, 1000, 8000, 8500, 9000];
    assert_eq!(times(2000, 10, &mut late.into_iter()), [1, 1001, 8001]);
    assert_eq!(times(1, 10, &mut [0, 100, 200].into_iter()), [1, 101, 201]);
    assert_eq!(times(u32::MAX, 10, &mut regular(300)), [1]);

    for codec in [0, 1, 2] {
        assert_eq!(
            key_times_with_interval(codec, 2000, 10, regular(100)),
            [1, 2000, 4000, 6000, 8000, 10_000]
        );
        // With other frames, they come earlier rather than later.
        assert_eq!(
            key_times_with_interval(codec, 2000, 10, regular(300)),
            [1, 1900, 3700, 5500, 7300, 9100]
        );
        // The limit of 128 frames of the VP8 encoder does not apply.
        assert_eq!(key_times_with_interval(codec, 9000, 30, regular(40)), [1, 8993]);
        // A frame that stays for a long time is a key frame, and so is the next one.
        assert_eq!(key_times_with_interval(codec, 2000, 10, late), [1, 1100, 8100]);
        assert_eq!(key_times_with_interval(codec, 1, 10, [0, 100, 200]), [1, 100, 300]);
        assert_eq!(key_times_with_interval(codec, u32::MAX, 10, regular(300)), [1]);
    }
}

/// Records for 80 seconds with long still parts, and a new size after the first one. The application calls every 50 ms.
fn record_still_parts(codec: u32, max_interval: u32, key_interval: u32, has_events: bool) -> Movie {
    let (functions, new) = (tested(), tested_new());
    let directory = TempDir::new(&format!("still-{codec}-{max_interval}-{key_interval}-{has_events}"));
    let path = directory.join("a.webm");
    let recorder = recorder(functions, &path, 64, 64);
    recorder.set(functions.set_frame_rate, 10);
    recorder.set(new.set_key_frame_interval, key_interval);
    recorder.set(new.set_max_frame_interval, max_interval);
    recorder.set(new.set_events_enabled, has_events);
    assert!(recorder.choose(new.set_codec, codec) && recorder.choose(new.set_resize_mode, 1));
    let mut size = 64;
    for time in (0..80_000).step_by(50) {
        recorder.set_time(1000 + time);
        if time == 9500 {
            size = 48;
            recorder.set_size(size, size);
        }
        let is_still = (2000..9500).contains(&time) || (28_000..60_000).contains(&time);
        if time % 400 == 0 && !is_still || time == 9500 {
            recorder.update(&Bgra::grey(size, size, u8::try_from(time / 400 % 200).unwrap()));
        } else {
            recorder.flush();
        }
    }
    drop(recorder);
    Movie::open(&path)
}

#[test]
#[cfg_attr(not(all(feature = "av1", feature = "h264")), ignore = "needs AV1 and H.264")]
fn still_pictures_can_be_repeated() {
    let max_gap = |movie: &Movie| movie.frames.windows(2).map(|pair| pair[1].time - pair[0].time).max();
    for (codec, has_events) in [(0, false), (1, false), (2, false), (3, false), (0, true)] {
        // By default, the picture stays for as long as the screen.
        assert!(max_gap(&record_still_parts(codec, 0, 5000, has_events)) >= Some(7000));

        for (max_interval, key_interval) in [(1000, 5000), (1000, 0), (3000, 1000), (10_000, 0), (u32::MAX, 60_000)] {
            let movie = record_still_parts(codec, max_interval, key_interval, has_events);
            let case = format!("{codec} {has_events} {max_interval} {key_interval}");
            let limit = i64::from(max_interval.min(10_000));
            assert!(max_gap(&movie) <= Some(limit + 50), "{case} {:?}", max_gap(&movie));
            let end = movie.frames.last().unwrap().time;
            assert!((79_000..=80_100).contains(&end), "{case} {end}");
            if codec == 3 {
                continue;
            }
            // Each cluster ends just before the next key frame, and none starts without one.
            for pair in movie.frames.windows(2).filter(|pair| pair[1].is_key) {
                assert_eq!(pair[1].time - pair[0].time, 1, "{case} at {}", pair[1].time);
                assert!(!pair[0].is_key, "{case}");
            }
            let keys = movie.key_times();
            assert!(
                keys.windows(2).all(|pair| pair[1] - pair[0] < 30_000),
                "{case} {keys:?}"
            );
        }
    }
}

#[test]
fn timeout_follows_the_longest_time_of_a_picture() {
    for has_events in [false, true] {
        let functions = tested();
        let directory = TempDir::new(&format!("still-timeout-{has_events}"));
        let recorder = recorder(functions, &directory.join("a.webm"), 32, 32);
        recorder.set(functions.set_minimum_frame_rate, 1);
        recorder.set(tested_new().set_max_frame_interval, 700);
        recorder.set(tested_new().set_events_enabled, has_events);
        recorder.set_time(1000);
        recorder.update(&Bgra::grey(32, 32, 0));
        assert_eq!(recorder.timeout(), 700);
        recorder.set_time(1300);
        recorder.flush();
        assert_eq!(recorder.timeout(), 400);
        recorder.set_time(1700);
        assert_eq!(recorder.timeout(), 0);
        recorder.flush();
        assert_eq!(recorder.timeout(), 700);
        // A clock that jumps gives one picture, not one for each interval.
        recorder.set_time(100_000_000);
        recorder.flush();
        assert_eq!(recorder.timeout(), 700);
    }
}

#[test]
fn frame_size_can_change_during_a_recording() {
    let functions = tested();
    let directory = TempDir::new("size");
    let path = directory.join("a.webm");
    let recorder = recorder(functions, &path, 65, 47);
    recorder.update(&Bgra::grey(65, 47, 40));

    recorder.set_time(1100);
    recorder.set_size(32, 16);
    recorder.update(&Bgra::grey(32, 16, 200)); // Only the top left corner.

    // A larger one cannot be recorded, but is a reason to encode the previous one.
    if env::var_os("XMF_LIBRARY").map_or(true, |path| Some(path) != env::var_os("XMF_REFERENCE_LIBRARY")) {
        recorder.set_time(1200);
        recorder.set_size(66, 47);
        recorder.update(&Bgra::grey(66, 47, 120));
    }
    recorder.set_time(1300);
    recorder.flush();
    recorder.uninit();
    let movie = Movie::open(&path);
    assert_eq!(movie.size, (65, 47));
    assert_eq!(movie.times(), [1, 100]);
    assert_levels(&movie.levels(8, 8), &[40, 200]);
    assert_levels(&movie.levels(60, 40), &[40, 40]);

    // The next recording has the last size, and replaces the file.
    recorder.set_size(20, 10);
    recorder.update(&Bgra::grey(20, 10, 90));
    drop(recorder);
    let movie = Movie::open(&path);
    assert_eq!((movie.size, movie.times()), ((20, 10), vec![1]));
}

#[test]
#[cfg_attr(not(all(feature = "av1", feature = "h264")), ignore = "needs AV1 and H.264")]
fn recordings_can_follow_the_size_of_the_frames() {
    const FOLLOW: u32 = 1;
    let functions = tested();
    let directory = TempDir::new("follow");
    let buffer = Buffer::new(functions);
    for codec in [0, 1, 2, 3] {
        let path = directory.join(&format!("{codec}.webm"));
        let recorder = recorder(functions, &path, 64, 48);
        // SAFETY: The recorder is valid, and only this thread uses it.
        assert!(unsafe { (tested_new().set_codec)(recorder.ptr, codec) });
        // SAFETY: Same reason.
        let set_mode = |mode| unsafe { (tested_new().set_resize_mode)(recorder.ptr, mode) };
        let record = || {
            assert!(set_mode(FOLLOW));
            assert!(recorder.init());
            assert!(set_mode(0)); // Too late for this recording.
            let update = |time, width, height, level| {
                recorder.set_time(time);
                recorder.set_size(width, height);
                recorder.update(&Bgra::grey(width, height, level));
            };
            update(1000, 401, 301, 100);
            update(1100, 401, 301, 60);
            update(1200, 160, 120, 200);
            update(1300, 160, 120, 180);
            // These frames replace the last one, since they come too soon. The second one has the same even size as before.
            update(1310, 100, 100, 10);
            update(1320, 159, 119, 90);
            update(1400, 642, 481, 140);
            recorder.set_time(1500);
            recorder.uninit();
        };
        record();
        let movie = Movie::open(&path);
        assert_eq!(movie.size, (402, 302)); // The one of the first frame.
        if codec == H264 {
            // This one has the times of the clock, and the other pictures are new scenes for it.
            assert_eq!(movie.times(), [1, 101, 201, 301, 401]);
            assert!([1, 201, 401].iter().all(|time| movie.key_times().contains(time)));
        } else {
            assert_eq!(movie.times(), [1, 100, 300, 400, 500]);
            assert_eq!(movie.key_times(), [1, 300, 500]);
        }
        // In MP4, the picture of 1300 was there at 1310, and the one of 1320 is too late.
        let fourth = if codec == H264 { 180 } else { 90 };
        let pictures = movie.decode_any_size();
        let sizes: Vec<_> = pictures.iter().map(Picture::size).collect();
        assert_eq!(sizes, [(402, 302), (402, 302), (160, 120), (160, 120), (642, 482)]);
        for (picture, level) in pictures.iter().zip([100, 60, 200, fourth, 140]) {
            // The last column and row are complete, even if the frame does not have them.
            let luma = &picture.0[0];
            let (right, bottom) = (luma[0].len() - 1, luma.len() - 1);
            let corners = [luma[0][right], luma[bottom][0], luma[bottom][right]];
            let is_close = |corner: &u8| corner.abs_diff(level) <= 6;
            assert!(corners.iter().all(is_close), "{corners:?} instead of {level}");
        }

        recorder.set(functions.set_bip_buffer, buffer.ptr);
        record();
        let mut live = Movie::parse(&buffer.read_all());
        if codec == H264 {
            live.remove_second();
            assert_eq!((live.size, live.times()), (movie.size, movie.times()));
        } else {
            assert_eq!((live.size, live.frames), (movie.size, movie.frames));
        }

        // Modes that do not exist change nothing: the size stays the same again.
        recorder.set(functions.set_bip_buffer, ptr::null_mut());
        assert!(!set_mode(2) && !set_mode(u32::MAX));
        recorder.set_size(65, 47);
        recorder.update(&Bgra::grey(65, 47, 40));
        recorder.set_time(1600);
        recorder.set_size(32, 16);
        recorder.update(&Bgra::grey(32, 16, 200));
        drop(recorder);
        let movie = Movie::open(&path);
        let (size, corner) = if codec == H264 {
            ((66, 48), (65, 47))
        } else {
            ((65, 47), (64, 46))
        };
        assert_eq!((movie.size, movie.key_times()), (size, vec![1]));
        assert_levels(&movie.levels(60, 40), &[40, 40]);
        assert_levels(&movie.levels(corner.0, corner.1), &[40, 40]);
    }
}

#[test]
#[cfg_attr(not(all(feature = "av1", feature = "h264")), ignore = "needs AV1 and H.264")]
fn vp9_can_keep_the_color_of_each_pixel() {
    const RED: [u8; 3] = [0, 0, 255];
    const BLUE: [u8; 3] = [255, 0, 0];

    /// Columns of one pixel, red and blue. The colors of 4:2:0 cannot have them.
    fn columns(width: u32, height: u32) -> Bgra {
        let mut frame = Bgra::plain(width, height, RED);
        for pixel in frame.data.chunks_exact_mut(8) {
            pixel[4..7].copy_from_slice(&BLUE);
        }
        frame
    }

    let functions = tested();
    let new = tested_new();
    let directory = TempDir::new("chroma");
    let path = directory.join("a.webm");
    let start = |codec, chroma| {
        let recorder = recorder(functions, &path, 64, 48);
        assert!(recorder.choose(new.set_chroma_format, chroma) && recorder.choose(new.set_codec, codec));
        let is_started = recorder.call(functions.init);
        (recorder, is_started)
    };
    // The other codecs do not record in 4:2:0 without a word.
    for codec in [0, 2, 3] {
        assert!(start(codec, 0).1);
        assert!(!start(codec, 1).1, "{codec}");
    }

    let mut differences = Vec::new();
    for chroma in [0, 1] {
        let (recorder, is_started) = start(1, chroma);
        assert!(is_started);
        for format in [2, u32::MAX] {
            assert!(!recorder.choose(new.set_chroma_format, format));
        }
        // A recording in progress keeps its format.
        assert!(recorder.choose(new.set_chroma_format, 1 - chroma));
        for time in [1000, 1100, 1200] {
            recorder.set_time(time);
            recorder.update(&columns(64, 48));
        }
        recorder.set_time(1300);
        drop(recorder);
        let picture = Movie::open(&path).decode().pop().unwrap();
        let (red, blue) = (picture.color(30, 20), picture.color(31, 20));
        differences.push(red[2].abs_diff(blue[2]));
    }
    assert!(differences[0] < 10 && differences[1] > 100, "{differences:?}");

    // An odd size gets a copy of the last column and row in all the planes, and a new size keeps the format.
    let recorder = recorder(functions, &path, 65, 47);
    for function in [new.set_chroma_format, new.set_codec, new.set_resize_mode] {
        assert!(recorder.choose(function, 1));
    }
    recorder.update(&Bgra::plain(65, 47, RED));
    recorder.set_time(1100);
    recorder.set_size(33, 31);
    recorder.update(&Bgra::plain(33, 31, BLUE));
    recorder.set_time(1200);
    drop(recorder);
    let pictures = Movie::open(&path).decode_any_size();
    for (picture, (width, height)) in pictures.iter().zip([(66u8, 48u8), (34, 32)]) {
        assert_eq!(picture.size(), (width.into(), height.into()));
        assert_eq!(picture.0[1].len(), picture.0[0].len());
        assert_levels(
            &picture.color(usize::from(width) - 1, usize::from(height) - 1),
            &picture.color(9, 9),
        );
    }
    assert_eq!(pictures.len(), 2);
}

#[test]
#[cfg_attr(not(all(feature = "av1", feature = "h264")), ignore = "needs AV1 and H.264")]
fn sizes_that_cannot_be_encoded_do_not_stop_a_recording() {
    let functions = tested();
    let directory = TempDir::new("unsupported");
    for codec in [0, 1, 2, 3] {
        let path = directory.join(&format!("{codec}.webm"));
        let recorder = recorder(functions, &path, 32, 32);
        // SAFETY: The recorder is valid, and only this thread uses it.
        assert!(unsafe { (tested_new().set_codec)(recorder.ptr, codec) });
        // SAFETY: Same reason.
        assert!(unsafe { (tested_new().set_resize_mode)(recorder.ptr, 1) });
        recorder.update(&Bgra::grey(32, 32, 50));
        for (time, width, height) in [(1100, 70_000, 2), (1200, 0, 0), (1300, 0, 32)] {
            recorder.set_time(time);
            recorder.set_size(width, height);
            recorder.update(&Bgra::grey(width, height, 200));
        }
        // A frame that cannot be read does not change the size.
        recorder.set_time(1400);
        recorder.set_size(48, 48);
        recorder.update(&Bgra::grey(48, 48, 120));
        recorder.set_time(1500);
        recorder.set_size(64, 64);
        recorder.update_raw(Bgra::grey(64, 64, 200).data.as_ptr(), 10);
        recorder.set_time(1600);
        drop(recorder);
        let pictures = Movie::open(&path).decode_any_size();
        let sizes: Vec<_> = pictures.iter().map(Picture::size).collect();
        assert_eq!(sizes, [(32, 32), (48, 48)]);
        assert_levels(&[pictures[0].color(9, 9)[0], pictures[1].color(9, 9)[0]], &[50, 120]);
    }
}

#[test]
fn frames_that_cannot_be_read_are_not_recorded() {
    let functions = tested();
    let directory = TempDir::new("invalid");
    let path = directory.join("a.webm");
    let recorder = recorder(functions, &path, 32, 32);
    let frame = Bgra::grey(32, 32, 70);
    recorder.update_raw(ptr::null(), 128); // Starts the recording.
    assert!(path.exists());
    recorder.update_raw(frame.data.as_ptr(), 127);
    assert_eq!(recorder.timeout(), 200);
    recorder.update(&frame);
    recorder.set_time(1010);
    recorder.update(&Bgra::grey(32, 32, 170));
    recorder.set_time(1020);
    recorder.update_raw(ptr::null(), 128); // Does the same as a timeout.
    recorder.set_time(1500);
    drop(recorder);
    let movie = Movie::open(&path);
    assert_eq!(movie.times(), [1, 100]);
    assert_levels(&movie.levels(10, 10), &[70, 170]);
}

#[test]
fn rows_can_be_apart() {
    let functions = tested();
    let directory = TempDir::new("step");
    let path = directory.join("a.webm");
    let recorder = recorder(functions, &path, 16, 16);
    // Rows of 20 pixels, of which 16 belong to the frame.
    let mut wide = Bgra::grey(20, 16, 255);
    for row in wide.data.chunks_exact_mut(80) {
        row[..64].fill(60);
    }
    recorder.update_raw(wide.data.as_ptr(), 80);
    drop(recorder);
    let picture = Movie::open(&path).decode().remove(0);
    assert_levels(&picture.0[0].concat(), &[60; 256]);
}

#[test]
fn colors_are_kept() {
    let functions = tested();
    let directory = TempDir::new("colors");
    let path = directory.join("a.webm");
    let recorder = recorder(functions, &path, 64, 32);
    // The left half is blue, and the right half red.
    let mut frame = Bgra::plain(64, 32, [200, 80, 20]);
    for row in frame.data.chunks_exact_mut(256) {
        row[128..].copy_from_slice(&[20, 80, 200, 255].repeat(32));
    }
    recorder.update(&frame);
    drop(recorder);
    let picture = Movie::open(&path).decode().remove(0);
    // Full range BT.709.
    assert_levels(&picture.color(8, 16), &[76, 195, 93]);
    assert_levels(&picture.color(56, 16), &[101, 84, 191]);
}

#[test]
fn quality_changes_the_size() {
    let functions = tested();
    let directory = TempDir::new("quality");
    let path = directory.join("a.webm");
    let [low, high] = [1, 10].map(|quality| {
        let recorder = recorder(functions, &path, 640, 360);
        recorder.set(functions.set_frame_rate, 30);
        recorder.set(functions.set_video_quality, quality);
        for i in 0..15 {
            recorder.set_time(1000 + u64::from(i) * 40);
            recorder.update(&Bgra::desktop(640, 360, i));
        }
        drop(recorder);
        fs::metadata(&path).unwrap().len()
    });
    assert!(high > low + low / 2, "{high} bytes instead of {low}");
}

#[test]
fn files_without_frames_are_deleted() {
    let functions = tested();
    let directory = TempDir::new("empty");
    let path = directory.join("a.webm");
    let recorder = recorder(functions, &path, 32, 32);
    assert!(recorder.init());
    assert_eq!(fs::metadata(&path).unwrap().len(), 0);
    recorder.uninit();
    assert!(!path.exists());

    // The previous recording stays if another one cannot start.
    fs::write(&path, b"previous").unwrap();
    for (width, height) in [(0, 32), (32, 0), (16_384, 16), (16, 16_384), (u32::MAX, u32::MAX)] {
        recorder.set_size(width, height);
        assert!(!recorder.init(), "{width}x{height}");
        assert_eq!(fs::read(&path).unwrap(), b"previous", "{width}x{height}");
    }

    recorder.set_size(32, 32);
    recorder.set_file(Path::new(""));
    assert!(!recorder.init());
    recorder.set_file(&directory.join("missing/a.webm"));
    assert!(!recorder.init());
    recorder.update(&Bgra::grey(32, 32, 0));
    assert_eq!(recorder.timeout(), 0);
    assert!(!Recorder::new(functions).init());

    recorder.set_file(&path);
    assert!(recorder.init());
}

/// Other programs can follow a recording, but not change it.
#[cfg(windows)]
#[test]
fn cues_can_be_at_the_start() {
    let functions = tested();
    let directory = TempDir::new("cues");
    let path = directory.join("a.webm");
    let buffer = Buffer::new(functions);
    let recorder = recorder(functions, &path, 32, 32);
    let record = |has_cues_first, count: u64, step: u64| {
        recorder.set(tested_new().set_cues_first, has_cues_first);
        for (i, level) in (0..count).zip([100, 101].into_iter().cycle()) {
            recorder.set_time(1000 + i * step);
            recorder.update(&Bgra::grey(32, 32, level));
            recorder.set(tested_new().set_cues_first, !has_cues_first); // Too late for this recording.
        }
        recorder.uninit();
    };
    let record_file = |has_cues_first, count, step| {
        record(has_cues_first, count, step);
        (Movie::open(&path), fs::metadata(&path).unwrap().len())
    };

    // By default, the cues also have the clusters without a key frame, which exist after 30 seconds.
    let (default, default_len) = record_file(false, 50, 1000);
    assert_eq!((default.key_times(), default.frames_before_cues), (vec![1], 50));
    assert_eq!(default.cue_times.len(), 2);
    let (movie, len) = record_file(true, 50, 1000);
    assert_eq!((&movie.frames, movie.duration), (&default.frames, default.duration));
    assert_eq!((movie.frames_before_cues, &*movie.cue_times), (0, &[1][..]));
    assert!((32_700..32_800).contains(&(len - default_len)), "{len} {default_len}");

    // Without enough room, some key frames are missing, but always the same number between two cues.
    recorder.set(tested_new().set_key_frame_interval, 1);
    let (movie, _) = record_file(true, 4000, 1000);
    let key_times = movie.key_times();
    assert_eq!((key_times.len(), movie.frames_before_cues), (4000, 0));
    let expected: Vec<_> = key_times.iter().copied().step_by(4).collect();
    assert_eq!(movie.cue_times, expected);

    // A live output does not change.
    recorder.set(functions.set_bip_buffer, buffer.ptr);
    record(false, 5, 100);
    let default = buffer.read_all();
    record(true, 5, 100);
    let live = buffer.read_all();
    assert_eq!(Movie::parse(&live).frames_before_cues, 5);
    // VP8 can change its speed with the load of the computer, so the sizes can differ by some bytes.
    assert!(
        live.len().abs_diff(default.len()) < 100,
        "{} {}",
        live.len(),
        default.len()
    );
}

#[test]
fn files_can_be_read_during_the_recording() {
    let functions = tested();
    let directory = TempDir::new("share");
    let path = directory.join("a.webm");
    let recorder = recorder(functions, &path, 320, 200);
    for i in 0..20 {
        recorder.set_time(1000 + u64::from(i) * 100);
        recorder.update(&Bgra::desktop(320, 200, i));
    }
    assert!(!fs::read(&path).unwrap().is_empty());
    // Other systems let programs change the file meanwhile.
    if cfg!(windows) {
        assert!(fs::OpenOptions::new().write(true).open(&path).is_err());
        assert!(fs::remove_file(&path).is_err());
    }
    drop(recorder);
    assert_eq!(Movie::open(&path).frames.len(), 20);
}

/// Records 30 pictures of 100 ms, and returns the error after each of them.
#[cfg(any(windows, target_os = "linux"))]
fn record_with_errors(recorder: &Recorder, start: u32) -> Vec<u32> {
    let get_error = tested_new().get_error;
    (start..start + 30)
        .map(|i| {
            recorder.set_time(1000 + u64::from(i) * 100);
            recorder.update(&Bgra::desktop(320, 200, i));
            recorder.call(get_error)
        })
        .collect()
}

#[cfg(target_os = "linux")]
#[test]
#[cfg_attr(not(all(feature = "av1", feature = "h264")), ignore = "needs AV1 and H.264")]
fn full_disks_are_reported() {
    const DISK_FULL: u32 = 1;
    let new = tested_new();
    let directory = TempDir::new("full");
    for codec in 0..4 {
        for has_events in [false, true] {
            let recorder = recorder(tested(), Path::new("/dev/full"), 320, 200);
            assert!(recorder.choose(new.set_codec, codec));
            recorder.set(new.set_events_enabled, has_events);
            recorder.set(new.set_max_frame_interval, 500);
            assert!(recorder.init());
            assert_eq!(recorder.call(new.get_error), 0);
            let errors = record_with_errors(&recorder, 0);
            assert_eq!(*errors.last().unwrap(), DISK_FULL, "codec {codec}: {errors:?}");
            assert!(errors.windows(2).all(|pair| pair[0] <= pair[1]), "the error stays");

            // The application must not have to call a function again and again.
            recorder.set_time(60_000);
            recorder.flush();
            assert_eq!(recorder.timeout(), 200);
            // SAFETY: The recorder is valid, and the texts are null-terminated strings.
            assert!(!unsafe { (new.add_event)(recorder.ptr, c"window".as_ptr(), c"a".as_ptr(), 60_000) });

            recorder.uninit();
            assert_eq!(recorder.call(new.get_error), DISK_FULL);

            // The next recording has its own errors.
            let path = directory.join("next");
            recorder.set_file(&path);
            assert!(recorder.init());
            assert_eq!(recorder.call(new.get_error), 0);
            assert_eq!(record_with_errors(&recorder, 600), [0; 30]);
            recorder.uninit();
            assert_eq!(recorder.call(new.get_error), 0);
            assert!(Movie::open(&path).frames.len() >= 30);
        }
    }
}

/// The end of a short recording is only written when it is over.
#[cfg(target_os = "linux")]
#[test]
#[cfg_attr(not(all(feature = "av1", feature = "h264")), ignore = "needs AV1 and H.264")]
fn errors_at_the_end_are_reported() {
    let new = tested_new();
    for codec in 0..4 {
        let recorder = recorder(tested(), Path::new("/dev/full"), 32, 32);
        assert!(recorder.choose(new.set_codec, codec));
        recorder.update(&Bgra::grey(32, 32, 100));
        recorder.uninit();
        assert_eq!(recorder.call(new.get_error), 1, "codec {codec}");
    }
}

#[cfg(windows)]
#[allow(clippy::incompatible_msrv)] // `File::lock` is only for this test.
#[test]
#[cfg_attr(not(all(feature = "av1", feature = "h264")), ignore = "needs AV1 and H.264")]
fn write_errors_are_reported() {
    const WRITE: u32 = 2;
    let new = tested_new();
    let directory = TempDir::new("locked");
    for codec in 0..4 {
        let path = directory.join(&format!("{codec}"));
        let recorder = recorder(tested(), &path, 320, 200);
        assert!(recorder.choose(new.set_codec, codec));
        assert_eq!(record_with_errors(&recorder, 0), [0; 30]);

        // Windows then refuses the writes of the recorder.
        let lock = fs::File::open(&path).unwrap();
        lock.lock().unwrap();
        let errors = record_with_errors(&recorder, 30);
        assert_eq!(*errors.last().unwrap(), WRITE, "codec {codec}: {errors:?}");

        // The recording stays over, even if the file can be written again.
        drop(lock);
        let size = fs::metadata(&path).unwrap().len();
        assert_eq!(record_with_errors(&recorder, 60), [WRITE; 30]);
        assert_eq!(fs::metadata(&path).unwrap().len(), size);
        recorder.uninit();
        assert_eq!(recorder.call(new.get_error), WRITE);

        // What was recorded before can be read, after a repair.
        let copy_path = directory.join("copy");
        let (input, output) = (c_path(&path), c_path(&copy_path));
        if codec == 3 {
            // SAFETY: Both are null-terminated strings.
            assert_eq!(unsafe { XmfMp4_Remux(input.as_ptr(), output.as_ptr()) }, 0);
        } else {
            // SAFETY: Same reason, and there is no array for the problems.
            let result =
                unsafe { XmfWebM_RepairFile(input.as_ptr(), output.as_ptr(), ptr::null(), 0, ptr::null_mut(), 0) };
            assert!(result >= 0, "{result}");
        }
        let count = Movie::open(&copy_path).frames.len();
        assert!((15..60).contains(&count), "codec {codec}: {count} frames");
    }
}

#[test]
fn buffer_can_be_released_before_the_recorder() {
    let functions = tested();
    let directory = TempDir::new("buffer");
    let recorder = recorder(functions, &directory.join("a.webm"), 32, 32);
    let buffer = Buffer::new(functions);
    recorder.set(functions.set_bip_buffer, buffer.ptr);
    recorder.update(&Bgra::grey(32, 32, 0));
    assert_eq!(Movie::parse(&buffer.read_all()).times(), [1]);
    drop(buffer);
    recorder.set_time(1100);
    recorder.update(&Bgra::grey(32, 32, 9));
    recorder.uninit();
    assert!(!directory.join("a.webm").exists());

    // Without a buffer, the file is used again.
    recorder.set(functions.set_bip_buffer, ptr::null_mut());
    recorder.update(&Bgra::grey(32, 32, 0));
    drop(recorder);
    assert_eq!(Movie::open(&directory.join("a.webm")).times(), [1]);
}

#[test]
fn recordings_can_be_remuxed() {
    let functions = tested();
    let directory = TempDir::new("remux");
    let [path, live, copy] = ["\u{e9}.webm", "live.webm", "copy.webm"].map(|name| directory.join(name));
    let buffer = Buffer::new(functions);
    let recorder = recorder(functions, &path, 32, 32);
    for use_buffer in [false, true] {
        if use_buffer {
            recorder.set(functions.set_bip_buffer, buffer.ptr);
        }
        for i in 0..5 {
            recorder.set_time(1000 + i * 100);
            recorder.update(&Bgra::desktop(32, 32, 1));
        }
        recorder.uninit();
    }
    fs::write(&live, buffer.read_all()).unwrap();
    for input in [&path, &live] {
        assert_eq!(remux(functions, &c_path(input), &c_path(&copy)), 0);
        let movie = Movie::open(&copy);
        assert_eq!(movie.frames, Movie::open(input).frames);
        assert_eq!(movie.duration, Some(500.0));
    }

    assert_eq!(
        remux(functions, &c_path(&directory.join("missing")), &c_path(&copy)),
        -1001
    );
    fs::write(&path, b"not a recording").unwrap();
    assert_eq!(remux(functions, &c_path(&path), &c_path(&copy)), -1002);
}

#[test]
fn time_comes_from_the_system_by_default() {
    let functions = tested();
    let directory = TempDir::new("system-clock");
    let path = directory.join("a.webm");
    let recorder = Recorder::new(functions);
    recorder.set_size(32, 32);
    recorder.set_file(&path);
    let start = recorder.time();
    assert!(start > 0);
    #[cfg(windows)]
    {
        // SAFETY: There are no preconditions.
        let expected = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() };
        assert!(expected.abs_diff(start) < 1000);
    }

    recorder.update(&Bgra::grey(32, 32, 10));
    recorder.set_time(5); // Too late: the recording has started.
    thread::sleep(Duration::from_millis(100));
    let duration = recorder.time() - start;
    assert!((60..5000).contains(&duration), "{duration}");
    assert!(recorder.timeout() <= 140, "{}", recorder.timeout());
    recorder.update(&Bgra::grey(32, 32, 90));
    recorder.uninit();
    assert_eq!(Movie::open(&path).times(), [1, 41]);

    recorder.set_time(5);
    assert_eq!(recorder.time(), 5);
    recorder.update(&Bgra::grey(32, 32, 10));
    recorder.set_time(6);
    assert_eq!(recorder.time(), 6);
}

#[test]
fn null_pointers_are_ignored() {
    // SAFETY: Null is allowed.
    assert!(!unsafe { XmfRecorder_SetCodec(ptr::null_mut(), 0) });
    // SAFETY: Same reason.
    assert!(!unsafe { XmfRecorder_SetResizeMode(ptr::null_mut(), 0) });
    // SAFETY: Same reason.
    unsafe { XmfRecorder_SetKeyFrameInterval(ptr::null_mut(), 1) };
    // SAFETY: Same reason.
    unsafe { XmfRecorder_SetMaxFrameInterval(ptr::null_mut(), 1) };
    // SAFETY: Same reason.
    unsafe { XmfRecorder_SetCuesFirst(ptr::null_mut(), true) };
    // SAFETY: Same reason.
    assert!(!unsafe { XmfRecorder_SetAudioFormat(ptr::null_mut(), 1, 48_000, 2) });
    // SAFETY: Same reason.
    unsafe { XmfRecorder_SetAudioBitRate(ptr::null_mut(), 1) };
    // SAFETY: Same reason.
    assert!(!unsafe { XmfRecorder_UpdateAudio(ptr::null_mut(), ptr::null(), 0, 0) });
    // SAFETY: Same reason.
    assert_eq!(unsafe { XmfRecorder_GetError(ptr::null_mut()) }, 0);

    let functions = Functions::LINKED;
    let recorder = Recorder {
        functions,
        ptr: ptr::null_mut(),
    };
    assert!(!recorder.init());
    recorder.uninit();
    recorder.flush();
    recorder.set_time(1);
    recorder.set_size(1, 1);
    recorder.update(&Bgra::grey(1, 1, 0));
    recorder.set(functions.set_bip_buffer, ptr::null_mut());
    recorder.set(functions.set_file_name, ptr::null());
    recorder.set(functions.set_video_quality, 1);
    assert_eq!((recorder.time(), recorder.timeout()), (0, 0));
    assert_eq!(recorder.call(functions.get_frame_rate), 0);

    let directory = TempDir::new("null");
    let recorder = self::recorder(functions, &directory.join("a.webm"), 16, 16);
    recorder.set(functions.set_file_name, ptr::null());
    assert!(recorder.init());
}

#[cfg(windows)]
#[test]
fn file_names_can_be_in_the_ansi_code_page() {
    // SAFETY: There are no preconditions.
    if unsafe { windows_sys::Win32::Globalization::GetACP() } != 1252 {
        return;
    }
    let functions = tested();
    let directory = TempDir::new("ansi");
    let Some(folder) = directory.0.to_str().filter(|folder| folder.is_ascii()) else {
        return;
    };
    let recorder = recorder(functions, Path::new(""), 16, 16);
    let name = |end: &[u8]| CString::new([folder.as_bytes(), b"/caf\xE9", end].concat()).unwrap();
    recorder.set(functions.set_file_name, name(b".webm").as_ptr());
    recorder.update(&Bgra::grey(16, 16, 0));
    drop(recorder);
    assert_eq!(Movie::open(&directory.join("caf\u{e9}.webm")).times(), [1]);

    assert_eq!(remux(functions, &name(b".webm"), &name(b"-copy.webm")), 0);
    assert_eq!(Movie::open(&directory.join("caf\u{e9}-copy.webm")).times(), [1]);
}

/// Small generator of numbers, to make scenarios.
struct Random(u32);

impl Random {
    fn pick(&mut self, range: RangeInclusive<u32>) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        range.start() + self.0 % (range.end() - range.start() + 1)
    }
}

/// Records random frames at random times. Returns what the application sees, and the recording.
fn play_scenario(functions: Functions, seed: u32, directory: &TempDir) -> (Vec<u64>, Movie) {
    let mut random = Random(seed);
    let (width, height) = (random.pick(1..=300), random.pick(1..=200));
    let path = directory.join("a.webm");
    // Release the buffer last, for any library.
    let buffer = Buffer::new(functions);
    let recorder = recorder(functions, &path, width, height);
    recorder.set(functions.set_frame_rate, random.pick(1..=30));
    recorder.set(functions.set_minimum_frame_rate, random.pick(1..=30));
    recorder.set(functions.set_video_quality, random.pick(1..=10));
    let use_buffer = random.pick(0..=1) == 1;
    if use_buffer {
        recorder.set(functions.set_bip_buffer, buffer.ptr);
    }

    let mut time = u64::from(random.pick(0..=2_000_000_000));
    let mut results = Vec::new();
    for step in 0..random.pick(1..=80) {
        time = match random.pick(0..=30) {
            0 => time + u64::from(random.pick(1000..=60_000)),
            1 => time.saturating_sub(u64::from(random.pick(0..=2000))),
            2 => time,
            _ => time + u64::from(random.pick(1..=120)),
        };
        recorder.set_time(time);
        results.push(recorder.timeout().into());
        match random.pick(0..=9) {
            0..=6 => recorder.update(&Bgra::desktop(width, height, step)),
            7 | 8 => recorder.flush(),
            _ => recorder.update_raw(ptr::null(), 0),
        }
        results.extend([recorder.timeout().into(), recorder.time()]);
    }
    recorder.update(&Bgra::desktop(width, height, 99));
    recorder.uninit();
    results.push(recorder.timeout().into());
    drop(recorder);

    let movie = if use_buffer {
        Movie::parse(&buffer.read_all())
    } else {
        Movie::open(&path)
    };
    (results, movie)
}

/// Compares the packets, byte for byte.
///
/// The VP8 encoder chooses its speed from the time that frames take. With the same speeds, both libraries give the same
/// packets. For a few seeds, this time is close to a limit between two speeds: a library then has several outputs, even the
/// reference. So a seed runs again until both libraries have given a same output, which took up to 33 attempts. All the rest
/// must be the same at each attempt.
#[test]
#[ignore = "needs XMF_REFERENCE_LIBRARY, the path of an XMF library with the C recorder, and --release"]
fn recordings_are_like_those_of_the_reference() {
    const ATTEMPTS: usize = 1000;

    // The encoder is about 25 times slower without optimizations, and chooses other speeds than the reference.
    assert!(
        !cfg!(debug_assertions) || env::var_os("XMF_LIBRARY").is_some(),
        "this test needs --release"
    );
    let (functions, reference) = (tested(), reference());
    let directory = TempDir::new("reference");
    for seed in 1..=150 {
        let mut outputs: [Vec<Movie>; 2] = [Vec::new(), Vec::new()];
        let has_same_packets = (0..ATTEMPTS).any(|_| {
            let (actual_results, actual) = play_scenario(functions, seed, &directory);
            let (expected_results, expected) = play_scenario(reference, seed, &directory);
            assert_eq!(actual_results, expected_results, "seed {seed}");
            assert_eq!(actual.codec, expected.codec, "seed {seed}");
            assert_eq!(actual.size, expected.size, "seed {seed}");
            assert_eq!(actual.duration, expected.duration, "seed {seed}");
            assert_eq!(actual.times(), expected.times(), "seed {seed}");
            assert_eq!(actual.key_times(), expected.key_times(), "seed {seed}");
            for (outputs, movie) in outputs.iter_mut().zip([actual, expected]) {
                if !outputs.iter().any(|output| output.frames == movie.frames) {
                    outputs.push(movie);
                }
            }
            let [actual, expected] = &outputs;
            actual.iter().any(|a| expected.iter().any(|b| a.frames == b.frames))
        });
        assert!(has_same_packets, "seed {seed}: the packets are never the same");
    }
}

#[test]
#[ignore = "needs XMF_REFERENCE_LIBRARY, the path of an XMF library with the C recorder"]
fn bitrates_are_those_of_the_reference() {
    let (functions, reference) = (tested(), reference());
    let mut random = Random(1);
    for _ in 0..100_000 {
        let max_size = [100, 5000, u32::MAX - 1][random.pick(0..=2) as usize];
        let size = (random.pick(0..=max_size), random.pick(0..=max_size));
        let (rate, quality) = (random.pick(0..=40), random.pick(0..=15));
        // SAFETY: There are no preconditions.
        let actual = unsafe { (functions.calculate_bit_rate)(size.0, size.1, rate, quality) };
        // SAFETY: There are no preconditions.
        let expected = unsafe { (reference.calculate_bit_rate)(size.0, size.1, rate, quality) };
        assert_eq!(actual, expected, "{size:?} {rate} {quality}");
    }
}
