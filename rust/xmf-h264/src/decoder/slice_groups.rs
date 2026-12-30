use super::sets::{ChangingMap, PictureSet, SequenceSet, SliceGroupMap, SliceGroups};
use crate::common::memory::filled;
use crate::error::{corrupt, DecodeError, Result};

/// The next macroblock of the same slice group, for each macroblock, if there are several groups.
///
/// A slice only has macroblocks of its group. Without groups, they follow each other in raster order.
#[derive(Debug, Default)]
pub struct MacroblockOrder {
    /// Empty if there is only one group. The last macroblock of a group has [`u32::MAX`].
    next: Vec<u32>,
}

impl MacroblockOrder {
    /// `change_cycle` is `slice_group_change_cycle`.
    pub fn new(sequence: &SequenceSet, picture: &PictureSet, change_cycle: u32) -> Result<Self> {
        let Some(groups) = &picture.slice_groups else {
            return Ok(Self::default());
        };
        let map = group_map(groups, sequence.mb_width, sequence.mb_height, change_cycle)?;
        let mut next = filled(u32::MAX, map.len()).ok_or(DecodeError::OutOfMemory)?;
        let mut first = [u32::MAX; 8];
        for (i, &group) in map.iter().enumerate().rev() {
            next[i] = first[usize::from(group)];
            first[usize::from(group)] = i as u32;
        }
        Ok(Self { next })
    }

    /// Whether each macroblock is after the one on its left.
    pub fn is_simple(&self) -> bool {
        self.next.is_empty()
    }

    /// The macroblock after this one. It can be after the end of the picture.
    #[inline]
    pub fn after(&self, address: usize) -> usize {
        match self.next.get(address) {
            Some(&next) => next as usize,
            None => address + 1,
        }
    }
}

/// Number of bits of `slice_group_change_cycle`.
pub fn change_cycle_bits(sequence: &SequenceSet, rate: u32) -> u32 {
    let steps = (sequence.mb_width * sequence.mb_height).div_ceil(rate);
    // The logarithm of `steps + 1`, rounded up.
    32 - steps.leading_zeros()
}

/// The slice group of each macroblock.
fn group_map(groups: &SliceGroups, width: u32, height: u32, change_cycle: u32) -> Result<Vec<u8>> {
    let len = (width * height) as usize;
    let last_group = (groups.count - 1) as u8;
    let mut map = filled(last_group, len).ok_or(DecodeError::OutOfMemory)?;
    match &groups.map {
        SliceGroupMap::Interleaved(runs) => {
            let mut left = &mut map[..];
            for (group, &run) in runs.iter().enumerate().cycle() {
                let (cells, rest) = left.split_at_mut((run as usize).min(left.len()));
                cells.fill(group as u8);
                if rest.is_empty() {
                    break;
                }
                left = rest;
            }
        }
        SliceGroupMap::Dispersed => {
            for (i, cell) in (0..).zip(&mut map) {
                *cell = (((i % width) + (((i / width) * groups.count) >> 1)) % groups.count) as u8;
            }
        }
        SliceGroupMap::Foreground(corners) => {
            // The first groups are above the others.
            for (group, &[first, last]) in corners.iter().enumerate().rev() {
                let ([left, top], [right, bottom]) = ([first % width, first / width], [last % width, last / width]);
                if first > last || bottom >= height || left > right {
                    return Err(corrupt("invalid slice group"));
                }
                for y in top..=bottom {
                    let row = &mut map[(y * width) as usize..][..width as usize];
                    row[left as usize..=right as usize].fill(group as u8);
                }
            }
        }
        SliceGroupMap::Changing { kind, reversed, rate } => {
            let units = u64::from(change_cycle) * u64::from(*rate);
            let units = units.min(len as u64) as usize;
            let first_len = if *reversed { len - units } else { units };
            let first_group = u8::from(*reversed);
            let (width, height) = (width as usize, height as usize);
            match kind {
                ChangingMap::BoxOut => box_out(&mut map, width, height, *reversed, units),
                ChangingMap::Raster => {
                    let (first, second) = map.split_at_mut(first_len);
                    first.fill(first_group);
                    second.fill(1 - first_group);
                }
                ChangingMap::Wipe => {
                    for (i, cell) in map.iter_mut().enumerate() {
                        let is_first = i % width * height + i / width < first_len;
                        *cell = if is_first { first_group } else { 1 - first_group };
                    }
                }
            }
        }
        SliceGroupMap::Explicit(explicit) => {
            if explicit.len() != len || explicit.iter().any(|&group| group > last_group) {
                return Err(corrupt("invalid slice group map"));
            }
            map.copy_from_slice(explicit);
        }
    }
    Ok(map)
}

