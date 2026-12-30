//! Undoes the transforms that made the picture easier to compress, one row after the other.

use wide::{i16x8, u32x4, u8x16};

use super::predict::{add_pixels, add_prediction, BLACK};
use super::tiles;
use crate::error::Result;
use crate::memory;

/// Values for tiles of `1 << bits` pixels.
#[derive(Debug, Clone)]
pub(super) struct Tiles {
    pub(super) bits: u32,
    pub(super) values: Vec<u32>,
}

impl Tiles {
    /// The values for the tiles of a row.
    fn row(&self, y: usize, width: usize) -> &[u32] {
        let width = tiles(width, self.bits);
        &self.values[(y >> self.bits) * width..][..width]
    }
}

#[derive(Debug, Clone)]
pub(super) enum Transform {
    /// The pixels are predicted from their neighbors, with a mode in each tile.
    Predictor {
        modes: Tiles,
        /// The row above, and one more pixel, which is the first one of the current row.
        above: Vec<u32>,
    },
    /// Red and blue are predicted from green, and blue from red.
    CrossColor(Tiles),
    /// Green was subtracted from red and blue.
    SubtractGreen,
    /// The pixels are in a palette.
    ColorIndexing(Palette),
}

impl Transform {
    pub(super) fn predictor(modes: Tiles, width: usize) -> Result<Self> {
        Ok(Self::Predictor {
            modes,
            above: memory::zeros(width + 1)?,
        })
    }

    /// Creates a palette from colors that are stored as differences.
    pub(super) fn color_indexing(bits: u32, differences: &[u32]) -> Self {
        // An index that is too large is transparent black.
        let mut colors = [0; 256];
        let mut last = 0;
        for (color, &difference) in colors.iter_mut().zip(differences) {
            last = add_pixels(last, difference);
            *color = last;
        }
        Self::ColorIndexing(Palette::new(bits, &colors))
    }

    /// Undoes the transform of row `y`. The rows must come in order.
    pub(super) fn undo(&mut self, y: usize, row: &mut [u32]) {
        match self {
            Self::Predictor { modes, above } => {
                undo_prediction(y, modes, above, row);
                above[..row.len()].copy_from_slice(row);
            }
            Self::CrossColor(multipliers) => {
                let of_row = multipliers.row(y, row.len());
                for (tile, &multipliers) in row.chunks_mut(1 << multipliers.bits).zip(of_row) {
                    undo_cross_color(multipliers, tile);
                }
            }
            Self::SubtractGreen => {
                for pixel in row {
                    let green = *pixel >> 8 & 0xff;
                    let red_blue = (*pixel & 0x00ff_00ff) + (green << 16 | green);
                    *pixel = *pixel & 0xff00_ff00 | red_blue & 0x00ff_00ff;
                }
            }
            Self::ColorIndexing(palette) => palette.look_up(row),
        }
    }
}

fn undo_prediction(y: usize, modes: &Tiles, above: &mut [u32], row: &mut [u32]) {
    let width = row.len();
    if y == 0 {
        row[0] = add_pixels(row[0], BLACK);
        let (first, rest) = row.split_at_mut(1);
        // Mode 1 does not use the row above, which is black here anyway.
        add_prediction(1, first[0], above, rest);
        return;
    }
    row[0] = add_pixels(row[0], above[0]);
    above[width] = row[0];
    let mut start = 1;
    for (tile, &mode) in modes.row(y, width).iter().enumerate() {
        let end = ((tile + 1) << modes.bits).min(width);
        let left = row[start - 1];
        add_prediction(mode >> 8 & 0xf, left, &above[start - 1..=end], &mut row[start..end]);
        start = end;
    }
}

