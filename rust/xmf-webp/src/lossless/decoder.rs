//! Decoder of pictures.

use super::bit_reader::BitReader;
use super::color_cache::ColorCache;
use super::huffman::{self, Code, Tree, MAX_SYMBOLS};
use super::inverse::{Tiles, Transform};
use super::{
    read_header, tiles, CODE_LENGTH_ORDER, DISTANCE_PREFIXES, LENGTH_PREFIXES, LITERALS, MAX_CACHE_BITS, MAX_CODE_LEN,
};
use crate::error::{DecodeError, Result};
use crate::memory;

/// Number of rows that are decoded before their transforms are undone.
const BAND_HEIGHT: usize = 16;

/// Most entries of the table of a code.
const MAX_TABLE_LEN: usize = 654 + (1 << MAX_CACHE_BITS) + 2;

/// Number of pixels that short copies move together.
const COPY_LEN: usize = 8;
/// Number of pixels after the ones that are decoded, which short copies can write.
const MARGIN: usize = COPY_LEN;
/// Longer copies are left to the standard library.
const MAX_SHORT_COPY: usize = 64;

/// Number of bits that choose an entry of the table of whole pixels.
const PIXEL_BITS: u32 = 8;

/// Marks an entry whose value is the symbol of the green component, which is not a literal.
const NOT_PIXEL: u8 = 0x80;
/// Marks an entry for pixels that take more than [`PIXEL_BITS`].
const LONG_PIXEL: u8 = 0xff;

/// Distances of the nearest pixels. The high half is the number of rows, and the low one is 8 minus the number of
/// columns.
#[rustfmt::skip]
const NEAR_DISTANCES: [u8; 120] = [
    0x18, 0x07, 0x17, 0x19, 0x28, 0x06, 0x27, 0x29, 0x16, 0x1a,
    0x26, 0x2a, 0x38, 0x05, 0x37, 0x39, 0x15, 0x1b, 0x36, 0x3a,
    0x25, 0x2b, 0x48, 0x04, 0x47, 0x49, 0x14, 0x1c, 0x35, 0x3b,
    0x46, 0x4a, 0x24, 0x2c, 0x58, 0x45, 0x4b, 0x34, 0x3c, 0x03,
    0x57, 0x59, 0x13, 0x1d, 0x56, 0x5a, 0x23, 0x2d, 0x44, 0x4c,
    0x55, 0x5b, 0x33, 0x3d, 0x68, 0x02, 0x67, 0x69, 0x12, 0x1e,
    0x66, 0x6a, 0x22, 0x2e, 0x54, 0x5c, 0x43, 0x4d, 0x65, 0x6b,
    0x32, 0x3e, 0x78, 0x01, 0x77, 0x79, 0x53, 0x5d, 0x11, 0x1f,
    0x64, 0x6c, 0x42, 0x4e, 0x76, 0x7a, 0x21, 0x2f, 0x75, 0x7b,
    0x31, 0x3f, 0x63, 0x6d, 0x52, 0x5e, 0x00, 0x74, 0x7c, 0x41,
    0x4f, 0x10, 0x20, 0x62, 0x6e, 0x30, 0x73, 0x7d, 0x51, 0x5f,
    0x40, 0x72, 0x7e, 0x61, 0x6f, 0x50, 0x71, 0x7f, 0x60, 0x70,
];

/// Decodes a picture. `on_row` gets the rows from the top, as `0xAARRGGBB`.
pub(crate) fn decode_picture(data: &[u8], on_row: impl FnMut(usize, &[u32])) -> Result<()> {
    let mut reader = BitReader::new(data);
    let (width, height, _) = read_header(&mut reader)?;
    decode_rows(reader, width as usize, height as usize, on_row)
}

/// Decodes the transparency of a picture, which has no header, and is in the green component.
pub(crate) fn decode_alpha(data: &[u8], width: usize, height: usize, on_row: impl FnMut(usize, &[u32])) -> Result<()> {
    decode_rows(BitReader::new(data), width, height, on_row)
}

