//! Changes of the pixels that make them easier to compress.

use wide::i16x8;

use super::entropy::{entropy, Total};
use super::log::{div_round, PRECISION};
use super::residual::write_residuals;
use crate::error::OutOfMemory;
use crate::lossless::tiles;
use crate::memory;

/// Alpha of the pixels of pictures that have settings for tiles.
const OPAQUE: u32 = 0xff00_0000;

/// Largest logarithm of the size of the tiles.
pub(super) const MAX_TILE_BITS: u32 = 9;

/// Number of ways to predict a pixel.
const MODES: usize = 14;
/// The one that is used without trying the other ones.
const FAST_MODE: u32 = 11;

/// Subtracts the components, modulo 256.
#[inline]
pub(super) fn sub_pixels(a: u32, b: u32) -> u32 {
    let alpha_green = (a | 0x00ff_00ff).wrapping_sub(b & 0xff00_ff00);
    let red_blue = (a | 0xff00_ff00).wrapping_sub(b & 0x00ff_00ff);
    alpha_green & 0xff00_ff00 | red_blue & 0x00ff_00ff
}

/// Subtracts the green component from the blue and red ones.
pub(super) fn subtract_green(argb: &mut [u32]) {
    for pixel in argb {
        let green = *pixel >> 8 & 0xff;
        *pixel = sub_pixels(*pixel, green << 16 | green);
    }
}

/// Settings of the tiles of a transform, stored as pixels.
#[derive(Debug)]
pub(super) struct TileSettings {
    pub(super) pixels: Vec<u32>,
    /// Logarithm of the size of the tiles.
    pub(super) tile_bits: u32,
}

impl TileSettings {
    /// Uses larger tiles if this changes nothing.
    pub(super) fn enlarge_tiles(&mut self, width: usize, height: usize) {
        let columns = tiles(width, self.tile_bits);
        let rows = tiles(height, self.tile_bits);
        let pixels = &mut self.pixels[..columns * rows];
        let row = |y: usize| &pixels[y * columns..][..columns];
        let mut bits = 0;
        while self.tile_bits + bits < MAX_TILE_BITS {
            let step = 1 << bits;
            if (0..rows.saturating_sub(step))
                .step_by(2 * step)
                .any(|y| row(y) != row(y + step))
            {
                break;
            }
            bits += 1;
        }
        while bits > 0 {
            let is_same = |tiles: &[u32]| tiles.iter().all(|&tile| tile == tiles[0]);
            if (0..rows).all(|y| row(y).chunks(1 << bits).all(is_same)) {
                break;
            }
            bits -= 1;
        }
        if bits > 0 {
            self.tile_bits += bits;
            let mut to = 0;
            for y in (0..rows).step_by(1 << bits) {
                for x in (0..columns).step_by(1 << bits) {
                    pixels[to] = pixels[y * columns + x];
                    to += 1;
                }
            }
            self.pixels.truncate(to);
        }
    }
}

/// Weights of the values near zero, from the nearest ones, for the first weight.
const fn near_weights(first: i64) -> [i64; 16] {
    let mut weights = [0; 16];
    let mut weight = first << PRECISION;
    let mut distance = 1;
    while distance < 16 {
        weights[distance] = weight;
        weight = div_round(6 * weight, 10);
        distance += 1;
    }
    weights
}

/// Reduction of the cost of a histogram for the values near zero.
fn bias(counts: &[u32; 256], weight_of_zero: i64, weights: &[i64; 16]) -> i64 {
    let mut bits = (weight_of_zero * i64::from(counts[0])) << PRECISION;
    for distance in 1..16 {
        let count = counts[distance] + counts[256 - distance];
        if count > 0 {
            bits += div_round(weights[distance] * i64::from(count), 100);
        }
    }
    div_round(bits, 10)
}

/// Histograms of the components of residuals.
type Residuals = [[u32; 256]; 4];

