use std::collections::BTreeMap;
use std::io::{Seek, Write};

use xmf_mp4::{Frame, MovieHeader, MuxError, Muxer};
use xmf_webm::Packet;

use super::extras::{cue_to_event, ExtraTracks};

/// How late a packet can be compared with those of the other tracks, as in WebM copies.
const WINDOW_NS: u64 = 1_000_000_000;

/// Longest silence that is added before the sound, in nanoseconds: one day. Above, the time comes from damage.
const MAX_SILENCE_NS: u64 = 24 * 3600 * 1_000_000_000;

/// Duration of a packet of silence, in nanoseconds.
const SILENCE_NS: u64 = 20_000_000;

/// Writes the packets of a WebM file to an MP4 file. They can be a little out of order.
pub(super) struct Mp4Writer<W> {
    muxer: Muxer<W>,
    tracks: ExtraTracks,
    /// By time, then with the video first, then in the order in which they came.
    waiting: BTreeMap<(u64, Kind, u64), OwnedPacket>,
    count: u64,
    latest_ns: u64,
    /// Time from which the packets wait, whatever the window is.
    held_from_ns: Option<u64>,
    /// Time of the first picture, once it is written.
    start_ns: Option<u64>,
    /// Packet to fill the time before the sound, until this is done.
    silence: Option<Vec<u8>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Video,
    Sound,
    Event,
}

struct OwnedPacket {
    is_key_frame: bool,
    padding_ns: u64,
    data: Vec<u8>,
}

impl<W: Write + Seek> Mp4Writer<W> {
    /// `tracks` has the numbers of the tracks that the header has.
    pub(super) fn new(output: W, header: MovieHeader, tracks: ExtraTracks) -> Result<Self, MuxError> {
        Ok(Self {
            tracks: ExtraTracks {
                sound: tracks.sound.filter(|_| header.audio.is_some()),
                events: tracks.events.filter(|_| header.events),
            },
            silence: header.audio.as_ref().and_then(xmf_mp4::AudioTrack::silence),
            muxer: Muxer::new_seekable(output, header)?,
            waiting: BTreeMap::new(),
            count: 0,
            latest_ns: 0,
            held_from_ns: None,
            start_ns: None,
        })
    }

    pub(super) fn write_video(&mut self, time_ns: u64, is_key_frame: bool, data: &[u8]) -> Result<(), MuxError> {
        let packet = OwnedPacket {
            is_key_frame,
            padding_ns: 0,
            data: data.to_vec(),
        };
        self.push(time_ns, Kind::Video, packet)
    }

    /// Writes a packet of another track, unless the file cannot have this track.
    pub(super) fn write_other(&mut self, packet: &Packet<'_>) -> Result<(), MuxError> {
        let frame = &packet.frame;
        let kind = match Some(frame.track) {
            track if track == self.tracks.sound => Kind::Sound,
            track if track == self.tracks.events => Kind::Event,
            _ => return Ok(()),
        };
        let owned = OwnedPacket {
            is_key_frame: true,
            padding_ns: frame
                .discard_padding_ns
                .map_or(0, |padding_ns| padding_ns.try_into().unwrap_or(0)),
            data: frame.data.to_vec(),
        };
        self.push(frame.timestamp_ns, kind, owned)
    }

    /// Keeps the packets from this time on, since a picture of this time still has to come. `None` stops this.
    pub(super) fn hold_from(&mut self, time_ns: Option<u64>) {
        self.held_from_ns = time_ns;
    }

    fn push(&mut self, time_ns: u64, kind: Kind, packet: OwnedPacket) -> Result<(), MuxError> {
        self.latest_ns = self.latest_ns.max(time_ns);
        self.waiting.insert((time_ns, kind, self.count), packet);
        self.count += 1;
        let limit_ns = self.latest_ns.saturating_sub(WINDOW_NS);
        self.write_before(self.held_from_ns.map_or(limit_ns, |held_ns| limit_ns.min(held_ns)))
    }

    fn write_before(&mut self, limit_ns: u64) -> Result<(), MuxError> {
        while let Some(entry) = self.waiting.first_entry() {
            let (time_ns, kind, _) = *entry.key();
            if time_ns >= limit_ns {
                break;
            }
            let packet = entry.remove();
            self.write(time_ns, kind, &packet)?;
        }
        Ok(())
    }

    fn write(&mut self, time_ns: u64, kind: Kind, packet: &OwnedPacket) -> Result<(), MuxError> {
        if kind == Kind::Video {
            self.start_ns.get_or_insert(time_ns);
            return self
                .muxer
                .write_frame(Frame::video(time_ns, packet.is_key_frame, &packet.data));
        }
        // An MP4 file starts with its first picture.
        let Some(start_ns) = self.start_ns.filter(|start_ns| *start_ns <= time_ns) else {
            return Ok(());
        };
        let result = if kind == Kind::Sound {
            if let Some(silence) = self.silence.take() {
                self.add_silence(&silence, start_ns, time_ns)?;
            }
            let mut frame = Frame::audio(time_ns, &packet.data);
            frame.discard_padding_ns = packet.padding_ns;
            self.muxer.write_frame(frame)
        } else {
            match cue_to_event(&packet.data) {
                Some((kind, text)) => self.muxer.write_event(time_ns, kind, text),
                None => return Ok(()),
            }
        };
        match result {
            // Only a damaged file has them, and the next ones can be right.
            Err(MuxError::InvalidFrame(_) | MuxError::NonMonotonicTimestamp { .. } | MuxError::TimestampOutOfRange) => {
                Ok(())
            }
            result => result,
        }
    }

    /// Fills the time before the sound. A file can say that the sound starts later, but some players ignore it.
    fn add_silence(&mut self, silence: &[u8], start_ns: u64, sound_ns: u64) -> Result<(), MuxError> {
        let missing_ns = sound_ns - start_ns;
        if missing_ns > MAX_SILENCE_NS {
            return Ok(());
        }
        // The last packet ends exactly where the sound starts.
        let mut time_ns = start_ns + missing_ns % SILENCE_NS;
        while time_ns < sound_ns {
            self.muxer.write_frame(Frame::audio(time_ns, silence))?;
            time_ns += SILENCE_NS;
        }
        Ok(())
    }

    /// Writes the rest of the file, whose last picture is shown until `end_ns`, and returns the output.
    pub(super) fn finish(mut self, end_ns: u64) -> Result<W, MuxError> {
        self.write_before(u64::MAX)?;
        self.muxer.finalize_at(end_ns)
    }
}