fn decode_rows(
    mut reader: BitReader<'_>,
    width: usize,
    height: usize,
    mut on_row: impl FnMut(usize, &[u32]),
) -> Result<()> {
    let (mut transforms, coded_width) = read_transforms(&mut reader, width, height)?;
    let mut pixels = Pixels::new(reader, coded_width, height, true)?;
    let mut row = memory::zeros(width)?;
    for band in (0..height).step_by(BAND_HEIGHT) {
        let end = height.min(band + BAND_HEIGHT);
        pixels.decode_until(end)?;
        for y in band..end {
            let coded = &pixels.picture.values[y * coded_width..][..coded_width];
            if transforms.is_empty() {
                on_row(y, coded);
                continue;
            }
            row[..coded_width].copy_from_slice(coded);
            for (transform, width) in transforms.iter_mut().rev() {
                transform.undo(y, &mut row[..*width]);
            }
            on_row(y, &row);
        }
    }
    Ok(())
}

/// Reads the transforms, in the order in which they were applied. Returns them with the width of the rows that they
/// give, and the width of what is coded.
fn read_transforms(
    reader: &mut BitReader<'_>,
    width: usize,
    height: usize,
) -> Result<(Vec<(Transform, usize)>, usize)> {
    let mut transforms = Vec::new();
    let mut coded_width = width;
    let mut seen = 0;
    while reader.read(1) == 1 {
        let kind = reader.read(2);
        if seen & 1 << kind != 0 {
            return Err(DecodeError::Corrupt("repeated transform"));
        }
        seen |= 1 << kind;
        let width = coded_width;
        let transform = match kind {
            0 => Transform::predictor(read_tiles(reader, width, height)?, width)?,
            1 => Transform::CrossColor(read_tiles(reader, width, height)?),
            2 => Transform::SubtractGreen,
            _ => {
                let len = reader.read(8) as usize + 1;
                let bits = match len {
                    1..=2 => 3,
                    3..=4 => 2,
                    5..=16 => 1,
                    _ => 0,
                };
                let differences = read_values(reader, len, 1)?;
                coded_width = tiles(width, bits);
                Transform::color_indexing(bits, &differences)
            }
        };
        transforms.push((transform, width));
    }
    Ok((transforms, coded_width))
}

/// Reads one value for each tile of the picture.
fn read_tiles(reader: &mut BitReader<'_>, width: usize, height: usize) -> Result<Tiles> {
    let bits = reader.read(3) + 2;
    let values = read_values(reader, tiles(width, bits), tiles(height, bits))?;
    Ok(Tiles { bits, values })
}

/// Reads values that are coded like the pixels of a picture.
fn read_values(reader: &mut BitReader<'_>, width: usize, height: usize) -> Result<Vec<u32>> {
    let mut pixels = Pixels::new(reader.clone(), width, height, false)?;
    pixels.decode_until(height)?;
    *reader = pixels.reader;
    let mut values = pixels.picture.values;
    values.truncate(width * height);
    Ok(values)
}

/// The codes for some tiles of the picture.
#[derive(Debug, Clone)]
struct Group {
    green: Tree,
    red: Tree,
    blue: Tree,
    alpha: Tree,
    distance: Tree,
    kind: GroupKind,
}

#[derive(Debug, Clone, Copy)]
enum GroupKind {
    /// All pixels have this color, and take no bits.
    Constant(u32),
    /// Only green changes. This is the rest of the color.
    OnlyGreen(u32),
    /// Where the table of whole pixels starts.
    Any(u32),
}

/// What the next [`PIXEL_BITS`] bits are.
#[derive(Debug, Clone, Copy, Default)]
struct PixelCode {
    value: u32,
    /// Number of bits, or [`LONG_PIXEL`], with [`NOT_PIXEL`].
    len: u8,
}

