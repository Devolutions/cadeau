//! Writes frames that are not exactly in order.

use std::collections::{BTreeMap, VecDeque};
use std::io::{Seek, Write};

use crate::header::{BlockAddition, SegmentHeader, Track, TrackNumber};
use crate::mux::{ratio, Frame, MuxError, Muxer};
use crate::order::{can_reorder, MAX_REORDERED};
use crate::reader::Packet;

/// How late a frame can be compared with those of the other tracks.
///
/// Files are often not sorted, and cutting also moves sound by about 100 ms.
pub(super) const WINDOW_NS: u64 = 1_000_000_000;

/// How much can wait when the time of a picture is wrong. If the time before it is one that is much too late, all the next
/// pictures wait until the end of the file.
const MAX_WAITING_BYTES: usize = 256 * 1024 * 1024;

#[derive(Debug)]
pub(super) struct OwnedFrame {
    pub(super) track: TrackNumber,
    pub(super) timestamp_ns: u64,
    /// Only for text.
    pub(super) duration_ns: Option<u64>,
    pub(super) is_keyframe: bool,
    pub(super) discard_padding_ns: Option<i64>,
    pub(super) data: Vec<u8>,
    pub(super) additions: Vec<BlockAddition>,
    pub(super) is_invisible: bool,
}

/// Place of a frame among those that wait: by time, then in the order in which they came.
type Place = (u64, u64);

/// How the frames of a track are sorted.
#[derive(Debug)]
enum Sorting {
    ByTime,
    /// Pictures that stay in the order in which they come. A time that goes back becomes the last one.
    Pictures {
        last_ns: u64,
    },
    /// Pictures that also stay in this order, but can need later ones, which come before them. All of them keep their time. Each
    /// has the place of the earliest one that comes after it, which needs it.
    Reordered {
        waiting: VecDeque<Place>,
        /// Time of the place of the last one that was written.
        written_ns: u64,
    },
}

/// Muxer that sorts the frames. Those of the encrypted tracks must already be encrypted.
///
/// The pictures of a track stay in the order in which they come, since each can need those before it.
#[derive(Debug)]
pub(super) struct Output<W> {
    muxer: Muxer<W>,
    timecode_scale_ns: u64,
    /// How late a frame can be.
    window_ns: u64,
    /// Time from which the frames wait, whatever the window is.
    held_from_ns: Option<u64>,
    waiting: BTreeMap<Place, OwnedFrame>,
    waiting_bytes: usize,
    count: u64,
    latest_ns: u64,
    /// By track.
    sortings: Vec<Sorting>,
}

impl<W: Write + Seek> Output<W> {
    pub(super) fn new(writer: W, header: SegmentHeader) -> Result<Self, MuxError> {
        Self::with_window(writer, header, WINDOW_NS)
    }

    pub(super) fn with_window(writer: W, header: SegmentHeader, window_ns: u64) -> Result<Self, MuxError> {
        let timecode_scale_ns = header.timecode_scale_ns;
        let is_encrypted = header.tracks.iter().any(|track| track.encryption.is_some());
        let to_sorting = |track: &Track| match track {
            track if can_reorder(track) => Sorting::Reordered {
                waiting: VecDeque::new(),
                written_ns: 0,
            },
            track if track.is_video() => Sorting::Pictures { last_ns: 0 },
            _ => Sorting::ByTime,
        };
        let sortings = header.tracks.iter().map(to_sorting).collect();
        let mut muxer = Muxer::new_seekable(writer, header)?;
        if is_encrypted {
            muxer.copy_encrypted();
        }
        Ok(Self {
            window_ns,
            held_from_ns: None,
            timecode_scale_ns,
            muxer,
            waiting: BTreeMap::new(),
            waiting_bytes: 0,
            count: 0,
            latest_ns: 0,
            sortings,
        })
    }

    /// Gives access to what is written before the first frame.
    pub(super) fn muxer(&mut self) -> &mut Muxer<W> {
        &mut self.muxer
    }

