//! Coefficients of a whole picture, for files that have several scans.

use crate::decoder::entropy::{Block, Coding, ScanReader};
use crate::decoder::markers::{Frame, QuantTable, Scan};
use crate::decoder::planes::Planes;
use crate::decoder::transform;
use crate::error::{DecodeError, OutOfMemory, Result};
use crate::memory;
use crate::pixels::Output;

/// Number of coefficients that [`smooth`](Smoothing::smooth) can guess, with the first one.
const SMOOTHED: usize = 10;

/// Number of bits of a coefficient that are missing, when nothing is known about it.
const UNKNOWN: i8 = -1;

#[derive(Debug)]
struct ComponentBlocks {
    /// Rows of blocks. They are added with the first scan.
    rows: Vec<BlockRow>,
    blocks_per_row: usize,
    /// Number of rows, with what fills the last unit.
    row_count: usize,
    /// Size in blocks, without what fills the last unit.
    size: (usize, usize),
    v: usize,
    /// Number of bits that are missing in each coefficient, in the order of the file, or [`UNKNOWN`].
    missing_bits: [i8; 64],
}

#[derive(Debug, Default)]
struct BlockRow {
    blocks: Vec<Block>,
    /// Which coefficients of each block are not zero, in the order of the file. The first one is not known.
    used: Vec<u64>,
}

#[derive(Debug)]
pub(super) struct Coefficients {
    components: Vec<ComponentBlocks>,
}

impl Coefficients {
    pub(super) fn new(frame: &Frame) -> Self {
        let components = frame.components.iter().map(|component| {
            let (width, height) = frame.component_size(component);
            ComponentBlocks {
                rows: Vec::new(),
                blocks_per_row: frame.units_per_row() * component.h,
                row_count: frame.unit_rows() * component.v,
                size: (width.div_ceil(8), height.div_ceil(8)),
                v: component.v,
                missing_bits: [UNKNOWN; 64],
            }
        });
        Self {
            components: components.collect(),
        }
    }

    /// Whether each component has had a scan.
    pub(super) fn is_complete(&self) -> bool {
        self.components
            .iter()
            .all(|component| component.missing_bits[0] != UNKNOWN)
    }

