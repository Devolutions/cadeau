//! Transparency of VP8 pictures.

use wide::u8x16;

use crate::error::{DecodeError, Result};
use crate::{lossless, memory};

/// How a value is predicted from its neighbors. The rest is what is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Filter {
    None,
    Horizontal,
    Vertical,
    Gradient,
}

/// Decodes the transparency of a picture of the given size.
pub(crate) fn decode(data: &[u8], width: usize, height: usize) -> Result<Vec<u8>> {
    let (&header, data) = data.split_first().ok_or(DecodeError::Truncated)?;
    let filter = match header >> 2 & 3 {
        0 => Filter::None,
        1 => Filter::Horizontal,
        2 => Filter::Vertical,
        _ => Filter::Gradient,
    };
    // Whether the values were made less precise before. It changes nothing here.
    let preprocessing = header >> 4 & 3;
    if preprocessing > 1 || header >> 6 != 0 {
        return Err(DecodeError::Unsupported("unknown kind of transparency"));
    }

    let mut values = memory::with_room(width * height)?;
    let mut add_row = |row: &mut dyn Iterator<Item = u8>| {
        let start = values.len();
        values.extend(row);
        let (above, row) = values.split_at_mut(start);
        let above = &above[start.saturating_sub(width)..];
        unfilter(filter, above, row);
    };
    match header & 3 {
        0 => {
            let data = data.get(..width * height).ok_or(DecodeError::Truncated)?;
            for row in data.chunks_exact(width) {
                add_row(&mut row.iter().copied());
            }
        }
        1 => lossless::decode_alpha(data, width, height, |_, row| {
            add_row(&mut row.iter().map(|&pixel| (pixel >> 8) as u8));
        })?,
        _ => return Err(DecodeError::Unsupported("unknown compression of the transparency")),
    }
    Ok(values)
}

/// Replaces a row of residuals by values. `above` is empty for the first row.
fn unfilter(filter: Filter, above: &[u8], row: &mut [u8]) {
    match (filter, above.first()) {
        (Filter::None, _) => {}
        (_, None) => add_left(0, row),
        (Filter::Horizontal, Some(&first)) => add_left(first, row),
        (Filter::Vertical, _) => {
            for (value, &above) in row.iter_mut().zip(above) {
                *value = value.wrapping_add(above);
            }
        }
        (Filter::Gradient, Some(&first)) => {
            let (mut left, mut above_left) = (i32::from(first), i32::from(first));
            for (value, &above) in row.iter_mut().zip(above) {
                let above = i32::from(above);
                let prediction = (left + above - above_left).clamp(0, 255);
                *value = value.wrapping_add(prediction as u8);
                left = i32::from(*value);
                above_left = above;
            }
        }
    }
}

/// Adds to each value the previous one.
fn add_left(first: u8, row: &mut [u8]) {
    let mut left = first;
    let mut chunks = row.chunks_exact_mut(16);
    for chunk in &mut chunks {
        // The sums of 2, 4, 8 then 16 values.
        let mut values = [0; 16];
        values.copy_from_slice(chunk);
        let mut sums = u128::from_le_bytes(values);
        for shift in [8, 16, 32, 64] {
            let a: u8x16 = bytemuck::cast(sums.to_le_bytes());
            let b: u8x16 = bytemuck::cast((sums << shift).to_le_bytes());
            sums = u128::from_le_bytes(bytemuck::cast(a + b));
        }
        let values = (u8x16::new(sums.to_le_bytes()) + u8x16::splat(left)).to_array();
        chunk.copy_from_slice(&values);
        left = values[15];
    }
    for value in chunks.into_remainder() {
        left = left.wrapping_add(*value);
        *value = left;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_are_undone() {
        let (width, height) = (37, 5);
        let values: Vec<u8> = (0..width * height).map(|i: usize| ((i * i * 31) >> 3) as u8).collect();
        for filter in 0..4 {
            let mut data = vec![filter << 2];
            for y in 0..height {
                for x in 0..width {
                    let at = |x: usize, y: usize| values[y * width + x];
                    let prediction = match (filter, x, y) {
                        (0, ..) | (_, 0, 0) => 0,
                        (1, 0, _) | (3, 0, _) | (2, _, 1..) => at(x, y - 1),
                        (1, ..) | (_, _, 0) => at(x - 1, y),
                        _ => {
                            let [left, above, above_left] =
                                [at(x - 1, y), at(x, y - 1), at(x - 1, y - 1)].map(i32::from);
                            u8::try_from((left + above - above_left).clamp(0, 255)).expect("a byte")
                        }
                    };
                    data.push(at(x, y).wrapping_sub(prediction));
                }
            }
            assert_eq!(decode(&data, width, height), Ok(values.clone()), "filter {filter}");
            assert_eq!(
                decode(&data[..data.len() - 1], width, height),
                Err(DecodeError::Truncated)
            );
        }
        assert!(matches!(decode(&[0x40, 0], 1, 1), Err(DecodeError::Unsupported(_))));
        assert!(matches!(decode(&[0x02, 0], 1, 1), Err(DecodeError::Unsupported(_))));
    }
}
