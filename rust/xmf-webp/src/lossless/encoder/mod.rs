//! Compression without loss.
//!
//! The files are the same ones as those of libwebp, for the same settings.

#![allow(clippy::cast_sign_loss)] // The costs are never negative, but their differences are.

mod bit_writer;
mod cost;
mod entropy;
mod histogram;
mod huffman;
mod log;
mod palette;
mod references;
mod residual;
mod simd;
mod transform;

use bit_writer::BitWriter;
use entropy::symbols_cost;
use histogram::{group_tiles, symbols, GroupSettings, Histograms, ALPHA, BLUE, COMPONENTS, DISTANCE, GREEN, RED};
use huffman::{Code, CodeBuilder};
use log::{log2, PRECISION};
use palette::Order;
use references::{find_references, prefix, Match, MatchFinder, Reference, ReferenceSettings, Search, MAX_CACHE_BITS};
use transform::{sub_pixels, TileSettings, MAX_TILE_BITS};

use super::{tiles, LENGTH_PREFIXES, LITERALS, SIGNATURE};
use crate::error::OutOfMemory;
use crate::memory;

const MIN_TILE_BITS: u32 = 2;

/// Types of the transforms in the files.
const PREDICTION: u32 = 0;
const DECORRELATION: u32 = 1;
const GREEN_SUBTRACTION: u32 = 2;
const PALETTE: u32 = 3;

/// How much work is done to make the file smaller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Effort {
    /// Which methods are used, from 0 to 6.
    pub(crate) method: u32,
    /// How long each method searches, from 0 to 100.
    pub(crate) quality: u32,
}

impl Effort {
    fn is_fast(self) -> bool {
        self.method == 0
    }
}

/// How the pixels are changed before they are compressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Transform {
    None,
    Prediction,
    Green,
    PredictionAndGreen,
    Palette(Order),
    PaletteAndPrediction(Order),
}

impl Transform {
    fn palette_order(self) -> Option<Order> {
        match self {
            Self::Palette(order) | Self::PaletteAndPrediction(order) => Some(order),
            _ => None,
        }
    }
}

/// Settings of the compression of a picture.
#[derive(Debug)]
struct Plan {
    /// Colors of the picture, if there are few.
    colors: Option<Vec<u32>>,
    transforms: Vec<Transform>,
    /// Whether the red and blue components are zeros after the first transform.
    is_green_only: bool,
    /// Logarithm of the size of the tiles that have their codes.
    group_bits: u32,
    /// Largest logarithm of the size of the tiles of the transforms.
    transform_bits: u32,
    /// Whether to also try without a cache.
    without_cache: bool,
}

/// Number of tiles of a picture.
fn tile_count(width: usize, height: usize, tile_bits: u32) -> usize {
    tiles(width, tile_bits) * tiles(height, tile_bits)
}

/// Changes the size of tiles if there are too many, or if there is only one.
fn limit_tile_bits(width: usize, height: usize, tile_bits: u32, max_count: usize) -> u32 {
    let mut tile_bits = tile_bits.clamp(MIN_TILE_BITS, MAX_TILE_BITS);
    while tile_bits < MAX_TILE_BITS && tile_count(width, height, tile_bits) > max_count {
        tile_bits += 1;
    }
    while tile_bits > MIN_TILE_BITS && tile_count(width, height, tile_bits - 1) == 1 {
        tile_bits -= 1;
    }
    tile_bits
}

impl Plan {
    fn new(argb: &[u32], width: usize, height: usize, effort: Effort) -> Self {
        const MAX_GROUP_TILES: usize = 2600;

        let Effort { method, quality } = effort;
        let colors = palette::colors(argb);
        let group_bits = if colors.is_some() { 9 } else { 7 } - method;
        let group_bits = limit_tile_bits(width, height, group_bits, MAX_GROUP_TILES);
        let transform_bits = group_bits.min(match method {
            0..=3 => 6,
            4 => 5,
            _ => 4,
        });
        let color_count = colors.as_ref().map(Vec::len);
        let mut plan = Self {
            colors,
            transforms: Vec::new(),
            is_green_only: false,
            group_bits,
            transform_bits,
            without_cache: false,
        };
        if effort.is_fast() {
            plan.transforms.push(match color_count {
                Some(_) => Transform::Palette(Order::Sorted),
                None => Transform::PredictionAndGreen,
            });
            return plan;
        }
        let (best, is_green_only) = best_transform(argb, width, color_count, tile_count(width, height, transform_bits));
        plan.is_green_only = is_green_only;
        if method == 6 && quality == 100 {
            plan.without_cache = true;
            plan.transforms.extend([
                Transform::None,
                Transform::Prediction,
                Transform::Green,
                Transform::PredictionAndGreen,
            ]);
            if color_count.is_some() {
                let orders = [Order::SmallSteps, Order::Neighbors];
                plan.transforms.extend(orders.map(Transform::Palette));
                plan.transforms.extend(orders.map(Transform::PaletteAndPrediction));
            }
        } else {
            plan.transforms.push(best);
            if method == 5 && quality >= 75 {
                plan.without_cache = true;
                if let Transform::Palette(order) = best {
                    plan.transforms.push(Transform::PaletteAndPrediction(order));
                }
            }
        }
        plan
    }
}

