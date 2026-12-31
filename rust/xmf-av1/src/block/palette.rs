//! Palettes: sections 5.11.46, 5.11.49 and 5.11.50 of the specification.

use super::tile::Neighbours;
use super::{Block, Coder, TileCoder};
use crate::entropy::Cdf;
use crate::memory::{filled, OutOfMemory};
use crate::types::IntraMode;

/// Colours of a palette.
pub const MAX_COLOURS: usize = 8;

/// Side of the largest block with a palette.
const MAX_SIDE: usize = 64;

/// Colour of each sample of a block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColourMap(Vec<u8>);

impl ColourMap {
    pub fn new() -> Result<Self, OutOfMemory> {
        filled(0, MAX_SIDE * MAX_SIDE).map(Self)
    }

    /// Distance between the rows.
    pub const STRIDE: usize = MAX_SIDE;

    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.0
    }
}

/// The colours around, sorted: `get_palette_cache()`.
struct ColourCache {
    colours: [u16; 2 * MAX_COLOURS],
    count: usize,
}

impl ColourCache {
    fn new(above: &[u16], left: &[u16]) -> Self {
        let mut colours = [0; 2 * MAX_COLOURS];
        let mut count = 0;
        let (mut above, mut left) = (above.iter().peekable(), left.iter().peekable());
        loop {
            let next = match (above.peek(), left.peek()) {
                (Some(a), Some(b)) if b < a => left.next(),
                (Some(_), _) => above.next(),
                (None, _) => left.next(),
            };
            let Some(&colour) = next else { break };
            if count == 0 || colours[count - 1] != colour {
                colours[count] = colour;
                count += 1;
            }
        }
        Self { colours, count }
    }
}

/// Number of bits for numbers below a limit: `CeilLog2()`.
fn bit_count(limit: u32) -> u32 {
    if limit < 2 {
        0
    } else {
        (limit - 1).ilog2() + 1
    }
}

/// Codes the sorted colours of luma or of U. They have to differ by at least `min_step`.
fn code_sorted_colours<C: Coder>(
    coder: &mut C,
    colours: &mut [u16],
    cache: &ColourCache,
    bit_depth: u32,
    min_step: u32,
) {
    let mut given = [0; MAX_COLOURS];
    given[..colours.len()].copy_from_slice(colours);
    let given = &given[..colours.len()];

    let mut index = 0;
    let mut is_cached = [false; MAX_COLOURS];
    for &colour in &cache.colours[..cache.count] {
        if index == colours.len() {
            break;
        }
        let position = if C::IS_READER {
            None
        } else {
            given.iter().position(|other| *other == colour)
        };
        if coder.bit(position.is_some()) {
            colours[index] = colour;
            index += 1;
            if let Some(position) = position {
                is_cached[position] = true;
            }
        }
    }

    // The other ones.
    let mut others = [0; MAX_COLOURS];
    let new_colours = given.iter().zip(&is_cached).filter(|(_, is_cached)| !**is_cached);
    for (other, (&colour, _)) in others.iter_mut().zip(new_colours) {
        *other = u32::from(colour);
    }
    let first_new = index;
    let largest = (1 << bit_depth) - 1;
    let mut bits = bit_depth;
    for index in first_new..colours.len() {
        let given = others[index - first_new];
        if index == first_new {
            colours[index] = coder.bits(bit_depth, given) as u16;
            if index + 1 < colours.len() {
                // The writer takes enough bits for the largest step.
                let steps = others[..colours.len() - first_new]
                    .windows(2)
                    .map(|pair| pair[1].wrapping_sub(pair[0]));
                let largest_step = if C::IS_READER {
                    0
                } else {
                    steps.max().unwrap_or(0).wrapping_sub(min_step)
                };
                let min_bits = bit_depth - 3;
                let extra = bit_count(largest_step.wrapping_add(1)).saturating_sub(min_bits);
                bits = min_bits + coder.bits(2, extra);
            }
            continue;
        }
        let previous = u32::from(colours[index - 1]);
        let step = min_step + coder.bits(bits, given.wrapping_sub(previous).wrapping_sub(min_step));
        let colour = (previous + step).min(largest);
        colours[index] = colour as u16;
        bits = bits.min(bit_count(largest + 1 - colour - min_step.min(largest + 1 - colour)));
    }
    colours.sort_unstable();
}

