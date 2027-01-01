//! Records a screen, with sound and events, as WebM or MP4.
//!
//! [`Recording`] receives the frames, the sound and the events with their times, encodes them, and puts them in order. This is the recorder
//! of `xmf.dll`, whose C interface is in `xmf-ffi`. It also works in a browser, so all that depends on the system comes from the caller: the
//! [`Clock`], the date, the [`Destination`], and the random number of a [`FileKey`].
//!
//! [`RecordingWriter`] only writes frames that are encoded. [`write_clip`] makes a short video of a recording.
//!
//! AV1, H.264 and Opus each have a feature, on by default.

#![forbid(unsafe_code)]

mod audio;
#[cfg(feature = "clip")]
mod clip;
mod codec;
mod events;
mod interleave;
mod keys;
mod mp4;
mod recording;
mod tags;
mod writer;

pub use audio::{AudioConfig, AudioFormat, SampleFormat};
#[cfg(feature = "clip")]
pub use clip::{write_clip, ClipError, ClipSettings};
pub use codec::Codec;
pub use events::Event;
pub use keys::{FileKey, Signer};
pub use recording::{Clock, Finished, Recording, RecordingConfig, ResizeMode};
pub use tags::Tags;
pub use writer::{Destination, EncodedFrame, RecordingError, RecordingWriter, WriteError, WriterConfig};