/// Estimates which transform is the best one, from the histograms of the components.
///
/// Also returns whether the red and blue components are zeros after it.
fn best_transform(argb: &[u32], width: usize, colors: Option<usize>, transform_tiles: usize) -> (Transform, bool) {
    /// The histograms of pixels and of their differences are after each other.
    const ALPHAS: usize = 0;
    const GREENS: usize = 2;
    const REDS: usize = 4;
    const BLUES: usize = 6;
    const REDS_WITHOUT_GREEN: usize = 8;
    const BLUES_WITHOUT_GREEN: usize = 10;
    const HASHES: usize = 12;

    if colors.is_some_and(|colors| colors <= 16) {
        return (Transform::Palette(Order::SmallSteps), true);
    }
    let mut counts = vec![[0u32; 256]; 13];
    let mut previous = argb[0];
    for (y, row) in argb.chunks_exact(width).enumerate() {
        let above = if y == 0 { &[] } else { &argb[(y - 1) * width..][..width] };
        for (x, &pixel) in row.iter().enumerate() {
            let difference = sub_pixels(pixel, previous);
            previous = pixel;
            // Most repeated pixels will be copies.
            if difference == 0 || above.get(x) == Some(&pixel) {
                continue;
            }
            for (i, pixel) in [pixel, difference].into_iter().enumerate() {
                let [blue, green, red, alpha] = pixel.to_le_bytes();
                counts[ALPHAS + i][usize::from(alpha)] += 1;
                counts[GREENS + i][usize::from(green)] += 1;
                counts[REDS + i][usize::from(red)] += 1;
                counts[BLUES + i][usize::from(blue)] += 1;
                counts[REDS_WITHOUT_GREEN + i][usize::from(red.wrapping_sub(green))] += 1;
                counts[BLUES_WITHOUT_GREEN + i][usize::from(blue.wrapping_sub(green))] += 1;
            }
            let hash = pixel.wrapping_add(pixel >> 19).wrapping_mul(0x39c5_fba7) >> 24;
            counts[HASHES][hash as usize] += 1;
        }
    }
    for differences in counts[..HASHES].iter_mut().skip(1).step_by(2) {
        differences[0] += 1;
    }

    let costs: Vec<u64> = counts.iter().map(|counts| symbols_cost(counts)).collect();
    let cost = |histograms: [usize; 4]| histograms.iter().map(|&i| costs[i]).sum::<u64>();
    let tiles_cost = |symbols: u32| transform_tiles as u64 * u64::from(log2(symbols));
    let candidates = [
        (Transform::None, [ALPHAS, GREENS, REDS, BLUES], 0),
        (
            Transform::Prediction,
            [ALPHAS + 1, GREENS + 1, REDS + 1, BLUES + 1],
            tiles_cost(14),
        ),
        (
            Transform::Green,
            [ALPHAS, GREENS, REDS_WITHOUT_GREEN, BLUES_WITHOUT_GREEN],
            0,
        ),
        (
            Transform::PredictionAndGreen,
            [ALPHAS + 1, GREENS + 1, REDS_WITHOUT_GREEN + 1, BLUES_WITHOUT_GREEN + 1],
            tiles_cost(24),
        ),
    ];
    let candidates = candidates.map(|(transform, histograms, extra)| {
        let [_, _, red, blue] = histograms;
        (transform, cost(histograms) + extra, [red, blue])
    });
    let palette = colors.map(|colors| {
        let cost = costs[HASHES] + ((colors as u64 * 8) << PRECISION);
        (Transform::Palette(Order::SmallSteps), cost, [REDS, BLUES])
    });
    let best = candidates.into_iter().chain(palette).min_by_key(|&(_, cost, _)| cost);
    let (transform, _, histograms) = best.unwrap_or(candidates[0]);
    let is_zero = |i: usize| counts[i][1..].iter().all(|&count| count == 0);
    (transform, histograms.into_iter().all(is_zero))
}

