use std::sync::Arc;

use super::picture::Picture;
use super::sets::{OrderKind, SequenceSet};
use super::slice_header::PictureIdentity;

/// Calculates the picture order count of each picture.
#[derive(Debug, Default)]
pub struct OrderCounter {
    /// For the last reference picture.
    high_bits: i32,
    low_bits: i32,
    /// For the last picture.
    frame_number: u32,
    frame_number_offset: i32,
}

impl OrderCounter {
    /// `forgets_all` is whether the picture starts a new order after it is decoded, as an IDR picture does.
    pub fn next(&mut self, sequence: &SequenceSet, picture: &PictureIdentity, forgets_all: bool) -> i32 {
        if picture.idr.is_some() {
            *self = Self::default();
        }
        let mut offset = self.frame_number_offset;
        if self.frame_number > picture.frame_number {
            offset = offset.wrapping_add(1 << sequence.frame_number_bits);
        }
        let frame_number = offset.wrapping_add(picture.frame_number as i32);
        let [top, bottom] = match &sequence.order {
            OrderKind::LowBits { bits } => {
                let low_bits = picture.order_low_bits as i32;
                let range = 1 << bits;
                let high_bits = if low_bits < self.low_bits && self.low_bits - low_bits >= range / 2 {
                    self.high_bits.wrapping_add(range)
                } else if low_bits > self.low_bits && low_bits - self.low_bits > range / 2 {
                    self.high_bits.wrapping_sub(range)
                } else {
                    self.high_bits
                };
                if picture.is_reference {
                    (self.high_bits, self.low_bits) = (high_bits, low_bits);
                }
                let top = high_bits.wrapping_add(low_bits);
                [top, top.wrapping_add(picture.order_differences[0])]
            }
            OrderKind::Cycle {
                not_reference,
                bottom,
                references,
                ..
            } => {
                let mut number = if references.is_empty() { 0 } else { frame_number };
                if !picture.is_reference && number > 0 {
                    number -= 1;
                }
                let sum = |offsets: &[i32]| offsets.iter().fold(0i32, |sum, &offset| sum.wrapping_add(offset));
                let mut top = if number > 0 {
                    let last = number as usize - 1;
                    let cycles = (last / references.len()) as i32;
                    cycles
                        .wrapping_mul(sum(references))
                        .wrapping_add(sum(&references[..=last % references.len()]))
                } else {
                    0
                };
                if !picture.is_reference {
                    top = top.wrapping_add(*not_reference);
                }
                let [first, second] = picture.order_differences;
                top = top.wrapping_add(first);
                [top, top.wrapping_add(*bottom).wrapping_add(second)]
            }
            OrderKind::Decoding => {
                [frame_number
                    .wrapping_mul(2)
                    .wrapping_sub(i32::from(!picture.is_reference)); 2]
            }
        };
        let order = top.min(bottom);
        if forgets_all {
            *self = Self {
                low_bits: top.wrapping_sub(order),
                ..Self::default()
            };
        } else {
            self.frame_number = picture.frame_number;
            self.frame_number_offset = offset;
        }
        order
    }
}

/// A picture to show.
#[derive(Debug)]
pub struct Output {
    pub picture: Arc<Picture>,
    /// Whether a picture that follows it in output order was already given.
    pub is_late: bool,
}

/// Puts the pictures in output order.
#[derive(Debug, Default)]
pub struct OutputOrder {
    /// The pictures that can still follow one that is not decoded.
    waiting: Vec<Arc<Picture>>,
    /// Largest order of the pictures given since the last [`flush`](Self::flush).
    last: Option<i32>,
}

impl OutputOrder {
    /// Adds a decoded picture. `ready` gets the pictures to show now.
    ///
    /// `reordered` is how many pictures can precede another one in decoding order and follow it in output order.
    pub fn add(&mut self, picture: Arc<Picture>, reordered: u32, ready: &mut impl Extend<Output>) {
        self.waiting.push(picture);
        while self.waiting.len() > reordered as usize {
            ready.extend(self.take_first());
        }
    }

    /// Ends a part of the stream: the next pictures follow all those before them.
    pub fn flush(&mut self, ready: &mut impl Extend<Output>) {
        while let Some(output) = self.take_first() {
            ready.extend(Some(output));
        }
        self.last = None;
    }

    fn take_first(&mut self) -> Option<Output> {
        let (first, _) = self
            .waiting
            .iter()
            .enumerate()
            .min_by_key(|(_, picture)| picture.order)?;
        let picture = self.waiting.remove(first);
        let is_late = self.last.is_some_and(|last| picture.order < last);
        if !is_late {
            self.last = Some(picture.order);
        }
        Some(Output { picture, is_late })
    }
}