/// The codes of a picture.
#[derive(Debug, Default)]
struct Codes {
    groups: Vec<Group>,
    /// The tables of all trees.
    codes: Vec<Code>,
    /// The tables of whole pixels.
    pixels: Vec<[PixelCode; 1 << PIXEL_BITS]>,
    /// The group of each tile. Empty if there is only one group.
    group_of_tile: Vec<u16>,
    tile_bits: u32,
    /// Number of tiles in a row.
    tiles_per_row: usize,
}

/// Decoder of coded pixels, before the transforms are undone.
struct Pixels<'a> {
    reader: BitReader<'a>,
    codes: Codes,
    picture: Picture,
    width: usize,
    /// Number of decoded pixels.
    len: usize,
}

/// The pixels that were decoded.
struct Picture {
    /// Has [`MARGIN`] more pixels than those that are being decoded.
    values: Vec<u32>,
    /// Number of pixels in the whole picture.
    len: usize,
    width: usize,
    cache: Option<ColorCache>,
    /// Number of pixels that were added to the cache. The others are added when it is used.
    cached: usize,
}

impl<'a> Pixels<'a> {
    /// Reads the codes. Only a `main` picture can have several groups of them.
    fn new(mut reader: BitReader<'a>, width: usize, height: usize, is_main: bool) -> Result<Self> {
        let (cache, cache_len) = match reader.read(1) {
            0 => (None, 0),
            _ => {
                let bits = reader.read(4);
                if !(1..=MAX_CACHE_BITS).contains(&bits) {
                    return Err(DecodeError::Corrupt("invalid size of the color cache"));
                }
                (Some(ColorCache::new(bits)?), 1 << bits)
            }
        };
        let codes = Codes::read(&mut reader, width, height, cache_len, is_main)?;
        Ok(Self {
            reader,
            codes,
            picture: Picture {
                values: memory::with_room(width * height + MARGIN)?,
                len: width * height,
                width,
                cache,
                cached: 0,
            },
            width,
            len: 0,
        })
    }

    /// Decodes the pixels of all rows before `end`.
    fn decode_until(&mut self, end: usize) -> Result<()> {
        let end = end * self.width;
        if self.len < end {
            memory::grow(&mut self.picture.values, end + MARGIN)?;
            // A copy, that the compiler can keep in registers.
            let mut reader = self.reader.clone();
            self.decode_pixels(end, &mut reader)?;
            self.reader = reader;
        }
        if self.reader.is_past_end() {
            return Err(DecodeError::Truncated);
        }
        Ok(())
    }

    #[inline(always)]
    fn decode_pixels(&mut self, end: usize, reader: &mut BitReader<'a>) -> Result<()> {
        let mut position = self.len;
        let mut row = position / self.width;
        while position < end {
            // Copies are seldom longer than a few rows.
            while position >= (row + 1) * self.width {
                row += 1;
            }
            let (group, span_end) = self.codes.group_at(position, row, self.width);
            let group = &self.codes.groups[group];
            let span_end = span_end.min(end);
            match group.kind {
                GroupKind::Constant(color) => {
                    self.picture.values[position..span_end].fill(color);
                    position = span_end;
                }
                GroupKind::OnlyGreen(rest) => {
                    while position < span_end {
                        reader.refill();
                        let green = group.green.read(&self.codes.codes, reader);
                        if green < LITERALS {
                            self.picture.values[position] = rest | (green as u32) << 8;
                            position += 1;
                        } else {
                            position =
                                self.picture
                                    .repeat(position, green - LITERALS, group.distance, &self.codes, reader)?;
                        }
                    }
                }
                GroupKind::Any(table) => {
                    let table = &self.codes.pixels[table as usize];
                    while position < span_end {
                        reader.refill();
                        let code = table[(reader.peek() & ((1 << PIXEL_BITS) - 1)) as usize];
                        if code.len & NOT_PIXEL == 0 {
                            reader.skip(code.len.into());
                            self.picture.values[position] = code.value;
                            position += 1;
                            continue;
                        }
                        let green = if code.len == LONG_PIXEL {
                            group.green.read(&self.codes.codes, reader)
                        } else {
                            reader.skip((code.len & !NOT_PIXEL).into());
                            code.value as usize
                        };
                        if green < LITERALS {
                            self.picture.values[position] = group.read_pixel(green, &self.codes.codes, reader);
                            position += 1;
                        } else {
                            position =
                                self.picture
                                    .repeat(position, green - LITERALS, group.distance, &self.codes, reader)?;
                        }
                    }
                }
            }
        }
        self.len = position;
        Ok(())
    }
}

