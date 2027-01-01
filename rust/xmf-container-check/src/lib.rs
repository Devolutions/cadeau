//! Compares the readers and the writers of XMF with FFmpeg.
//!
//! [`Movie`] is what a file has. [`ffprobe::read`], [`webm::read`] and [`mp4::read`] make one, and [`compare`] tells how two of
//! them differ. See `README.md`.

#![forbid(unsafe_code)]

mod cases;
mod compare;
mod decode;
pub mod ffprobe;
mod long;
mod movie;
pub mod mp4;
mod protect;
#[cfg(feature = "recorder")]
mod record;
mod report;
mod run;
mod script;
mod seek;
pub mod webm;
mod write;

pub use compare::{compare, compare_cut, compare_encoded, compare_join, Difference};
pub use movie::{Attachment, Chapter, Data, Kind, Movie, Packet, Tags, Track};
#[cfg(feature = "recorder")]
pub use record::{record_all, record_long};
pub use report::{check_all, check_long, check_writers};
pub use run::{check_saved, save};
pub use write::check_saved_writers;

/// Why a file could not be read or written.
pub type Failure = Box<dyn std::error::Error + Send + Sync>;
