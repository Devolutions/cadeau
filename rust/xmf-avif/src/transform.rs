//! Crops, rotations and mirrors, which a reader must apply.

use crate::boxes::Reader;
use crate::error::Result;

/// Which decoded sample each pixel of the picture comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Transform {
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// Column and row of the sample for the first pixel.
    origin: [i64; 2],
    /// How they change for the next pixel, and for the next row. One is 0, and the other is 1 or -1.
    along: [i64; 2],
    down: [i64; 2],
}

/// Decoded samples: first column, first row, width and height.
pub(crate) type Area = [usize; 4];

/// Where the pixels of a group of samples go, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Placement {
    pub(crate) start: usize,
    /// Distance between the pixels of two samples of a row.
    pub(crate) next: isize,
    /// Distance between the pixels of two rows of samples.
    next_row: isize,
}

impl Placement {
    /// Where the first pixel of a row of samples goes. The row must be visible.
    pub(crate) fn start_of_row(&self, row: usize) -> usize {
        #[allow(clippy::cast_possible_wrap)] // The distance is in the memory of the picture.
        let distance = row as isize * self.next_row;
        self.start.wrapping_add_signed(distance)
    }
}

impl Transform {
    /// Gives the samples as they are.
    pub(crate) fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            origin: [0, 0],
            along: [1, 0],
            down: [0, 1],
        }
    }

    fn sample(&self, x: i64, y: i64) -> [i64; 2] {
        [0, 1].map(|axis| self.origin[axis] + x * self.along[axis] + y * self.down[axis])
    }

    /// Turns by a quarter, anticlockwise.
    fn rotate(&mut self) {
        self.origin = self.sample(i64::from(self.width) - 1, 0);
        (self.along, self.down) = (self.down, self.along.map(|step| -step));
        (self.width, self.height) = (self.height, self.width);
    }

    /// `irot`: a number of quarters, anticlockwise.
    pub(crate) fn read_rotation(&mut self, mut data: Reader<'_>) -> Result<()> {
        for _ in 0..data.u8()? & 3 {
            self.rotate();
        }
        Ok(())
    }

    /// `imir`: exchanges the left and the right with 1, and the top and the bottom with 0.
    pub(crate) fn read_mirror(&mut self, mut data: Reader<'_>) -> Result<()> {
        if data.u8()? & 1 == 1 {
            self.origin = self.sample(i64::from(self.width) - 1, 0);
            self.along = self.along.map(|step| -step);
        } else {
            self.origin = self.sample(0, i64::from(self.height) - 1);
            self.down = self.down.map(|step| -step);
        }
        Ok(())
    }

    /// `clap`: the size to keep, and the distance between the middle of this part and the one of the picture.
    ///
    /// Nothing changes when this is not a part of the picture, or not a whole number of pixels. Browsers do the same.
    pub(crate) fn read_crop(&mut self, mut data: Reader<'_>) -> Result<()> {
        let mut fraction = || Ok::<_, crate::DecodeError>((data.u32()?, data.u32()?));
        let [width, height, x, y] = [fraction()?, fraction()?, fraction()?, fraction()?];
        let part = |size: u32, kept: (u32, u32), offset: (u32, u32)| -> Option<(u32, u32)> {
            if kept.1 == 0 || kept.0 % kept.1 != 0 || offset.1 == 0 || offset.1 > i32::MAX as u32 {
                return None;
            }
            let kept = kept.0 / kept.1;
            // Only the offset has a sign.
            let above = i64::from(i32::from_be_bytes(offset.0.to_be_bytes()));
            let below = i64::from(offset.1);
            // The start is `(size - kept) / 2 + offset`.
            let twice = (i64::from(size) - i64::from(kept)) * below + 2 * above;
            if twice % (2 * below) != 0 {
                return None;
            }
            let start = u32::try_from(twice / (2 * below)).ok()?;
            (kept > 0 && start.checked_add(kept)? <= size).then_some((start, kept))
        };
        if let (Some((x, width)), Some((y, height))) = (part(self.width, width, x), part(self.height, height, y)) {
            self.origin = self.sample(x.into(), y.into());
            (self.width, self.height) = (width, height);
        }
        Ok(())
    }

    /// The part of an area that the picture shows.
    pub(crate) fn visible(&self, area: Area) -> Option<Area> {
        let ends = [
            self.origin,
            self.sample(i64::from(self.width) - 1, i64::from(self.height) - 1),
        ];
        // None of these numbers has more than 33 bits.
        let part = |axis: usize| -> Option<(usize, usize)> {
            let first = usize::try_from(ends[0][axis].min(ends[1][axis])).ok()?;
            let last = usize::try_from(ends[0][axis].max(ends[1][axis])).ok()?;
            let start = first.max(area[axis]);
            let end = (last + 1).min(area[axis] + area[axis + 2]);
            (start < end).then(|| (start, end - start))
        };
        let ((x, width), (y, height)) = (part(0)?, part(1)?);
        Some([x, y, width, height])
    }

    /// Finds the pixels of samples that are visible, when the rows of the picture start `stride` bytes apart.
    pub(crate) fn place(&self, column: usize, row: usize, pixel_len: usize, stride: usize) -> Placement {
        // The numbers are positions in the memory of the picture, or their differences, so they fit.
        #[allow(clippy::cast_possible_wrap)]
        let (pixel_len, stride, column, row) = (pixel_len as isize, stride as isize, column as i64, row as i64);
        // Both steps have a length of 1, so that the opposite of the transform is made of the same numbers.
        #[allow(clippy::cast_possible_truncation)]
        let position = |column: i64, row: i64| {
            let x = (column * self.along[0] + row * self.along[1]) as isize;
            let y = (column * self.down[0] + row * self.down[1]) as isize;
            x * pixel_len + y * stride
        };
        #[allow(clippy::cast_sign_loss)] // The sample is visible.
        let start = position(column - self.origin[0], row - self.origin[1]) as usize;
        Placement {
            start,
            next: position(1, 0),
            next_row: position(0, 1),
        }
    }
}