    pub(super) fn push(&mut self, mut frame: OwnedFrame) -> Result<(), MuxError> {
        let mut place = (frame.timestamp_ns, self.count);
        match self.sortings.get_mut(frame.track.index()) {
            Some(Sorting::Pictures { last_ns }) => {
                if frame.timestamp_ns < *last_ns && self.waiting_bytes > MAX_WAITING_BYTES {
                    return Err(MuxError::InvalidFrame("too many pictures have a wrong time"));
                }
                *last_ns = frame.timestamp_ns.max(*last_ns);
                frame.timestamp_ns = *last_ns;
                place.0 = *last_ns;
            }
            Some(Sorting::Reordered { waiting, written_ns }) => {
                // With more pictures than what is possible, their times are wrong. Their order is still right.
                let first = waiting.len().saturating_sub(MAX_REORDERED);
                let earliest_ns = first
                    .checked_sub(1)
                    .and_then(|last| waiting.get(last))
                    .map(|place| place.0);
                place.0 = place.0.max(earliest_ns.unwrap_or(*written_ns));
                for other in waiting.iter_mut().skip(first).filter(|other| other.0 > place.0) {
                    if let Some(frame) = self.waiting.remove(other) {
                        other.0 = place.0;
                        self.waiting.insert(*other, frame);
                    }
                }
                waiting.push_back(place);
            }
            Some(Sorting::ByTime) | None => {}
        }
        self.latest_ns = self.latest_ns.max(frame.timestamp_ns);
        self.waiting_bytes += frame.data.len();
        self.waiting.insert(place, frame);
        self.count += 1;
        let limit_ns = self.latest_ns.saturating_sub(self.window_ns);
        match self.held_from_ns {
            Some(0) => Ok(()),
            Some(held_ns) => self.write_until(limit_ns.min(held_ns - 1)),
            None => self.write_until(limit_ns),
        }
    }

    /// Keeps the frames from this time on, until the next call.
    pub(super) fn hold_from(&mut self, time_ns: Option<u64>) {
        self.held_from_ns = time_ns;
    }

    fn write_until(&mut self, limit_ns: u64) -> Result<(), MuxError> {
        while let Some(entry) = self.waiting.first_entry() {
            if entry.key().0 > limit_ns {
                break;
            }
            let ((place_ns, _), frame) = entry.remove_entry();
            if let Some(Sorting::Reordered { waiting, written_ns }) = self.sortings.get_mut(frame.track.index()) {
                waiting.pop_front();
                *written_ns = place_ns;
            }
            self.waiting_bytes -= frame.data.len();
            self.muxer.write_unless_empty(Packet {
                duration_ns: frame.duration_ns,
                additions: &frame.additions,
                is_invisible: frame.is_invisible,
                ..Packet::new(Frame {
                    track: frame.track,
                    timestamp_ns: frame.timestamp_ns,
                    is_keyframe: frame.is_keyframe,
                    discard_padding_ns: frame.discard_padding_ns,
                    data: &frame.data,
                })
            })?;
        }
        Ok(())
    }

    /// Writes the rest of the file, whose duration is `duration_ns`.
    pub(super) fn finish(mut self, duration_ns: u64) -> Result<W, MuxError> {
        self.write_until(u64::MAX)?;
        // The timestamps of sound can be later than this, since they include its delay.
        self.muxer.set_duration(ratio(duration_ns, self.timecode_scale_ns));
        self.muxer.finalize()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)] // A panic is how a test fails.

    use std::io::Cursor;

    use super::*;
    use crate::header::{CodecId, Dimensions};

    #[test]
    fn a_wrong_time_does_not_keep_the_whole_file_in_memory() {
        const LEN: usize = 32 * 1024 * 1024;

        let mut header = SegmentHeader::new("test");
        let track = header
            .add_track(Track::video(CodecId::Vp8, Dimensions::new(64, 48)))
            .unwrap();
        let mut output = Output::new(Cursor::new(Vec::new()), header).unwrap();
        let mut push = |time: u64| {
            output.push(OwnedFrame {
                track,
                timestamp_ns: time * WINDOW_NS,
                duration_ns: None,
                is_keyframe: true,
                discard_padding_ns: None,
                data: vec![0; LEN],
                additions: Vec::new(),
                is_invisible: false,
            })
        };
        push(1_000_000).unwrap();
        let count = (1..100).take_while(|time| push(*time).is_ok()).count();
        assert_eq!(count, MAX_WAITING_BYTES / LEN);
    }
}
