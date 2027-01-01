use std::sync::Arc;

use super::picture::Picture;
use super::sets::SequenceSet;
use super::slice_header::{Marking, MarkingCommand, Reordering, SliceHeader, SliceKind};
use crate::error::{corrupt, Result};

const MISSING: crate::DecodeError = corrupt("missing reference picture");

/// A picture that others can refer to.
#[derive(Debug, Clone)]
struct Reference {
    /// `None` if the stream skipped this frame number on purpose. Such a picture must not be used.
    picture: Option<Arc<Picture>>,
    frame_number: i32,
    /// Index of a long-term reference.
    long_term: Option<u32>,
}

impl Reference {
    /// The frame number, minus the number of values if the picture is from before the last wrap.
    ///
    /// `None` for a long-term reference.
    fn number(&self, current: i32, range: i32) -> Option<i32> {
        if self.long_term.is_some() {
            None
        } else if self.frame_number > current {
            Some(self.frame_number - range)
        } else {
            Some(self.frame_number)
        }
    }

    fn order(&self) -> Option<i32> {
        self.picture.as_ref().map(|picture| picture.order)
    }
}

/// An entry of a reference list.
#[derive(Debug, Clone)]
pub struct ListEntry {
    pub picture: Arc<Picture>,
    /// Index of the picture in the slots, for [`Motion::slots`](super::picture::Motion::slots).
    pub slot: i8,
    pub is_long_term: bool,
}

/// The entries of a list can be missing, which only matters if the slice uses them.
pub type List = Vec<Option<ListEntry>>;

/// The reference pictures, marked as the stream says.
#[derive(Debug, Default)]
pub struct References {
    slots: Vec<Reference>,
    /// Indices of long-term references are below this.
    long_term_count: u32,
    /// Frame number of the last reference picture.
    last_frame_number: i32,
}

impl References {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Starts before a frame that can refer to others that the decoder does not have. `picture` replaces them.
    pub fn start(&mut self, picture: &Arc<Picture>, frame_number: i32, sequence: &SequenceSet) {
        self.clear();
        let range = 1 << sequence.frame_number_bits;
        let count = (sequence.max_references as i32).min(range - 1);
        self.slots.extend((1..=count).rev().map(|back| Reference {
            picture: Some(Arc::clone(picture)),
            frame_number: (frame_number - back).rem_euclid(range),
            long_term: None,
        }));
        self.last_frame_number = (frame_number - 1).rem_euclid(range);
    }

