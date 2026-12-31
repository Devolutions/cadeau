//! Pictures with few colors.

use super::simd::matching_len;
use super::transform::sub_pixels;
use crate::error::OutOfMemory;
use crate::memory;

pub(super) const MAX_COLORS: usize = 256;

/// From this number of colors, a transparent black at the end need not be stored.
pub(super) const MIN_TRIMMED: usize = 18;

/// Order of the colors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Order {
    /// By value, with transparent black at the end.
    Sorted,
    /// From each color to the nearest one.
    SmallSteps,
    /// Colors that are often near in the picture are near.
    Neighbors,
}

/// Colors with numbers.
struct ColorTable([Option<(u32, u8)>; Self::LEN]);

impl ColorTable {
    const LEN: usize = MAX_COLORS * 4;

    fn new() -> Self {
        Self([None; Self::LEN])
    }

    /// Returns the entry of a color, or an empty one. There must be fewer colors than entries.
    #[inline]
    fn entry(&mut self, color: u32) -> &mut Option<(u32, u8)> {
        let mut index = (color.wrapping_mul(0x1e35_a7bd) >> 22) as usize;
        while self.0[index].is_some_and(|(other, _)| other != color) {
            index = (index + 1) % Self::LEN;
        }
        &mut self.0[index]
    }
}

/// Returns the colors of a picture, sorted by value, or `None` if there are too many.
pub(super) fn colors(argb: &[u32]) -> Option<Vec<u32>> {
    let mut table = ColorTable::new();
    let mut colors = Vec::with_capacity(MAX_COLORS);
    let mut rest = argb;
    while let Some(&color) = rest.first() {
        let entry = table.entry(color);
        if entry.is_none() {
            if colors.len() == MAX_COLORS {
                return None;
            }
            *entry = Some((color, 0));
            colors.push(color);
        }
        // Most pixels are the same as the previous one.
        rest = &rest[1 + matching_len(rest, &rest[1..], rest.len() - 1)..];
    }
    colors.sort_unstable();
    Some(colors)
}

/// Puts sorted colors in another order.
pub(super) fn reorder(sorted: &[u32], order: Order, argb: &[u32], width: usize) -> Result<Vec<u32>, OutOfMemory> {
    Ok(match order {
        Order::Sorted => {
            let mut colors = sorted.to_vec();
            if sorted[0] == 0 && sorted.len() >= MIN_TRIMMED {
                colors.rotate_left(1);
            }
            colors
        }
        Order::SmallSteps => with_small_steps(sorted),
        Order::Neighbors => with_neighbors(sorted, argb, width)?,
    })
}

/// Whether a component of the colors increases and decreases.
fn has_changing_steps(colors: &[u32]) -> bool {
    let mut previous = 0;
    let (mut increases, mut decreases) = ([false; 3], [false; 3]);
    for &color in colors {
        let [blue, green, red, _] = sub_pixels(color, previous).to_le_bytes();
        for (i, step) in [blue, green, red].into_iter().enumerate() {
            increases[i] |= (1..0x80).contains(&step);
            decreases[i] |= step >= 0x80;
        }
        previous = color;
    }
    increases
        .iter()
        .zip(decreases)
        .any(|(&increases, decreases)| increases && decreases)
}

fn with_small_steps(sorted: &[u32]) -> Vec<u32> {
    let mut colors = sorted.to_vec();
    if !has_changing_steps(sorted) {
        return colors;
    }
    let mut len = colors.len();
    if len >= MIN_TRIMMED && colors[0] == 0 {
        len -= 1;
        colors.swap(0, len);
    }
    let mut previous = 0;
    for first in 0..len {
        let distance = |color: u32| {
            let step = sub_pixels(color, previous).to_le_bytes();
            let [blue, green, red, alpha] = step.map(|step| u32::from(step.min(step.wrapping_neg())));
            9 * (blue + green + red) + alpha
        };
        let nearest = (first..len).min_by_key(|&i| distance(colors[i])).unwrap_or(first);
        colors.swap(first, nearest);
        previous = colors[first];
    }
    colors
}