fn add_residuals(counts: &mut Residuals, residuals: &[u32]) {
    /// Adds the components, but not the zeros in alpha.
    #[inline(always)]
    fn add(counts: &mut Residuals, residual: u32) {
        let [blue, green, red, alpha] = residual.to_le_bytes().map(usize::from);
        counts[0][blue] += 1;
        counts[1][green] += 1;
        counts[2][red] += 1;
        counts[3][alpha] += u32::from(alpha > 0);
    }

    // Zeros are frequent, and it is slow to always add to the same counts.
    let (mut zeros, mut opaque) = (0, 0);
    let groups = residuals.chunks_exact(4);
    for &residual in groups.remainder() {
        add(counts, residual);
        opaque += u32::from(residual >> 24 == 0);
    }
    for group in groups {
        let all = group.iter().fold(0, |all, residual| all | residual);
        if all == 0 {
            zeros += 4;
        } else if all >> 24 == 0 {
            opaque += 4;
            for &residual in group {
                let [blue, green, red, _] = residual.to_le_bytes().map(usize::from);
                counts[0][blue] += 1;
                counts[1][green] += 1;
                counts[2][red] += 1;
            }
        } else {
            for &residual in group {
                add(counts, residual);
                opaque += u32::from(residual >> 24 == 0);
            }
        }
    }
    for (counts, more) in counts.iter_mut().zip([0, 0, 0, opaque]) {
        counts[0] += zeros + more;
    }
}

fn add_all(to: &mut Residuals, from: &Residuals) {
    for (to, from) in to.iter_mut().flatten().zip(from.iter().flatten()) {
        *to += from;
    }
}

/// Choice of the predictions for one size of the tiles.
struct ModeChoice {
    tile_bits: u32,
    tiles_per_row: usize,
    /// Residuals of the current tile, for each mode.
    current: Vec<Residuals>,
    /// Residuals of the previous tiles, with their modes.
    total: [Total; 4],
    /// Number of uses of each mode.
    uses: [u32; MODES],
    modes: Vec<u32>,
}

impl ModeChoice {
    fn new(width: usize, height: usize, tile_bits: u32) -> Result<Self, OutOfMemory> {
        let tiles_per_row = tiles(width, tile_bits);
        let mut current = memory::with_room(MODES)?;
        current.resize(MODES, [[0; 256]; 4]);
        Ok(Self {
            tile_bits,
            tiles_per_row,
            current,
            total: core::array::from_fn(|_| Total::new()),
            uses: [0; MODES],
            modes: memory::zeros(tiles_per_row * tiles(height, tile_bits))?,
        })
    }

    /// Chooses the best mode for a tile.
    fn choose(&mut self, x: usize, y: usize) {
        const WEIGHTS: [i64; 16] = near_weights(94);

        let index = y * self.tiles_per_row + x;
        let mode_at = |index: usize| (self.modes[index] >> 8 & 0xff) as usize;
        let left = (x > 0).then(|| mode_at(index - 1));
        let above = (y > 0).then(|| mode_at(index - self.tiles_per_row));
        let cost = |mode: usize| {
            // From alpha to blue. The order does not matter.
            let components = self.current[mode].iter().zip(&self.total);
            let cost: i64 = components
                .map(|(current, total)| total.entropy_with(current) - bias(current, 1, &WEIGHTS))
                .sum();
            let same = i64::from(left == Some(mode)) + i64::from(above == Some(mode));
            cost - same * (15 << PRECISION)
        };
        let best = (0..MODES).min_by_key(|&mode| cost(mode)).unwrap_or(0);
        for (total, counts) in self.total.iter_mut().zip(&self.current[best]) {
            total.add(counts);
        }
        self.uses[best] += 1;
        self.modes[index] = OPAQUE | (best as u32) << 8;
    }

    /// Cost of the residuals and of the modes.
    fn cost(&self) -> i64 {
        entropy(&self.uses) + self.total.iter().map(Total::entropy).sum::<i64>()
    }
}