impl Picture {
    /// Repeats earlier pixels, or one of the color cache, as told by a symbol that is not a literal. Returns the
    /// position after them.
    #[inline(always)]
    fn repeat(
        &mut self,
        position: usize,
        symbol: usize,
        distance: Tree,
        codes: &Codes,
        reader: &mut BitReader<'_>,
    ) -> Result<usize> {
        if symbol >= LENGTH_PREFIXES {
            self.add_cached(position, symbol - LENGTH_PREFIXES);
            return Ok(position + 1);
        }
        // At most 25 bits were used since the refill, with these ones.
        let len = read_prefixed(symbol, reader);
        let prefix = distance.read(&codes.codes, reader);
        let distance = distance_from_code(read_prefixed(prefix, reader), self.width);
        self.copy(position, distance, len, reader)?;
        Ok(position + len)
    }

    #[inline(always)]
    fn copy(&mut self, position: usize, distance: usize, len: usize, reader: &BitReader<'_>) -> Result<()> {
        if distance > position || len > self.len - position {
            return Err(if reader.is_past_end() {
                DecodeError::Truncated
            } else {
                DecodeError::Corrupt("invalid copy")
            });
        }
        // Copies can go past the rows that are being decoded.
        if position + len + MARGIN > self.values.len() {
            memory::grow(&mut self.values, position + len + MARGIN)?;
        }
        if len > MAX_SHORT_COPY {
            self.copy_many(position, distance, len);
        } else if distance >= COPY_LEN {
            let area = &mut self.values[position - distance..position + len + MARGIN];
            for start in (0..len).step_by(COPY_LEN) {
                let mut pixels = [0; COPY_LEN];
                pixels.copy_from_slice(&area[start..start + COPY_LEN]);
                area[start + distance..][..COPY_LEN].copy_from_slice(&pixels);
            }
        } else {
            let area = &mut self.values[position - distance..position + len];
            for i in 0..len {
                area[i + distance] = area[i];
            }
        }
        Ok(())
    }

    #[inline(never)]
    fn copy_many(&mut self, position: usize, distance: usize, len: usize) {
        let (before, after) = self.values.split_at_mut(position);
        let source = &before[position - distance..];
        let target = &mut after[..len];
        if distance >= len {
            target.copy_from_slice(&source[..len]);
        } else if distance == 1 {
            target.fill(source[0]);
        } else {
            target[..distance].copy_from_slice(source);
            let mut copied = distance;
            while copied < len {
                let count = copied.min(len - copied);
                target.copy_within(..count, copied);
                copied += count;
            }
        }
    }

    /// Adds a pixel from the color cache.
    #[inline(always)]
    fn add_cached(&mut self, position: usize, index: usize) {
        // There are symbols for the cache only if there is one.
        if let Some(cache) = &mut self.cache {
            for &pixel in &self.values[self.cached..position] {
                cache.insert(pixel);
            }
            self.cached = position;
            self.values[position] = cache.get(index);
        }
    }
}

/// Reads the rest of a length or of a distance. At most 56 bits are used by a prefix and what follows.
#[inline]
fn read_prefixed(prefix: usize, reader: &mut BitReader<'_>) -> usize {
    if prefix < 4 {
        return prefix + 1;
    }
    let bits = (prefix as u32 - 2) >> 1;
    reader.ensure(bits);
    ((2 + (prefix & 1)) << bits) + reader.take(bits) as usize + 1
}

