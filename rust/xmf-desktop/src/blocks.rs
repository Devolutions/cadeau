//! Sets of blocks of 16x16 pixels, the parts of an image that the packets change.

use core::ops::Range;

use xmf_color::Rect;

/// Side of a block. It is the one of the macroblocks of H.264.
pub(crate) const BLOCK: usize = 16;

/// Some blocks of an image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Blocks {
    columns: usize,
    rows: usize,
    /// Whether each block is in the set, row by row.
    is_in: Vec<bool>,
}

impl Blocks {
    /// An empty set for an image with this number of blocks.
    pub(crate) fn new(columns: usize, rows: usize) -> Self {
        Self {
            columns,
            rows,
            is_in: vec![false; columns * rows],
        }
    }

    /// An empty set for the same image.
    pub(crate) fn empty(&self) -> Self {
        Self::new(self.columns, self.rows)
    }

    /// The number of blocks of the image.
    pub(crate) fn area(&self) -> usize {
        self.is_in.len()
    }

    /// The position of a block, row by row.
    pub(crate) fn index(&self, column: usize, row: usize) -> usize {
        row * self.columns + column
    }

    pub(crate) fn is_empty(&self) -> bool {
        !self.is_in.contains(&true)
    }

    pub(crate) fn len(&self) -> usize {
        self.is_in.iter().filter(|&&is_in| is_in).count()
    }

    pub(crate) fn contains(&self, column: usize, row: usize) -> bool {
        self.is_in[row * self.columns + column]
    }

    pub(crate) fn set(&mut self, column: usize, row: usize, is_in: bool) {
        self.is_in[row * self.columns + column] = is_in;
    }

    pub(crate) fn fill(&mut self) {
        self.is_in.fill(true);
    }

    /// Adds the blocks that have pixels of a rectangle. The parts outside of the image are ignored.
    pub(crate) fn add_rect(&mut self, rect: Rect) {
        self.set_rect(rect, true);
    }

    /// Removes the blocks that have pixels of a rectangle.
    pub(crate) fn remove_rect(&mut self, rect: Rect) {
        self.set_rect(rect, false);
    }

    fn set_rect(&mut self, rect: Rect, is_in: bool) {
        let range = |start: usize, len: usize, count: usize| {
            let end = start.saturating_add(len).div_ceil(BLOCK).min(count);
            if len == 0 {
                0..0
            } else {
                start / BLOCK..end
            }
        };
        let columns = range(rect.x, rect.width, self.columns);
        if columns.is_empty() {
            return;
        }
        for row in range(rect.y, rect.height, self.rows) {
            self.is_in[row * self.columns..][columns.clone()].fill(is_in);
        }
    }

    /// Whether each block of the image is in the set, row by row.
    pub(crate) fn flags(&self) -> &[bool] {
        &self.is_in
    }

    /// The blocks, row by row.
    pub(crate) fn iter(&self) -> impl Iterator<Item = [usize; 2]> + '_ {
        let blocks = self.is_in.iter().enumerate().filter(|(_, &is_in)| is_in);
        blocks.map(|(i, _)| [i % self.columns, i / self.columns])
    }

    /// Adds blocks until the set needs at most `limit` rectangles, which must be at least 1.
    pub(crate) fn simplify(&mut self, limit: usize) {
        if self.rects().len() <= limit {
            return;
        }
        for row in self.is_in.chunks_mut(self.columns) {
            let first = row.iter().position(|&is_in| is_in);
            let last = row.iter().rposition(|&is_in| is_in);
            if let (Some(first), Some(last)) = (first, last) {
                row[first..=last].fill(true);
            }
        }
        if self.rects().len() > limit {
            self.fill();
        }
    }

    /// Rectangles that cover the set exactly, without overlapping. Their unit is a block.
    pub(crate) fn rects(&self) -> Vec<Rect> {
        let mut complete = Vec::new();
        // The rectangles that end at the previous row, by column.
        let mut growing: Vec<Rect> = Vec::new();
        for (y, row) in self.is_in.chunks(self.columns).enumerate() {
            let mut above = growing.into_iter().peekable();
            growing = Vec::new();
            for run in runs(row) {
                while let Some(rect) = above.next_if(|rect| rect.x < run.start) {
                    complete.push(rect);
                }
                let same = above.next_if(|rect| (rect.x, rect.width) == (run.start, run.len()));
                growing.push(match same {
                    Some(rect) => Rect {
                        height: rect.height + 1,
                        ..rect
                    },
                    None => Rect {
                        x: run.start,
                        y,
                        width: run.len(),
                        height: 1,
                    },
                });
            }
            complete.extend(above);
        }
        complete.extend(growing);
        complete
    }
}

