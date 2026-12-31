//! Compression of a picture into a baseline file.

mod color;
mod entropy;
mod huffman;
mod transform;

use crate::encoder::entropy::{BitWriter, Symbols};
use crate::encoder::huffman::Codes;
use crate::encoder::transform::Divisors;
use crate::error::EncodeError;
use crate::memory;
use crate::pixels::Input;
use crate::tables::{TableSpec, DEFAULT_AC, DEFAULT_DC, NATURAL_ORDER};

/// Quality of a file, from 0 to 100. Higher qualities give larger files.
///
/// The files are those of `cjpeg -baseline -quality`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Quality(u8);

impl Quality {
    /// Smallest files.
    pub const LOWEST: Self = Self(0);
    /// Best quality. This is not lossless.
    pub const HIGHEST: Self = Self(100);

    /// Returns `None` if the quality is more than 100.
    pub fn new(quality: u8) -> Option<Self> {
        (quality <= Self::HIGHEST.0).then_some(Self(quality))
    }

    /// Returns what divides the coefficients of the brightness and of the colors.
    fn quant_tables(self) -> [[u8; 64]; 2] {
        // The tables of section K.1 of the standard.
        #[rustfmt::skip]
        const BASE: [[u8; 64]; 2] = [
            [
                16, 11, 10, 16,  24,  40,  51,  61,
                12, 12, 14, 19,  26,  58,  60,  55,
                14, 13, 16, 24,  40,  57,  69,  56,
                14, 17, 22, 29,  51,  87,  80,  62,
                18, 22, 37, 56,  68, 109, 103,  77,
                24, 35, 55, 64,  81, 104, 113,  92,
                49, 64, 78, 87, 103, 121, 120, 101,
                72, 92, 95, 98, 112, 100, 103,  99,
            ],
            [
                17, 18, 24, 47, 99, 99, 99, 99,
                18, 21, 26, 66, 99, 99, 99, 99,
                24, 26, 56, 99, 99, 99, 99, 99,
                47, 66, 99, 99, 99, 99, 99, 99,
                99, 99, 99, 99, 99, 99, 99, 99,
                99, 99, 99, 99, 99, 99, 99, 99,
                99, 99, 99, 99, 99, 99, 99, 99,
                99, 99, 99, 99, 99, 99, 99, 99,
            ],
        ];

        let quality = u32::from(self.0.max(1));
        let percents = if quality < 50 {
            5000 / quality
        } else {
            200 - quality * 2
        };
        BASE.map(|table| table.map(|value| ((u32::from(value) * percents + 50) / 100).clamp(1, 255) as u8))
    }
}

impl Default for Quality {
    /// 90.
    fn default() -> Self {
        Self(90)
    }
}

/// How many values of the colors are kept. The brightness of each pixel always is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subsampling {
    /// The colors of each pixel. Small colored text stays sharp.
    S444,
    /// The average colors of two pixels of the same row.
    S422,
    /// The average colors of squares of four pixels.
    S420,
}

/// Which codes a file uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HuffmanTables {
    /// The best ones for the picture, for a smaller file. All its symbols are kept in memory to choose them.
    Optimized,
    /// The usual ones, which are the same in all files.
    Standard,
}

/// Compresses pictures into JPEG files.
///
/// This always loses something, even with the highest quality.
///
/// ```
/// # fn main() -> Result<(), xmf_jpeg::EncodeError> {
/// use xmf_jpeg::{Encoder, Quality};
///
/// let pixels = [200; 16 * 8 * 4];
/// let file = Encoder::new(Quality::default()).encode(&pixels, 16 * 4, 16, 8)?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Copy)]
pub struct Encoder {
    quality: Quality,
    subsampling: Subsampling,
    huffman_tables: HuffmanTables,
}

impl Encoder {
    /// Keeps the colors of each pixel from the quality 90, and the average ones of four pixels below it.
    pub fn new(quality: Quality) -> Self {
        Self {
            quality,
            subsampling: if quality.0 < 90 {
                Subsampling::S420
            } else {
                Subsampling::S444
            },
            huffman_tables: HuffmanTables::Optimized,
        }
    }

    /// Chooses how many values of the colors are kept.
    #[must_use]
    pub fn subsampling(mut self, subsampling: Subsampling) -> Self {
        self.subsampling = subsampling;
        self
    }

    /// Chooses the codes of the file.
    #[must_use]
    pub fn huffman_tables(mut self, tables: HuffmanTables) -> Self {
        self.huffman_tables = tables;
        self
    }

