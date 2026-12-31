//! Writes frames that are not exactly in order.

use std::collections::BTreeMap;
use std::io::{Seek, Write};

use crate::header::{BlockAddition, SegmentHeader, TrackNumber};
use crate::mux::{ratio, Frame, MuxError, Muxer};
use crate::reader::Packet;

/// How late a frame can be compared with those of the other tracks.
///
/// Files are often not sorted, and cutting also moves sound by about 100 ms.
pub(super) const WINDOW_NS: u64 = 1_000_000_000;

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
}

/// Muxer that sorts the frames. Those of the encrypted tracks must already be encrypted.
#[derive(Debug)]
pub(super) struct Output<W> {
    muxer: Muxer<W>,
    timecode_scale_ns: u64,
    /// How late a frame can be.
    window_ns: u64,
    /// Time from which the frames wait, whatever the window is.
    held_from_ns: Option<u64>,
    /// By time, then in the order in which they came.
    waiting: BTreeMap<(u64, u64), OwnedFrame>,
    count: u64,
    latest_ns: u64,
}

impl<W: Write + Seek> Output<W> {
    pub(super) fn new(writer: W, header: SegmentHeader) -> Result<Self, MuxError> {
        Self::with_window(writer, header, WINDOW_NS)
    }

    pub(super) fn with_window(writer: W, header: SegmentHeader, window_ns: u64) -> Result<Self, MuxError> {
        let timecode_scale_ns = header.timecode_scale_ns;
        let is_encrypted = header.tracks.iter().any(|track| track.encryption.is_some());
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
            count: 0,
            latest_ns: 0,
        })
    }

    pub(super) fn push(&mut self, frame: OwnedFrame) -> Result<(), MuxError> {
        self.latest_ns = self.latest_ns.max(frame.timestamp_ns);
        self.waiting.insert((frame.timestamp_ns, self.count), frame);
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
            let frame = entry.remove();
            self.muxer.write_unless_empty(Packet {
                duration_ns: frame.duration_ns,
                additions: &frame.additions,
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
