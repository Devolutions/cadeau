//! What changed between two pictures: the parts that moved, the scrolling and the new scenes.

use super::distortion::sad;
use super::picture::Picture;

/// Difference of an 8x8 block that moved.
const MOVED: i32 = 320;
/// Rows that must be the same on both sides of the one that is searched.
const CHECKED_ROWS: i32 = 25;
/// Longest scrolling, in samples.
const MAX_SCROLL: i32 = 511;

/// How an 8x8 block of a screen moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Motion {
    #[default]
    Unknown,
    Still,
    /// Like the whole screen.
    Scrolled,
}

/// How different a picture is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Change {
    Small,
    Medium,
    /// It is another scene.
    Large,
}

/// The differences with a picture.
#[derive(Debug, Clone, Copy)]
pub(super) struct Comparison {
    pub(super) change: Change,
    /// Sum of the differences.
    pub(super) complexity: i64,
    /// Number of 8x8 blocks that moved.
    pub(super) moved: i32,
}

impl Comparison {
    fn new(complexity: i64, moved: i32, count: usize, large: f32) -> Self {
        let threshold = |ratio: f32| (f64::from(ratio * count as f32 + 0.5) + 1e-6) as i32;
        let change = if moved >= threshold(large) {
            Change::Large
        } else if moved >= threshold(0.5) {
            Change::Medium
        } else {
            Change::Small
        };
        Comparison {
            change,
            complexity,
            moved,
        }
    }
}

/// The best reference so far.
#[derive(Debug, Clone, Copy)]
pub(super) struct Judgement {
    /// Its number.
    pub(super) reference: Option<usize>,
    quantizer: i32,
    /// Complexities that another reference must be under, or not above if its quantizer is better.
    much_lower: i64,
    similar: i64,
}

impl Default for Judgement {
    fn default() -> Self {
        Judgement {
            reference: None,
            quantizer: i32::MAX,
            much_lower: i32::MAX.into(),
            similar: i32::MAX.into(),
        }
    }
}

impl Judgement {
    /// Takes this reference if it is better, and returns whether it is. `quantizer` is its average quantizer.
    pub(super) fn judge(&mut self, number: usize, comparison: &Comparison, quantizer: i32, is_last: bool) -> bool {
        let complexity = comparison.complexity;
        let is_better = if is_last {
            complexity < self.similar
        } else {
            complexity < self.much_lower || (complexity <= self.similar && quantizer < self.quantizer)
        };
        if is_better {
            let part = |ratio: f64| i64::from((complexity as f64 * ratio) as i32);
            *self = Judgement {
                reference: Some(number),
                quantizer,
                much_lower: part(0.8),
                similar: part(1.1),
            };
        }
        is_better
    }
}

/// Compares two pictures of a video.
pub(super) fn compare_video(source: &Picture, reference: &Picture) -> Comparison {
    let mut moved = 0;
    let count = for_each_block(source, reference, |_, [a, b], stride, _| {
        moved += i32::from(sad::<8, 8>(a, stride, b, stride) > MOVED);
    });
    Comparison::new(0, moved, count, 0.85)
}

/// Compares two pictures of a screen, and writes the motion of the 8x8 blocks.
pub(super) fn compare_screens(
    source: &Picture,
    reference: &Picture,
    scroll: Option<[i32; 2]>,
    motion: &mut [Motion],
) -> Comparison {
    let plane = &reference.planes[0];
    let (width, height) = (plane.width() as i32, plane.height() as i32);
    let mut complexity = 0;
    let mut moved = 0;
    let count = for_each_block(source, reference, |index, [a, b], stride, [x, y]| {
        let difference = sad::<8, 8>(a, stride, b, stride);
        motion[index] = if difference == 0 {
            Motion::Still
        } else {
            let scrolled = scroll.filter(|scroll| {
                let (x, y) = (x as i32 + scroll[0], y as i32 + scroll[1]);
                (scroll[0] == 0 || scroll[1] == 0) && (0..=width - 8).contains(&x) && (0..=height - 8).contains(&y) && {
                    let scrolled = &plane.samples()[plane.position(x as usize, y as usize)..];
                    sad::<8, 8>(a, stride, scrolled, stride) == 0
                }
            });
            if scrolled.is_some() {
                Motion::Scrolled
            } else {
                complexity += i64::from(difference);
                moved += i32::from(difference > MOVED);
                Motion::Unknown
            }
        };
    });
    Comparison::new(complexity, moved, count, 0.8)
}