/// Compresses pictures. This has the memory that it needs.
#[derive(Debug)]
struct Encoder {
    effort: Effort,
    finder: MatchFinder,
    matches: Vec<Match>,
    /// The matches of the small pictures.
    small_matches: Vec<Match>,
    codes: CodeBuilder,
}

impl Encoder {
    /// Writes a small picture that has no transform, no cache and no groups, such as the settings of the tiles.
    fn write_simple(
        &mut self,
        argb: &[u32],
        width: usize,
        quality: u32,
        writer: &mut BitWriter,
    ) -> Result<(), OutOfMemory> {
        let is_fast = self.effort.is_fast();
        let matches = self
            .finder
            .find(&mut self.small_matches, argb, width, quality, is_fast)?;
        let settings = ReferenceSettings {
            quality,
            // These pictures are small: only the search for the matches is fast.
            is_fast: false,
            search: Search::Everywhere,
            max_cache_bits: 0,
            without_cache: false,
        };
        let (found, _) = find_references(argb, width, matches, settings)?;
        let mut histograms = Histograms::of(&found.references, 0)?;
        writer.reserve(1)?;
        writer.put(0, 1); // No cache.
        let codes = self.write_codes(&mut histograms, writer)?;
        write_references(&found.references, &codes, histograms.symbols_len(), writer, |_| 0)
    }

    /// Creates and writes the codes of groups. Returns them.
    fn write_codes(&mut self, histograms: &mut Histograms, writer: &mut BitWriter) -> Result<Vec<Code>, OutOfMemory> {
        let len = histograms.symbols_len();
        let count = histograms.iter_mut().count();
        let mut codes = memory::zeros::<Code>(count * len)?;
        for (counts, codes) in histograms.iter_mut().zip(codes.chunks_exact_mut(len)) {
            for component in 0..COMPONENTS {
                let symbols = symbols(component, len);
                let codes = &mut codes[symbols.clone()];
                self.codes.build(&mut counts[symbols], codes);
                self.codes.write(codes, writer)?;
            }
        }
        Ok(codes)
    }

    /// Writes the pixels in several ways, and keeps the smallest one.
    fn write_pixels(
        &mut self,
        argb: &[u32],
        width: usize,
        plan: &Plan,
        max_cache_bits: u32,
        start: BitWriter,
    ) -> Result<BitWriter, OutOfMemory> {
        let Effort { quality, .. } = self.effort;
        let is_fast = self.effort.is_fast();
        let height = argb.len() / width;
        let has_very_few_colors = plan.colors.as_ref().is_some_and(|colors| colors.len() <= 16);
        let searches: &[Search] = if has_very_few_colors && !is_fast {
            &[Search::Everywhere, Search::Near]
        } else {
            &[Search::Everywhere]
        };
        let mut matches_memory = core::mem::take(&mut self.matches);
        let matches = self.finder.find(&mut matches_memory, argb, width, quality, is_fast)?;
        let mut best: Option<BitWriter> = None;
        for &search in searches {
            let settings = ReferenceSettings {
                quality,
                is_fast,
                search,
                max_cache_bits,
                without_cache: plan.without_cache,
            };
            let (found, without_cache) = find_references(argb, width, matches, settings)?;
            let without_cache = without_cache.filter(|_| found.cache_bits > 0);
            let attempts = [
                Some((found.references, found.cache_bits)),
                without_cache.map(|references| (references, 0)),
            ];
            for (references, cache_bits) in attempts.into_iter().flatten() {
                let mut writer = start.clone();
                writer.reserve(4)?;
                if cache_bits > 0 {
                    writer.put(cache_bits << 1 | 1, 5);
                } else {
                    writer.put(0, 1);
                }
                let settings = GroupSettings {
                    quality,
                    is_fast,
                    tile_bits: plan.group_bits,
                    cache_bits,
                };
                let (groups, mut histograms) = group_tiles(&references, width, height, settings)?;
                let has_groups = groups.iter().any(|&group| group > 0);
                let mut tiles_of_groups = TileSettings {
                    pixels: groups.into_iter().map(|group| group << 8).collect(),
                    tile_bits: plan.group_bits,
                };
                writer.put(u32::from(has_groups), 1);
                if has_groups {
                    tiles_of_groups.enlarge_tiles(width, height);
                    writer.put(tiles_of_groups.tile_bits - MIN_TILE_BITS, 3);
                    let tiles_per_row = tiles(width, tiles_of_groups.tile_bits);
                    self.write_simple(&tiles_of_groups.pixels, tiles_per_row, quality, &mut writer)?;
                }
                let codes = self.write_codes(&mut histograms, &mut writer)?;
                let len = histograms.symbols_len();
                if has_groups {
                    let TileSettings { pixels, tile_bits } = &tiles_of_groups;
                    let tiles_per_row = tiles(width, *tile_bits);
                    let (mut x, mut y) = (0, 0);
                    write_references(&references, &codes, len, &mut writer, |reference| {
                        let tile = (y >> tile_bits) * tiles_per_row + (x >> tile_bits);
                        x += reference.len();
                        while x >= width {
                            x -= width;
                            y += 1;
                        }
                        (pixels[tile] >> 8) as usize
                    })?;
                } else {
                    write_references(&references, &codes, len, &mut writer, |_| 0)?;
                }
                if best.as_ref().map_or(true, |best| writer.len() < best.len()) {
                    best = Some(writer);
                }
            }
        }
        self.matches = matches_memory;
        Ok(best.unwrap_or(start))
    }

