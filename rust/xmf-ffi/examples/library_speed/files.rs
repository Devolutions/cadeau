//! WebM files, and the packets of files.

// Each object is used with the functions of its library, until it is dropped.
#![allow(clippy::undocumented_unsafe_blocks)]
#![allow(clippy::multiple_unsafe_ops_per_block)]

use core::ffi::{c_char, c_int};
use core::{ptr, slice};
use std::ffi::CString;
use std::path::PathBuf;
use std::{env, fs};

use xmf_ffi::*;

use crate::codecs::struct_size;
use crate::library::Functions;
use crate::measure::{Case, Work};

/// A folder for the files.
pub(crate) struct TempDir(PathBuf);

impl TempDir {
    /// The folder of the process with this number.
    pub(crate) fn new(process: u32) -> Self {
        let folder = env::temp_dir().join(format!("library-speed-{process}"));
        fs::create_dir_all(&folder).expect("create a folder");
        Self(folder)
    }

    pub(crate) fn create(&self, name: &str) -> PathBuf {
        let folder = self.0.join(name);
        fs::create_dir_all(&folder).expect("create a folder");
        folder
    }

    pub(crate) fn remove(self) {
        fs::remove_dir_all(self.0).expect("remove the files");
    }

    pub(crate) fn path(&self, name: &str) -> CString {
        let path = self.0.join(name);
        CString::new(path.to_str().expect("a path in Unicode")).expect("a path without zeros")
    }
}

/// Where a recording goes.
pub(crate) struct Buffer {
    library: Functions,
    pub(crate) raw: *mut XmfBipBuffer,
    content: Vec<u8>,
    read: usize,
}

impl Buffer {
    pub(crate) fn new(library: &Functions) -> Option<Self> {
        Some(Self {
            library: *library,
            raw: unsafe { library.new_buffer?(1 << 20) },
            content: Vec::new(),
            read: 0,
        })
    }

    pub(crate) fn empty(&mut self) {
        let (used_size, read) = self
            .library
            .used_size
            .zip(self.library.read_buffer)
            .expect("functions of the buffer");
        loop {
            let used = unsafe { used_size(self.raw) };
            if used == 0 {
                return;
            }
            self.content.resize(used, 0);
            let count = unsafe { read(self.raw, self.content.as_mut_ptr(), used) };
            self.read += usize::try_from(count).expect("a buffer that can be read");
        }
    }

    /// The bytes that went through the buffer, until the last time that it was empty.
    pub(crate) fn written(&self) -> usize {
        self.read
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        if let Some(free) = self.library.free_buffer {
            unsafe { free(self.raw) };
        }
    }
}

pub(crate) struct Packet {
    pub(crate) data: Vec<u8>,
    /// In nanoseconds.
    pub(crate) time: u64,
}

const EMPTY_FRAME: XmfWebMFrame = XmfWebMFrame {
    struct_size: 0,
    track: 0,
    flags: 0,
    reserved: 0,
    time: 0,
    duration: 0,
    discard_padding: 0,
    data: ptr::null(),
    size: 0,
    alpha: ptr::null(),
    alpha_size: 0,
};

fn empty_frame() -> XmfWebMFrame {
    XmfWebMFrame {
        struct_size: struct_size::<XmfWebMFrame>(),
        ..EMPTY_FRAME
    }
}

/// Functions of a reader: open, next frame and close.
type Reader<T> = (
    unsafe extern "C" fn(*const c_char, *mut c_int) -> *mut T,
    unsafe extern "C" fn(*mut T, *mut XmfWebMFrame) -> c_int,
    unsafe extern "C" fn(*mut T),
);

fn packets<T>((open, next, close): Reader<T>, path: &CString, track: u32) -> Vec<Packet> {
    let mut packets = Vec::new();
    let mut frame = empty_frame();
    unsafe {
        let reader = open(path.as_ptr(), ptr::null_mut());
        assert!(!reader.is_null(), "open the recording");
        while next(reader, &mut frame) > 0 {
            if frame.track == track {
                packets.push(Packet {
                    data: slice::from_raw_parts(frame.data, frame.size).to_vec(),
                    time: frame.time,
                });
            }
        }
        close(reader);
    }
    assert!(!packets.is_empty(), "a recording without packets");
    packets
}

pub(crate) fn webm_packets(library: &Functions, path: &CString, track: u32) -> Option<Vec<Packet>> {
    let reader = (library.open_webm?, library.next_webm_frame?, library.close_webm?);
    Some(packets(reader, path, track))
}

pub(crate) fn mp4_packets(library: &Functions, path: &CString) -> Option<Vec<Packet>> {
    let reader = (library.open_mp4?, library.next_mp4_frame?, library.close_mp4?);
    Some(packets(reader, path, 1))
}

/// Small frames, so that the content of the frames counts less than the file.
const FRAME_SIZE: usize = 200;
const FRAMES_PER_STEP: usize = 500;
const STEPS: usize = 20;
/// Milliseconds between two frames.
const INTERVAL: usize = 40;

struct Write {
    library: Functions,
    raw: *mut XmfWebMWriter,
    buffer: Option<Buffer>,
}

