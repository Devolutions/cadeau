//! Writes the encoded frames of a recording, as MP4.

use std::io::Write;

use xmf_mp4::{Codec, Colour, Frame, MovieHeader, MuxError, Muxer, VideoTrack};

use crate::writer::EncodedFrame;

/// After this time, a frame is written without waiting for the next one, in nanoseconds.
const MAX_DELAY_NS: u64 = 1_000_000_000;

/// Writes H.264 to an MP4 file, or to a stream of fragments.
///
/// The muxer keeps the last frames until it knows how long they last. The recorder knows it already.
pub(crate) struct Mp4Writer<W> {
    output: Output<W>,
    create: fn(W, MovieHeader) -> Result<Muxer<W>, MuxError>,
    /// Writes each frame at once.
    is_live: bool,
    /// End of the last frame.
    end_ns: u64,
}

enum Output<W> {
    /// No frame was written.
    Empty(W),
    Started(Box<Muxer<W>>),
    /// The first frame failed.
    Failed,
}

impl<W: Write> Mp4Writer<W> {
    pub(crate) fn new(output: W, create: fn(W, MovieHeader) -> Result<Muxer<W>, MuxError>, is_live: bool) -> Self {
        Self {
            output: Output::Empty(output),
            create,
            is_live,
            end_ns: 0,
        }
    }

    pub(crate) fn write(&mut self, frame: &EncodedFrame<'_>) -> Result<(), MuxError> {
        self.output = match core::mem::replace(&mut self.output, Output::Failed) {
            Output::Empty(output) => {
                // The size comes from the frame: an odd one loses its last column or row.
                let mut video = VideoTrack::new(Codec::H264);
                video.colour = Some(Colour::full_range_bt709());
                Output::Started(Box::new((self.create)(output, MovieHeader::new(video))?))
            }
            output => output,
        };
        let Output::Started(muxer) = &mut self.output else {
            return Err(MuxError::AlreadyFailed);
        };
        muxer.write_frame(Frame::video(frame.timestamp_ns, frame.is_key_frame, frame.data))?;
        self.end_ns = frame.end_ns;
        if self.is_live || frame.end_ns.saturating_sub(frame.timestamp_ns) >= MAX_DELAY_NS {
            muxer.flush_until(frame.end_ns)?;
        }
        Ok(())
    }

    /// Writes the frames that wait for the next one.
    pub(crate) fn flush(&mut self) -> Result<(), MuxError> {
        match &mut self.output {
            Output::Started(muxer) => muxer.flush_until(self.end_ns),
            Output::Empty(_) | Output::Failed => Ok(()),
        }
    }

    /// Returns the output, which is complete.
    pub(crate) fn finish(self) -> Result<W, MuxError> {
        match self.output {
            Output::Empty(_) => Err(MuxError::NoFrames),
            Output::Started(muxer) => muxer.finalize_at(self.end_ns),
            Output::Failed => Err(MuxError::AlreadyFailed),
        }
    }
}
