//! Compares the readers and the writers of XMF with FFmpeg.
//!
//! [`Movie`] is what a file has. [`ffprobe::read`], [`webm::read`] and [`mp4::read`] make one, and [`compare`] tells how two of
//! them differ. See `README.md`.

#![forbid(unsafe_code)]

mod cases;
mod compare;
pub mod ffprobe;
mod movie;
pub mod mp4;
mod report;
mod run;
pub mod webm;

pub use compare::{compare, compare_cut, compare_join, Difference};
pub use movie::{Attachment, Chapter, Data, Kind, Movie, Packet, Tags, Track};
pub use report::check_all;
pub use run::{check_saved, save};

/// Why a file could not be read or written.
pub type Failure = Box<dyn std::error::Error + Send + Sync>;
