use core::ffi::{c_char, c_int};
use core::{ptr, slice};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use xmf_stream::BufferWriter;
use xmf_webm::{
    remux_file, CodecId, Colour, Dimensions, Frame, MuxError, Muxer, RemuxError, SegmentHeader, Track, TrackNumber,
};

use crate::{guard, path, XmfBipBuffer};

/// Repairs recordings. It has no state, so the only instance is shared.
pub struct XmfWebMMuxer(());

static MUXER: XmfWebMMuxer = XmfWebMMuxer(());

/// Returns an instance to give to [`XmfWebMMuxer_Remux`].
#[no_mangle]
pub extern "C" fn XmfWebMMuxer_New() -> *mut XmfWebMMuxer {
    ptr::addr_of!(MUXER).cast_mut()
}

/// Does nothing, as the instance is shared.
#[no_mangle]
pub extern "C" fn XmfWebMMuxer_Free(_muxer: *mut XmfWebMMuxer) {}

/// Copies a recording, which may not have been finished, to a new file that players can seek.
///
/// Returns 0, or -1001 if a file cannot be opened, -1002 if the input is invalid, or -1003 if writing fails.
///
/// # Safety
///
/// The paths must be null or null-terminated strings.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMMuxer_Remux(
    _muxer: *mut XmfWebMMuxer,
    input_path: *const c_char,
    output_path: *const c_char,
) -> c_int {
    const OPEN_ERROR: c_int = -1001;
    const PARSE_ERROR: c_int = -1002;
    const MUX_ERROR: c_int = -1003;
    const OTHER_ERROR: c_int = 1;

    guard(OTHER_ERROR, || {
        // SAFETY: Same contract.
        let input = unsafe { path::from_c(input_path) };
        // SAFETY: Same contract.
        let output = unsafe { path::from_c(output_path) };
        let (Some(input), Some(output)) = (input, output) else {
            return OPEN_ERROR;
        };

        match remux_file(input, output) {
            Ok(()) => 0,
            Err(RemuxError::Open(_)) => OPEN_ERROR,
            Err(RemuxError::Parse(_)) => PARSE_ERROR,
            Err(RemuxError::Mux(_)) => MUX_ERROR,
            Err(_) => OTHER_ERROR,
        }
    })
}

/// Writes a recording to a file or to a buffer. Only for `XmfWebM.c`, not exported.
pub struct XmfWebMWriter {
    output: Output,
    track: TrackNumber,
}

enum Output {
    File(Muxer<BufWriter<File>>, PathBuf),
    Buffer(Muxer<BufferWriter>),
}

impl XmfWebMWriter {
    /// Size of the writes to the file, the same as with the C runtime. Other programs can read the file meanwhile.
    const FILE_BLOCK: usize = 4096;

    fn new(size: Dimensions, sink: Sink<'_>) -> Result<Self, MuxError> {
        let mut header = SegmentHeader::new("xmf");
        header.date_utc_ns = date_utc_ns();
        let mut track = Track::video(CodecId::Vp8, size);
        if let Some(video) = track.video_settings_mut() {
            video.colour = Some(Colour::full_range_bt709());
        }
        let track = header.add_track(track)?;

        let output = match sink {
            Sink::File(path) => {
                let file = BufWriter::with_capacity(Self::FILE_BLOCK, create(&path)?);
                Output::File(Muxer::new_seekable(file, header)?, path)
            }
            Sink::Buffer(buffer) => {
                Output::Buffer(Muxer::new_live(BufferWriter::new(buffer.buffer().clone()), header)?)
            }
        };
        Ok(Self { output, track })
    }

    fn write(&mut self, data: &[u8], timestamp_ns: u64, is_keyframe: bool) -> Result<(), MuxError> {
        let frame = Frame {
            track: self.track,
            timestamp_ns,
            is_keyframe,
            discard_padding_ns: None,
            data,
        };
        match &mut self.output {
            Output::File(muxer, _) => muxer.write_frame(frame),
            Output::Buffer(muxer) => muxer.write_frame(frame),
        }
    }