impl Write {
    fn new(library: &Functions, file: Option<&CString>) -> Option<Self> {
        let raw = unsafe { library.new_writer?() };
        let mut writer = Self {
            library: *library,
            raw,
            buffer: None,
        };
        let info = XmfWebMTrackInfo {
            struct_size: struct_size::<XmfWebMTrackInfo>(),
            kind: 1,
            codec: 1,
            width: 1280,
            height: 720,
            display_width: 0,
            display_height: 0,
            color_primaries: 0,
            color_transfer: 0,
            color_matrix: 0,
            color_range: 0,
            channels: 0,
            sampling_frequency: 0.0,
            codec_delay: 0,
            seek_pre_roll: 0,
            default_duration: 0,
            codec_private: ptr::null(),
            codec_private_size: 0,
            codec_id: ptr::null(),
            name: ptr::null(),
            language: ptr::null(),
            encoding: 0,
            flags: 0,
        };
        unsafe {
            if let Some(file) = file {
                assert_eq!(library.set_writer_file?(raw, file.as_ptr()), 0);
            } else {
                let buffer = Buffer::new(library)?;
                assert_eq!(library.set_writer_buffer?(raw, buffer.raw), 0);
                writer.buffer = Some(buffer);
            }
            assert!(library.add_track?(raw, &info) >= 0, "add a track");
        }
        Some(writer)
    }

    fn finish(self) {
        let finish = self.library.finish_writer.expect("a function of the writer");
        assert_eq!(unsafe { finish(self.raw) }, 0);
    }
}

impl Work for Write {
    fn prepare(&mut self, _step: usize) {
        if let Some(buffer) = &mut self.buffer {
            buffer.empty();
        }
    }

    fn run(&mut self, step: usize) {
        let write = self.library.write_frame.expect("a function of the writer");
        let data = [7; FRAME_SIZE];
        for index in step * FRAMES_PER_STEP..(step + 1) * FRAMES_PER_STEP {
            let frame = XmfWebMFrame {
                track: 1,
                flags: u32::from(index % 100 == 0),
                time: (index * INTERVAL) as u64 * 1_000_000,
                data: data.as_ptr(),
                size: data.len(),
                ..empty_frame()
            };
            assert_eq!(unsafe { write(self.raw, &frame) }, 0);
        }
    }

    fn written(&self) -> usize {
        self.buffer.as_ref().map_or(0, Buffer::written)
    }
}

impl Drop for Write {
    fn drop(&mut self) {
        if let Some(free) = self.library.free_writer {
            unsafe { free(self.raw) };
        }
    }
}

struct Read {
    library: Functions,
    raw: *mut XmfWebMReader,
}

impl Work for Read {
    fn run(&mut self, _step: usize) {
        let next = self.library.next_webm_frame.expect("a function of the reader");
        let mut frame = empty_frame();
        for _ in 0..FRAMES_PER_STEP {
            assert_eq!(unsafe { next(self.raw, &mut frame) }, 1);
        }
    }
}

impl Drop for Read {
    fn drop(&mut self) {
        if let Some(close) = self.library.close_webm {
            unsafe { close(self.raw) };
        }
    }
}

struct Remux<'a> {
    library: Functions,
    raw: *mut XmfWebMMuxer,
    input: &'a CString,
    output: CString,
}

impl Work for Remux<'_> {
    fn run(&mut self, _step: usize) {
        let remux = self.library.remux.expect("a function of the muxer");
        assert_eq!(unsafe { remux(self.raw, self.input.as_ptr(), self.output.as_ptr()) }, 0);
    }
}

impl Drop for Remux<'_> {
    fn drop(&mut self) {
        if let Some(free) = self.library.free_muxer {
            unsafe { free(self.raw) };
        }
    }
}

/// The cases about WebM files. This also writes the file `input`.
pub(crate) fn cases<'a>(folder: &'a TempDir, input: &'a CString, limit: f64) -> Vec<Case<'a>> {
    let mut cases = vec![Case {
        name: "WebM writer".to_owned(),
        limit: Some(limit),
        steps: STEPS,
        is_repeatable: false,
        start: Box::new(|library| Some(Box::new(Write::new(library, None)?))),
    }];
    let mut file = Write::new(&Functions::LINKED, Some(input)).expect("functions of the writer");
    (0..STEPS).for_each(|step| file.run(step));
    file.finish();
    cases.push(Case {
        name: "WebM reader".to_owned(),
        limit: Some(limit),
        steps: STEPS,
        is_repeatable: false,
        start: Box::new(|library| {
            library.next_webm_frame?;
            let raw = unsafe { library.open_webm?(input.as_ptr(), ptr::null_mut()) };
            assert!(!raw.is_null(), "open the file");
            Some(Box::new(Read { library: *library, raw }))
        }),
    });
    cases.push(Case {
        name: "WebM copy of a file".to_owned(),
        limit: Some(limit),
        steps: 1,
        is_repeatable: false,
        start: Box::new(|library| {
            library.remux?;
            Some(Box::new(Remux {
                library: *library,
                raw: unsafe { library.new_muxer?() },
                input,
                output: folder.path("copy.webm"),
            }))
        }),
    });
    cases
}