/// The method of Zeng, with the changes of Pinho and Neves.
fn with_neighbors(sorted: &[u32], argb: &[u32], width: usize) -> Result<Vec<u32>, OutOfMemory> {
    let len = sorted.len();
    if len <= 1 {
        return Ok(sorted.to_vec());
    }
    // How often two colors are neighbors.
    let mut counts = memory::zeros::<u32>(len * len)?;
    let mut above = memory::zeros::<u8>(width)?;
    let mut previous = (argb[0], index_of(sorted, argb[0]));
    for (y, row) in argb.chunks_exact(width).enumerate() {
        let mut left = None;
        for (&pixel, above) in row.iter().zip(&mut above) {
            if pixel != previous.0 {
                previous = (pixel, index_of(sorted, pixel));
            }
            let index = previous.1;
            let mut add = |other: usize| {
                if other != index {
                    counts[index * len + other] += 1;
                    counts[other * len + index] += 1;
                }
            };
            if let Some(left) = left {
                add(left);
            }
            if y > 0 {
                add(usize::from(*above));
            }
            *above = index as u8;
            left = Some(index);
        }
    }
    let count = |a: usize, b: usize| counts[a * len + b];

    // The first of the largest values.
    let largest = |value: &dyn Fn(usize) -> u32| (0..len).rev().max_by_key(|&i| value(i)).unwrap_or(0);
    let start = largest(&|a| (0..len).map(|b| count(a, b)).sum());
    let second = largest(&|b| count(start, b));
    let mut order = std::collections::VecDeque::with_capacity(len);
    order.extend([start, second]);
    let mut left: Vec<(usize, u32)> = (0..len)
        .filter(|&color| color != start && color != second)
        .map(|color| (color, count(color, start) + count(color, second)))
        .collect();
    while !left.is_empty() {
        let best = (0..left.len()).rev().max_by_key(|&i| left[i].1).unwrap_or(0);
        let (color, _) = left.swap_remove(best);
        let last = order.len() as i32 - 1;
        let weights = (0..).map(|i| last - 2 * i);
        let delta = order.iter().zip(weights).fold(0i32, |sum, (&other, weight)| {
            sum.wrapping_add(weight.wrapping_mul(count(color, other) as i32))
        });
        if delta > 0 {
            order.push_front(color);
        } else {
            order.push_back(color);
        }
        for (other, sum) in &mut left {
            *sum += count(color, *other);
        }
    }
    Ok(order.into_iter().map(|index| sorted[index]).collect())
}

fn index_of(sorted: &[u32], color: u32) -> usize {
    sorted.binary_search(&color).unwrap_or(0)
}

/// Number of pixels in a byte, as a logarithm.
pub(super) fn packing_bits(colors: usize) -> u32 {
    match colors {
        0..=2 => 3,
        3..=4 => 2,
        5..=16 => 1,
        _ => 0,
    }
}

/// Replaces the pixels by the positions of their colors, in the green component. A pixel can have several positions.
pub(super) fn apply(argb: &[u32], width: usize, colors: &[u32]) -> Result<Vec<u32>, OutOfMemory> {
    let mut table = ColorTable::new();
    for (&color, position) in colors.iter().zip(0..=255) {
        table.entry(color).get_or_insert((color, position));
    }
    let packing = packing_bits(colors.len());
    let per_pixel = 1 << packing;
    let position_len = 8 >> packing;
    let mut result = memory::with_room(width.div_ceil(per_pixel) * (argb.len() / width))?;
    let mut previous = (!argb[0], 0);
    // What is stored for pixels that are all the same as the previous one.
    let mut repeated = 0;
    let repetition = (0..per_pixel).fold(0, |bits, i| bits | 0x100 << (position_len * i));
    for row in argb.chunks_exact(width) {
        for pixels in row.chunks(per_pixel) {
            let difference = pixels.iter().fold(0, |all, pixel| all | (pixel ^ previous.0));
            if difference == 0 && pixels.len() == per_pixel {
                result.push(repeated);
                continue;
            }
            let mut packed = 0xff00_0000;
            for (&pixel, i) in pixels.iter().zip(0..) {
                if pixel != previous.0 {
                    previous = (pixel, table.entry(pixel).map_or(0, |(_, position)| position.into()));
                    repeated = 0xff00_0000 | (previous.1 * repetition);
                }
                packed |= previous.1 << (8 + position_len * i);
            }
            result.push(packed);
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_are_all_kept() {
        let argb: Vec<u32> = (0..4000u32).map(|i| (i * i % 97).wrapping_mul(0x0123_4567)).collect();
        let sorted = colors(&argb).expect("there are few colors");
        assert!(sorted.windows(2).all(|pair| pair[0] < pair[1]));
        for order in [Order::Sorted, Order::SmallSteps, Order::Neighbors] {
            let mut colors = reorder(&sorted, order, &argb, 50).expect("there is enough memory");
            let positions = apply(&argb, 50, &colors).expect("there is enough memory");
            let pixels = positions.iter().map(|position| colors[(position >> 8 & 0xff) as usize]);
            assert!(pixels.eq(argb.iter().copied()), "{order:?}");
            colors.sort_unstable();
            assert_eq!(colors, sorted, "{order:?}");
        }
    }

    #[test]
    fn many_colors_are_refused() {
        let argb: Vec<u32> = (0..257).collect();
        assert!(colors(&argb).is_none());
        assert_eq!(colors(&argb[1..]).map(|colors| colors.len()), Some(256));
    }
}