    fn finish(self) -> Result<(), MuxError> {
        match self.output {
            Output::File(muxer, _) => {
                muxer.finalize()?.into_inner().map_err(io::IntoInnerError::into_error)?;
            }
            Output::Buffer(muxer) => {
                muxer.finalize()?;
            }
        }
        Ok(())
    }

    fn discard(self) -> io::Result<()> {
        match self.output {
            Output::File(muxer, path) => {
                // Windows cannot delete an open file.
                drop(muxer);
                fs::remove_file(path)
            }
            Output::Buffer(_) => Ok(()),
        }
    }
}

enum Sink<'a> {
    File(PathBuf),
    Buffer(&'a XmfBipBuffer),
}

/// Creates a file that other programs can read, but not change, while it is open.
fn create(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(windows)]
    {
        const FILE_SHARE_READ: u32 = 1;
        std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, FILE_SHARE_READ);
    }
    options.open(path)
}

/// Returns the date, in nanoseconds since the start of 2001.
fn date_utc_ns() -> Option<i64> {
    const START_OF_2001: i64 = 978_307_200;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    let seconds = i64::try_from(now.as_secs()).ok()?;
    (seconds - START_OF_2001).checked_mul(1_000_000_000)
}

/// Creates a writer for a VP8 recording, to `buffer` if it is not null, and otherwise to the file `filename`.
///
/// Returns null if the file cannot be created.
///
/// # Safety
///
/// `filename` must be null or a null-terminated string, and `buffer` must be null or a valid buffer. The buffer can be
/// released before the writer.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMWriter_New(
    width: u32,
    height: u32,
    filename: *const c_char,
    buffer: *const XmfBipBuffer,
) -> *mut XmfWebMWriter {
    guard(ptr::null_mut(), || {
        // SAFETY: Same contract.
        let sink = if let Some(buffer) = unsafe { buffer.as_ref() } {
            Sink::Buffer(buffer)
        } else {
            // SAFETY: Same contract.
            let Some(path) = (unsafe { path::from_c(filename) }) else {
                return ptr::null_mut();
            };
            Sink::File(path)
        };
        XmfWebMWriter::new(Dimensions::new(width, height), sink)
            .map_or(ptr::null_mut(), |writer| Box::into_raw(Box::new(writer)))
    })
}

/// Writes a frame. After an error in the output, all the next frames fail too.
///
/// # Safety
///
/// `writer` must be null or a valid writer that no other thread uses meanwhile, and `data` must be null or readable for
/// `size` bytes.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMWriter_WriteFrame(
    writer: *mut XmfWebMWriter,
    data: *const u8,
    size: usize,
    timestamp_ns: u64,
    is_keyframe: bool,
) -> bool {
    guard(false, || {
        // SAFETY: Same contract.
        let Some(writer) = (unsafe { writer.as_mut() }) else {
            return false;
        };
        if data.is_null() || isize::try_from(size).is_err() {
            return false;
        }
        // SAFETY: `data` is not null, and the caller guarantees the rest.
        let data = unsafe { slice::from_raw_parts(data, size) };
        writer.write(data, timestamp_ns, is_keyframe).is_ok()
    })
}

/// Releases a writer, after finishing the recording, or deleting its file if `discard` is true.
///
/// Returns false if the recording is not complete.
///
/// # Safety
///
/// `writer` must be null or a valid writer that no other thread uses meanwhile, and must not be used again.
#[no_mangle]
pub unsafe extern "C" fn XmfWebMWriter_Close(writer: *mut XmfWebMWriter, discard: bool) -> bool {
    guard(false, || {
        if writer.is_null() {
            return false;
        }
        // SAFETY: `XmfWebMWriter_New` made this pointer, and the caller gives up its ownership.
        let writer = unsafe { Box::from_raw(writer) };
        if discard {
            writer.discard().is_ok()
        } else {
            writer.finish().is_ok()
        }
    })
}
