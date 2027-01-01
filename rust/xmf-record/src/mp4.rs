//! Writes the encoded frames of a recording, as MP4.

use std::io::Write;

use xmf_mp4::{AudioTrack, Codec, Colour, Frame, MovieHeader, MuxError, Muxer, VideoTrack};

use crate::audio::SoundPacket;
use crate::events::Event;
use crate::writer::{EncodedFrame, WriterConfig};

/// After this time, a frame of a file is written without waiting for the next one, in nanoseconds. Other programs can then read it.
const MAX_DELAY_NS: u64 = 1_000_000_000;

/// How much time a fragment of a live stream has at most, in nanoseconds. Each one takes about 100 bytes more than
/// its packets.
const LIVE_FRAGMENT_NS: u64 = 100_000_000;

/// Writes H.264 to an MP4 file, or to a stream of fragments.
///
/// The muxer keeps the last frames until it knows how long they last: a picture has the time when it came, and lasts until the next one.
pub(crate) struct Mp4Writer<W> {
    output: Output<W>,
    create: fn(W, MovieHeader) -> Result<Muxer<W>, MuxError>,
    /// What the file has besides its frames. Only the first one needs it.
    header: MovieHeader,
    /// Writes each frame as soon as possible.
    is_live: bool,
    /// Whether there are only frames, without sound or events.
    has_only_video: bool,
    /// End of the last frame, unless the next one comes later.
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
    pub(crate) fn new(
        config: WriterConfig,
        output: W,
        create: fn(W, MovieHeader) -> Result<Muxer<W>, MuxError>,
        is_live: bool,
    ) -> Self {
        // The size comes from the first frame.
        let mut video = VideoTrack::new(Codec::H264);
        video.colour = Some(Colour::full_range_bt709());
        let mut header = MovieHeader::new(video);
        let has_only_video = config.sound.is_none() && !config.has_events;
        if is_live {
            header.max_fragment_duration_ns = LIVE_FRAGMENT_NS;
        }
        header.audio = config.sound.and_then(|track| track.codec_private).map(AudioTrack::opus);
        header.events = config.has_events;
        header.tags = config.tags;
        header.date_utc_ns = config.date_utc_ns;
        Self {
            output: Output::Empty(output),
            create,
            header,
            is_live,
            has_only_video,
            end_ns: 0,
        }
    }

    pub(crate) fn write(&mut self, frame: &EncodedFrame<'_>) -> Result<(), MuxError> {
        self.output = match core::mem::replace(&mut self.output, Output::Failed) {
            Output::Empty(output) => Output::Started(Box::new((self.create)(output, self.header.clone())?)),
            output => output,
        };
        let Output::Started(muxer) = &mut self.output else {
            return Err(MuxError::AlreadyFailed);
        };
        muxer.write_frame(Frame::video(frame.timestamp_ns, frame.is_key_frame, frame.data))?;
        self.end_ns = frame.end_ns;
        if self.is_live {
            muxer.flush_finished()?;
        } else if self.has_only_video && frame.end_ns.saturating_sub(frame.timestamp_ns) >= MAX_DELAY_NS {
            muxer.flush_until(frame.end_ns)?;
        }
        Ok(())
    }

    /// Writes a packet of sound. This is only possible after the first frame.
    pub(crate) fn write_sound(&mut self, packet: &SoundPacket) -> Result<(), MuxError> {
        let mut frame = Frame::audio(packet.timestamp_ns, &packet.data);
        let padding_ns = packet.discard_padding_ns.unwrap_or(0);
        frame.discard_padding_ns = padding_ns.try_into().unwrap_or(0);
        self.started()?.write_frame(frame)
    }

    /// Writes an event. This is only possible after the first frame.
    pub(crate) fn write_event(&mut self, time_ns: u64, event: &Event) -> Result<(), MuxError> {
        self.started()?.write_event(time_ns, event.kind(), event.text())
    }

    fn started(&mut self) -> Result<&mut Muxer<W>, MuxError> {
        match &mut self.output {
            Output::Started(muxer) => Ok(muxer),
            Output::Empty(_) => Err(MuxError::NoFrames),
            Output::Failed => Err(MuxError::AlreadyFailed),
        }
    }

    /// Writes the events, and all that is before the last frame.
    pub(crate) fn sync(&mut self) -> Result<(), MuxError> {
        match &mut self.output {
            Output::Started(muxer) => muxer.flush_finished(),
            Output::Empty(_) | Output::Failed => Ok(()),
        }
    }

    /// Writes the frames that wait for the next one, except the last one of a live stream if this would make a hole after it.
    pub(crate) fn flush(&mut self) -> Result<(), MuxError> {
        if self.is_live {
            return self.sync();
        }
        match &mut self.output {
            Output::Started(muxer) => muxer.flush_until(self.end_ns),
            Output::Empty(_) | Output::Failed => Ok(()),
        }
    }

    /// Shows the last frame until this time, if it ends before.
    pub(crate) fn extend_until(&mut self, end_ns: u64) {
        self.end_ns = self.end_ns.max(end_ns);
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
