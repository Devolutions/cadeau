//! Sums of the samples of the blocks along a column or a row of macroblocks.
//!
//! The difference between two blocks is at least the difference between their sums. So the search along a line does not
//! need to compare the samples of most blocks.

use wide::u16x8;
use xmf_vp9_avx2::Avx2;

use super::lines_avx2::{Next, STEP};
use crate::common::memory::filled;
use crate::common::plane::Plane;

/// Side of the blocks.
const SIDE: usize = 8;
/// The first position of a line, before the start of the picture.
const START: usize = 16;
/// How much longer than the picture a line is. The search can always read [`STEP`] positions after a useful
/// one, and as many 8 positions further.
const MARGIN: usize = START + 24;

/// Sums of the blocks of 8x8 along two lines next to each other.
pub(super) type Lines<'a> = [&'a [u16]; 2];

/// The lines of a picture, which are only calculated when they are needed.
#[derive(Debug, Clone, Default)]
pub(super) struct LineSums {
    /// Two lines for each column of macroblocks. They are empty until they are needed.
    columns: Vec<Vec<u16>>,
    /// Two lines for a row of macroblocks.
    row: Vec<u16>,
    ready_row: Option<usize>,
    /// Sums of the columns of a block.
    buffer: Vec<u16>,
    /// Whether some lines were not calculated because there was not enough memory.
    pub(super) is_out_of_memory: bool,
}

impl LineSums {
    /// The blocks at the left and at the right of a column of macroblocks. The first ones are 16 rows above the picture.
    ///
    /// Returns `None` if there is not enough memory.
    pub(super) fn column(&mut self, plane: &Plane, mb_x: usize) -> Option<Lines<'_>> {
        let len = plane.height() + MARGIN;
        if self.columns.is_empty() {
            let columns = filled(Vec::new(), plane.width() / 16);
            self.is_out_of_memory |= columns.is_none();
            self.columns = columns?;
        }
        let lines = &mut self.columns[mb_x];
        let is_ready = !lines.is_empty();
        if !is_ready {
            let new = filled(0, 2 * len);
            self.is_out_of_memory |= new.is_none();
            *lines = new?;
        }
        let (left, right) = lines.split_at_mut(len);
        if !is_ready {
            let start = plane.position_with_border(16 * mb_x as isize, -(START as isize));
            let mut rows = plane.samples()[start..].chunks(plane.stride()).map(|row| {
                let sum = |half: &[u8]| half.iter().map(|&sample| u16::from(sample)).sum::<u16>();
                [sum(&row[..SIDE]), sum(&row[SIDE..2 * SIDE])]
            });
            // The last rows, and the one to add.
            let mut last = [[0; 2]; SIDE];
            let mut sums = [0u16; 2];
            for (row, new) in last.iter_mut().zip(&mut rows) {
                *row = new;
                sums = [sums[0] + new[0], sums[1] + new[1]];
            }
            let count = len - SIDE;
            for (y, ((left, right), new)) in left.iter_mut().zip(&mut *right).zip(rows).take(count).enumerate() {
                [*left, *right] = sums;
                let old = std::mem::replace(&mut last[y % SIDE], new);
                sums = [sums[0] + new[0] - old[0], sums[1] + new[1] - old[1]];
            }
        }
        Some([left, right])
    }

    /// The blocks at the top and at the bottom of a row of macroblocks. The first ones are 16 columns before the picture.
    ///
    /// Returns `None` if there is not enough memory.
    pub(super) fn row(&mut self, plane: &Plane, mb_y: usize) -> Option<Lines<'_>> {
        let len = plane.width() + MARGIN;
        if self.row.is_empty() {
            let new = filled(0, 2 * len).zip(filled(0, len));
            self.is_out_of_memory |= new.is_none();
            (self.row, self.buffer) = new?;
        }
        let (top, bottom) = self.row.split_at_mut(len);
        if self.ready_row != Some(mb_y) {
            self.ready_row = Some(mb_y);
            for (part, sums) in [&mut *top, &mut *bottom].into_iter().enumerate() {
                let start = plane.position_with_border(-(START as isize), (16 * mb_y + SIDE * part) as isize);
                self.buffer.fill(0);
                for row in plane.samples()[start..].chunks(plane.stride()).take(SIDE) {
                    for (sum, &sample) in self.buffer.iter_mut().zip(row) {
                        *sum += u16::from(sample);
                    }
                }
                sums_of_eight(&self.buffer, sums);
            }
        }
        Some([top, bottom])
    }
}

