use core::ops::Range;

/// What replaces the content of an area.
///
/// Only black is safe. The other ones are for how a picture looks, for example over a face or a logo that is no secret: a simple
/// program found the right one of 5000 passwords each time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum RedactStyle {
    /// Nothing of the content stays.
    #[default]
    Black,
    /// The content is blurred. **A program can read text again.**
    BlurNotSafe,
    /// The content becomes squares of 16 pixels. **A program can read text again.**
    SquaresNotSafe,
}

/// Width of a square, in pixels.
pub(super) const SQUARE: usize = 16;

/// How far each of the passes of the blur mixes the pixels.
pub(super) const BLUR_RADIUS: usize = 8;

/// Number of passes. With three, it looks like a Gaussian blur.
const BLUR_PASSES: usize = 3;

/// Part of a plane of 8 bits.
pub(super) struct Part<'a> {
    pub(super) data: &'a mut [u8],
    pub(super) stride: usize,
    pub(super) rows: Range<usize>,
    pub(super) columns: Range<usize>,
}

impl Part<'_> {
    fn rows(&mut self) -> impl Iterator<Item = &mut [u8]> {
        let rows = self.data.chunks_mut(self.stride.max(1));
        let rows = rows.take(self.rows.end).skip(self.rows.start);
        rows.map(|row| &mut row[self.columns.clone()])
    }

    /// Gives each square of this size its average. Those at the end can be smaller.
    pub(super) fn make_squares(&mut self, width: usize, height: usize) {
        let mut rows: Vec<&mut [u8]> = self.rows().collect();
        for rows in rows.chunks_mut(height) {
            let len = rows.first().map_or(0, |row| row.len());
            for start in (0..len).step_by(width) {
                let columns = start..len.min(start + width);
                let samples = rows.iter().flat_map(|row| &row[columns.clone()]);
                let sum: u64 = samples.map(|sample| u64::from(*sample)).sum();
                let average = rounded(sum, (rows.len() * columns.len()) as u64);
                rows.iter_mut().for_each(|row| row[columns.clone()].fill(average));
            }
        }
    }

    /// Blurs the part. Nothing comes from what is around it, and nothing goes there.
    pub(super) fn blur(&mut self, radius_x: usize, radius_y: usize) {
        let (width, height) = (self.columns.len(), self.rows.len());
        if width == 0 || height == 0 {
            return;
        }
        let mut samples: Vec<u8> = self.rows().flat_map(|row| row.iter().copied()).collect();
        let mut turned = vec![0; samples.len()];
        for _ in 0..BLUR_PASSES {
            blur_rows(&samples, width, radius_x, &mut turned);
            blur_rows(&turned, height, radius_y, &mut samples);
        }
        for (row, samples) in self.rows().zip(samples.chunks(width)) {
            row.copy_from_slice(samples);
        }
    }
}

/// Gives each sample the average of those of its row that are at most `radius` away. The rows become columns.
fn blur_rows(samples: &[u8], width: usize, radius: usize, turned: &mut [u8]) {
    let height = samples.len() / width;
    for (y, row) in samples.chunks(width).enumerate() {
        // The sum and the number of the samples that are close enough.
        let mut sum: u64 = row.iter().take(radius).map(|sample| u64::from(*sample)).sum();
        let mut count = width.min(radius) as u64;
        for x in 0..width {
            if let Some(sample) = row.get(x + radius) {
                sum += u64::from(*sample);
                count += 1;
            }
            if let Some(past) = x.checked_sub(radius + 1) {
                sum -= u64::from(row[past]);
                count -= 1;
            }
            turned[x * height + y] = rounded(sum, count);
        }
    }
}

/// Returns the average. It fits, since the samples do.
fn rounded(sum: u64, count: u64) -> u8 {
    u8::try_from((sum + count / 2) / count.max(1)).unwrap_or(u8::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    const STRIDE: usize = 50;

    fn plane() -> Vec<u8> {
        (0..STRIDE * 40)
            .map(|index| u8::try_from(index * 31 % 251).unwrap_or(0))
            .collect()
    }

    fn part(data: &mut [u8]) -> Part<'_> {
        Part {
            data,
            stride: STRIDE,
            rows: 4..39,
            columns: 7..47,
        }
    }

    /// Checks that nothing changed around the part, and that what was around it does not matter.
    fn assert_only_inside(change: impl Fn(&mut Part<'_>)) -> Vec<u8> {
        let is_inside = |index: usize| (4..39).contains(&(index / STRIDE)) && (7..47).contains(&(index % STRIDE));
        let original = plane();
        let mut changed = original.clone();
        change(&mut part(&mut changed));
        let mut other = original.clone();
        let outside = other.iter_mut().enumerate().filter(|(index, _)| !is_inside(*index));
        outside.for_each(|(_, sample)| *sample = 255 - *sample);
        change(&mut part(&mut other));
        for (index, sample) in changed.iter().enumerate() {
            if is_inside(index) {
                assert_eq!(*sample, other[index], "{index}");
            } else {
                assert_eq!(*sample, original[index], "{index}");
            }
        }
        changed
    }

    #[test]
    fn squares_have_one_level() {
        let original = plane();
        let changed = assert_only_inside(|part| part.make_squares(16, 8));
        for (y, x) in (4..39).flat_map(|y| (7..47).map(move |x| (y, x))) {
            let (top, left) = (4 + (y - 4) / 8 * 8, 7 + (x - 7) / 16 * 16);
            let rows = top..39.min(top + 8);
            let samples = rows.flat_map(|y| &original[y * STRIDE + left..y * STRIDE + 47.min(left + 16)]);
            let (sum, count) = samples.fold((0, 0), |(sum, count), sample| (sum + u32::from(*sample), count + 1));
            let expected = (sum + count / 2) / count;
            assert_eq!(u32::from(changed[y * STRIDE + x]), expected, "{x}, {y}");
        }
    }

    #[test]
    fn blur_is_an_average() {
        let changed = assert_only_inside(|part| part.blur(8, 4));
        let inside = |y: usize| &changed[y * STRIDE + 7..y * STRIDE + 47];
        let samples: Vec<u8> = (4..39).flat_map(inside).copied().collect();
        // The samples had all the levels.
        assert!(samples.iter().all(|sample| (90..165).contains(sample)), "{samples:?}");

        // A single point spreads as far as the passes go, and is the same on both sides.
        let mut row = vec![0; 41];
        let mut line: Vec<u8> = (0..41).map(|x| if x == 20 { 255 } else { 0 }).collect();
        for _ in 0..3 {
            blur_rows(&line, 41, 2, &mut row);
            line.clone_from(&row);
        }
        assert!(line[..14].iter().all(|sample| *sample == 0) && line[16] > 0 && line[20] > line[17]);
        assert!(line.iter().eq(line.iter().rev()));

        // One level stays as it is, also in a part that is smaller than the radius.
        for (width, height) in [(1, 1), (3, 2), (40, 1)] {
            let mut data = vec![77; width * height];
            Part {
                data: &mut data,
                stride: width,
                rows: 0..height,
                columns: 0..width,
            }
            .blur(8, 8);
            assert!(data.iter().all(|sample| *sample == 77));
        }
    }
}