    /// Ids of the pictures in the slots. They stay the same during a picture.
    pub fn ids(&self) -> impl Iterator<Item = u32> + '_ {
        // Nothing refers to the missing ones.
        self.slots
            .iter()
            .map(|slot| slot.picture.as_ref().map_or(0, |picture| picture.id))
    }

    /// Checks that no reference picture is missing before a picture that is not an IDR picture.
    ///
    /// If the stream can skip frame numbers, this adds the skipped ones, which removes older references.
    pub fn follow(&mut self, frame_number: u32, sequence: &SequenceSet) -> Result<()> {
        let range = 1 << sequence.frame_number_bits;
        let skipped = (frame_number as i32 - self.last_frame_number - 1).rem_euclid(range);
        // The number of the last reference is valid too: it is the one of a picture that is not a reference.
        if skipped == 0 || skipped == range - 1 {
            return Ok(());
        }
        if !sequence.allows_frame_number_gaps {
            return Err(MISSING);
        }
        for back in (1..=skipped.min(sequence.max_references as i32)).rev() {
            self.slide(sequence)?;
            self.slots.push(Reference {
                picture: None,
                frame_number: (frame_number as i32 - back).rem_euclid(range),
                long_term: None,
            });
        }
        self.last_frame_number = (frame_number as i32 - 1).rem_euclid(range);
        Ok(())
    }

    /// Makes the reference lists of a slice of a picture with this order.
    pub fn lists(&self, header: &SliceHeader, order: i32, sequence: &SequenceSet) -> Result<[List; 2]> {
        let current = header.picture.frame_number as i32;
        let range = 1 << sequence.frame_number_bits;
        let mut lists = self.initial_lists(header.kind, order, current, range);
        for ((list, &count), reorderings) in lists.iter_mut().zip(&header.reference_counts).zip(&header.reorderings) {
            list.resize(count as usize, None);
            self.reorder(list, reorderings, current, range)?;
        }
        Ok(lists.map(|list| {
            list.into_iter()
                .map(|slot| {
                    let slot = slot?;
                    let reference = &self.slots[slot];
                    Some(ListEntry {
                        picture: Arc::clone(reference.picture.as_ref()?),
                        slot: slot as i8,
                        is_long_term: reference.long_term.is_some(),
                    })
                })
                .collect()
        }))
    }

    /// The lists before the changes of the slice header, as slots.
    fn initial_lists(&self, kind: SliceKind, order: i32, current: i32, range: i32) -> [Vec<Option<usize>>; 2] {
        // The slots that have a key, from the smallest one.
        let sorted = |key: &dyn Fn(&Reference) -> Option<i64>| {
            let mut slots: Vec<_> = self
                .slots
                .iter()
                .enumerate()
                .filter_map(|(slot, reference)| Some((key(reference)?, slot)))
                .collect();
            slots.sort_unstable();
            slots.into_iter().map(|(_, slot)| Some(slot))
        };
        let long_term = || sorted(&|reference| reference.long_term.map(i64::from));
        match kind {
            SliceKind::I => [Vec::new(), Vec::new()],
            SliceKind::P => {
                let short_term = sorted(&|reference| reference.number(current, range).map(|number| -i64::from(number)));
                [short_term.chain(long_term()).collect(), Vec::new()]
            }
            SliceKind::B => {
                let short_term_order = |reference: &Reference| match reference.long_term {
                    Some(_) => None,
                    None => reference.order(),
                };
                let before = sorted(&|reference| {
                    short_term_order(reference)
                        .filter(|&other| other <= order)
                        .map(|order| -i64::from(order))
                });
                let after = sorted(&|reference| {
                    short_term_order(reference)
                        .filter(|&other| other > order)
                        .map(i64::from)
                });
                let first: Vec<_> = before.clone().chain(after.clone()).chain(long_term()).collect();
                let mut second: Vec<_> = after.chain(before).chain(long_term()).collect();
                if second.len() > 1 && first == second {
                    second.swap(0, 1);
                }
                [first, second]
            }
        }
    }

    /// Moves references to the start of a list.
    fn reorder(
        &self,
        list: &mut Vec<Option<usize>>,
        reorderings: &[Reordering],
        current: i32,
        range: i32,
    ) -> Result<()> {
        let len = list.len();
        let mut predicted = current;
        for (i, reordering) in reorderings.iter().enumerate() {
            let slot = match *reordering {
                Reordering::ShortTerm { difference } => {
                    predicted = (predicted + difference).rem_euclid(range);
                    let number = if predicted > current {
                        predicted - range
                    } else {
                        predicted
                    };
                    self.short_term(number, current, range)
                }
                Reordering::LongTerm { number } => self.long_term(number),
            };
            let slot = slot.ok_or(MISSING)?;
            // The rest of the list moves by one entry, without this reference.
            list.insert(i, Some(slot));
            if let Some(other) = list[i + 1..].iter().position(|&other| other == Some(slot)) {
                list.remove(i + 1 + other);
            }
            list.truncate(len);
        }
        Ok(())
    }

    fn short_term(&self, number: i32, current: i32, range: i32) -> Option<usize> {
        self.slots
            .iter()
            .position(|reference| reference.number(current, range) == Some(number))
    }

    fn long_term(&self, index: u32) -> Option<usize> {
        self.slots
            .iter()
            .position(|reference| reference.long_term == Some(index))
    }

    /// Adds a picture after it is decoded, and forgets others.
    pub fn add(
        &mut self,
        picture: Arc<Picture>,
        frame_number: u32,
        marking: &Marking,
        sequence: &SequenceSet,
    ) -> Result<()> {
        let mut current = Reference {
            picture: Some(picture),
            frame_number: frame_number as i32,
            long_term: None,
        };
        match marking {
            Marking::Idr { is_long_term } => {
                self.clear();
                if *is_long_term {
                    self.long_term_count = 1;
                    current.long_term = Some(0);
                }
            }
            Marking::SlidingWindow => self.slide(sequence)?,
            Marking::Commands(commands) => {
                for command in commands {
                    self.apply(*command, &mut current, 1 << sequence.frame_number_bits)?;
                }
            }
        }
        if self.slots.len() >= sequence.max_references.max(1) as usize {
            return Err(corrupt("too many reference pictures"));
        }
        self.last_frame_number = current.frame_number;
        let has_same_number =
            |other: &Reference| other.long_term.is_none() && other.frame_number == current.frame_number;
        if current.long_term.is_none() && self.slots.iter().any(has_same_number) {
            return Err(corrupt("two reference pictures with the same frame number"));
        }
        self.slots.push(current);
        Ok(())
    }

    /// Makes place for one more reference.
    fn slide(&mut self, sequence: &SequenceSet) -> Result<()> {
        if self.slots.len() < sequence.max_references.max(1) as usize {
            return Ok(());
        }
        // They are in decoding order.
        let oldest = self
            .slots
            .iter()
            .position(|reference| reference.long_term.is_none())
            .ok_or(corrupt("too many long-term reference pictures"))?;
        self.slots.remove(oldest);
        Ok(())
    }

    fn apply(&mut self, command: MarkingCommand, current: &mut Reference, range: i32) -> Result<()> {
        // As in openh264, forgetting a reference that is not there is not an error.
        let frame_number = current.frame_number;
        let number = |difference: u32| frame_number.wrapping_sub_unsigned(difference);
        match command {
            MarkingCommand::ForgetShortTerm { difference } => {
                if let Some(slot) = self.short_term(number(difference), frame_number, range) {
                    self.slots.remove(slot);
                }
            }
            MarkingCommand::ForgetLongTerm { number } => self.forget_long_term(number),
            MarkingCommand::MakeLongTerm { difference, index } => {
                self.check_long_term(index)?;
                if let Some(slot) = self.short_term(number(difference), frame_number, range) {
                    let mut reference = self.slots.remove(slot);
                    self.forget_long_term(index);
                    reference.long_term = Some(index);
                    self.slots.push(reference);
                }
            }
            MarkingCommand::SetLongTermCount { count } => {
                self.long_term_count = count;
                self.slots
                    .retain(|reference| reference.long_term.map_or(true, |index| index < count));
            }
            MarkingCommand::ForgetAll => {
                self.slots.clear();
                self.long_term_count = 0;
                current.frame_number = 0;
            }
            MarkingCommand::MakeCurrentLongTerm { index } => {
                self.check_long_term(index)?;
                self.forget_long_term(index);
                current.long_term = Some(index);
            }
        }
        Ok(())
    }

    fn check_long_term(&self, index: u32) -> Result<()> {
        if index >= self.long_term_count {
            return Err(corrupt("invalid long-term reference"));
        }
        Ok(())
    }

    fn forget_long_term(&mut self, index: u32) {
        self.slots.retain(|reference| reference.long_term != Some(index));
    }
}