/// A spiral of `units` macroblocks from the center.
fn box_out(map: &mut [u8], width: usize, height: usize, reversed: bool, units: usize) {
    map.fill(1);
    let direction = usize::from(reversed);
    let (mut x, mut y) = ((width - direction) / 2, (height - direction) / 2);
    let [mut left, mut top, mut right, mut bottom] = [x, y, x, y];
    let (mut dx, mut dy) = (direction as isize - 1, direction as isize);
    let sign = 2 * direction as isize - 1;
    let mut done = 0;
    while done < units {
        let cell = &mut map[y * width + x];
        done += usize::from(*cell);
        *cell = 0;
        if dx == -1 && x == left {
            left = left.saturating_sub(1);
            x = left;
            (dx, dy) = (0, sign);
        } else if dx == 1 && x == right {
            right = (right + 1).min(width - 1);
            x = right;
            (dx, dy) = (0, -sign);
        } else if dy == -1 && y == top {
            top = top.saturating_sub(1);
            y = top;
            (dx, dy) = (-sign, 0);
        } else if dy == 1 && y == bottom {
            bottom = (bottom + 1).min(height - 1);
            y = bottom;
            (dx, dy) = (sign, 0);
        } else {
            x = x.wrapping_add_signed(dx);
            y = y.wrapping_add_signed(dy);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(count: u32, map: SliceGroupMap, width: u32, height: u32, change_cycle: u32) -> Vec<u8> {
        group_map(&SliceGroups { count, map }, width, height, change_cycle).expect("the map is valid")
    }

    fn changing(kind: ChangingMap, reversed: bool) -> SliceGroupMap {
        SliceGroupMap::Changing {
            kind,
            reversed,
            rate: 1,
        }
    }

    #[test]
    fn interleaved_and_dispersed_maps() {
        assert_eq!(
            map(2, SliceGroupMap::Interleaved(vec![2, 3]), 4, 3, 0),
            [0, 0, 1, 1, 1, 0, 0, 1, 1, 1, 0, 0]
        );
        assert_eq!(map(2, SliceGroupMap::Dispersed, 4, 2, 0), [0, 1, 0, 1, 1, 0, 1, 0]);
        assert_eq!(map(3, SliceGroupMap::Dispersed, 4, 2, 0), [0, 1, 2, 0, 1, 2, 0, 1]);
    }

    #[test]
    fn foreground_map() {
        assert_eq!(
            map(3, SliceGroupMap::Foreground(vec![[0, 5], [1, 10]]), 4, 3, 0),
            [0, 0, 1, 2, 0, 0, 1, 2, 2, 1, 1, 2]
        );
    }

    #[test]
    fn changing_maps() {
        assert_eq!(
            map(2, changing(ChangingMap::Raster, false), 3, 2, 2),
            [0, 0, 1, 1, 1, 1]
        );
        assert_eq!(map(2, changing(ChangingMap::Raster, true), 3, 2, 2), [1, 1, 1, 1, 0, 0]);
        assert_eq!(map(2, changing(ChangingMap::Wipe, false), 3, 2, 3), [0, 0, 1, 0, 1, 1]);
        // The spiral goes left, up, right, then down, or the other way.
        assert_eq!(
            map(2, changing(ChangingMap::BoxOut, false), 3, 3, 4),
            [0, 0, 1, 0, 0, 1, 1, 1, 1]
        );
        assert_eq!(
            map(2, changing(ChangingMap::BoxOut, true), 4, 4, 3),
            [1, 1, 1, 1, 1, 0, 1, 1, 1, 0, 0, 1, 1, 1, 1, 1]
        );
        for reversed in [false, true] {
            for units in 0..=35 {
                let map = map(2, changing(ChangingMap::BoxOut, reversed), 7, 5, units);
                assert_eq!(map.iter().filter(|&&group| group == 0).count(), units as usize);
            }
        }
    }

    #[test]
    fn invalid_maps_are_errors() {
        let is_error = |map| group_map(&SliceGroups { count: 2, map }, 4, 3, 0).is_err();
        assert!(is_error(SliceGroupMap::Foreground(vec![[0, 12]])));
        assert!(is_error(SliceGroupMap::Foreground(vec![[1, 4]])));
        assert!(is_error(SliceGroupMap::Explicit(vec![0; 11])));
        assert!(is_error(SliceGroupMap::Explicit(vec![2; 12])));
    }
}