/// Codes the colours of V, which are in any order.
fn code_v_colours<C: Coder>(coder: &mut C, colours: &mut [u16], bit_depth: u32) {
    let limit = 1i32 << bit_depth;
    let min_bits = bit_depth - 4;
    let mut given = [0; MAX_COLOURS];
    given[..colours.len()].copy_from_slice(colours);
    let given = &given[..colours.len()];

    // The shortest way between two colours, which can go through 0.
    let step = |from: u16, to: u16| {
        let step = i32::from(to) - i32::from(from);
        match step {
            _ if step > limit / 2 => step - limit,
            _ if step < -limit / 2 => step + limit,
            _ => step,
        }
    };
    let steps = given.windows(2).map(|pair| step(pair[0], pair[1]).unsigned_abs());
    let given_bits = bit_count(steps.max().unwrap_or(0) + 1).max(min_bits);
    let signs = given.windows(2).filter(|pair| pair[0] != pair[1]).count() as u32;
    let count = colours.len() as u32;
    let uses_steps = given_bits < min_bits + 4 && 2 + (count - 1) * given_bits + signs < (count - 1) * bit_depth;

    if coder.bit(uses_steps) {
        let bits = min_bits + coder.bits(2, given_bits.wrapping_sub(min_bits));
        colours[0] = coder.bits(bit_depth, u32::from(given[0])) as u16;
        for index in 1..colours.len() {
            let given = step(colours[index - 1], given[index]);
            let size = coder.bits(bits, given.unsigned_abs()) as i32;
            let step = if size != 0 && coder.bit(given < 0) { -size } else { size };
            colours[index] = (i32::from(colours[index - 1]) + step).rem_euclid(limit) as u16;
        }
    } else {
        for colour in colours {
            *colour = coder.bits(bit_depth, u32::from(*colour)) as u16;
        }
    }
}

/// Order of the colours of a palette for one sample, and the context: `get_palette_color_context()`.
///
/// The colours of the samples around come first. The other ones follow in their own order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ColourOrder {
    first: [u8; 3],
    /// How many of them are different.
    count: usize,
    context: usize,
}

impl ColourOrder {
    #[inline(always)]
    fn new(above_left: u8, above: u8, left: u8) -> Self {
        // The sample above and the one on the left count twice.
        let (first, count, context) = if left == above {
            if above == above_left {
                ([above; 3], 1, 4)
            } else {
                ([above, above_left, above_left], 2, 3)
            }
        } else if above == above_left {
            ([above, left, left], 2, 2)
        } else if left == above_left {
            ([left, above, above], 2, 2)
        } else {
            ([left.min(above), left.max(above), above_left], 3, 1)
        };
        Self { first, count, context }
    }

    /// The order in the first row or column, where there is only one sample around.
    fn with_one(colour: u8) -> Self {
        Self {
            first: [colour; 3],
            count: 1,
            context: 0,
        }
    }

    /// Codes a colour.
    #[inline(always)]
    fn code<C: Coder>(&self, coder: &mut C, cdfs: &mut [Cdf<8>; 5], colour_count: usize, given: u8) -> u8 {
        let given = if C::IS_READER { 0 } else { self.position(given) };
        match coder.symbol(&mut cdfs[self.context], colour_count, given) {
            0 => self.first[0],
            position => self.colour(position),
        }
    }

    /// The colour at a position.
    #[inline]
    fn colour(&self, position: usize) -> u8 {
        if position < self.count {
            return self.first[position];
        }
        // The colours that are not used go after all others, where they change nothing.
        let or_last = |index: usize| if index < self.count { self.first[index] } else { u8::MAX };
        let (a, b, c) = (self.first[0], or_last(1), or_last(2));
        let (a, b) = (a.min(b), a.max(b));
        let (b, c) = (b.min(c), b.max(c));
        let (a, b) = (a.min(b), a.max(b));
        let mut colour = (position - self.count) as u8;
        for before in [a, b, c] {
            colour += u8::from(colour >= before);
        }
        colour
    }