/// Finds the best predictions, for the best size of the tiles.
fn choose_modes(
    argb: &[u32],
    width: usize,
    height: usize,
    min_bits: u32,
    max_bits: u32,
) -> Result<TileSettings, OutOfMemory> {
    let mut choices = memory::with_room((max_bits - min_bits) as usize + 1)?;
    for tile_bits in min_bits..=max_bits {
        choices.push(ModeChoice::new(width, height, tile_bits)?);
    }
    let last = choices.len() - 1;
    // The histograms of tiles of up to 16 pixels are updated directly. Those of larger ones are sums.
    let direct = (max_bits.min(4).max(min_bits) - min_bits) as usize;
    let (columns, rows) = (tiles(width, min_bits), tiles(height, min_bits));
    let mut residuals = [0; 1 << MAX_TILE_BITS];

    // The tiles of each large tile, in Z order.
    let large = 1 << last;
    let mut chosen = memory::zeros::<u8>(0)?;
    chosen.clear();
    for large_y in (0..rows).step_by(large) {
        for large_x in (0..columns).step_by(large) {
            for order in 0..large * large {
                let (x, y) = (large_x + even_bits(order), large_y + even_bits(order >> 1));
                if x >= columns || y >= rows {
                    continue;
                }
                let (start_x, start_y) = (x << min_bits, y << min_bits);
                let tile_width = (width - start_x).min(1 << min_bits);
                for mode in 0..MODES {
                    for row in start_y..height.min(start_y + (1 << min_bits)) {
                        let residuals = &mut residuals[..tile_width];
                        write_residuals(mode as u32, argb, width, start_x, row, residuals);
                        for choice in &mut choices[..=direct] {
                            add_residuals(&mut choice.current[mode], residuals);
                        }
                    }
                }

                // Choose for this tile, and for larger ones that end here.
                for level in 0..=last {
                    let is_end = |position: usize, start: usize, count: usize| {
                        position == count - 1 || (position - start + 1) % (1 << level) == 0
                    };
                    if level > direct {
                        let (smaller, larger) = choices.split_at_mut(level);
                        for (to, from) in larger[0].current.iter_mut().zip(&smaller[level - 1].current) {
                            add_all(to, from);
                        }
                    }
                    if level > 0 && !(is_end(x, large_x, columns) && is_end(y, large_y, rows)) {
                        break;
                    }
                    choices[level].choose(x >> level, y >> level);
                    chosen.push(level as u8);
                }
                for level in chosen.drain(..) {
                    choices[usize::from(level)].current.fill([[0; 256]; 4]);
                }
            }
        }
    }
    let best = choices.into_iter().min_by_key(ModeChoice::cost);
    let best = best.expect("there is at least one size");
    let mut settings = TileSettings {
        pixels: best.modes,
        tile_bits: best.tile_bits,
    };
    settings.enlarge_tiles(width, height);
    Ok(settings)
}

/// Puts the even bits of a number together.
fn even_bits(value: usize) -> usize {
    (0..usize::BITS / 2).fold(0, |bits, i| bits | (value >> (2 * i) & 1) << i)
}

/// Replaces the pixels by their differences from predictions. Returns the predictions of the tiles.
pub(super) fn predict(
    argb: &mut [u32],
    width: usize,
    height: usize,
    min_bits: u32,
    max_bits: u32,
    is_fast: bool,
) -> Result<TileSettings, OutOfMemory> {
    let settings = if is_fast {
        let count = tiles(width, max_bits) * tiles(height, max_bits);
        let mut pixels = memory::with_room(count)?;
        pixels.resize(count, OPAQUE | FAST_MODE << 8);
        TileSettings {
            pixels,
            tile_bits: max_bits,
        }
    } else {
        choose_modes(argb, width, height, min_bits, max_bits)?
    };

    // From the last row, because the residuals depend on the row above.
    let tile_len = 1 << settings.tile_bits;
    let tiles_per_row = tiles(width, settings.tile_bits);
    let mut residuals = memory::zeros(width)?;
    for y in (0..height).rev() {
        let modes = &settings.pixels[(y >> settings.tile_bits) * tiles_per_row..][..tiles_per_row];
        for (x, residuals) in residuals.chunks_mut(tile_len).enumerate() {
            write_residuals(modes[x] >> 8 & 0xff, argb, width, x * tile_len, y, residuals);
        }
        argb[y * width..][..width].copy_from_slice(&residuals);
    }
    Ok(settings)
}

/// Factors of the green and red components that are subtracted from other ones, in 1/32.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Factors {
    green_to_red: u8,
    green_to_blue: u8,
    red_to_blue: u8,
}

impl Factors {
    fn from_pixel(pixel: u32) -> Self {
        let [green_to_red, green_to_blue, red_to_blue, _] = pixel.to_le_bytes();
        Self {
            green_to_red,
            green_to_blue,
            red_to_blue,
        }
    }

    fn to_pixel(self) -> u32 {
        u32::from_le_bytes([self.green_to_red, self.green_to_blue, self.red_to_blue, 0xff])
    }

    fn apply(self, row: &mut [u32]) {
        for pixel in row {
            let red = red_without_green(*pixel, self.green_to_red);
            let blue = blue_without_others(*pixel, self.green_to_blue, self.red_to_blue);
            *pixel = *pixel & 0xff00_ff00 | u32::from(red) << 16 | u32::from(blue);
        }
    }
}