#[cfg(test)]
#[allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)] // Small numbers.
mod tests {
    use super::*;

    /// Applies a transform to a picture whose samples have the letters of `source`.
    fn apply(source: [&str; 2], change: impl FnOnce(&mut Transform)) -> Vec<String> {
        let mut transform = Transform::new(3, 2);
        change(&mut transform);
        let (width, height) = (transform.width as usize, transform.height as usize);
        let mut out = vec![b'.'; width * height];
        let [x, y, columns, rows] = transform.visible([0, 0, 3, 2]).expect("something is visible");
        for row in 0..rows {
            for column in 0..columns {
                // From the first sample, as the decoder does.
                let place = transform.place(x, y, 1, width);
                let at = place.start_of_row(row) as isize + column as isize * place.next;
                out[at as usize] = source[y + row].as_bytes()[x + column];
            }
        }
        out.chunks(width)
            .map(|row| String::from_utf8_lossy(row).into_owned())
            .collect()
    }

    fn crop(values: [i32; 8]) -> Vec<u8> {
        values.iter().flat_map(|value| value.to_be_bytes()).collect()
    }

    #[test]
    fn pictures_turn_and_are_cut() {
        let source = ["abc", "def"];
        let rotated = |quarters: u8| {
            apply(source, |transform| {
                transform.read_rotation(Reader(&[quarters])).expect("data")
            })
        };
        assert_eq!(rotated(0), ["abc", "def"]);
        assert_eq!(rotated(1), ["cf", "be", "ad"]);
        assert_eq!(rotated(2), ["fed", "cba"]);
        assert_eq!(rotated(3), ["da", "eb", "fc"]);

        let mirrored = |axis: u8| {
            apply(source, |transform| {
                transform.read_mirror(Reader(&[axis])).expect("data")
            })
        };
        assert_eq!(mirrored(0), ["def", "abc"]);
        assert_eq!(mirrored(1), ["cba", "fed"]);

        // Two columns, whose middle is half a pixel to the right of the one of the picture.
        let part = crop([2, 1, 1, 1, 1, 2, -1, 2]);
        assert_eq!(
            apply(source, |transform| transform.read_crop(Reader(&part)).expect("data")),
            ["bc"]
        );
        let all = apply(source, |transform| {
            transform.read_crop(Reader(&part)).expect("data");
            transform.read_rotation(Reader(&[1])).expect("data");
            transform.read_mirror(Reader(&[0])).expect("data");
        });
        assert_eq!(all, ["b", "c"]);
    }

    #[test]
    fn crops_that_are_not_a_part_of_the_picture_are_ignored() {
        for values in [
            [4, 1, 1, 1, 0, 1, 0, 1],                // Too wide.
            [0, 1, 1, 1, 0, 1, 0, 1],                // Empty.
            [2, 1, 1, 1, 0, 1, 0, 1],                // Between two pixels.
            [1, 1, 1, 1, 2, 1, 1, 2],                // Outside.
            [3, 2, 2, 1, 0, 1, 0, 1],                // Not a whole number.
            [1, 0, 1, 1, 0, 1, 0, 1],                // No denominator.
            [1, 1, 1, 1, i32::MIN, i32::MAX, 0, -1], // As far as possible.
        ] {
            let mut transform = Transform::new(3, 2);
            transform.read_crop(Reader(&crop(values))).expect("enough data");
            assert_eq!(transform, Transform::new(3, 2), "{values:?}");
        }
    }

    #[test]
    fn hidden_parts_are_not_visible() {
        let mut transform = Transform::new(10, 10);
        transform
            .read_crop(Reader(&crop([4, 1, 4, 1, -3, 1, 3, 1])))
            .expect("data");
        assert_eq!(transform.visible([0, 0, 10, 10]), Some([0, 6, 4, 4]));
        assert_eq!(transform.visible([2, 5, 5, 3]), Some([2, 6, 2, 2]));
        assert_eq!(transform.visible([4, 0, 6, 10]), None);
    }
}