    /// Reads a scan, and returns what follows it.
    pub(super) fn read_scan<'a>(&mut self, data: &'a [u8], scan: &Scan) -> Result<&'a [u8]> {
        for component in &scan.components {
            self.components[component.index].start_scan(scan.coding)?;
        }
        let mut reader = ScanReader::new(data, scan);
        match scan.coding {
            Coding::Sequential => {
                self.read_blocks(&mut reader, scan, |reader, i, block, used| {
                    let (dc_table, ac_table) = scan.components[i].tables()?;
                    reader.read_dc_first(i, dc_table, 0, block);
                    let last = reader.read_ac_sequential(ac_table, block);
                    *used = u64::MAX >> (63 - last);
                    Ok(())
                })?;
            }
            Coding::DcFirst(shift) => {
                self.read_blocks(&mut reader, scan, |reader, i, block, _| {
                    let table = scan.components[i].dc_table.as_ref().ok_or(NO_TABLE)?;
                    reader.read_dc_first(i, table, shift, block);
                    Ok(())
                })?;
            }
            Coding::DcRefine(shift) => {
                self.read_blocks(&mut reader, scan, |reader, _, block, _| {
                    reader.read_dc_refine(shift, block);
                    Ok(())
                })?;
            }
            Coding::AcFirst(ac) => {
                let table = scan.components[0].ac_table.as_ref().ok_or(NO_TABLE)?;
                self.read_blocks(&mut reader, scan, |reader, _, block, used| {
                    reader.read_ac_first(table, ac, block, used);
                    Ok(())
                })?;
            }
            Coding::AcRefine(ac) => {
                let table = scan.components[0].ac_table.as_ref().ok_or(NO_TABLE)?;
                self.read_blocks(&mut reader, scan, |reader, _, block, used| {
                    reader.read_ac_refine(table, ac, block, used);
                    Ok(())
                })?;
            }
        }
        Ok(reader.bits.rest())
    }

    /// Calls `read` for the blocks of a scan, in their order. Its second argument is the index of the component.
    #[inline(always)]
    fn read_blocks<'a>(
        &mut self,
        reader: &mut ScanReader<'a>,
        scan: &Scan,
        read: impl Fn(&mut ScanReader<'a>, usize, &mut Block, &mut u64) -> Result<()>,
    ) -> Result<()> {
        if let [component] = &*scan.components {
            let blocks = &mut self.components[component.index];
            let (width, height) = blocks.size;
            for y in 0..height {
                blocks.add_rows(y + 1)?;
                let row = &mut blocks.rows[y];
                for (block, used) in row.blocks[..width].iter_mut().zip(&mut row.used) {
                    reader.start_unit()?;
                    read(reader, 0, block, used)?;
                }
                reader.check()?;
            }
            return Ok(());
        }

        let first = &scan.components[0];
        let blocks = &self.components[first.index];
        let (units_per_row, unit_rows) = (blocks.blocks_per_row / first.h, blocks.row_count / first.v);
        for unit_y in 0..unit_rows {
            for component in &scan.components {
                self.components[component.index].add_rows((unit_y + 1) * component.v)?;
            }
            for unit_x in 0..units_per_row {
                reader.start_unit()?;
                for (i, component) in scan.components.iter().enumerate() {
                    let blocks = &mut self.components[component.index];
                    for row in &mut blocks.rows[unit_y * component.v..(unit_y + 1) * component.v] {
                        let range = unit_x * component.h..(unit_x + 1) * component.h;
                        for (block, used) in row.blocks[range.clone()].iter_mut().zip(&mut row.used[range]) {
                            read(reader, i, block, used)?;
                        }
                    }
                }
            }
            reader.check()?;
        }
        Ok(())
    }

    /// Writes the pixels.
    pub(super) fn output(&mut self, frame: &Frame, planes: &mut Planes, output: &mut Output<'_>) -> Result<()> {
        for component in &mut self.components {
            component.add_rows(component.row_count)?;
        }
        let smoothing = Smoothing::new(frame, &self.components);
        for unit_y in 0..frame.unit_rows() {
            for (i, component) in self.components.iter().enumerate() {
                for y in 0..component.v {
                    let row_y = unit_y * component.v + y;
                    if row_y >= component.size.1 {
                        continue;
                    }
                    if let Some(smoothing) = &smoothing {
                        smoothing[i].smooth(component, row_y, |x, block| {
                            planes.set_block(i, (x, y), block, transform::last_position(block));
                        });
                        continue;
                    }
                    let row = &component.rows[row_y];
                    for (x, (block, used)) in row.blocks[..component.size.0].iter().zip(&row.used).enumerate() {
                        planes.set_block(i, (x, y), block, 63 - (used | 1).leading_zeros() as usize);
                    }
                }
            }
            planes.output(unit_y, output);
        }
        Ok(())
    }
}

const NO_TABLE: DecodeError = DecodeError::Corrupt("missing table");

impl ComponentBlocks {
    /// Checks that a scan follows the previous ones.
    fn start_scan(&mut self, coding: Coding) -> Result<()> {
        const INVALID: DecodeError = DecodeError::Corrupt("invalid order of the scans");

        let (range, previous, shift) = match coding {
            Coding::Sequential => {
                if self.missing_bits[0] != UNKNOWN {
                    return Err(INVALID);
                }
                (0..=63, UNKNOWN, 0)
            }
            Coding::DcFirst(shift) => (0..=0, UNKNOWN, shift),
            Coding::DcRefine(shift) => (0..=0, shift as i8 + 1, shift),
            Coding::AcFirst(ac) => (ac.first.into()..=ac.last.into(), UNKNOWN, ac.shift),
            Coding::AcRefine(ac) => (ac.first.into()..=ac.last.into(), ac.shift as i8 + 1, ac.shift),
        };
        if coding.is_ac_only() && self.missing_bits[0] == UNKNOWN {
            return Err(INVALID);
        }
        for bits in &mut self.missing_bits[range] {
            if *bits != previous {
                return Err(INVALID);
            }
            *bits = shift as i8;
        }
        Ok(())
    }