    /// Writes a picture with a transform.
    fn write_transformed(
        &mut self,
        mut argb: Vec<u32>,
        width: usize,
        plan: &Plan,
        transform: Transform,
        mut writer: BitWriter,
    ) -> Result<BitWriter, OutOfMemory> {
        /// Quality of the search for the colors.
        const PALETTE_QUALITY: u32 = 20;
        const MAX_PREDICTION_TILES: usize = 1 << 14;

        let Effort { method, quality } = self.effort;
        let height = argb.len() / width;
        let mut width = width;
        writer.reserve(16)?;
        let mut max_cache_bits = MAX_CACHE_BITS;
        if let (Some(order), Some(sorted)) = (transform.palette_order(), &plan.colors) {
            let colors = palette::reorder(sorted, order, &argb, width)?;
            argb = palette::apply(&argb, width, &colors)?;
            width = tiles(width, palette::packing_bits(colors.len()));

            let is_trimmed = colors.len() >= palette::MIN_TRIMMED && colors.last() == Some(&0);
            let stored = &colors[..colors.len() - usize::from(is_trimmed)];
            put_transform(&mut writer, PALETTE);
            writer.put(stored.len() as u32 - 1, 8);
            let previous = core::iter::once(&0).chain(stored);
            let steps: Vec<u32> = stored.iter().zip(previous).map(|(&a, &b)| sub_pixels(a, b)).collect();
            self.write_simple(&steps, steps.len(), PALETTE_QUALITY, &mut writer)?;
            max_cache_bits = colors.len().ilog2() + 1;
        }
        if matches!(transform, Transform::Green | Transform::PredictionAndGreen) {
            put_transform(&mut writer, GREEN_SUBTRACTION);
            transform::subtract_green(&mut argb);
        }
        let write_tiles = |encoder: &mut Self, writer: &mut BitWriter, transform: u32, settings: &TileSettings| {
            writer.reserve(4)?;
            put_transform(writer, transform);
            writer.put(settings.tile_bits - MIN_TILE_BITS, 3);
            encoder.write_simple(&settings.pixels, tiles(width, settings.tile_bits), quality, writer)
        };
        if matches!(
            transform,
            Transform::Prediction | Transform::PredictionAndGreen | Transform::PaletteAndPrediction(_)
        ) {
            let max_bits = limit_tile_bits(width, height, plan.transform_bits, MAX_PREDICTION_TILES);
            let min_bits = max_bits.saturating_sub(2 * method.saturating_sub(4));
            let min_bits = limit_tile_bits(width, height, min_bits, MAX_PREDICTION_TILES);
            let is_fast = self.effort.is_fast();
            let settings = transform::predict(&mut argb, width, height, min_bits, max_bits, is_fast)?;
            write_tiles(self, &mut writer, PREDICTION, &settings)?;
            if !is_fast && transform.palette_order().is_none() && !plan.is_green_only {
                let settings = transform::decorrelate(&mut argb, width, height, plan.transform_bits, quality)?;
                write_tiles(self, &mut writer, DECORRELATION, &settings)?;
            }
        }
        writer.put(0, 1); // No other transform.
        self.write_pixels(&argb, width, plan, max_cache_bits, writer)
    }
}

