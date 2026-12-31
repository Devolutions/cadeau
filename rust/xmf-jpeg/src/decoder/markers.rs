//! The segments of a file, which start with markers.

use crate::decoder::entropy::{Coding, ScanComponent};
use crate::decoder::huffman::{DecodingTable, TableSpec, DEFAULT_AC, DEFAULT_DC};
use crate::error::{DecodeError, Result};

/// Positions of the coefficients in a block, in the order of the file.
///
/// The last ones are for damaged files, whose zeros can go past the end.
#[rustfmt::skip]
pub(super) const NATURAL_ORDER: [u8; 64 + 16] = [
     0,  1,  8, 16,  9,  2,  3, 10,
    17, 24, 32, 25, 18, 11,  4,  5,
    12, 19, 26, 33, 40, 48, 41, 34,
    27, 20, 13,  6,  7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36,
    29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46,
    53, 60, 61, 54, 47, 55, 62, 63,
    63, 63, 63, 63, 63, 63, 63, 63,
    63, 63, 63, 63, 63, 63, 63, 63,
];

/// Number of scans that a file can have.
///
/// A scan of a progressive picture can be much shorter than the time that it takes. Real files have about 10 of them.
const MAX_SCANS: u32 = 500;

/// Quantization table, in the order of the pixels.
pub(super) type QuantTable = [u16; 64];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ColorSpace {
    Gray,
    YCbCr,
    Rgb,
    /// Adobe programs, which make most of these files, save the opposite of the values.
    Cmyk,
    /// The opposite of the three first values of [`Cmyk`](Self::Cmyk), as YCbCr.
    Ycck,
}

#[derive(Debug, Clone)]
pub(super) struct Component {
    id: u8,
    quant_index: u8,
    /// Number of blocks in a unit of the picture, from 1 to 4.
    pub(super) h: usize,
    pub(super) v: usize,
    /// The table when the first scan of the component starts.
    pub(super) quant: Option<QuantTable>,
}

#[derive(Debug, Clone)]
pub(super) struct Frame {
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) is_progressive: bool,
    pub(super) components: Vec<Component>,
    /// Largest sampling factors.
    pub(super) max_h: usize,
    pub(super) max_v: usize,
}

impl Frame {
    /// Number of units in a row. A unit has blocks of all the components.
    pub(super) fn units_per_row(&self) -> usize {
        self.width.div_ceil(self.max_h * 8)
    }

    pub(super) fn unit_rows(&self) -> usize {
        self.height.div_ceil(self.max_v * 8)
    }

    /// Size of a component in samples, without what fills the last blocks.
    pub(super) fn component_size(&self, component: &Component) -> (usize, usize) {
        (
            (self.width * component.h).div_ceil(self.max_h),
            (self.height * component.v).div_ceil(self.max_v),
        )
    }
}

/// What starts before the coefficients.
#[derive(Debug, Clone)]
pub(super) struct Scan {
    pub(super) components: Vec<ScanComponent>,
    pub(super) coding: Coding,
    /// Number of units between restart markers, or 0.
    pub(super) restart_interval: u32,
}

#[derive(Debug, Clone)]
pub(super) struct Parser<'a> {
    /// What follows the last segment.
    data: &'a [u8],
    quant_tables: [Option<QuantTable>; 4],
    dc_tables: [Option<TableSpec>; 4],
    ac_tables: [Option<TableSpec>; 4],
    restart_interval: u32,
    frame: Option<Frame>,
    is_jfif: bool,
    adobe_transform: Option<u8>,
    scan_count: u32,
}

/// Content of a segment.
struct Segment<'a>(&'a [u8]);

