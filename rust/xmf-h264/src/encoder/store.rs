//! The frames that the encoder keeps, and those that can be references.

use super::config::Params;
use super::features::Features;
use super::param_sets::FRAME_NUMBER_BITS;
use super::picture::Picture;

/// Largest number of references.
pub(super) const MAX_REFERENCES: usize = 4;
/// Among the long term references, those that can be the first frame of a scene. The others are for the last frames.
const SCENES: usize = MAX_REFERENCES - 1;

/// A frame, before and after its encoding.
#[derive(Debug, Clone)]
pub(super) struct StoredFrame {
    pub(super) source: Picture,
    pub(super) decoded: Picture,
    /// Whether it is the first one of a scene.
    pub(super) starts_scene: bool,
}

/// The frame to encode and the references.
#[derive(Debug, Clone)]
pub(super) struct Store {
    frames: Vec<StoredFrame>,
    /// The frame to encode.
    current: usize,
    /// The references, by number of long term reference. Without long term references, only the first one is used.
    references: [Option<usize>; MAX_REFERENCES],
    /// Number of the reference that was encoded last.
    last: usize,
    /// Number of scenes since the key frame, with its own.
    scenes: usize,
    has_long_term: bool,
}

impl Store {
    /// Returns `None` if there is not enough memory.
    pub(super) fn new(params: &Params) -> Option<Self> {
        let picture = || Picture::new(params.mb_width, params.mb_height);
        let has_long_term = params.long_term_count > 0;
        let count = 1 + if has_long_term { MAX_REFERENCES } else { 1 };
        let mut frames = Vec::with_capacity(count);
        for _ in 0..count {
            let mut decoded = picture()?;
            if params.screen {
                decoded.features = Some(Features::new(16 * params.mb_width, 16 * params.mb_height)?);
            }
            frames.push(StoredFrame {
                source: picture()?,
                decoded,
                starts_scene: false,
            });
        }
        Some(Store {
            frames,
            current: 0,
            references: [None; MAX_REFERENCES],
            last: 0,
            scenes: 0,
            has_long_term,
        })
    }

    pub(super) fn has_reference(&self) -> bool {
        self.references.iter().any(Option::is_some)
    }

    /// Removes all the references.
    pub(super) fn clear(&mut self) {
        self.references = [None; MAX_REFERENCES];
        self.last = 0;
    }

    /// The frame to encode.
    pub(super) fn current(&mut self) -> &mut StoredFrame {
        &mut self.frames[self.current]
    }

    /// The frame to encode and the reference with this number.
    pub(super) fn with_reference(&mut self, number: usize) -> [&mut StoredFrame; 2] {
        let current = self.current;
        let reference = self.references[number].expect("the caller chooses a reference that is kept");
        let (start, end) = self.frames.split_at_mut(current.max(reference));
        if current < reference {
            [&mut start[current], &mut end[0]]
        } else {
            [&mut end[0], &mut start[reference]]
        }
    }

    /// Numbers of the references, from the last encoded one, then from the largest number.
    pub(super) fn candidates(&self) -> impl Iterator<Item = usize> {
        let (references, last) = (self.references, self.last);
        let others = (0..MAX_REFERENCES).rev().filter(move |&number| number != last);
        std::iter::once(last)
            .chain(others)
            .filter(move |&number| references[number].is_some())
    }

    /// The reference that was encoded last.
    pub(super) fn last(&self) -> usize {
        self.last
    }

    /// Chooses the number that the frame to encode will have as a reference.
    pub(super) fn choose_number(&self, starts_scene: bool, frame_number: u32) -> usize {
        if !self.has_long_term {
            return 0;
        }
        if starts_scene {
            return self.scenes % SCENES;
        }
        if let Some(free) = self.references.iter().position(Option::is_none) {
            return free;
        }
        // The oldest one that does not start a scene.
        let mut oldest = (self.last, -1);
        for (number, &reference) in self.references.iter().enumerate() {
            let Some(frame) = reference.map(|index| &self.frames[index]) else {
                continue;
            };
            let age = (frame_number.wrapping_sub(frame.decoded.number) % (1 << FRAME_NUMBER_BITS)) as i32;
            if !frame.starts_scene && age > oldest.1 {
                oldest = (number, age);
            }
        }
        oldest.0
    }

    /// Keeps the encoded frame as the reference with this number, and prepares the next one.
    pub(super) fn keep(&mut self, number: usize, is_key: bool, starts_scene: bool) {
        if is_key {
            self.clear();
            self.scenes = 0;
        }
        self.scenes += usize::from(starts_scene);
        if starts_scene {
            // The frames of the previous scene are not useful, except the first one.
            let frames = &self.frames;
            for reference in &mut self.references {
                *reference = reference.filter(|&index| frames[index].starts_scene);
            }
        }
        self.current().starts_scene = starts_scene;
        self.references[number] = Some(self.current);
        self.last = number;
        let is_free = |index: &usize| !self.references.contains(&Some(*index));
        self.current = (0..self.frames.len())
            .find(is_free)
            .expect("there is one more frame than references");
    }
}