/// Calls a function with the index of each 8x8 block, its samples in both pictures, the stride and its position.
/// Returns the number of blocks.
fn for_each_block(
    source: &Picture,
    reference: &Picture,
    mut each: impl FnMut(usize, [&[u8]; 2], usize, [usize; 2]),
) -> usize {
    let (a, b) = (&source.planes[0], &reference.planes[0]);
    let (columns, rows) = (a.width() / 8, a.height() / 8);
    for index in 0..columns * rows {
        let (x, y) = (index % columns * 8, index / columns * 8);
        let at = a.position(x, y);
        each(index, [&a.samples()[at..], &b.samples()[at..]], a.stride(), [x, y]);
    }
    columns * rows
}

/// Finds by how much a screen scrolled, up to `limit` samples. A result of zero is also possible.
pub(super) fn find_scroll(source: &Picture, reference: &Picture, limit: i32) -> Option<[i32; 2]> {
    let plane = &source.planes[0];
    let (width, height) = (plane.width() as i32, plane.height() as i32);
    let border = height >> 4;
    let region_width = (width - 2 * border) / 3;
    if region_width < 2 {
        return None;
    }
    let mut found = None;
    for region in 0..9 {
        let columns = region_width / 2;
        let x = border + region % 3 * region_width + columns / 2;
        let y = -height * 7 / 48 + region / 3 * (height * 5 / 24);
        let region = Region {
            source,
            reference,
            x,
            columns,
            y,
            rows: (height * 7) >> 3,
            height,
        };
        found = region.find_scroll();
        if found.is_some_and(|y| y != 0) {
            break;
        }
    }
    found.map(|y| [0, y.max(-limit).min(limit)])
}

/// A part of the pictures where the scrolling is searched. It can start and end outside.
struct Region<'a> {
    source: &'a Picture,
    reference: &'a Picture,
    x: i32,
    columns: i32,
    y: i32,
    rows: i32,
    /// Height of the pictures.
    height: i32,
}

impl Region<'_> {
    fn row<'a>(&self, picture: &'a Picture, y: i32) -> &'a [u8] {
        let plane = &picture.planes[0];
        // openh264 always compares at least 12 columns.
        &plane.samples()[plane.position(self.x as usize, y as usize)..][..self.columns.max(12) as usize]
    }

    /// Whether the rows of the source from `source_y` are the same as those of the reference from `reference_y`.
    fn are_same(&self, source_y: i32, reference_y: i32, count: i32) -> bool {
        (0..count).all(|i| self.row(self.source, source_y + i) == self.row(self.reference, reference_y + i))
    }

    /// The row closest to the middle with enough details.
    fn row_with_details(&self) -> Option<i32> {
        let middle = self.y + self.rows / 2;
        (0..self.rows / 2)
            .flat_map(|distance| [middle + distance, middle - distance])
            .filter(|y| (0..self.height).contains(y))
            .find(|&y| has_details(&self.row(self.source, y)[..self.columns as usize]))
    }

    fn find_scroll(&self) -> Option<i32> {
        let tested = self.row_with_details()?;
        let first = self.y.max(0);
        let last = (self.y + self.rows - 1).min(self.height - 1);
        let longest = (tested - first - 1).max(last - tested).min(MAX_SCROLL);
        for distance in 0..=longest {
            let below = tested + distance;
            if below <= last && self.are_same(tested, below, 1) {
                let after = (last - below).min(CHECKED_ROWS);
                let count = (tested - first + after).min(2 * CHECKED_ROWS);
                let before = count - after;
                if self.are_same(tested - before, below - before, count) {
                    return Some(distance);
                }
            }
            let above = tested - distance - 1;
            if above >= first && self.are_same(tested, above, 1) {
                let before = (above - first).min(CHECKED_ROWS);
                let count = (last - tested + before).min(2 * CHECKED_ROWS);
                if self.are_same(tested - before, above - before, count) {
                    return Some(-distance - 1);
                }
            }
        }
        None
    }
}

/// Whether a row has enough colors to be recognized.
fn has_details(row: &[u8]) -> bool {
    let mut colors = [row[0]; 3];
    let mut count = 1;
    let mut changes = 0;
    let mut last = row[0];
    for samples in row.chunks(16) {
        if samples == &[last; 16][..samples.len()] {
            continue;
        }
        for &sample in samples {
            changes += u32::from(sample != last);
            last = sample;
            if !colors.contains(&sample) {
                if count == colors.len() {
                    return true;
                }
                colors[count] = sample;
                count += 1;
            }
        }
    }
    count > 1 && changes > 3
}