/// Writes the sums of eight values that follow each other. The last seven sums are not calculated.
pub(super) fn sums_of_eight(values: &[u16], sums: &mut [u16]) {
    let count = values.len().min(sums.len()) - 7;
    let values = &values[..count + 7];
    // Slices with the same length, so that the bounds are not checked again.
    let [a, b, c, d, e, f, g, h]: [&[u16]; 8] = std::array::from_fn(|i| &values[i..][..count]);
    for (i, sum) in sums[..count].iter_mut().enumerate() {
        *sum = a[i] + b[i] + c[i] + d[i] + e[i] + f[i] + g[i] + h[i];
    }
}

/// A search for the blocks of a line that can be closer than a limit.
pub(super) struct Candidates<'a> {
    lines: Lines<'a>,
    /// Sums of the block to search, for each line, and for the blocks 8 positions further.
    sums: [[u16; 2]; 2],
    /// Whether the block has 16 columns and 16 rows, rather than 8.
    is_large: bool,
}

impl<'a> Candidates<'a> {
    /// Searches a block of 16x16. `sums` has the sums of its parts for each line, then for the blocks 8 positions further.
    pub(super) fn large(lines: Lines<'a>, sums: [[u16; 2]; 2]) -> Self {
        Candidates {
            lines,
            sums,
            is_large: true,
        }
    }

    /// Searches a block of 8x8 with this sum in a line.
    pub(super) fn small(line: &'a [u16], sum: u16) -> Self {
        Candidates {
            lines: [line, line],
            sums: [[sum; 2]; 2],
            is_large: false,
        }
    }

    /// The next blocks from `start` that can have a difference below `limit`: the position of the first one that was
    /// tested, and a bit for each. Those from `end` do not count, but can have a bit. The positions are relative to the
    /// start of the picture.
    #[inline]
    pub(super) fn next(&self, start: i32, end: i32, limit: i32) -> Option<(i32, u32)> {
        if let Some(avx2) = Avx2::detect() {
            let index = |position: i32| (position + START as i32) as usize;
            let next = avx2.run(Next {
                lines: self.lines,
                sums: self.sums,
                is_large: self.is_large,
                start: index(start),
                end: index(end),
                limit: limit.clamp(0, 0xFFFF) as u16,
            });
            return next.map(|(at, mask)| (at as i32 - START as i32, mask));
        }
        (start..end)
            .step_by(8)
            .map(|position| (position, self.test(position, limit)))
            .find(|(_, mask)| *mask != 0)
    }

    /// How far the next search starts after a position of [`next`](Self::next).
    pub(super) fn step() -> i32 {
        if Avx2::detect().is_some() {
            STEP as i32
        } else {
            8
        }
    }