    /// Returns the file of a picture, whose pixels are blue, green, red and alpha bytes. The format has no transparency.
    ///
    /// `stride` is the distance between rows, in bytes.
    ///
    /// # Errors
    ///
    /// Returns an error if the width or the height is not from 1 to 65500, if `pixels` or `stride` is too small for the
    /// picture, or if there is not enough memory.
    pub fn encode(&self, pixels: &[u8], stride: usize, width: u32, height: u32) -> Result<Vec<u8>, EncodeError> {
        let input = Input::new(pixels, stride, width, height)?;
        let quant_tables = self.quality.quant_tables();
        let mut strip = Strip::new(&input, self.subsampling, &quant_tables)?;

        let mut out = Vec::new();
        out.try_reserve(1024).map_err(|_| EncodeError::OutOfMemory)?;
        write_header(&mut out, (width, height), self.subsampling, &quant_tables);

        let rows = (0..input.height()).step_by(strip.block_rows() * 8);
        let mut writer;
        match self.huffman_tables {
            HuffmanTables::Standard => {
                let tables = [DEFAULT_DC[0], DEFAULT_DC[1], DEFAULT_AC[0], DEFAULT_AC[1]];
                write_scan_header(&mut out, &tables);
                let codes = Codes::new(&tables);
                writer = BitWriter::new(out);
                for y in rows {
                    strip.encode(&input, y);
                    writer.write(strip.symbols.values(), &codes)?;
                }
            }
            HuffmanTables::Optimized => {
                let mut symbols = Vec::new();
                symbols
                    .try_reserve_exact(rows.len())
                    .map_err(|_| EncodeError::OutOfMemory)?;
                for y in rows {
                    strip.encode(&input, y);
                    symbols.push(memory::copy(strip.symbols.values())?);
                }
                let tables = huffman::best_tables(&strip.symbols);
                write_scan_header(&mut out, &tables);
                let codes = Codes::new(&tables);
                writer = BitWriter::new(out);
                for symbols in symbols {
                    writer.write(&symbols, &codes)?;
                }
            }
        }
        let mut out = writer.finish();
        out.try_reserve(2).map_err(|_| EncodeError::OutOfMemory)?;
        out.extend([0xff, 0xd9]);
        Ok(out)
    }
}

/// The samples of a row of groups of blocks, and their symbols.
///
/// A group has the blocks of the brightness, then one block for each color.
struct Strip {
    /// Number of columns and rows of brightness blocks in a group.
    group_blocks: (usize, usize),
    /// Number of groups.
    group_count: usize,
    /// Distance between the rows of samples. It is a multiple of 32.
    stride: usize,
    luma: Vec<u8>,
    chroma: [Vec<u8>; 2],
    /// Colors of each pixel of one or two rows, before their averages.
    full_chroma: [Vec<u8>; 2],
    divisors: [Divisors; 2],
    symbols: Symbols,
    /// The first coefficient of the last block of each component.
    last_firsts: [i16; 3],
}

impl Strip {
    fn new(input: &Input<'_>, subsampling: Subsampling, quant_tables: &[[u8; 64]; 2]) -> Result<Self, EncodeError> {
        let (columns, rows) = subsampling.factors();
        let group_count = input.width().div_ceil(columns * 8);
        let stride = input.width().next_multiple_of(32);
        let zeros = |rows: usize| memory::zeros(stride * rows);
        let full_rows = if columns == 1 { 0 } else { rows };
        Ok(Self {
            group_blocks: (columns, rows),
            group_count,
            stride,
            luma: zeros(rows * 8)?,
            chroma: [zeros(8)?, zeros(8)?],
            full_chroma: [zeros(full_rows)?, zeros(full_rows)?],
            divisors: [Divisors::new(&quant_tables[0]), Divisors::new(&quant_tables[1])],
            symbols: Symbols::new(group_count * (columns * rows + 2))?,
            last_firsts: [0; 3],
        })
    }

    fn block_rows(&self) -> usize {
        self.group_blocks.1
    }

