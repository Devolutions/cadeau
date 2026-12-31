//! Floor of type 0: a curve from line spectral pairs. Only encoders from before 2001 used it.

use std::f64::consts::PI;

use crate::bits::{bit_width, BitReader};
use crate::codebook::Codebook;
use crate::HeaderError;

#[derive(Clone, Debug)]
pub(crate) struct Floor0 {
    order: usize,
    amplitude_bits: u32,
    amplitude_offset: f32,
    /// Indices of codebooks.
    books: Vec<usize>,
    /// For short and long blocks, the parts where the curve is flat.
    bands: [Vec<Band>; 2],
}

#[derive(Clone, Debug)]
struct Band {
    end: usize,
    /// Twice the cosine of the frequency.
    cosine: f32,
}

impl Floor0 {
    /// `half_blocks` are the numbers of frequencies of short and long blocks.
    pub(crate) fn parse(
        reader: &mut BitReader<'_>,
        books: &[Codebook],
        half_blocks: [usize; 2],
    ) -> Result<Self, HeaderError> {
        let mut read = |bits| reader.read(bits).ok_or(HeaderError::Invalid);
        let order = read(8)?;
        let rate = read(16)?;
        let map_size = read(16)?;
        let amplitude_bits = read(6)?;
        let amplitude_offset = read(8)?;
        let book_count = read(4)? + 1;
        if order == 0 || rate == 0 || map_size == 0 {
            return Err(HeaderError::Invalid);
        }
        let used_books = (0..book_count).map(|_| read(8).map(|index| index as usize));
        let used_books: Vec<usize> = used_books.collect::<Result<_, _>>()?;
        let is_usable = |&index: &usize| {
            let book: Option<&Codebook> = books.get(index);
            book.is_some_and(|book| book.has_vectors() && book.dimensions() > 0)
        };
        if !used_books.iter().all(is_usable) {
            return Err(HeaderError::Invalid);
        }
        Ok(Self {
            order: order as usize,
            amplitude_bits,
            amplitude_offset: amplitude_offset as f32,
            books: used_books,
            bands: half_blocks.map(|len| make_bands(rate as f32, map_size, len)),
        })
    }

    /// Reads the amplitude and the coefficients. Returns `None` if there is no sound, or not enough data.
    pub(crate) fn read(&self, reader: &mut BitReader<'_>, books: &[Codebook], curve: &mut Vec<f32>) -> Option<f32> {
        let amplitude = reader
            .read(self.amplitude_bits.min(32))
            .filter(|&amplitude| amplitude > 0)?;
        if self.amplitude_bits > 32 {
            return None; // As in libvorbis.
        }
        let largest = (1u64 << self.amplitude_bits) - 1;
        let amplitude = amplitude as f32 / largest as f32 * self.amplitude_offset;
        let book = reader.read_usize(bit_width(self.books.len() as u32))?;
        let book = &books[*self.books.get(book)?];

        curve.clear();
        curve.resize(self.order, 0.0);
        if !book.is_empty() {
            let mut last = 0.0;
            for out in curve.chunks_mut(book.dimensions()) {
                for (out, value) in out.iter_mut().zip(book.read_vector(reader)?) {
                    *out = value + last;
                }
                last = out[out.len() - 1];
            }
        }
        Some(amplitude)
    }

    /// Multiplies the spectrum of a block, or its start, by the curve.
    pub(crate) fn apply(&self, is_long: bool, amplitude: f32, curve: &mut [f32], spectrum: &mut [f32]) {
        for value in &mut *curve {
            *value = (2.0 * f64::from(*value).cos()) as f32;
        }
        let mut start = 0;
        for band in &self.bands[usize::from(is_long)] {
            if start >= spectrum.len() {
                break;
            }
            let end = band.end.min(spectrum.len());
            let gain = gain(curve, band.cosine, amplitude, self.amplitude_offset);
            for value in &mut spectrum[start..end] {
                *value *= gain;
            }
            start = end;
        }
    }
}

fn gain(curve: &[f32], cosine: f32, amplitude: f32, offset: f32) -> f32 {
    let (mut p, mut q) = (0.5f32, 0.5f32);
    let pairs = curve.chunks_exact(2);
    let last = pairs.remainder();
    for pair in pairs {
        q *= cosine - pair[0];
        p *= cosine - pair[1];
    }
    if let [last] = last {
        q *= cosine - last;
        p = p * (p * (4.0 - cosine * cosine));
        q *= q;
    } else {
        p = p * (p * (2.0 - cosine));
        q = q * (q * (2.0 + cosine));
    }
    let decibels = f64::from(amplitude) / f64::from(p + q).sqrt() - f64::from(offset);
    (decibels * f64::from(0.115_129_25f32)).exp() as f32
}

fn make_bands(rate: f32, map_size: u32, len: usize) -> Vec<Band> {
    let bark = |frequency: f32| {
        f64::from(13.1f32) * f64::from(0.000_74f32 * frequency).atan()
            + f64::from(2.24f32) * f64::from(frequency * frequency * 1.85e-8f32).atan()
            + f64::from(1e-4f32 * frequency)
    };
    let scale = (f64::from(map_size) / bark(rate / 2.0)) as f32;
    let step = (PI / f64::from(map_size)) as f32;

    let mut bands: Vec<Band> = Vec::new();
    let mut last = None;
    for i in 0..len {
        let position = bark(rate / 2.0 / len as f32 * i as f32) * f64::from(scale);
        let position = (position as u32).min(map_size - 1);
        if last == Some(position) {
            if let Some(band) = bands.last_mut() {
                band.end = i + 1;
            }
        } else {
            bands.push(Band {
                end: i + 1,
                cosine: (2.0 * f64::from(step * position as f32).cos()) as f32,
            });
            last = Some(position);
        }
    }
    bands
}