fn put_transform(writer: &mut BitWriter, transform: u32) {
    writer.put(transform << 1 | 1, 3);
}

/// Writes pixels. `group_of` gives the group of the codes of each reference.
#[inline]
fn write_references(
    references: &[Reference],
    codes: &[Code],
    len: usize,
    writer: &mut BitWriter,
    mut group_of: impl FnMut(Reference) -> usize,
) -> Result<(), OutOfMemory> {
    for references in references.chunks(1024) {
        writer.reserve(4 * references.len())?;
        for &reference in references {
            let codes = &codes[group_of(reference) * len..][..len];
            let code = |component: usize, symbol: usize| codes[symbols(component, len).start + symbol];
            match reference {
                Reference::Literal(argb) => {
                    let [blue, green, red, alpha] = argb.to_le_bytes().map(usize::from);
                    let (green, red) = (code(GREEN, green), code(RED, red));
                    writer.put(green.bits() | red.bits() << green.len(), green.len() + red.len());
                    let (blue, alpha) = (code(BLUE, blue), code(ALPHA, alpha));
                    writer.put(blue.bits() | alpha.bits() << blue.len(), blue.len() + alpha.len());
                }
                Reference::Cached(index) => {
                    let code = code(GREEN, LITERALS + LENGTH_PREFIXES + usize::from(index));
                    writer.put(code.bits(), code.len());
                }
                Reference::Copy { len, distance } => {
                    for (component, first, value) in [(GREEN, LITERALS, u32::from(len)), (DISTANCE, 0, distance)] {
                        let (prefix, extra_len) = prefix(value);
                        let code = code(component, first + prefix as usize);
                        writer.put(code.bits(), code.len());
                        writer.put((value - 1) & ((1 << extra_len) - 1), extra_len);
                    }
                }
            }
        }
    }
    Ok(())
}

/// Compresses a picture. Returns the data of its chunk.
///
/// `argb` has the rows without padding. The width and the height are at most 16384.
pub(crate) fn encode_picture(argb: Vec<u32>, width: usize, effort: Effort) -> Result<Vec<u8>, OutOfMemory> {
    let height = argb.len() / width;
    let has_alpha = argb.iter().fold(u32::MAX, |all, pixel| all & pixel) < 0xff00_0000;
    let mut writer = BitWriter::default();
    writer.reserve(4)?;
    writer.put(SIGNATURE, 8);
    writer.put(width as u32 - 1, 14);
    writer.put(height as u32 - 1, 14);
    writer.put(u32::from(has_alpha), 1);
    writer.put(0, 3); // Version.
    Ok(encode(argb, width, effort, writer)?.into_bytes())
}

/// Compresses the transparency of a lossy picture.
pub(crate) fn encode_alpha(values: &[u8], width: usize) -> Result<Vec<u8>, OutOfMemory> {
    let mut argb = memory::with_room(values.len())?;
    argb.extend(values.iter().map(|&value| u32::from(value) << 8));
    let effort = Effort { method: 4, quality: 32 };
    Ok(encode(argb, width, effort, BitWriter::default())?.into_bytes())
}

/// Compresses the pixels, after what `writer` already has.
fn encode(mut argb: Vec<u32>, width: usize, effort: Effort, writer: BitWriter) -> Result<BitWriter, OutOfMemory> {
    let plan = Plan::new(&argb, width, argb.len() / width, effort);
    let mut encoder = Encoder {
        effort,
        finder: MatchFinder::default(),
        matches: Vec::new(),
        small_matches: Vec::new(),
        codes: CodeBuilder::default(),
    };
    let mut best: Option<BitWriter> = None;
    for (i, &transform) in plan.transforms.iter().enumerate() {
        let is_last = i == plan.transforms.len() - 1;
        let pixels = if is_last {
            core::mem::take(&mut argb)
        } else {
            let mut copy = memory::with_room(argb.len())?;
            copy.extend_from_slice(&argb);
            copy
        };
        let attempt = encoder.write_transformed(pixels, width, &plan, transform, writer.clone())?;
        if best.as_ref().map_or(true, |best| attempt.len() < best.len()) {
            best = Some(attempt);
        }
    }
    Ok(best.unwrap_or(writer))
}
