use core::ffi::c_int;
use core::fmt;
use std::ffi::CString;
use std::path::Path;

use xmf_sys::{
    XmfMp4_Remux, XmfWebMMuxer, XmfWebMMuxer_Free, XmfWebMMuxer_New, XmfWebMMuxer_RemuxEx, XMF_MUXER_FILE_OPEN_ERROR,
    XMF_MUXER_MUXER_ERROR, XMF_MUXER_PARSER_ERROR, XMF_WEBM_REMUX_CUES_FIRST, XMF_WEBM_REMUX_KEEP_ALL,
    XMF_WEBM_REMUX_KEEP_MATROSKA,
};

#[derive(Debug, Clone)]
pub enum MuxerError {
    BadArgument { name: &'static str },
    FileOpen,
    Parser,
    Muxer,
    Unexpected,
}

impl std::error::Error for MuxerError {}

impl fmt::Display for MuxerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MuxerError::BadArgument { name } => write!(f, "bad argument: {name}"),
            MuxerError::FileOpen => write!(f, "failed to open a file"),
            MuxerError::Parser => write!(f, "parser failed"),
            MuxerError::Muxer => write!(f, "muxer failed"),
            MuxerError::Unexpected => write!(f, "an unexpected error happened"),
        }
    }
}

/// Performs a remux operation on the WebM file found at `input_path` and writes the result into a new file at `output_path`
pub fn webm_remux(input_path: impl AsRef<Path>, output_path: impl AsRef<Path>) -> Result<(), MuxerError> {
    webm_remux_with(input_path, output_path, WebmRemuxOptions::default())
}

/// Options of [`webm_remux_with`]. By default, the result is the same as with [`webm_remux`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WebmRemuxOptions {
    /// Puts the index of the key frames before the frames.
    ///
    /// Players can then seek as soon as they have the start of the file, for instance over HTTP.
    pub cues_first: bool,
    /// Copies all the video and audio tracks, and all their settings such as the display size and the language.
    ///
    /// Otherwise, the frames of all the tracks of a type go to the last one.
    pub keep_all: bool,
    /// Also copies what only Matroska files have, such as H.264 video, any subtitles and attached files.
    ///
    /// The copy of a Matroska file is then one too, so its name should end with `.mkv`. This changes nothing for a WebM file.
    pub keep_matroska: bool,
}

/// Does the same as [`webm_remux`], with options.
pub fn webm_remux_with(
    input_path: impl AsRef<Path>,
    output_path: impl AsRef<Path>,
    options: WebmRemuxOptions,
) -> Result<(), MuxerError> {
    let mut webm_muxer = WebMMuxer::new();
    webm_muxer.remux(input_path.as_ref(), output_path.as_ref(), options)
}

/// Copies the MP4 file at `input_path`, which may not have been finished, to a new file at `output_path`, with its index at
/// the start. Players can then seek as soon as they have the start of the file.
///
/// The copy of a file of another program has all its tracks, with any codec, and its chapters, tags and dates. Encrypted
/// files cannot be copied.
pub fn mp4_remux(input_path: impl AsRef<Path>, output_path: impl AsRef<Path>) -> Result<(), MuxerError> {
    let (input_path, output_path) = to_c_paths(input_path.as_ref(), output_path.as_ref())?;
    // SAFETY: input_path and output_path are valid C strings (null-terminated char arrays).
    check(unsafe { XmfMp4_Remux(input_path.as_ptr(), output_path.as_ptr()) })
}

fn to_c_paths(input_path: &Path, output_path: &Path) -> Result<(CString, CString), MuxerError> {
    let convert = |path: &Path, name| {
        path.to_str()
            .and_then(|s| CString::new(s).ok())
            .ok_or(MuxerError::BadArgument { name })
    };
    Ok((convert(input_path, "input_path")?, convert(output_path, "output_path")?))
}

fn check(ret: c_int) -> Result<(), MuxerError> {
    match ret {
        XMF_MUXER_FILE_OPEN_ERROR => Err(MuxerError::FileOpen),
        XMF_MUXER_PARSER_ERROR => Err(MuxerError::Parser),
        XMF_MUXER_MUXER_ERROR => Err(MuxerError::Muxer),
        0 => Ok(()),
        _ => Err(MuxerError::Unexpected),
    }
}

struct WebMMuxer {
    ptr: *mut XmfWebMMuxer,
}

impl WebMMuxer {
    fn new() -> Self {
        // SAFETY: FFI call with no outstanding precondition.
        let inner = unsafe { XmfWebMMuxer_New() };

        Self { ptr: inner }
    }

    fn remux(&mut self, input_path: &Path, output_path: &Path, options: WebmRemuxOptions) -> Result<(), MuxerError> {
        let (input_path, output_path) = to_c_paths(input_path, output_path)?;

        let mut flags = 0;
        if options.cues_first {
            flags |= XMF_WEBM_REMUX_CUES_FIRST;
        }
        if options.keep_all {
            flags |= XMF_WEBM_REMUX_KEEP_ALL;
        }
        if options.keep_matroska {
            flags |= XMF_WEBM_REMUX_KEEP_MATROSKA;
        }

        // SAFETY: input_path and output_path are valid C strings (null-terminated char arrays).
        check(unsafe { XmfWebMMuxer_RemuxEx(self.ptr, input_path.as_ptr(), output_path.as_ptr(), flags) })
    }
}

impl Drop for WebMMuxer {
    fn drop(&mut self) {
        // SAFETY: Data owned by this type, and we are not going to use it again after executing drop.
        unsafe { XmfWebMMuxer_Free(self.ptr) };
    }
}

impl Default for WebMMuxer {
    fn default() -> Self {
        Self::new()
    }
}
