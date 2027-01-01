//! The pictures that the decoder keeps, and which ones are worth it.
//!
//! The last picture is always there. When the screen did not change much for a frame, and then changes a lot, its picture
//! is kept too: the same windows often come back.

use std::sync::Arc;

use super::analysis::SQUARE;
use super::changes::{Changes, PictureView};
use super::distortion::is_equal;
use super::image::Source;
use super::rate::Shown;
use crate::header::{FrameHeader, References, REF_SLOTS};
use crate::picture::Plane;

/// The most older pictures that a frame can use.
pub const MAX_OLDER: usize = 2;

/// A picture of the decoder.
#[derive(Debug)]
pub struct StoredPicture {
    /// The image that was coded.
    pub source: Source,
    /// What the decoder makes of it.
    pub planes: [Plane<u8>; 3],
    /// The quantizer of each square of 8x8.
    pub qualities: Vec<u8>,
    pub header: Arc<FrameHeader>,
}

impl StoredPicture {
    /// Returns how good the picture is.
    pub fn quality(&self) -> Shown {
        let (source, decoded) = (self.source.view().planes[0], &self.planes[0]);
        let errors = (0..decoded.height).map(|y| {
            let pairs = source.row(y, decoded.width).iter().zip(decoded.row(y));
            pairs.map(|(a, b)| u32::from(a.abs_diff(*b)).pow(2)).sum::<u32>()
        });
        let quantizers: u64 = self.qualities.iter().map(|quantizer| u64::from(*quantizer)).sum();
        Shown {
            squared_error: errors.map(f64::from).sum(),
            quantizer: (quantizers / (self.qualities.len() as u64).max(1)) as u8,
        }
    }
}

/// How a frame changes the screen, in squares of 8x8.
#[derive(Debug, Clone, Copy)]
pub struct FrameChanges {
    /// Squares of the picture.
    pub all: usize,
    /// Squares that are not somewhere in the last picture.
    pub new: usize,
    /// Those that are in each of the older pictures.
    pub older: [usize; MAX_OLDER],
}

/// Where a frame is stored.
#[derive(Debug, Clone, Copy, Default)]
pub struct Placement {
    pub slot: usize,
    /// See [`History::is_changing`] and [`History::twin`].
    is_changing: bool,
    twin: Option<usize>,
    /// The older pictures that the frame uses.
    used: [Option<usize>; MAX_OLDER],
}

/// The pictures in the slots of the decoder.
#[derive(Debug, Default)]
pub struct History {
    pictures: [Option<StoredPicture>; REF_SLOTS],
    /// Number of the last frame that used each of them.
    last_uses: [u64; REF_SLOTS],
    /// Slots that can be used.
    capacity: usize,
    /// Slot of the last picture.
    last: usize,
    frame_count: u64,
    /// Whether the last frame changed many squares.
    is_changing: bool,
    /// Slot of an older picture that is about the same as the last one.
    twin: Option<usize>,
}

impl History {
    pub fn new(width: u32, height: u32) -> Self {
        /// The pictures take about three bytes for each of these pixels.
        const MAX_PIXELS: u64 = 1 << 25;
        let capacity = MAX_PIXELS / (u64::from(width) * u64::from(height));
        Self {
            capacity: capacity.clamp(1, REF_SLOTS as u64) as usize,
            ..Self::default()
        }
    }

    pub fn last_slot(&self) -> usize {
        self.last
    }

    pub fn last(&self) -> Option<&StoredPicture> {
        self.get(self.last)
    }

    pub fn get(&self, slot: usize) -> Option<&StoredPicture> {
        self.pictures[slot].as_ref()
    }

    /// The headers of the pictures.
    pub fn headers(&self) -> References {
        std::array::from_fn(|slot| self.get(slot).map(|picture| Arc::clone(&picture.header)))
    }

    /// Returns the slots of the older pictures that have the most of the squares that changed.
    pub fn find_older(&self, source: &PictureView<'_>, changes: &Changes) -> Vec<usize> {
        /// Squares that are compared.
        const SAMPLES: usize = 256;
        /// Part of them that must be the same.
        const MIN_PART: usize = 100;

        let older = (0..self.capacity).filter(|slot| *slot != self.last);
        let older: Vec<_> = older
            .filter_map(|slot| Some((slot, self.get(slot)?.source.view())))
            .collect();
        if older.is_empty() {
            return Vec::new();
        }
        let step = changes.count().div_ceil(SAMPLES).max(1);
        let mut counts = vec![0; older.len()];
        let mut sample_count = 0;
        for (row, column) in changes.squares().step_by(step) {
            let place = (column * SQUARE, row * SQUARE);
            let square = source.planes[0].at(place.0, place.1);
            sample_count += 1;
            for (count, (_, picture)) in counts.iter_mut().zip(&older) {
                let other = picture.planes[0].at(place.0, place.1);
                *count += usize::from(is_equal(square, other, (SQUARE, SQUARE)));
            }
        }
        let mut found: Vec<_> = counts.into_iter().zip(older.iter().map(|(slot, _)| *slot)).collect();
        found.retain(|(count, _)| count * MIN_PART > sample_count);
        found.sort_unstable_by(|a, b| b.cmp(a));
        found.into_iter().map(|(_, slot)| slot).take(MAX_OLDER).collect()
    }

