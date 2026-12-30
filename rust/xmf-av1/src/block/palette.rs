//! Palettes: sections 5.11.46, 5.11.49 and 5.11.50 of the specification.

use super::tile::Neighbours;
use super::{Block, Coder, TileCoder};
use crate::entropy::Cdf;
use crate::types::IntraMode;

/// Colours of a palette.
pub const MAX_COLOURS: usize = 8;

/// Side of the largest block with a palette.
const MAX_SIDE: usize = 64;

/// Colour of each sample of a block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColourMap(Vec<u8>);

impl Default for ColourMap {
    fn default() -> Self {
        Self(vec![0; MAX_SIDE * MAX_SIDE])
    }
}

impl ColourMap {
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
    let mut other_count = 0;
    for (&colour, _) in given.iter().zip(&is_cached).filter(|(_, is_cached)| !**is_cached) {
        others[other_count] = u32::from(colour);
        other_count += 1;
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
struct ColourOrder {
    colours: [u8; MAX_COLOURS],
    context: usize,
}

impl ColourOrder {
    #[inline]
    fn new(above_left: Option<u8>, above: Option<u8>, left: Option<u8>) -> Self {
        // The colours of the three samples around come first, in the order of their scores, then in their own order.
        let mut around = [(0u8, 0u8); 3];
        let mut count = 0;
        for (colour, score) in [(left, 2), (above_left, 1), (above, 2)] {
            let Some(colour) = colour else { continue };
            if let Some(known) = around[..count].iter_mut().find(|known| known.1 == colour) {
                known.0 += score;
            } else {
                around[count] = (score, colour);
                count += 1;
            }
        }
        let around = &mut around[..count];
        around.sort_unstable_by_key(|(score, colour)| (u8::MAX - score, *colour));

        let mut colours = [0; MAX_COLOURS];
        let mut is_used = [false; MAX_COLOURS];
        let mut hash = 0;
        for (index, (score, colour)) in around.iter().enumerate() {
            colours[index] = *colour;
            is_used[usize::from(*colour) % MAX_COLOURS] = true;
            hash += usize::from(*score) * [1, 2, 2][index];
        }
        let others = (0..MAX_COLOURS as u8).filter(|colour| !is_used[usize::from(*colour)]);
        for (place, colour) in colours[count..].iter_mut().zip(others) {
            *place = colour;
        }
        // `Palette_Color_Context`
        let context = match hash {
            8 => 1,
            7 => 2,
            6 => 3,
            5 => 4,
            _ => 0,
        };
        Self { colours, context }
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
    for diagonal in 1..width + height - 1 {
        for column in (diagonal.saturating_sub(height - 1)..=diagonal.min(width - 1)).rev() {
            let position = (diagonal - column) * STRIDE + column;
            let above = (diagonal > column).then(|| map[position - STRIDE]);
            let left = (column > 0).then(|| map[position - 1]);
            let above_left = (diagonal > column && column > 0).then(|| map[position - STRIDE - 1]);
            let order = ColourOrder::new(above_left, above, left);
            let cdf = &mut cdfs[order.context];
            map[position] = coder.choice(cdf, &order.colours[..colour_count], map[position]);
        }
    }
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