    /// Makes the rows of the first scan, which has some bits for each block.
    ///
    /// They are not in one vector, which would be copied when it grows.
    fn add_rows(&mut self, count: usize) -> Result<()> {
        if self.rows.capacity() == 0 {
            self.rows.try_reserve(self.row_count).map_err(|_| OutOfMemory)?;
        }
        while self.rows.len() < count {
            let mut row = BlockRow::default();
            memory::grow(&mut row.blocks, self.blocks_per_row, [0; 64])?;
            memory::grow(&mut row.used, self.blocks_per_row, 0)?;
            self.rows.push(row);
        }
        Ok(())
    }
}

/// Guesses the coefficients of a component that are not known yet, or not exactly, from the average colors of the blocks
/// around each block. It makes pictures that are not completely sent look better.
#[derive(Debug)]
struct Smoothing {
    missing_bits: [i8; SMOOTHED],
    quant: QuantTable,
}

/// A guess from a block and the 24 ones around it.
struct Guess {
    /// Position of the coefficient in the order of the pixels.
    position: usize,
    weights: [[i16; 5]; 5],
}

#[rustfmt::skip]
const GUESSES: [Guess; 5] = [
    Guess { position: 1, weights: [[0; 5], [0; 5], [-7, 50, 0, -50, 7], [0; 5], [0; 5]] },
    Guess { position: 8, weights: [[0, 0, -7, 0, 0], [0, 0, 50, 0, 0], [0; 5], [0, 0, -50, 0, 0], [0, 0, 7, 0, 0]] },
    Guess { position: 16, weights: [[0, 0, -1, 0, 0], [0, 0, 13, 0, 0], [0, 0, -24, 0, 0], [0, 0, 13, 0, 0], [0, 0, -1, 0, 0]] },
    Guess { position: 9, weights: [[0, -1, 0, 1, 0], [-1, 10, 0, -10, 1], [0; 5], [1, -10, 0, 10, -1], [0, 1, 0, -1, 0]] },
    Guess { position: 2, weights: [[0; 5], [0; 5], [-1, 13, -24, 13, -1], [0; 5], [0; 5]] },
];

/// For blocks of which only the first coefficient is known.
#[rustfmt::skip]
const FIRST_GUESSES: [Guess; 9] = [
    Guess { position: 1, weights: [[-1, -1, 0, 1, 1], [-3, 13, 0, -13, 3], [-3, 38, 0, -38, 3], [-3, 13, 0, -13, 3], [-1, -1, 0, 1, 1]] },
    Guess { position: 8, weights: [[-1, -3, -3, -3, -1], [-1, 13, 38, 13, -1], [0; 5], [1, -13, -38, -13, 1], [1, 3, 3, 3, 1]] },
    Guess { position: 16, weights: [[0, 0, 1, 0, 0], [0, 2, 7, 2, 0], [0, -5, -14, -5, 0], [0, 2, 7, 2, 0], [0, 0, 1, 0, 0]] },
    Guess { position: 9, weights: [[-1, 0, 0, 0, 1], [0, 9, 0, -9, 0], [0; 5], [0, -9, 0, 9, 0], [1, 0, 0, 0, -1]] },
    Guess { position: 2, weights: [[0; 5], [0, 2, -5, 2, 0], [1, 7, -14, 7, 1], [0, 2, -5, 2, 0], [0; 5]] },
    Guess { position: 3, weights: [[0; 5], [0, 1, 0, -1, 0], [0, 2, 0, -2, 0], [0, 1, 0, -1, 0], [0; 5]] },
    Guess { position: 10, weights: [[0; 5], [0, 1, -3, 1, 0], [0; 5], [0, -1, 3, -1, 0], [0; 5]] },
    Guess { position: 17, weights: [[0; 5], [0, 1, 0, -1, 0], [0, -3, 0, 3, 0], [0, 1, 0, -1, 0], [0; 5]] },
    Guess { position: 24, weights: [[0; 5], [0, 1, 2, 1, 0], [0; 5], [0, -1, -2, -1, 0], [0; 5]] },
];