    /// The position of a colour.
    #[inline(always)]
    fn position(&self, colour: u8) -> usize {
        let first = &self.first[..self.count];
        first.iter().position(|other| *other == colour).unwrap_or_else(|| {
            let after = first.iter().filter(|other| **other > colour).count();
            usize::from(colour) + after
        })
    }
}

/// Codes the colours of the samples, one diagonal after the other. The size is the one that is in the frame.
fn code_colour_map<C: Coder>(
    coder: &mut C,
    cdfs: &mut [Cdf<8>; 5],
    map: &mut [u8],
    colour_count: usize,
    (width, height): (usize, usize),
) {
    const STRIDE: usize = ColourMap::STRIDE;
    map[0] = coder.below(colour_count as u32, u32::from(map[0])) as u8;
    coder.run(|coder| {
        for diagonal in 1..width + height - 1 {
            // From the top to the bottom.
            if diagonal < width {
                let order = ColourOrder::with_one(map[diagonal - 1]);
                map[diagonal] = order.code(coder, cdfs, colour_count, map[diagonal]);
            }
            let first_row = (diagonal + 1).saturating_sub(width).max(1);
            let last_row = (diagonal - 1).min(height - 1);
            if first_row <= last_row {
                // The samples of the diagonal, and those around, are at regular distances.
                let start = (first_row - 1) * STRIDE + diagonal - first_row - 1;
                for around in 0..=last_row - first_row {
                    let position = start + around * (STRIDE - 1);
                    let window = &mut map[position..position + STRIDE + 2];
                    let order = ColourOrder::new(window[0], window[1], window[STRIDE]);
                    window[STRIDE + 1] = order.code(coder, cdfs, colour_count, window[STRIDE + 1]);
                }
            }
            if diagonal < height {
                let position = diagonal * STRIDE;
                let order = ColourOrder::with_one(map[position - STRIDE]);
                map[position] = order.code(coder, cdfs, colour_count, map[position]);
            }
        }
    });
}

/// Repeats the last samples of the frame in the rest of the block.
fn extend_colour_map(map: &mut [u8], (width, height): (usize, usize), (block_width, block_height): (usize, usize)) {
    const STRIDE: usize = ColourMap::STRIDE;
    if width < block_width {
        for line in map.chunks_exact_mut(STRIDE).take(height) {
            let last = line[width - 1];
            line[width..block_width].fill(last);
        }
    }
    let last = (height - 1) * STRIDE;
    for row in height..block_height {
        map.copy_within(last..last + block_width, row * STRIDE);
    }
}

