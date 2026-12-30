//! Finds the few colours of a block.

use super::samples::Samples;

/// Colours of a palette at most.
pub const MAX_COLOURS: usize = 8;
/// Largest side of the blocks that can have a palette.
const MAX_SIDE: usize = 64;

/// Colours of a block, from the darkest one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Palette {
    colours: [u8; MAX_COLOURS],
    count: usize,
    /// Sum of the squares of the differences between the samples and their colour.
    pub error: u32,
}

impl Palette {
    pub fn colours(&self) -> &[u8] {
        &self.colours[..self.count]
    }

    /// Returns the index of the closest colour for all the samples.
    pub fn indices(&self) -> [u8; 256] {
        let mut indices = [0; 256];
        let mut index = 0;
        for (value, out) in indices.iter_mut().enumerate() {
            let distance = |colour: u8| usize::from(colour).abs_diff(value);
            while index + 1 < self.count && distance(self.colours[index + 1]) < distance(self.colours[index]) {
                index += 1;
            }
            *out = index as u8;
        }
        indices
    }
}

/// How many times each value is in a block of the luma plane.
#[derive(Debug, Clone)]
pub struct Histogram([u16; 256]);

impl Histogram {
    /// `None` when the block has more than `max_colours` colours.
    pub fn new(samples: Samples<'_>, (width, height): (usize, usize), max_colours: usize) -> Option<Self> {
        debug_assert!(width <= MAX_SIDE && height <= MAX_SIDE);
        let mut counts = [0u16; 256];
        let mut colour_count = 0;
        for y in 0..height {
            for sample in samples.row(y, width) {
                let count = &mut counts[usize::from(*sample)];
                colour_count += usize::from(*count == 0);
                *count += 1;
            }
            if colour_count > max_colours {
                return None;
            }
        }
        Some(Self(counts))
    }

    /// The colours that the block has.
    fn used(&self) -> impl Iterator<Item = (i32, u32)> + Clone + '_ {
        let counts = (0..).zip(&self.0);
        counts
            .filter(|(_, count)| **count > 0)
            .map(|(value, count)| (value, u32::from(*count)))
    }

    /// Returns the palette that is the closest to the samples, with at most `max_count` colours. `None` when the block
    /// has only one colour: it does not need a palette.
    pub fn palette(&self, max_count: usize) -> Option<Palette> {
        let mut palette = Palette::default();
        let used = self.used().count();
        if used < 2 {
            return None;
        }
        if used <= max_count {
            for (out, (value, _)) in palette.colours.iter_mut().zip(self.used()) {
                *out = value as u8;
            }
            palette.count = used;
            return Some(palette);
        }

        // Cuts the values in groups with about the same number of samples, then moves the boundaries between them to the
        // middle of the colours, and the colours to the mean of their group.
        const ROUNDS: usize = 4;
        let mut colours = self.first_colours(max_count);
        for _ in 0..ROUNDS {
            let mut sums = [(0, 0); MAX_COLOURS];
            self.group(&colours[..max_count], |index, value, count| {
                sums[index].0 += value * count as i32;
                sums[index].1 += count as i32;
            });
            let old = colours;
            for (colour, (sum, count)) in colours.iter_mut().zip(sums) {
                if count > 0 {
                    *colour = (sum + count / 2) / count;
                }
            }
            if old == colours {
                break;
            }
        }

        // Two groups can end with the same colour.
        for colour in &colours[..max_count] {
            if palette.colours().last() != Some(&(*colour as u8)) {
                palette.colours[palette.count] = *colour as u8;
                palette.count += 1;
            }
        }
        let mut error = 0;
        let colours = palette.colours.map(i32::from);
        self.group(&colours[..palette.count], |index, value, count| {
            error += (value - colours[index]).pow(2) as u32 * count;
        });
        palette.error = error;
        (palette.count > 1).then_some(palette)
    }

    /// Starts with the most frequent colours that are not too close to each other.
    fn first_colours(&self, count: usize) -> [i32; MAX_COLOURS] {
        let mut colours = [0; MAX_COLOURS];
        for index in 0..count {
            let chosen = colours[..index].iter();
            // Frequent, and far from the colours that are already there.
            let score = |(value, samples): (i32, u32)| {
                let distance = chosen.clone().map(|colour| (value - colour).unsigned_abs()).min();
                samples * distance.unwrap_or(1).min(32)
            };
            let best = self.used().max_by_key(|used| score(*used));
            colours[index] = best.map_or(0, |(value, _)| value);
        }
        colours[..count].sort_unstable();
        colours
    }

    /// Calls a function with the index of the closest colour of each value. The colours are in increasing order.
    fn group(&self, colours: &[i32], mut found: impl FnMut(usize, i32, u32)) {
        let mut index = 0;
        for (value, count) in self.used() {
            while index + 1 < colours.len() && (colours[index + 1] - value).abs() < (colours[index] - value).abs() {
                index += 1;
            }
            found(index, value, count);
        }
    }
}