/// Turns the code of a distance into a number of pixels.
#[inline]
fn distance_from_code(code: usize, width: usize) -> usize {
    let Some(&near) = NEAR_DISTANCES.get(code - 1) else {
        return code - NEAR_DISTANCES.len();
    };
    let (rows, columns) = (usize::from(near >> 4), usize::from(near & 0xf));
    (rows * width + 8).saturating_sub(columns).max(1)
}

impl Group {
    /// Reads the components after green, for which there must be 30 bits.
    #[inline]
    fn read_pixel(&self, green: usize, codes: &[Code], reader: &mut BitReader<'_>) -> u32 {
        let red = self.red.read(codes, reader);
        let blue = self.blue.read(codes, reader);
        reader.ensure(MAX_CODE_LEN as u32);
        let alpha = self.alpha.read(codes, reader);
        (alpha << 24 | red << 16 | green << 8 | blue) as u32
    }
}

impl Codes {
    fn read(
        reader: &mut BitReader<'_>,
        width: usize,
        height: usize,
        cache_len: usize,
        can_have_groups: bool,
    ) -> Result<Self> {
        let mut result = Self::default();
        // Index of the groups that are used, in the order in which they are first used.
        let mut used = Vec::new();
        let mut used_len = 1;
        if can_have_groups && reader.read(1) == 1 {
            let tiles = read_tiles(reader, width, height)?;
            result.tile_bits = tiles.bits;
            result.tiles_per_row = super::tiles(width, tiles.bits);
            result.group_of_tile = memory::zeros(tiles.values.len())?;
            used_len = 0;
            for (group, value) in result.group_of_tile.iter_mut().zip(tiles.values) {
                let index = (value >> 8 & 0xffff) as usize;
                if index >= used.len() {
                    used.resize(index + 1, None);
                }
                *group = *used[index].get_or_insert_with(|| {
                    let index = used_len as u16;
                    used_len += 1;
                    index
                });
            }
        } else {
            used.push(Some(0));
        }

        let empty = Group {
            green: Tree::default(),
            red: Tree::default(),
            blue: Tree::default(),
            alpha: Tree::default(),
            distance: Tree::default(),
            kind: GroupKind::Constant(0),
        };
        result.groups = memory::with_room(used_len)?;
        result.groups.resize(used_len, empty);
        let mut lens = [0; MAX_SYMBOLS];
        for index in used {
            let start = result.codes.len();
            let mut read = |alphabet| {
                result
                    .codes
                    .try_reserve(MAX_TABLE_LEN)
                    .map_err(|_| DecodeError::OutOfMemory)?;
                read_tree(reader, &mut lens, alphabet, &mut result.codes)
            };
            let mut group = Group {
                green: read(LITERALS + LENGTH_PREFIXES + cache_len)?,
                red: read(LITERALS)?,
                blue: read(LITERALS)?,
                alpha: read(LITERALS)?,
                distance: read(DISTANCE_PREFIXES)?,
                kind: GroupKind::Constant(0),
            };
            if reader.is_past_end() {
                return Err(DecodeError::Truncated);
            }
            let Some(index) = index else {
                // Not used.
                result.codes.truncate(start);
                continue;
            };
            group.kind = result.kind_of(&group)?;
            result.groups[usize::from(index)] = group;
        }
        Ok(result)
    }