    /// Chooses where to store a frame: over the last picture, unless this one is worth keeping. `older` has the slots
    /// that the frame uses.
    pub fn choose_slot(&self, changes: &FrameChanges, older: &[usize]) -> Placement {
        /// Part of the picture that a large change has.
        const LARGE_PART: usize = 128;

        let used = || older.iter().copied().zip(changes.older);
        let is_large = changes.new * LARGE_PART > changes.all;
        let mut slot = self.last;
        if is_large && !self.is_changing {
            let others = (0..self.capacity).filter(|slot| *slot != self.last);
            let last_use = |slot: &usize| {
                let is_used = used().any(|(older, count)| older == *slot && count > 0);
                self.get(*slot)
                    .map(|_| if is_used { u64::MAX } else { self.last_uses[*slot] })
            };
            slot = self.twin.or_else(|| others.min_by_key(last_use)).unwrap_or(self.last);
        }
        let twin = if is_large {
            let twin = used().filter(|(older, count)| count * 2 > changes.new && *older != slot);
            twin.map(|(older, _)| older).next()
        } else {
            self.twin
        };
        Placement {
            slot,
            is_changing: is_large,
            twin,
            used: std::array::from_fn(|index| older.get(index).copied().filter(|_| changes.older[index] > 0)),
        }
    }

    /// Stores a frame, and returns the picture that was there. A key frame replaces all the others.
    pub fn store(&mut self, placement: Placement, picture: StoredPicture) -> Option<StoredPicture> {
        if picture.header.is_intra() {
            for other in (0..REF_SLOTS).filter(|other| *other != placement.slot) {
                self.pictures[other] = None;
            }
        }
        self.frame_count += 1;
        for slot in placement.used.into_iter().flatten().chain([placement.slot]) {
            self.last_uses[slot] = self.frame_count;
        }
        self.last = placement.slot;
        self.is_changing = placement.is_changing;
        self.twin = placement.twin;
        self.pictures[placement.slot].replace(picture)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoder::config::EncoderConfig;
    use crate::encoder::headers::{frame_header, FrameSettings};
    use crate::header::REFS_PER_FRAME;

    fn store(history: &mut History, placement: Placement, is_key: bool) {
        let settings = FrameSettings {
            is_key,
            quantizer: 100,
            filter_level: 0,
            slot: placement.slot,
            ref_slots: [0; REFS_PER_FRAME],
            has_whole_motions: true,
            cuts: 0,
        };
        let picture = StoredPicture {
            source: Source::new(64, 64, 3).unwrap(),
            planes: Default::default(),
            qualities: Vec::new(),
            header: Arc::new(frame_header(&EncoderConfig::new(64, 64), settings)),
        };
        history.store(placement, picture);
    }

    #[test]
    fn only_settled_screens_are_kept() {
        let changes = |new, older| FrameChanges {
            all: 1000,
            new,
            older: [older, 0],
        };
        let mut history = History::new(1920, 1200);
        store(&mut history, Placement::default(), true);

        // Small changes replace the last picture, and the first large one keeps it.
        let placement = history.choose_slot(&changes(3, 0), &[]);
        assert_eq!(placement.slot, 0);
        store(&mut history, placement, false);
        let placement = history.choose_slot(&changes(900, 0), &[]);
        assert_eq!(placement.slot, 1);
        store(&mut history, placement, false);
        // The screen still changes.
        let placement = history.choose_slot(&changes(500, 0), &[]);
        assert_eq!(placement.slot, 1);
        store(&mut history, placement, false);
        let placement = history.choose_slot(&changes(0, 0), &[]);
        store(&mut history, placement, false);

        // The first screen comes back: the second one is kept, and later the first one is not kept twice.
        let placement = history.choose_slot(&changes(900, 890), &[0]);
        assert_eq!(placement.slot, 2);
        store(&mut history, placement, false);
        let placement = history.choose_slot(&changes(1, 0), &[]);
        store(&mut history, placement, false);
        let placement = history.choose_slot(&changes(900, 890), &[1]);
        assert_eq!(placement.slot, 0);
        store(&mut history, placement, false);
        assert_eq!((0..REF_SLOTS).filter(|slot| history.get(*slot).is_some()).count(), 3);

        store(&mut history, Placement::default(), true);
        assert_eq!((0..REF_SLOTS).filter(|slot| history.get(*slot).is_some()).count(), 1);
    }

    #[test]
    fn large_pictures_only_have_one_slot() {
        let mut history = History::new(8192, 8192);
        store(&mut history, Placement::default(), true);
        for new in [0, 1000, 0, 1000] {
            let changes = FrameChanges {
                all: 1000,
                new,
                older: [0; MAX_OLDER],
            };
            let placement = history.choose_slot(&changes, &[]);
            assert_eq!(placement.slot, 0);
            store(&mut history, placement, false);
        }
    }
}