/// Finds the colours of a block in the chroma planes, as pairs of values from the lowest value of U.
///
/// `None` when there are more than `max_count`, or only one.
pub fn chroma_palette(
    planes: [Samples<'_>; 2],
    (width, height): (usize, usize),
    max_count: usize,
) -> Option<([[u8; MAX_COLOURS]; 2], usize)> {
    let mut pairs = [(0, 0); MAX_COLOURS];
    let mut count = 0;
    for y in 0..height {
        let [u, v] = planes.map(|plane| plane.row(y, width));
        for pair in u.iter().copied().zip(v.iter().copied()) {
            if !pairs[..count].contains(&pair) {
                if count == max_count {
                    return None;
                }
                pairs[count] = pair;
                count += 1;
            }
        }
    }
    pairs[..count].sort_unstable();
    (count > 1).then(|| ([pairs.map(|pair| pair.0), pairs.map(|pair| pair.1)], count))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn palette(samples: &[u8], max_count: usize) -> Option<Palette> {
        Histogram::new(Samples::new(samples, 8), (8, samples.len() / 8), 256)?.palette(max_count)
    }

    #[test]
    fn few_colours_are_exact() {
        let samples: Vec<u8> = (0..64).map(|index| [200, 3, 90][index % 3]).collect();
        let found = palette(&samples, 8).unwrap();
        assert_eq!((found.colours(), found.error), (&[3, 90, 200][..], 0));
        let indices = found.indices();
        assert!(samples
            .iter()
            .all(|sample| found.colours()[usize::from(indices[usize::from(*sample)])] == *sample));
        assert_eq!(palette(&[7; 64], 8), None);
        let many: Vec<u8> = (0..64).collect();
        assert!(Histogram::new(Samples::new(&many, 8), (8, 8), 63).is_none());
    }

    #[test]
    fn close_colours_are_joined() {
        // Text with some noise.
        let samples: Vec<u8> = (0..256usize)
            .map(|index| if index * 7 % 11 < 4 { 20 } else { 230 } + (index % 5) as u8)
            .collect();
        let found = palette(&samples, 2).unwrap();
        assert_eq!(found.colours(), [22, 232]);
        let indices = found.indices();
        let error: u32 = samples
            .iter()
            .map(|sample| {
                u32::from(found.colours()[usize::from(indices[usize::from(*sample)])].abs_diff(*sample)).pow(2)
            })
            .sum();
        assert_eq!(found.error, error);
        assert!(palette(&samples, 8).unwrap().error < error);
    }

    #[test]
    fn any_block_gives_increasing_colours() {
        let mut number = 0x1234_5678u32;
        for step in 0..2000 {
            let limit = 1 + step % 256;
            let samples: Vec<u8> = (0..64)
                .map(|_| {
                    number ^= number << 13;
                    number ^= number >> 17;
                    number ^= number << 5;
                    ((number >> 8) % limit) as u8
                })
                .collect();
            for count in 2..=MAX_COLOURS {
                if let Some(found) = palette(&samples, count) {
                    assert!((2..=count).contains(&found.colours().len()));
                    assert!(found.colours().windows(2).all(|pair| pair[0] < pair[1]));
                }
            }
        }
    }

    #[test]
    fn chroma_colours_are_pairs() {
        let u: Vec<u8> = (0..64).map(|index| [100, 50][index % 2]).collect();
        let v: Vec<u8> = (0..64).map(|index| [1, 2, 3, 2][index % 4]).collect();
        let planes = [Samples::new(&u, 8), Samples::new(&v, 8)];
        let (colours, count) = chroma_palette(planes, (8, 8), 8).unwrap();
        assert_eq!(
            (&colours[0][..count], &colours[1][..count]),
            (&[50, 100, 100][..], &[2, 1, 3][..])
        );
        assert!(chroma_palette(planes, (8, 8), 2).is_none());
    }
}
