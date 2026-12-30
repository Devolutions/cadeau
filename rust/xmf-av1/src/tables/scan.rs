//! Order of the coefficients in the stream: section 9.2 of the specification.
//!
//! The specification lists the orders. They are simple, so this computes them.

use crate::types::{TxClass, TxSize};

/// `get_scan()`: positions of the coefficients, when these are stored one column after the other.
pub fn scan(size: TxSize, class: TxClass) -> &'static [u16] {
    /// The scans of a size, in an array for the largest one.
    macro_rules! scans {
        ($width:literal, $height:literal) => {{
            static DIAGONAL: [u16; $width * $height] = diagonal($width, $height);
            static ROWS: [u16; $width * $height] = rows($width, $height);
            static COLUMNS: [u16; $width * $height] = columns();
            match class {
                TxClass::TwoDimensions => &DIAGONAL,
                TxClass::Vertical => &ROWS,
                TxClass::Horizontal => &COLUMNS,
            }
        }};
    }

    match (size.coded_width_log2(), size.coded_height_log2()) {
        (2, 2) => scans!(4, 4),
        (2, 3) => scans!(4, 8),
        (2, 4) => scans!(4, 16),
        (3, 2) => scans!(8, 4),
        (3, 3) => scans!(8, 8),
        (3, 4) => scans!(8, 16),
        (3, 5) => scans!(8, 32),
        (4, 2) => scans!(16, 4),
        (4, 3) => scans!(16, 8),
        (4, 4) => scans!(16, 16),
        (4, 5) => scans!(16, 32),
        (5, 3) => scans!(32, 8),
        (5, 4) => scans!(32, 16),
        _ => scans!(32, 32),
    }
}

/// `Default_Scan`: one diagonal after the other. They go down in tall blocks, and up in wide ones. In square blocks, the
/// first one goes up, and then they alternate.
const fn diagonal<const COUNT: usize>(width: usize, height: usize) -> [u16; COUNT] {
    let mut positions = [0; COUNT];
    let mut index = 0;
    let mut line = 0;
    while line < width + height - 1 {
        let goes_up = width > height || (width == height && line % 2 == 0);
        let mut step = 0;
        while step <= line {
            let row = if goes_up { line - step } else { step };
            let column = line - row;
            if row < height && column < width {
                positions[index] = (column * height + row) as u16;
                index += 1;
            }
            step += 1;
        }
        line += 1;
    }
    positions
}

/// `Mrow_Scan`: one row after the other.
const fn rows<const COUNT: usize>(width: usize, height: usize) -> [u16; COUNT] {
    let mut positions = [0; COUNT];
    let mut index = 0;
    while index < COUNT {
        positions[index] = (index % width * height + index / width) as u16;
        index += 1;
    }
    positions
}

/// `Mcol_Scan`: one column after the other.
const fn columns<const COUNT: usize>() -> [u16; COUNT] {
    let mut positions = [0; COUNT];
    let mut index = 0;
    while index < COUNT {
        positions[index] = index as u16;
        index += 1;
    }
    positions
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Turns a position of the specification, where rows come one after the other, into one of here.
    fn swap(positions: &[u16], width: u16, height: u16) -> Vec<u16> {
        let swap = |position: &u16| position % width * height + position / width;
        positions.iter().map(swap).collect()
    }

    #[test]
    fn scans_are_those_of_the_specification() {
        let expected = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];
        assert_eq!(scan(TxSize::T4x4, TxClass::TwoDimensions), swap(&expected, 4, 4));
        let expected = [
            0, 1, 4, 2, 5, 8, 3, 6, 9, 12, 7, 10, 13, 16, 11, 14, 17, 20, 15, 18, 21, 24, 19, 22, 25, 28, 23, 26, 29,
            27, 30, 31,
        ];
        assert_eq!(scan(TxSize::T4x8, TxClass::TwoDimensions), swap(&expected, 4, 8));
        let expected = [
            0, 8, 1, 16, 9, 2, 24, 17, 10, 3, 25, 18, 11, 4, 26, 19, 12, 5, 27, 20, 13, 6, 28, 21, 14, 7, 29, 22, 15,
            30, 23, 31,
        ];
        assert_eq!(scan(TxSize::T8x4, TxClass::TwoDimensions), swap(&expected, 8, 4));
        let columns_4x4 = [0, 4, 8, 12, 1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15];
        assert_eq!(scan(TxSize::T4x4, TxClass::Horizontal), swap(&columns_4x4, 4, 4));
        assert_eq!(
            scan(TxSize::T8x4, TxClass::Vertical),
            swap(&(0..32).collect::<Vec<_>>(), 8, 4)
        );
    }

    #[test]
    fn every_position_comes_once() {
        for &size in TxSize::ALL {
            for class in [TxClass::TwoDimensions, TxClass::Vertical, TxClass::Horizontal] {
                let mut positions = scan(size, class).to_vec();
                positions.sort_unstable();
                assert!(positions.iter().copied().eq(0..positions.len() as u16), "{size:?}");
            }
        }
    }
}