#[inline]
fn part(factor: u8, component: u32) -> u8 {
    ((i32::from(factor as i8) * i32::from(component as u8 as i8)) >> 5) as u8
}

#[inline]
fn red_without_green(pixel: u32, green_to_red: u8) -> u8 {
    ((pixel >> 16) as u8).wrapping_sub(part(green_to_red, pixel >> 8))
}

#[inline]
fn blue_without_others(pixel: u32, green_to_blue: u8, red_to_blue: u8) -> u8 {
    (pixel as u8)
        .wrapping_sub(part(green_to_blue, pixel >> 8))
        .wrapping_sub(part(red_to_blue, pixel >> 16))
}

/// Eight pixels of a tile, without their alpha.
#[derive(Debug, Clone, Copy, Default)]
struct Pixels {
    /// The components are in the high bytes, except the blue one.
    red: i16x8,
    green: i16x8,
    blue: i16x8,
}

/// The different pixels of a tile. Some are there several times.
#[derive(Debug, Default)]
struct Tile {
    pixels: Vec<Pixels>,
    counts: Vec<[u32; 8]>,
    left: Factors,
    above: Factors,
}

impl Tile {
    /// Collects the pixels of a tile, whose first one is the first one of `argb`.
    fn read(&mut self, argb: &[u32], stride: usize, width: usize, height: usize) {
        const POSITION_BITS: u32 = 8;

        self.pixels.clear();
        self.counts.clear();
        let mut len = 0;
        let mut colors = [0; 8];
        // Position of the last pixel with each hash.
        let mut positions = [(0, usize::MAX); 1 << POSITION_BITS];
        for row in argb.chunks(stride).take(height) {
            for &pixel in &row[..width] {
                let color = pixel & 0x00ff_ffff;
                let (last_color, position) =
                    &mut positions[(color.wrapping_mul(0x9e37_79b1) >> (32 - POSITION_BITS)) as usize];
                if *last_color == color && *position != usize::MAX {
                    self.counts[*position / 8][*position % 8] += 1;
                    continue;
                }
                (*last_color, *position) = (color, len);
                if len % 8 == 0 {
                    self.counts.push([0; 8]);
                }
                self.counts[len / 8][len % 8] = 1;
                colors[len % 8] = color;
                len += 1;
                if len % 8 == 0 {
                    self.push(&colors);
                }
            }
        }
        if len % 8 != 0 {
            self.push(&colors);
        }
    }

    fn push(&mut self, colors: &[u32; 8]) {
        self.pixels.push(Pixels {
            red: colors.map(|color| (color >> 8) as i16 & !0xff).into(),
            green: colors.map(|color| color as i16 & !0xff).into(),
            blue: colors.map(|color| color as i16 & 0xff).into(),
        });
    }

    /// Cost of a component, from its values in this tile and in the previous ones.
    #[inline(always)]
    fn cost(&self, component: impl Fn(&Pixels) -> i16x8, total: &Total) -> i64 {
        const WEIGHTS: [i64; 16] = near_weights(240);

        let mut counts = [0; 256];
        for (pixels, pixel_counts) in self.pixels.iter().zip(&self.counts) {
            let values = component(pixels).to_array();
            for (value, count) in values.into_iter().zip(pixel_counts) {
                counts[usize::from(value as u8)] += count;
            }
        }
        total.entropy_with(&counts) - bias(&counts, 3, &WEIGHTS)
    }

    /// Reduction of the cost of a factor that is easy to store.
    fn bonus(&self, factor: u8, of: impl Fn(&Factors) -> u8) -> i64 {
        let same = [of(&self.left), of(&self.above), 0];
        same.iter().map(|&other| i64::from(factor == other)).sum::<i64>() * (3 << PRECISION)
    }

    fn best_green_to_red(&self, quality: u32, total: &Total) -> u8 {
        let cost = |factor: i32| {
            // The high bits of the products have the components times the factor, divided by 32.
            let multiplier = i16x8::splat((factor as i8).into()) << 3;
            self.cost(
                |pixels| (pixels.red >> 8) - i16x8::mul_keep_high(pixels.green, multiplier),
                total,
            ) - self.bonus(factor as u8, |other| other.green_to_red)
        };
        let mut best = 0;
        let mut best_cost = cost(0);
        for round in 0..4 + ((7 * quality) >> 8) {
            let step = 32 >> round;
            for step in [-step, step] {
                let factor = best + step;
                let cost = cost(factor);
                if cost < best_cost {
                    (best, best_cost) = (factor, cost);
                }
            }
        }
        best as u8
    }