    /// Replaces the symbols by those of the rows of pixels from `top`.
    fn encode(&mut self, input: &Input<'_>, top: usize) {
        self.convert(input, top);
        self.symbols.clear();

        let (columns, rows) = self.group_blocks;
        // What is after the last pixel has no useful block.
        let block_columns = input.width().div_ceil(8);
        let block_rows = (input.height() - top).div_ceil(8);
        let [first, first_blue, first_red] = &mut self.last_firsts;
        for group in 0..self.group_count {
            for y in 0..rows {
                for x in group * columns..(group + 1) * columns {
                    if x < block_columns && y < block_rows {
                        let samples = &self.luma[y * 8 * self.stride + x * 8..];
                        let (block, used) = transform::forward(samples, self.stride, &self.divisors[0]);
                        self.symbols.push(&block, used, 0, first);
                    } else {
                        self.symbols.push_empty(0, first);
                    }
                }
            }
            for (chroma, first) in self.chroma.iter().zip([&mut *first_blue, &mut *first_red]) {
                let (block, used) = transform::forward(&chroma[group * 8..], self.stride, &self.divisors[1]);
                self.symbols.push(&block, used, 1, first);
            }
        }
    }

    /// Reads the rows of pixels from `top`. The last one is repeated after the end of the picture.
    fn convert(&mut self, input: &Input<'_>, top: usize) {
        let stride = self.stride;
        let (columns, rows) = self.group_blocks;
        let pixel_rows = input.height() - top;
        let [blue, red] = &mut self.chroma;
        let [full_blue, full_red] = &mut self.full_chroma;
        for y in 0..8 {
            let start = y * stride;
            let luma = &mut self.luma[start * rows..][..stride * rows];
            if y * rows >= pixel_rows {
                // The rows of colors are repeated after their averages, as in libjpeg.
                self.luma.copy_within(start * rows - stride..start * rows, start * rows);
                if rows == 2 {
                    self.luma
                        .copy_within(start * rows - stride..start * rows, start * rows + stride);
                }
                for chroma in [&mut *blue, &mut *red] {
                    chroma.copy_within(start - stride..start, start);
                }
                continue;
            }
            let (blue, red) = (&mut blue[start..][..stride], &mut red[start..][..stride]);
            if columns == 1 {
                color::convert(input.row(top + y), [luma, blue, red]);
                continue;
            }
            for (i, luma) in luma.chunks_exact_mut(stride).enumerate() {
                let row = input.row(top + (y * rows + i).min(pixel_rows - 1));
                let full = i * stride..(i + 1) * stride;
                color::convert(row, [luma, &mut full_blue[full.clone()], &mut full_red[full]]);
            }
            for (full, out) in [(&*full_blue, blue), (&*full_red, red)] {
                if rows == 1 {
                    color::halve_width(full, out);
                } else {
                    let (above, below) = full.split_at(stride);
                    color::halve([above, below], out);
                }
            }
        }
    }
}

impl Subsampling {
    /// Number of columns and rows of pixels for each value of the colors.
    fn factors(self) -> (usize, usize) {
        match self {
            Self::S444 => (1, 1),
            Self::S422 => (2, 1),
            Self::S420 => (2, 2),
        }
    }
}

fn write_header(
    out: &mut Vec<u8>,
    (width, height): (u32, u32),
    subsampling: Subsampling,
    quant_tables: &[[u8; 64]; 2],
) {
    // The start of the file, then the version 1.1 of JFIF, without the size of the pixels.
    out.extend(b"\xff\xd8\xff\xe0\0\x10JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
    for (i, table) in (0..).zip(quant_tables) {
        out.extend([0xff, 0xdb, 0, 67, i]);
        out.extend(NATURAL_ORDER[..64].iter().map(|&position| table[usize::from(position)]));
    }
    let [_, _, height_high, height_low] = height.to_be_bytes();
    let [_, _, width_high, width_low] = width.to_be_bytes();
    out.extend([0xff, 0xc0, 0, 17, 8, height_high, height_low, width_high, width_low, 3]);
    let (columns, rows) = subsampling.factors();
    out.extend([1, (columns << 4 | rows) as u8, 0, 2, 0x11, 1, 3, 0x11, 1]);
}

/// Writes what comes after [`write_header`]. The tables are in the order of [`Symbols`].
fn write_scan_header(out: &mut Vec<u8>, tables: &[TableSpec; 4]) {
    // The order of libjpeg.
    for (table, index) in [(&tables[0], 0), (&tables[2], 0x10), (&tables[1], 1), (&tables[3], 0x11)] {
        let count: usize = table.counts.iter().copied().map(usize::from).sum();
        let [high, low] = (19 + count as u16).to_be_bytes();
        out.extend([0xff, 0xc4, high, low, index]);
        out.extend(table.counts);
        out.extend(&table.symbols[..count]);
    }
    out.extend([0xff, 0xda, 0, 12, 3, 1, 0, 2, 0x11, 3, 0x11, 0, 63, 0]);
}