impl<C: Coder> TileCoder<'_, C> {
    /// `palette_mode_info()`
    pub(super) fn code_palettes(&mut self, block: &mut Block, around: &Neighbours) {
        let size = block.info.size;
        let size_context = size.width4_log2() + size.height4_log2() - 2;
        let bit_depth = u32::from(self.frame.sequence.colour.bit_depth);
        let (row, column) = self.offsets(block.row, block.column);
        let given = block.info.palette_sizes;
        block.info.palette_sizes = [0; 2];

        if block.info.y_mode == IntraMode::Dc {
            let context = around.count(|block| block.palette_sizes[0] > 0);
            let cdf = &mut self.cdfs.modes.has_palette_y[size_context][context];
            if self.coder.flag(cdf, given[0] > 0) {
                let count = self.code_palette_size(0, size_context, given[0]);
                block.info.palette_sizes[0] = count;
                let cache = self.colour_cache(0, block, around);
                let colours = &mut block.palettes[0][..usize::from(count)];
                code_sorted_colours(&mut self.coder, colours, &cache, bit_depth, 1);
            }
        }
        if block.has_chroma && block.info.uv_mode == IntraMode::Dc {
            let context = usize::from(block.info.palette_sizes[0] > 0);
            if self
                .coder
                .flag(&mut self.cdfs.modes.has_palette_uv[context], given[1] > 0)
            {
                let count = self.code_palette_size(1, size_context, given[1]);
                block.info.palette_sizes[1] = count;
                let cache = self.colour_cache(1, block, around);
                let colours = &mut block.palettes[1][..usize::from(count)];
                code_sorted_colours(&mut self.coder, colours, &cache, bit_depth, 0);
                code_v_colours(&mut self.coder, &mut block.palettes[2][..usize::from(count)], bit_depth);
            }
        }

        if block.info.palette_sizes != [0; 2] {
            let palettes = [block.palettes[0], block.palettes[1]];
            self.above.palettes[column..][..size.width4()].fill(palettes);
            self.left.palettes[row..][..size.height4()].fill(palettes);
        }
    }

    fn code_palette_size(&mut self, plane_type: usize, size_context: usize, count: u8) -> u8 {
        let cdf = &mut self.cdfs.modes.palette_size[plane_type][size_context];
        2 + self.coder.symbol(cdf, 7, usize::from(count).wrapping_sub(2)) as u8
    }

    fn colour_cache(&self, plane: usize, block: &Block, around: &Neighbours) -> ColourCache {
        let (row, column) = self.offsets(block.row, block.column);
        let mut above = &[][..];
        // Only the row of 64 samples is kept.
        if let Some(info) = around.above.filter(|_| block.row % 16 != 0) {
            above = &self.above.palettes[column][plane][..usize::from(info.palette_sizes[plane])];
        }
        let mut left = &[][..];
        if let Some(info) = around.left {
            left = &self.left.palettes[row][plane][..usize::from(info.palette_sizes[plane])];
        }
        ColourCache::new(above, left)
    }

    /// `palette_tokens()`
    pub(super) fn code_colour_maps(&mut self, block: &Block) {
        let size = block.info.size;
        let whole = (size.width(), size.height());
        let coded = (
            whole.0.min((self.frame.columns - block.column) * 4),
            whole.1.min((self.frame.rows - block.row) * 4),
        );
        let subsampling = u32::from(self.frame.sequence.colour.subsampling_x);
        for (plane_type, count) in block.info.palette_sizes.into_iter().enumerate() {
            if count == 0 {
                continue;
            }
            let count = usize::from(count);
            let shift = if plane_type == 0 { 0 } else { subsampling };
            // The chroma samples of a block with a side of 4 are also those of the block before.
            let size = |(width, height): (usize, usize)| {
                let extra = |side: usize| if side >> shift < 4 { 2 } else { 0 };
                ((width >> shift) + extra(whole.0), (height >> shift) + extra(whole.1))
            };
            let (coded, whole) = (size(coded), size(whole));
            let cdfs = &mut self.cdfs.modes.palette_colour[plane_type][count - 2];
            let map = &mut self.colour_maps[plane_type].0;
            code_colour_map(&mut self.coder, cdfs, map, count, coded);
            extend_colour_map(map, coded, whole);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The order as the specification describes it.
    fn slow_order(above_left: u8, above: u8, left: u8) -> ([u8; MAX_COLOURS], usize) {
        let mut scores = [0; MAX_COLOURS];
        for (colour, score) in [(left, 2), (above_left, 1), (above, 2)] {
            scores[usize::from(colour)] += score;
        }
        let mut order: [u8; MAX_COLOURS] = std::array::from_fn(|index| index as u8);
        order.sort_by_key(|colour| -scores[usize::from(*colour)]);
        let hash: i32 = order
            .iter()
            .zip([1, 2, 2])
            .map(|(colour, by)| scores[usize::from(*colour)] * by)
            .sum();
        (order, [4, 3, 2, 1][(hash - 5) as usize])
    }

    #[test]
    fn colours_have_the_order_of_the_specification() {
        for index in 0..512u16 {
            let around = [index / 64, index / 8 % 8, index % 8].map(|colour| colour as u8);
            let order = ColourOrder::new(around[0], around[1], around[2]);
            let (colours, context) = slow_order(around[0], around[1], around[2]);
            assert_eq!(order.context, context);
            assert_eq!(
                std::array::from_fn(|position| order.colour(position)),
                colours,
                "{around:?}"
            );
            for (position, colour) in colours.into_iter().enumerate() {
                assert_eq!(order.position(colour), position);
            }
        }
        let order = ColourOrder::with_one(2);
        assert_eq!([0, 1, 2, 3].map(|position| order.colour(position)), [2, 0, 1, 3]);
    }
}
