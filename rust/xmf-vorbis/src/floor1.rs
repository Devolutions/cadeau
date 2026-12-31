//! Floor of type 1: a curve made of lines.

use crate::bits::{bit_width, BitReader};
use crate::codebook::Codebook;
use crate::decibels::FROM_DECIBELS;
use crate::HeaderError;

/// The first two points are the ends. The others are in partitions.
const MAX_POINTS: usize = 65;

/// Marks a point that is on the line between its neighbors, so that it is not needed.
const UNUSED: i32 = 0x8000;

/// The height of each point, before the multiplier.
pub(crate) type Heights = [i32; MAX_POINTS];

#[derive(Clone, Debug)]
pub(crate) struct Floor1 {
    /// Class of each partition.
    partitions: Vec<Class>,
    multiplier: i32,
    /// Number of heights.
    range: i32,
    points: Vec<Point>,
    /// Indices of the points after the first one, from the left to the right.
    order: Vec<usize>,
}

#[derive(Clone, Debug, Default)]
struct Class {
    dimensions: usize,
    /// Bits that choose the codebook of each point.
    selector_bits: u32,
    selector_book: usize,
    books: Vec<Option<usize>>,
}

#[derive(Clone, Copy, Debug, Default)]
struct Point {
    x: i32,
    /// The nearest points among the ones before.
    left: usize,
    right: usize,
}

impl Class {
    fn parse(reader: &mut BitReader<'_>, book_count: usize) -> Option<Self> {
        let dimensions = reader.read_usize(3)? + 1;
        let selector_bits = reader.read(2)?;
        let selector_book = if selector_bits > 0 { reader.read_usize(8)? } else { 0 };
        let books = (0..1 << selector_bits).map(|_| reader.read_usize(8).map(|index| index.checked_sub(1)));
        let books: Vec<Option<usize>> = books.collect::<Option<_>>()?;
        let is_valid = selector_book < book_count && books.iter().flatten().all(|&index| index < book_count);
        is_valid.then_some(Self {
            dimensions,
            selector_bits,
            selector_book,
            books,
        })
    }
}

impl Floor1 {
    pub(crate) fn parse(reader: &mut BitReader<'_>, book_count: usize) -> Result<Self, HeaderError> {
        Self::try_parse(reader, book_count).ok_or(HeaderError::Invalid)
    }

    fn try_parse(reader: &mut BitReader<'_>, book_count: usize) -> Option<Self> {
        let partition_count = reader.read(5)?;
        let partitions = (0..partition_count).map(|_| reader.read_usize(4));
        let partitions: Vec<usize> = partitions.collect::<Option<_>>()?;
        let class_count = partitions.iter().max().map_or(0, |last| last + 1);
        let classes = (0..class_count).map(|_| Class::parse(reader, book_count));
        let classes: Vec<Class> = classes.collect::<Option<_>>()?;
        let partitions: Vec<Class> = partitions.iter().map(|&class| classes[class].clone()).collect();

        let multiplier = reader.read(2)? as i32 + 1;
        let x_bits = reader.read(4)?;
        let count = 2 + partitions.iter().map(|class| class.dimensions).sum::<usize>();
        if count > MAX_POINTS {
            return None;
        }
        let mut points = vec![Point::default(); count];
        points[1].x = 1 << x_bits;
        for i in 2..count {
            let x = reader.read(x_bits)? as i32;
            let before = 0..i;
            let left = before
                .clone()
                .filter(|&j| points[j].x <= x)
                .max_by_key(|&j| points[j].x)?;
            let right = before.filter(|&j| points[j].x > x).min_by_key(|&j| points[j].x)?;
            if points[left].x == x {
                return None; // A line would have no length.
            }
            points[i] = Point { x, left, right };
        }
        let mut order: Vec<usize> = (1..count).collect();
        order.sort_unstable_by_key(|&i| points[i].x);
        Some(Self {
            partitions,
            multiplier,
            range: [256, 128, 86, 64][multiplier as usize - 1],
            points,
            order,
        })
    }