impl<'a> Segment<'a> {
    fn bytes(&mut self, len: usize) -> Result<&'a [u8]> {
        if len > self.0.len() {
            return Err(DecodeError::Corrupt("too short segment"));
        }
        let (bytes, rest) = self.0.split_at(len);
        self.0 = rest;
        Ok(bytes)
    }

    fn u8(&mut self) -> Result<u8> {
        self.bytes(1).map(|bytes| bytes[0])
    }

    fn u16(&mut self) -> Result<u16> {
        self.bytes(2).map(|bytes| u16::from_be_bytes([bytes[0], bytes[1]]))
    }

    /// Reads two numbers of 4 bits.
    fn nibbles(&mut self) -> Result<(u8, u8)> {
        self.u8().map(|byte| (byte >> 4, byte & 15))
    }

    fn finish(&self) -> Result<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(DecodeError::Corrupt("too long segment"))
        }
    }
}

/// Returns the next marker and what follows it.
///
/// Files with useless bytes before a marker exist, and other programs read them.
pub(super) fn next_marker(mut data: &[u8]) -> Result<(u8, &[u8])> {
    loop {
        let start = data
            .iter()
            .position(|&byte| byte == 0xff)
            .ok_or(DecodeError::Truncated)?;
        data = &data[start..];
        let len = data
            .iter()
            .position(|&byte| byte != 0xff)
            .ok_or(DecodeError::Truncated)?;
        let marker = data[len];
        data = &data[len + 1..];
        if marker != 0 {
            return Ok((marker, data));
        }
    }
}

impl<'a> Parser<'a> {
    pub(super) fn new(file: &'a [u8]) -> Result<Self> {
        match file {
            [0xff, 0xd8, data @ ..] => Ok(Self {
                data,
                quant_tables: [None; 4],
                dc_tables: [Some(DEFAULT_DC[0]), Some(DEFAULT_DC[1]), None, None],
                ac_tables: [Some(DEFAULT_AC[0]), Some(DEFAULT_AC[1]), None, None],
                restart_interval: 0,
                frame: None,
                is_jfif: false,
                adobe_transform: None,
                scan_count: 0,
            }),
            [] | [0xff] => Err(DecodeError::Truncated),
            _ => Err(DecodeError::NotJpeg),
        }
    }

    /// The headers of the picture, which are known once there is a scan.
    pub(super) fn frame(&self) -> Result<&Frame> {
        self.frame
            .as_ref()
            .ok_or(DecodeError::Corrupt("scan before the size of the picture"))
    }

