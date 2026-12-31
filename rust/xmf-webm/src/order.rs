//! Pictures that are not stored in the order of their times.

use crate::header::{CodecId, SegmentHeader, Track, TrackNumber};

/// Most pictures that can come before one that is shown earlier. This is the limit of H.264 and HEVC, and other codecs have less.
pub(crate) const MAX_REORDERED: usize = 16;

/// Corrects the times of the pictures that go back, which only happens in a damaged file.
///
/// Pictures can need those that are stored before them, so a copy keeps their order. A time that goes back becomes the one before.
#[derive(Debug)]
pub(crate) struct PictureTimes(Vec<Option<u64>>);

impl PictureTimes {
    pub(crate) fn new(header: &SegmentHeader) -> Self {
        // The others have pictures that come after later ones.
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
///
/// In Matroska, H.264 and others can have pictures that need a later one, and come after it, which are called B-frames. Copies must
/// keep the order of the file, with the times.
pub(crate) fn can_reorder(track: &Track) -> bool {
    track.is_video() && !matches!(track.codec_id, CodecId::Vp8 | CodecId::Vp9 | CodecId::Av1)
}