const FIRST_COEFFICIENT: Guess = Guess {
    position: 0,
    weights: [
        [-2, -6, -8, -6, -2],
        [-6, 6, 42, 6, -6],
        [-8, 42, 152, 42, -8],
        [-6, 6, 42, 6, -6],
        [-2, -6, -8, -6, -2],
    ],
};

impl Guess {
    fn value(&self, averages: &[[i16; 5]; 5], quant: &QuantTable, missing_bits: i8) -> i16 {
        let sum: i64 = self
            .weights
            .iter()
            .flatten()
            .zip(averages.iter().flatten())
            .map(|(&weight, &average)| i64::from(weight) * i64::from(average))
            .sum();
        let sum = sum * i64::from(quant[0]);
        let factor = i64::from(quant[self.position]);
        let mut value = ((factor << 7) + sum.abs()) / (factor << 8);
        if missing_bits > 0 {
            // Otherwise the file would have had it.
            value = value.min((1 << missing_bits) - 1);
        }
        (value * sum.signum()) as i16
    }
}

impl Smoothing {
    /// Returns nothing if the picture is complete, which is nearly always the case.
    fn new(frame: &Frame, components: &[ComponentBlocks]) -> Option<Vec<Self>> {
        if !frame.is_progressive {
            return None;
        }
        let all: Option<Vec<_>> = frame
            .components
            .iter()
            .zip(components)
            .map(|(component, blocks)| {
                let mut missing_bits = [0; SMOOTHED];
                missing_bits.copy_from_slice(&blocks.missing_bits[..SMOOTHED]);
                let quant = component.quant?;
                let is_valid = quant[0] != 0 && FIRST_GUESSES.iter().all(|guess| quant[guess.position] != 0);
                is_valid.then_some(Self { missing_bits, quant })
            })
            .collect();
        all.filter(|all| {
            all.iter()
                .any(|smoothing| smoothing.missing_bits[1..].iter().any(|&bits| bits != 0))
        })
    }

    /// Calls `set_block` for the blocks of a row.
    fn smooth(&self, component: &ComponentBlocks, y: usize, mut set_block: impl FnMut(usize, &Block)) {
        let (width, height) = component.size;
        let is_first = self.missing_bits[1..].iter().all(|&bits| bits == UNKNOWN);
        let guesses: &[Guess] = if is_first { &FIRST_GUESSES } else { &GUESSES };

        // The rows around this one. libjpeg-turbo can use one that only fills the last unit, and counts the rows of that
        // unit as if the other ones had as many.
        let unit_start = y - y % component.v;
        let is_last_unit = unit_start + component.v >= component.row_count;
        let rows_in_unit = if is_last_unit { height - unit_start } else { component.v };
        let counted_y = unit_start / component.v * rows_in_unit + y % component.v;
        let end = if is_last_unit { height } else { component.row_count };
        let above = y - usize::from(counted_y > 0);
        let below = (y + 1).min(end - 1);
        let rows = [
            if counted_y > 1 { y - 2 } else { above },
            above,
            y,
            below,
            if y + 2 < end { y + 2 } else { below },
        ]
        .map(|y| &component.rows[y].blocks[..width]);

        for (x, block) in rows[2].iter().enumerate() {
            let columns = [
                x.saturating_sub(2),
                x.saturating_sub(1),
                x,
                (x + 1).min(width - 1),
                (x + 2).min(width - 1),
            ];
            let averages = rows.map(|row| columns.map(|x| row[x][0]));
            let mut block = *block;
            for (guess, &missing_bits) in guesses.iter().zip(&self.missing_bits[1..]) {
                let coefficient = &mut block[guess.position];
                if missing_bits != 0 && *coefficient == 0 {
                    *coefficient = guess.value(&averages, &self.quant, missing_bits);
                }
            }
            if is_first {
                block[0] = FIRST_COEFFICIENT.value(&averages, &self.quant, 0);
            }
            set_block(x, &block);
        }
    }
}