/// `multipliers` has those of green to red, of green to blue, and of red to blue, from the lowest byte.
fn undo_cross_color(multipliers: u32, row: &mut [u32]) {
    // The components are in the high byte of 16 bits, so the high half of the products is what `>> 5` would give.
    let multiplier = |shift: u32| i16::from((multipliers >> shift) as u8 as i8) << 3;
    let (to_red, to_blue, red_to_blue) = (multiplier(0), multiplier(8), multiplier(16));
    let from_green = i16x8::new([to_blue, to_red, to_blue, to_red, to_blue, to_red, to_blue, to_red]);
    let from_red = i16x8::new([0, red_to_blue, 0, red_to_blue, 0, red_to_blue, 0, red_to_blue]);

    let undo = |pixels: [u32; 4]| -> [u32; 4] {
        let pixels = u32x4::new(pixels);
        let alpha_green = pixels & u32x4::splat(0xff00_ff00);
        let green = pixels & u32x4::splat(0x0000_ff00);
        let green: i16x8 = bytemuck::cast(green | green << 16);
        // Only the low bytes of the sums matter.
        let red_blue: i16x8 = bytemuck::cast(pixels);
        let red_blue = red_blue + i16x8::mul_keep_high(green, from_green);
        let red: i16x8 = red_blue << 8;
        // Moves what red adds to the place of blue.
        let to_blue: u32x4 = bytemuck::cast(i16x8::mul_keep_high(red, from_red));
        let red_blue: u8x16 = bytemuck::cast::<_, u8x16>(red_blue) + bytemuck::cast::<_, u8x16>(to_blue >> 16);
        let red_blue = bytemuck::cast::<_, u32x4>(red_blue) & u32x4::splat(0x00ff_00ff);
        (alpha_green | red_blue).to_array()
    };
    let mut chunks = row.chunks_exact_mut(4);
    for pixels in &mut chunks {
        pixels.copy_from_slice(&undo([pixels[0], pixels[1], pixels[2], pixels[3]]));
    }
    let rest = chunks.into_remainder();
    let mut pixels = [0; 4];
    pixels[..rest.len()].copy_from_slice(rest);
    rest.copy_from_slice(&undo(pixels)[..rest.len()]);
}

/// The colors of the pixels that are packed in the green component of a coded pixel.
#[derive(Debug, Clone)]
pub(super) enum Palette {
    One(Box<[[u32; 1]; 256]>),
    Two(Box<[[u32; 2]; 256]>),
    Four(Box<[[u32; 4]; 256]>),
    Eight(Box<[[u32; 8]; 256]>),
}

impl Palette {
    /// `bits` is the logarithm of the number of pixels in one.
    fn new(bits: u32, colors: &[u32; 256]) -> Self {
        match bits {
            0 => Self::One(Box::new(unpacked(colors))),
            1 => Self::Two(Box::new(unpacked(colors))),
            2 => Self::Four(Box::new(unpacked(colors))),
            _ => Self::Eight(Box::new(unpacked(colors))),
        }
    }

    /// Replaces the packed indexes at the start of the row by their colors.
    fn look_up(&self, row: &mut [u32]) {
        match self {
            Self::One(colors) => look_up(colors, row),
            Self::Two(colors) => look_up(colors, row),
            Self::Four(colors) => look_up(colors, row),
            Self::Eight(colors) => look_up(colors, row),
        }
    }
}

/// The colors for each byte that has `N` indexes, from the lowest bits.
fn unpacked<const N: usize>(colors: &[u32; 256]) -> [[u32; N]; 256] {
    let mut table = [[0; N]; 256];
    let index_bits = 8 / N;
    for (byte, unpacked) in table.iter_mut().enumerate() {
        for (i, color) in unpacked.iter_mut().enumerate() {
            *color = colors[byte >> (i * index_bits) & ((1 << index_bits) - 1)];
        }
    }
    table
}

#[inline(always)]
fn look_up<const N: usize>(table: &[[u32; N]; 256], row: &mut [u32]) {
    let index = |pixel: u32| usize::from((pixel >> 8) as u8);
    // From the end, so that a byte is read before its place is written.
    let whole = row.len() / N;
    let rest = row.len() % N;
    if rest > 0 {
        let colors = &table[index(row[whole])];
        row[whole * N..].copy_from_slice(&colors[..rest]);
    }
    for i in (0..whole).rev() {
        let colors = &table[index(row[i])];
        row[i * N..(i + 1) * N].copy_from_slice(colors);
    }
}