    fn best_to_blue(&self, quality: u32, total: &Total) -> (u8, u8) {
        const DIRECTIONS: [(i32, i32); 8] = [(0, -1), (0, 1), (-1, 0), (1, 0), (-1, -1), (-1, 1), (1, -1), (1, 1)];

        let cost = |(green, red): (i32, i32)| {
            let multipliers = [green, red].map(|factor| i16x8::splat((factor as i8).into()) << 3);
            self.cost(
                |pixels| {
                    let green = i16x8::mul_keep_high(pixels.green, multipliers[0]);
                    let red = i16x8::mul_keep_high(pixels.red, multipliers[1]);
                    pixels.blue - green - red
                },
                total,
            ) - self.bonus(green as u8, |other| other.green_to_blue)
                - self.bonus(red as u8, |other| other.red_to_blue)
        };
        let rounds = match quality {
            0..=24 => 1,
            25..=50 => 4,
            _ => 7,
        };
        let mut best = (0, 0);
        let mut best_cost = cost(best);
        let mut tried = Vec::with_capacity(1 + rounds * DIRECTIONS.len());
        tried.push(best);
        for step in [16, 16, 8, 4, 2, 2, 2].into_iter().take(rounds) {
            for (green, red) in DIRECTIONS {
                let factors = (best.0 + green * step, best.1 + red * step);
                if tried.contains(&factors) {
                    continue;
                }
                tried.push(factors);
                let cost = cost(factors);
                if cost < best_cost {
                    (best, best_cost) = (factors, cost);
                }
            }
            if step == 2 && best == (0, 0) {
                break;
            }
        }
        (best.0 as u8, best.1 as u8)
    }
}

/// Subtracts parts of the green and red components from the red and blue ones. Returns the factors of the tiles.
pub(super) fn decorrelate(
    argb: &mut [u32],
    width: usize,
    height: usize,
    tile_bits: u32,
    quality: u32,
) -> Result<TileSettings, OutOfMemory> {
    let tiles_per_row = tiles(width, tile_bits);
    let mut pixels: Vec<u32> = memory::with_room(tiles_per_row * tiles(height, tile_bits))?;
    let (mut total_red, mut total_blue) = (Total::new(), Total::new());
    let mut tile = Tile::default();
    for start_y in (0..height).step_by(1 << tile_bits) {
        for start_x in (0..width).step_by(1 << tile_bits) {
            if start_y > 0 {
                tile.above = Factors::from_pixel(pixels[pixels.len() - tiles_per_row]);
            }
            let tile_width = (width - start_x).min(1 << tile_bits);
            let tile_height = (height - start_y).min(1 << tile_bits);
            tile.read(&argb[start_y * width + start_x..], width, tile_width, tile_height);
            let green_to_red = tile.best_green_to_red(quality, &total_red);
            let (green_to_blue, red_to_blue) = tile.best_to_blue(quality, &total_blue);
            tile.left = Factors {
                green_to_red,
                green_to_blue,
                red_to_blue,
            };
            pixels.push(tile.left.to_pixel());

            for y in start_y..start_y + tile_height {
                tile.left.apply(&mut argb[y * width + start_x..][..tile_width]);
            }
            let (mut reds, mut blues) = ([0; 256], [0; 256]);
            for y in start_y..start_y + tile_height {
                let start = y * width + start_x;
                for position in start..start + tile_width {
                    // Most repeated pixels will be copies.
                    let pixel = argb[position];
                    if position >= 2 && pixel == argb[position - 2] && pixel == argb[position - 1] {
                        continue;
                    }
                    if position >= width + 2
                        && argb[position - 2..=position] == argb[position - width - 2..=position - width]
                    {
                        continue;
                    }
                    let [blue, _, red, _] = pixel.to_le_bytes();
                    reds[usize::from(red)] += 1;
                    blues[usize::from(blue)] += 1;
                }
            }
            total_red.add(&reds);
            total_blue.add(&blues);
        }
    }
    let mut settings = TileSettings { pixels, tile_bits };
    settings.enlarge_tiles(width, height);
    Ok(settings)
}
