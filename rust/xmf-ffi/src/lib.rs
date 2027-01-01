//! C interface of the pure Rust parts of XMF.
//!
//! CMake builds this crate as a static library and links it into `xmf`, where it replaces the C and C++ code that had
//! the same functions. The declarations are in the headers of `libxmf` and in `include/xpp/color.h`.
//!
//! The functions exported by the native library are listed in `libxmf/exports-rust.txt`.
//!
//! See `PORTING.md` for what differs from the C code.
//!
//! # Safety
//!
//! Every pointer must be null or valid for the documented use, as for any C function. A null pointer gives an error
//! rather than undefined behavior. Panics stop at this interface, and become errors.

mod audio_decoder;
mod buffer;
mod clip;
mod codec;
mod converter;
mod decode_error;
mod destination;
mod encryption;
#[cfg_attr(not(feature = "h264"), path = "h264_absent.rs")]
mod h264;
mod h264_types;
mod image;
mod live_stream;
mod media_error;
mod mp4_edit;
mod mp4_metadata;
mod mp4_reader;
mod mp4_remux;
#[cfg_attr(not(feature = "opus"), path = "opus_decoder_absent.rs")]
mod opus_decoder;
mod path;
mod preview;
mod recorder;
mod redactor;
mod signature;
mod time_source;
mod video_decoder;
mod vpx;
mod webm;
mod webm_changes;
mod webm_edit;
mod webm_extract;
mod webm_file;
mod webm_reader;
mod webm_repair;
mod webm_shorten;
mod webm_types;
mod webm_writer;

#[cfg(test)]
use {libloading as _, xmf_av1 as _, xmf_desktop as _, xmf_h264 as _, xmf_opus as _, xmf_vorbis as _}; // Used by the integration tests.

use std::panic::{catch_unwind, AssertUnwindSafe};

pub use audio_decoder::*;
pub use buffer::*;
pub use converter::*;
pub use encryption::XmfWebM_ChangeKey;
pub use h264::*;
pub use h264_types::*;
pub use image::*;
pub use live_stream::*;
pub use mp4_edit::*;
pub use mp4_metadata::*;
pub use mp4_reader::*;
pub use mp4_remux::*;
pub use opus_decoder::*;
pub use preview::*;
pub use recorder::*;
pub use redactor::*;
pub use signature::{XmfWebMSignatureInfo, XmfWebM_CheckSignature, XmfWebM_GetPublicKey};
pub use video_decoder::*;
pub use vpx::*;
pub use webm::*;
pub use webm_changes::*;
pub use webm_edit::*;
pub use webm_extract::*;
pub use webm_reader::*;
pub use webm_repair::*;
pub use webm_shorten::*;
pub use webm_types::*;
pub use webm_writer::*;
pub use xpp_ffi_ycbcr::*;

/// Runs the body of an exported function, and returns `error` if it panics.
fn guard<T>(error: T, body: impl FnOnce() -> T) -> T {
    // After a panic, the caller only sees an error. The shared states are protected by mutexes, or are not used again.
    catch_unwind(AssertUnwindSafe(body)).unwrap_or(error)
}
