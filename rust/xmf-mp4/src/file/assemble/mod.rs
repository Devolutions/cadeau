//! Makes a movie from packets that do not come from an MP4 file.

mod builder;
mod dolby;
mod entry;
mod text;

pub use builder::{BuildError, MovieBuilder, NewPacket, NewTrack};
pub use entry::{FormatError, MediaSettings, TrackFormat, VideoSettings};
pub(super) use text::plain_text;
pub use text::{Cue, CueDecoder};