    /// Which of the eight blocks from `position` can have a difference below `limit`, from the lowest bit. `position` is
    /// relative to the start of the picture.
    #[inline(always)]
    fn test(&self, position: i32, limit: i32) -> u32 {
        let at = (position + START as i32) as usize;
        let difference = |line: usize, part: usize| {
            let sums: [u16; 8] = self.lines[line][at + SIDE * part..][..8]
                .try_into()
                .expect("eight sums");
            let (a, b) = (u16x8::new(sums), u16x8::splat(self.sums[part][line]));
            a.saturating_sub(b) | b.saturating_sub(a)
        };
        let mut least = difference(0, 0);
        if self.is_large {
            // At most 65280.
            least = least + difference(1, 0) + difference(0, 1) + difference(1, 1);
        }
        let limit = u16x8::splat(limit.clamp(0, 0xFFFF) as u16);
        let below: wide::i16x8 = bytemuck::cast(limit.saturating_sub(least));
        // A lane is zero when the difference is too large.
        !wide::CmpEq::cmp_eq(below, wide::i16x8::ZERO).move_mask() as u32 & 0xFF
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::test_samples;

    #[test]
    fn lines_have_the_sums_of_the_blocks() {
        for samples in test_samples(48 * 32) {
            let mut plane = Plane::new(48, 32, 32).expect("small plane");
            for (i, sample) in samples.into_iter().enumerate() {
                let position = plane.position(i % 48, i / 48);
                plane.samples_mut()[position] = sample;
            }
            plane.extend_borders();
            let sum = |x: isize, y: isize| -> u16 {
                (0..64)
                    .map(|i| u16::from(plane.samples()[plane.position_with_border(x + i % 8, y + i / 8)]))
                    .sum()
            };
            let mut lines = LineSums::default();
            for mb_x in [1, 2, 1] {
                let columns = lines.column(&plane, mb_x).expect("enough memory");
                for (part, line) in columns.into_iter().enumerate() {
                    for y in -16..32 + 8 {
                        let x = (16 * mb_x + 8 * part) as isize;
                        assert_eq!(line[(y + 16) as usize], sum(x, y), "column {mb_x}, {part}, {y}");
                    }
                }
            }
            for mb_y in [0, 1, 0] {
                let rows = lines.row(&plane, mb_y).expect("enough memory");
                for (part, line) in rows.into_iter().enumerate() {
                    for x in -16..48 + 8 {
                        let y = (16 * mb_y + 8 * part) as isize;
                        assert_eq!(line[(x + 16) as usize], sum(x, y), "row {mb_y}, {part}, {x}");
                    }
                }
            }
        }
    }

    #[test]
    fn candidates_are_below_the_limit() {
        let lines: [Vec<u16>; 2] = [0, 1].map(|i| (0..64).map(|x| ((x * 7919 + i * 31) % 16_321) as u16).collect());
        let sums = [[1000, 16_320], [0, 8000]];
        for limit in [-5, 0, 1, 9000, 20_000, 40_000, 65_280, 100_000] {
            let large = Candidates::large([&lines[0], &lines[1]], sums);
            let small = Candidates::small(&lines[1], 700);
            for position in -16..16 {
                for i in 0..8 {
                    let at = (position + 16 + i) as usize;
                    let difference =
                        |line: usize, part: usize| i32::from(lines[line][at + 8 * part].abs_diff(sums[part][line]));
                    let least = difference(0, 0) + difference(1, 0) + difference(0, 1) + difference(1, 1);
                    assert_eq!(large.test(position, limit) >> i & 1 != 0, least < limit.min(0xFFFF));
                    let next = large.next(position + i, position + i + 1, limit);
                    let is_first = next.is_some_and(|(start, mask)| start == position + i && mask & 1 != 0);
                    assert_eq!(is_first, least < limit.min(0xFFFF));
                    let least = i32::from(lines[1][at].abs_diff(700));
                    assert_eq!(small.test(position, limit) >> i & 1 != 0, least < limit.min(0xFFFF));
                    let mut found = Vec::new();
                    let mut start = position + i;
                    while let Some((first, mask)) = small.next(start, 16, limit) {
                        found.extend(
                            (0..32)
                                .filter(|i| mask >> i & 1 != 0)
                                .map(|i| first + i)
                                .filter(|at| *at < 16),
                        );
                        start = first + Candidates::step();
                    }
                    let is_below = |at: &i32| i32::from(lines[1][(at + 16) as usize].abs_diff(700)) < limit.min(0xFFFF);
                    assert_eq!(found, (position + i..16).filter(is_below).collect::<Vec<_>>());
                }
            }
        }
    }
}