    /// Reads the heights. Returns `None` if there is no sound, or not enough data.
    pub(crate) fn read(&self, reader: &mut BitReader<'_>, books: &[Codebook], heights: &mut Heights) -> Option<()> {
        if !reader.read_flag()? {
            return None;
        }
        let bits = bit_width(self.range as u32 - 1);
        // As in libvorbis, the end of the packet only matters if something else must be read.
        heights[0] = reader.read(bits).map_or(-1, |height| height as i32);
        heights[1] = reader.read(bits).map_or(-1, |height| height as i32);
        let mut rest = &mut heights[2..];
        for class in &self.partitions {
            let mut selector = match class.selector_bits {
                0 => 0,
                _ => books[class.selector_book].read_entry(reader)?,
            };
            let (partition, after) = rest.split_at_mut(class.dimensions);
            for height in partition {
                let book = class.books[selector as usize & (class.books.len() - 1)];
                selector >>= class.selector_bits;
                *height = match book {
                    Some(book) => books[book].read_entry(reader)? as i32,
                    None => 0,
                };
            }
            rest = after;
        }

        for i in 2..self.points.len() {
            let Point { x, left, right } = self.points[i];
            let predicted = self.predict(heights, left, right, x);
            let value = heights[i];
            if value == 0 {
                heights[i] = predicted | UNUSED;
                continue;
            }
            let above = self.range - predicted;
            let below = predicted;
            let offset = if value >= 2 * above.min(below) {
                if above > below {
                    value - below
                } else {
                    above - value - 1
                }
            } else if value & 1 != 0 {
                -((value + 1) >> 1)
            } else {
                value >> 1
            };
            heights[i] = (predicted + offset) & (UNUSED - 1);
            heights[left] &= UNUSED - 1;
            heights[right] &= UNUSED - 1;
        }
        Some(())
    }

    /// The height at `x` of the line between two points.
    fn predict(&self, heights: &Heights, left: usize, right: usize, x: i32) -> i32 {
        let (x0, x1) = (self.points[left].x, self.points[right].x);
        let (y0, y1) = (heights[left] & (UNUSED - 1), heights[right] & (UNUSED - 1));
        let offset = (y1 - y0).abs() * (x - x0) / (x1 - x0);
        if y1 < y0 {
            y0 - offset
        } else {
            y0 + offset
        }
    }

    /// Multiplies the spectrum of a block, or its start, by the curve.
    pub(crate) fn apply(&self, heights: &Heights, spectrum: &mut [f32]) {
        let to_index = |height: i32| (height * self.multiplier).clamp(0, 255);
        let mut x0 = 0;
        let mut y0 = to_index(heights[0]);
        for &i in &self.order {
            let height = heights[i];
            if height & (UNUSED - 1) != height {
                continue;
            }
            let x1 = self.points[i].x;
            let y1 = to_index(height);
            multiply_by_line(spectrum, [x0, x1], [y0, y1]);
            (x0, y0) = (x1, y1);
            if x0 as usize >= spectrum.len() {
                return;
            }
        }
        for value in &mut spectrum[x0 as usize..] {
            *value *= FROM_DECIBELS[y0 as usize & 255];
        }
    }
}

/// Multiplies the values from `x[0]` to `x[1]` by a line in decibels.
fn multiply_by_line(spectrum: &mut [f32], x: [i32; 2], y: [i32; 2]) {
    let end = spectrum.len().min(x[1] as usize);
    let Some(spectrum) = spectrum.get_mut(x[0] as usize..end) else {
        return;
    };
    let run = x[1] - x[0];
    let rise = y[1] - y[0];
    let base = rise / run;
    let step = if rise < 0 { base - 1 } else { base + 1 };
    let remainder = rise.abs() - (base * run).abs();
    let mut y = y[0];
    let mut error = 0;
    for value in spectrum {
        *value *= FROM_DECIBELS[y as usize & 255];
        error += remainder;
        if error >= run {
            error -= run;
            y += step;
        } else {
            y += base;
        }
    }
}
