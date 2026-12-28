//! Writes the encoded frames of a recording, as WebM.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use xmf_stream::{BipBuffer, BufferWriter};
use xmf_webm::{CodecId, Colour, Dimensions, Frame, MuxError, Muxer, SegmentHeader, Track, TrackNumber};

/// Size of the writes to the file, the same as with the C runtime. Other programs can read the file meanwhile.
const FILE_BLOCK: usize = 4096;

/// Where to write a recording.
#[derive(Debug, Clone)]
pub(crate) enum Destination {
    File(PathBuf),
    Buffer(BipBuffer),
}

/// Writes a VP8 recording to a file or to a buffer.
pub(crate) struct RecordingWriter {
    output: Output,
    track: TrackNumber,
}

enum Output {
    File(Muxer<BufWriter<File>>, PathBuf),
    Buffer(Muxer<BufferWriter>),
}

impl RecordingWriter {
    /// Creates the file, if any. Nothing is written before the first frame.
    pub(crate) fn new(size: Dimensions, destination: Destination) -> Result<Self, MuxError> {
        let mut header = SegmentHeader::new("xmf");
        header.date_utc_ns = date_utc_ns();
        let mut track = Track::video(CodecId::Vp8, size);
        if let Some(video) = track.video_settings_mut() {
            video.colour = Some(Colour::full_range_bt709());
        }
        let track = header.add_track(track)?;

        let output = match destination {
            Destination::File(path) => {
                let file = BufWriter::with_capacity(FILE_BLOCK, create(&path)?);
                Output::File(Muxer::new_seekable(file, header)?, path)
            }
            Destination::Buffer(buffer) => Output::Buffer(Muxer::new_live(BufferWriter::new(buffer), header)?),
        };
        Ok(Self { output, track })
    }

    /// Writes a frame. After an error in the output, all the next frames fail too.
    pub(crate) fn write(&mut self, data: &[u8], timestamp_ns: u64, is_keyframe: bool) -> Result<(), MuxError> {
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

    /// Completes the recording.
    pub(crate) fn finish(self) -> Result<(), MuxError> {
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

    /// Deletes the file, if any.
    pub(crate) fn discard(self) -> io::Result<()> {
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
