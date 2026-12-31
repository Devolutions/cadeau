//! Pictures that are not stored in the order of their times.

use std::io::{Read, Seek};

use crate::header::{CodecId, SegmentHeader, Track, TrackNumber};
use crate::parse::{ParseError, Result};
use crate::reader::{Cursor, Reader};

/// Times of the pictures so far, by track.
///
/// In Matroska, H.264 and others can have pictures that need a later one, and come after it. A copy puts the frames in the order
/// of their times, and these pictures could not be decoded anymore. Such a file must thus be refused.
#[derive(Debug)]
pub(crate) struct PictureOrder(Vec<Option<u64>>);

impl PictureOrder {
    /// Returns `None` when the pictures of the file are always in order, so that there is nothing to check.
    pub(crate) fn new(header: &SegmentHeader) -> Option<Self> {
        let is_needed = header.tracks.iter().any(can_reorder);
        is_needed.then(|| Self(vec![None; header.tracks.len()]))
    }

    /// Adds the next frame of the file, which is at `offset`.
    ///
    /// # Errors
    ///
    /// Fails if it is a picture that is earlier than one before it.
    pub(crate) fn add(&mut self, track: &Track, number: TrackNumber, time_ns: u64, offset: u64) -> Result<()> {
        let Some(last_ns) = self.0.get_mut(number.index()).filter(|_| can_reorder(track)) else {
            return Ok(());
        };
        if last_ns.is_some_and(|last_ns| time_ns < last_ns) {
            let reason = "the pictures are not in the order of their times";
            return Err(ParseError::invalid(offset, reason));
        }
        *last_ns = Some(time_ns);
        Ok(())
    }
}

/// Corrects the times of the pictures that go back, which only happens in a damaged file.
///
/// Pictures can need those that are stored before them, so a copy keeps their order. A time that goes back becomes the one before.
#[derive(Debug)]
pub(crate) struct PictureTimes(Vec<Option<u64>>);

impl PictureTimes {
    pub(crate) fn new(header: &SegmentHeader) -> Self {
        // For the others, `PictureOrder` must see the times of the file.
        let is_corrected = |track: &Track| track.is_video() && !can_reorder(track);
        let to_last = |track: &Track| is_corrected(track).then_some(0);
        Self(header.tracks.iter().map(to_last).collect())
    }

    /// Returns the right time of the next frame of a track. Only those of pictures change.
    pub(crate) fn correct(&mut self, number: TrackNumber, time_ns: u64) -> u64 {
        match self.0.get_mut(number.index()) {
            Some(Some(last_ns)) => {
                *last_ns = time_ns.max(*last_ns);
                *last_ns
            }
            _ => time_ns,
        }
    }
}

/// Whether the pictures of a track can be in another order than their times. Those of the codecs of WebM never are, unless the
/// file is damaged.
pub(crate) fn can_reorder(track: &Track) -> bool {
    track.is_video() && !matches!(track.codec_id, CodecId::Vp8 | CodecId::Vp9 | CodecId::Av1)
}

/// Checks the pictures from a position, up to the first one at `limit_ns` or after. This moves the reader.
///
/// # Errors
///
/// Fails if they are not in order, and when the input fails. What is damaged is ignored.
pub(crate) fn check_order<R: Read + Seek>(reader: &mut Reader<R>, start: Cursor, limit_ns: u64) -> Result<()> {
    let Some(mut order) = PictureOrder::new(reader.header()) else {
        return Ok(());
    };
    reader.set_cursor(start);
    loop {
        let block = match reader.next_block() {
            Ok(Some(block)) => block,
            Ok(None) => return Ok(()),
            Err(ParseError::Io(error)) => return Err(ParseError::Io(error)),
            Err(_) => continue,
        };
        let offset = block.frames.first().map_or(0, |frame| frame.offset);
        let Some(track) = reader.header().track(block.track) else {
            continue;
        };
        order.add(track, block.track, block.timestamp_ns, offset)?;
        if can_reorder(track) && block.timestamp_ns >= limit_ns {
            return Ok(());
        }
    }
}