    /// Finds how to decode the pixels of a group.
    fn kind_of(&mut self, group: &Group) -> Result<GroupKind> {
        if [group.red, group.blue, group.alpha].into_iter().all(Tree::is_trivial) {
            // Nothing is read for these components.
            let rest = group.read_pixel(0, &self.codes, &mut BitReader::new(&[]));
            let green = u32::from(group.green.root(&self.codes, 0).value);
            return Ok(if group.green.is_trivial() && green < LITERALS as u32 {
                GroupKind::Constant(rest | green << 8)
            } else {
                GroupKind::OnlyGreen(rest)
            });
        }
        let mut table = [PixelCode::default(); 1 << PIXEL_BITS];
        for (bits, entry) in (0u32..).zip(&mut table) {
            let green = group.green.root(&self.codes, bits);
            let mut len = u32::from(green.len);
            if len > PIXEL_BITS {
                entry.len = LONG_PIXEL;
                continue;
            }
            entry.value = u32::from(green.value);
            entry.len = green.len | NOT_PIXEL;
            if entry.value >= LITERALS as u32 {
                continue;
            }
            let mut value = entry.value << 8;
            for (tree, shift) in [(group.red, 16), (group.blue, 0), (group.alpha, 24)] {
                let code = tree.root(&self.codes, bits >> len);
                len += u32::from(code.len);
                if len > PIXEL_BITS {
                    break;
                }
                value |= u32::from(code.value) << shift;
            }
            if len <= PIXEL_BITS {
                *entry = PixelCode { value, len: len as u8 };
            }
        }
        self.pixels.try_reserve(1).map_err(|_| DecodeError::OutOfMemory)?;
        self.pixels.push(table);
        Ok(GroupKind::Any(self.pixels.len() as u32 - 1))
    }

    /// Returns the group of a pixel, and the first position from which the group may be another one.
    #[inline]
    fn group_at(&self, position: usize, row: usize, width: usize) -> (usize, usize) {
        if self.group_of_tile.is_empty() {
            return (0, usize::MAX);
        }
        let row_start = row * width;
        let tile = (position - row_start) >> self.tile_bits;
        let group = self.group_of_tile[(row >> self.tile_bits) * self.tiles_per_row + tile];
        (group.into(), row_start + width.min((tile + 1) << self.tile_bits))
    }
}

/// Reads a code, and adds its table to `codes`.
fn read_tree(
    reader: &mut BitReader<'_>,
    lens: &mut [u8; MAX_SYMBOLS],
    alphabet: usize,
    codes: &mut Vec<Code>,
) -> Result<Tree> {
    let lens = &mut lens[..];
    lens[..alphabet.max(LITERALS)].fill(0);
    if reader.read(1) == 1 {
        // One or two symbols.
        let has_two = reader.read(1) == 1;
        let bits = if reader.read(1) == 1 { 8 } else { 1 };
        lens[reader.read(bits) as usize] = 1;
        if has_two {
            lens[reader.read(8) as usize] = 1;
        }
    } else {
        read_code_lengths(reader, &mut lens[..alphabet])?;
    }
    huffman::build(&lens[..alphabet], codes).ok_or(DecodeError::Corrupt("invalid code"))
}

/// Reads the lengths of the codes of the symbols, which are coded too.
fn read_code_lengths(reader: &mut BitReader<'_>, lens: &mut [u8]) -> Result<()> {
    let mut lens_of_lens = [0; CODE_LENGTH_ORDER.len()];
    let count = reader.read(4) as usize + 4;
    for &symbol in &CODE_LENGTH_ORDER[..count] {
        lens_of_lens[symbol] = reader.read(3) as u8;
    }
    let mut codes = Vec::with_capacity(1 << 7);
    let tree = huffman::build(&lens_of_lens, &mut codes).ok_or(DecodeError::Corrupt("invalid code"))?;

    let mut symbols_left = usize::MAX;
    if reader.read(1) == 1 {
        let bits = 2 + 2 * reader.read(3);
        symbols_left = 2 + reader.read(bits) as usize;
        if symbols_left > lens.len() {
            return Err(DecodeError::Corrupt("too many symbols"));
        }
    }
    let mut last = 8;
    let mut i = 0;
    while i < lens.len() && symbols_left > 0 {
        symbols_left -= 1;
        reader.ensure(MAX_CODE_LEN as u32);
        let (len, repeat) = match tree.read(&codes, reader) {
            16 => (last, reader.read(2) + 3),
            17 => (0, reader.read(3) + 3),
            18 => (0, reader.read(7) + 11),
            len => {
                let len = len as u8;
                if len > 0 {
                    last = len;
                }
                (len, 1)
            }
        };
        lens.get_mut(i..i + repeat as usize)
            .ok_or(DecodeError::Corrupt("too many symbols"))?
            .fill(len);
        i += repeat as usize;
    }
    Ok(())
}
