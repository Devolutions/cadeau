use std::io::BufWriter;
use std::mem;

use xmf_mp4::MovieHeader;
use xmf_webm::{BlockAddition, CopyWriter, Frame, Packet, SegmentHeader, Track, TrackNumber};

use super::extras::ExtraTracks;
use super::mp4_writer::Mp4Writer;
use super::{Rewrite, RewriteError};
use crate::source::OutputFile;
use crate::Error;

type Writer = BufWriter<OutputFile>;

/// Header of a copy, which also tells its container.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum FileHeader {
    /// WebM.
    WebM(Box<SegmentHeader>),
    /// MP4.
    Mp4(MovieHeader),
}

/// Writes the copy.
pub(super) struct Output {
    state: State,
    /// The tracks of the recording that an MP4 file can have.
    extra_tracks: ExtraTracks,
}

enum State {
    /// The header needs the first packet of the video. The others wait.
    Waiting {
        file: Writer,
        header: FileHeader,
        packets: Vec<OwnedPacket>,
    },
    WebM {
        writer: Box<CopyWriter<Writer>>,
        video: TrackNumber,
    },
    Mp4(Box<Mp4Writer<Writer>>),
    /// Creating the file failed.
    Failed,
}

/// Copy of a [`Packet`].
pub(super) struct OwnedPacket {
    track: TrackNumber,
    timestamp_ns: u64,
    is_keyframe: bool,
    discard_padding_ns: Option<i64>,
    duration_ns: Option<u64>,
    pub(super) data: Vec<u8>,
    additions: Vec<BlockAddition>,
}

impl OwnedPacket {
    pub(super) fn new(packet: &Packet<'_>) -> Self {
        Self {
            track: packet.frame.track,
            timestamp_ns: packet.frame.timestamp_ns,
            is_keyframe: packet.frame.is_keyframe,
            discard_padding_ns: packet.frame.discard_padding_ns,
            duration_ns: packet.duration_ns,
            data: packet.frame.data.to_vec(),
            additions: packet.additions.to_vec(),
        }
    }

    pub(super) fn packet(&self) -> Packet<'_> {
        let mut packet = Packet::new(Frame {
            track: self.track,
            timestamp_ns: self.timestamp_ns,
            is_keyframe: self.is_keyframe,
            discard_padding_ns: self.discard_padding_ns,
            data: &self.data,
        });
        packet.duration_ns = self.duration_ns;
        packet.additions = &self.additions;
        packet
    }
}

impl Output {
    pub(super) fn new(file: Writer, header: FileHeader, extra_tracks: ExtraTracks) -> Self {
        Self {
            extra_tracks,
            state: State::Waiting {
                file,
                header,
                packets: Vec::new(),
            },
        }
    }

    /// Writes a packet of the video.
    pub(super) fn write_video(
        &mut self,
        rewrite: &mut impl Rewrite,
        time_ns: u64,
        is_key_frame: bool,
        data: &[u8],
        additions: &[BlockAddition],
    ) -> Result<(), RewriteError> {
        if let State::Waiting { .. } = self.state {
            self.open(rewrite, data)?;
        }
        match &mut self.state {
            State::WebM { writer, video } => {
                let mut packet = Packet::new(Frame {
                    track: *video,
                    timestamp_ns: time_ns,
                    is_keyframe: is_key_frame,
                    discard_padding_ns: None,
                    data,
                });
                packet.additions = additions;
                writer.write(packet)?;
            }
            State::Mp4(writer) => writer.write_video(time_ns, is_key_frame, data)?,
            State::Waiting { .. } | State::Failed => {}
        }
        Ok(())
    }

    /// Writes a packet of another track.
    pub(super) fn write_other(&mut self, packet: Packet<'_>) -> Result<(), RewriteError> {
        match &mut self.state {
            State::Waiting { packets, .. } => packets.push(OwnedPacket::new(&packet)),
            State::WebM { writer, .. } => writer.write(packet)?,
            State::Mp4(writer) => writer.write_other(&packet)?,
            State::Failed => {}
        }
        Ok(())
    }

    /// Tells that a picture of this time still has to come, so that the other tracks wait for it.
    pub(super) fn hold_from(&mut self, time_ns: Option<u64>) {
        match &mut self.state {
            State::WebM { writer, .. } => writer.hold_from(time_ns),
            State::Mp4(writer) => writer.hold_from(time_ns),
            State::Waiting { .. } | State::Failed => {}
        }
    }

    fn open(&mut self, rewrite: &mut impl Rewrite, first_packet: &[u8]) -> Result<(), RewriteError> {
        let State::Waiting { file, header, packets } = mem::replace(&mut self.state, State::Failed) else {
            return Ok(());
        };
        self.state = match rewrite.header(header, first_packet)? {
            FileHeader::WebM(header) => {
                let index = header.tracks.iter().position(Track::is_video);
                let video = index
                    .and_then(|index| header.track_number(index))
                    .ok_or(Error::NoVideo)?;
                State::WebM {
                    writer: Box::new(CopyWriter::new(file, *header)?),
                    video,
                }
            }
            FileHeader::Mp4(header) => State::Mp4(Box::new(Mp4Writer::new(file, header, self.extra_tracks)?)),
        };
        for owned in &packets {
            self.write_other(owned.packet())?;
        }
        Ok(())
    }

    /// Writes the rest of the file, and closes it.
    pub(super) fn finish(self, end_ns: u64) -> Result<(), RewriteError> {
        let writer = match self.state {
            State::WebM { writer, .. } => writer.finish(end_ns)?,
            State::Mp4(writer) => writer.finish(end_ns)?,
            // No picture could be decoded.
            State::Waiting { .. } | State::Failed => return Err(Error::NoVideo.into()),
        };
        writer
            .into_inner()
            .map(drop)
            .map_err(|error| RewriteError::Create(error.into_error()))
    }
}