/// The groups of neighbours in a row.
fn runs(row: &[bool]) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut x = 0;
    core::iter::from_fn(move || {
        let start = x + row[x..].iter().position(|&is_in| is_in)?;
        let len = row[start..].iter().position(|&is_in| !is_in);
        x = len.map_or(row.len(), |len| start + len);
        Some(start..x)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A set from rows of `#` and `.`.
    fn blocks(rows: &[&str]) -> Blocks {
        let mut blocks = Blocks::new(rows[0].len(), rows.len());
        for (y, row) in rows.iter().enumerate() {
            row.bytes()
                .enumerate()
                .for_each(|(x, byte)| blocks.set(x, y, byte == b'#'));
        }
        blocks
    }

    fn rect(x: usize, y: usize, width: usize, height: usize) -> Rect {
        Rect { x, y, width, height }
    }

    #[test]
    fn rects_join_the_same_runs() {
        let blocks = blocks(&["##.#", "##.#", ".#.#", "####"]);
        let mut rects = blocks.rects();
        rects.sort_by_key(|rect| (rect.y, rect.x));
        assert_eq!(
            rects,
            [rect(0, 0, 2, 2), rect(3, 0, 1, 3), rect(1, 2, 1, 1), rect(0, 3, 4, 1)]
        );
    }

    /// The rectangles have each block once, whatever the set is.
    #[test]
    fn rects_cover_the_set() {
        let mut state = 1u32;
        for (columns, rows) in [(1, 1), (7, 5), (5, 40), (33, 2)] {
            for density in 1..8 {
                let mut set = Blocks::new(columns, rows);
                for i in 0..columns * rows {
                    state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    set.set(i % columns, i / columns, state >> 16 & 7 < density);
                }
                let mut covered = Blocks::new(columns, rows);
                for rect in set.rects() {
                    for y in rect.y..rect.y + rect.height {
                        for x in rect.x..rect.x + rect.width {
                            assert!(!covered.contains(x, y));
                            covered.set(x, y, true);
                        }
                    }
                }
                assert_eq!(covered, set);
                let mut simple = set.clone();
                for limit in [rows, 1] {
                    simple.simplify(limit);
                    assert!(simple.rects().len() <= limit);
                    assert!(set.iter().all(|[x, y]| simple.contains(x, y)));
                }
            }
        }
    }

    #[test]
    fn a_rect_adds_the_blocks_that_it_touches() {
        let add = |rect| {
            let mut blocks = Blocks::new(4, 3);
            blocks.add_rect(rect);
            blocks
        };
        assert_eq!(add(rect(15, 16, 2, 16)), blocks(&["....", "##..", "...."]));
        assert_eq!(add(rect(16, 0, 16, 17)), blocks(&[".#..", ".#..", "...."]));
        assert_eq!(add(rect(40, 40, usize::MAX, 500)), blocks(&["....", "....", "..##"]));
        for outside in [
            rect(64, 0, 9, 9),
            rect(500, 0, 9, 9),
            rect(20, 20, 0, 9),
            rect(20, 20, 9, 0),
        ] {
            assert!(add(outside).is_empty());
        }
    }
}