    /// What follows the last segment.
    pub(super) fn rest(&self) -> &'a [u8] {
        self.data
    }

    /// Goes on after a scan.
    pub(super) fn set_rest(&mut self, data: &'a [u8]) {
        self.data = data;
    }

    /// Reads the segments up to the next scan. Returns `None` at the end of the picture.
    pub(super) fn next_scan(&mut self) -> Result<Option<Scan>> {
        loop {
            let (marker, data) = next_marker(self.data)?;
            self.data = data;
            match marker {
                0xd9 => return Ok(None),
                // Markers without content. The restart ones should not be here.
                0x01 | 0xd0..=0xd7 => continue,
                0xd8 => return Err(DecodeError::Corrupt("second picture")),
                _ => {}
            }

            let len = match *data {
                [high, low, ..] => usize::from(u16::from_be_bytes([high, low])),
                _ => return Err(DecodeError::Truncated),
            };
            if len < 2 {
                return Err(DecodeError::Corrupt("too short segment"));
            }
            if len > data.len() {
                return Err(DecodeError::Truncated);
            }
            let mut segment = Segment(&data[2..len]);
            self.data = &data[len..];
            match marker {
                0xc0..=0xc2 => self.read_frame(&mut segment, marker == 0xc2)?,
                0xc3 => return Err(DecodeError::Unsupported("lossless JPEG")),
                0xc4 => self.read_huffman_tables(&mut segment)?,
                0xc5..=0xc7 => return Err(DecodeError::Unsupported("hierarchical JPEG")),
                0xc8..=0xcf => return Err(DecodeError::Unsupported("arithmetic coding")),
                0xda => return self.read_scan(&mut segment).map(Some),
                0xdb => self.read_quant_tables(&mut segment)?,
                0xdd => {
                    self.restart_interval = segment.u16()?.into();
                    segment.finish()?;
                }
                0xe0 => self.is_jfif |= segment.0.len() >= 14 && segment.0.starts_with(b"JFIF\0"),
                0xee => {
                    if let [b'A', b'd', b'o', b'b', b'e', _, _, _, _, _, _, transform, ..] = *segment.0 {
                        self.adobe_transform = Some(transform);
                    }
                }
                // Other data of programs, comments, and the number of rows, which is already known.
                0xe1..=0xed | 0xef | 0xfe | 0xdc => {}
                _ => return Err(DecodeError::Corrupt("unknown marker")),
            }
        }
    }

    fn read_quant_tables(&mut self, segment: &mut Segment<'_>) -> Result<()> {
        while !segment.0.is_empty() {
            let (precision, index) = segment.nibbles()?;
            let mut table = [0; 64];
            for &position in &NATURAL_ORDER[..64] {
                table[usize::from(position)] = if precision == 0 {
                    segment.u8()?.into()
                } else {
                    segment.u16()?
                };
            }
            *self
                .quant_tables
                .get_mut(usize::from(index))
                .ok_or(DecodeError::Corrupt("invalid table number"))? = Some(table);
        }
        Ok(())
    }

    fn read_huffman_tables(&mut self, segment: &mut Segment<'_>) -> Result<()> {
        while !segment.0.is_empty() {
            let (class, index) = segment.nibbles()?;
            let mut spec = TableSpec {
                counts: [0; 16],
                symbols: [0; 256],
            };
            spec.counts.copy_from_slice(segment.bytes(16)?);
            let len = spec.counts.iter().map(|&count| usize::from(count)).sum();
            let symbols = spec.symbols.get_mut(..len);
            symbols
                .ok_or(DecodeError::Corrupt("invalid Huffman table"))?
                .copy_from_slice(segment.bytes(len)?);
            let tables = match class {
                0 => &mut self.dc_tables,
                1 => &mut self.ac_tables,
                _ => return Err(DecodeError::Corrupt("invalid table number")),
            };
            *tables
                .get_mut(usize::from(index))
                .ok_or(DecodeError::Corrupt("invalid table number"))? = Some(spec);
        }
        Ok(())
    }

    fn read_frame(&mut self, segment: &mut Segment<'_>, is_progressive: bool) -> Result<()> {
        if self.frame.is_some() {
            return Err(DecodeError::Corrupt("second picture"));
        }
        if segment.u8()? != 8 {
            return Err(DecodeError::Unsupported("more than 8 bits per sample"));
        }
        let (height, width) = (usize::from(segment.u16()?), usize::from(segment.u16()?));
        if width == 0 {
            return Err(DecodeError::Corrupt("empty picture"));
        }
        if height == 0 {
            return Err(DecodeError::Unsupported("number of rows after the picture"));
        }
        let count = segment.u8()?;
        if !matches!(count, 1 | 3 | 4) {
            return Err(DecodeError::Unsupported("number of components"));
        }
        let mut components = Vec::new();
        for _ in 0..count {
            let id = segment.u8()?;
            let (h, v) = segment.nibbles()?;
            if !(1..=4).contains(&h) || !(1..=4).contains(&v) {
                return Err(DecodeError::Corrupt("invalid sampling factors"));
            }
            // The factors have no effect when there is nothing to compare them with.
            let (h, v) = if count == 1 { (1, 1) } else { (h, v) };
            components.push(Component {
                id,
                quant_index: segment.u8()?,
                h: h.into(),
                v: v.into(),
                quant: None,
            });
        }
        segment.finish()?;
        let max_h = components.iter().map(|component| component.h).max().unwrap_or(1);
        let max_v = components.iter().map(|component| component.v).max().unwrap_or(1);
        if components
            .iter()
            .any(|component| max_h % component.h != 0 || max_v % component.v != 0)
        {
            return Err(DecodeError::Unsupported("sampling factors"));
        }
        self.frame = Some(Frame {
            width,
            height,
            is_progressive,
            components,
            max_h,
            max_v,
        });
        Ok(())
    }

    fn read_scan(&mut self, segment: &mut Segment<'_>) -> Result<Scan> {
        const NO_TABLE: DecodeError = DecodeError::Corrupt("missing table");

        let frame = self
            .frame
            .as_mut()
            .ok_or(DecodeError::Corrupt("scan before the size of the picture"))?;
        self.scan_count += 1;
        if self.scan_count > MAX_SCANS {
            return Err(DecodeError::Unsupported("too many scans"));
        }

        let count = usize::from(segment.u8()?);
        if !(1..=4).contains(&count) {
            return Err(DecodeError::Corrupt("invalid number of components in a scan"));
        }
        let mut specs = Vec::new();
        for _ in 0..count {
            let id = segment.u8()?;
            let tables = segment.nibbles()?;
            let is_free = |index: &usize| specs.iter().all(|&(used, _)| used != *index);
            let index = (0..frame.components.len())
                .filter(is_free)
                .find(|&index| frame.components[index].id == id)
                .ok_or(DecodeError::Corrupt("invalid component in a scan"))?;
            specs.push((index, tables));
        }
        let (first, last) = (segment.u8()?, segment.u8()?);
        let (previous_shift, shift) = segment.nibbles()?;
        segment.finish()?;

        let coding = if frame.is_progressive {
            Coding::progressive(first, last, previous_shift, shift)?
        } else {
            Coding::Sequential
        };
        if count > 1 && coding.is_ac_only() {
            return Err(DecodeError::Corrupt("invalid progressive scan"));
        }

        let table = |tables: &[Option<TableSpec>; 4], index: u8, max_symbol| {
            let spec = tables
                .get(usize::from(index))
                .and_then(Option::as_ref)
                .ok_or(NO_TABLE)?;
            DecodingTable::new(spec, max_symbol).map(Box::new)
        };
        let mut components = Vec::new();
        for (index, (dc_index, ac_index)) in specs {
            let component = &mut frame.components[index];
            if component.quant.is_none() {
                let quant = self.quant_tables.get(usize::from(component.quant_index));
                component.quant = Some(quant.copied().flatten().ok_or(NO_TABLE)?);
            }
            components.push(ScanComponent {
                index,
                // A scan of only one component does not have what fills the last unit.
                h: if count == 1 { 1 } else { component.h },
                v: if count == 1 { 1 } else { component.v },
                dc_table: if coding.has_dc_codes() {
                    Some(table(&self.dc_tables, dc_index, 15)?)
                } else {
                    None
                },
                ac_table: if coding.has_ac_codes() {
                    Some(table(&self.ac_tables, ac_index, 255)?)
                } else {
                    None
                },
            });
        }
        if components
            .iter()
            .map(|component| component.h * component.v)
            .sum::<usize>()
            > 10
        {
            return Err(DecodeError::Corrupt("too many blocks in a unit"));
        }
        Ok(Scan {
            components,
            coding,
            restart_interval: self.restart_interval,
        })
    }

    pub(super) fn color_space(&self) -> Result<ColorSpace> {
        let components = &self.frame()?.components;
        let is_rgb = |[r, g, b]: [u8; 3]| [components[0].id, components[1].id, components[2].id] == [r, g, b];
        Ok(match (components.len(), self.adobe_transform) {
            (1, _) => ColorSpace::Gray,
            (3, _) if self.is_jfif => ColorSpace::YCbCr,
            (3, Some(0)) => ColorSpace::Rgb,
            (3, None) if is_rgb(*b"RGB") => ColorSpace::Rgb,
            (3, _) => ColorSpace::YCbCr,
            (_, None | Some(0)) => ColorSpace::Cmyk,
            (_, Some(_)) => ColorSpace::Ycck,
        })
    }
}
