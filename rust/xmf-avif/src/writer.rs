//! Writes the boxes of a file with one picture.

use crate::boxes::Kind;
use crate::error::EncodeError;
use crate::memory;

/// `primaries` and `transfer` of sRGB, in ITU-T H.273.
const SRGB: [u16; 2] = [1, 13];
/// The matrix of BT.601, which is the one of JPEG.
pub(crate) const MATRIX: u8 = 6;

/// The items. The picture is the main one.
const COLOR: u16 = 1;
const ALPHA: u16 = 2;

/// Highest level of the baseline profile of AVIF, which is 5.1.
const MAX_BASELINE_LEVEL: u8 = 13;

/// An AV1 frame.
pub(crate) struct Frame {
    pub(crate) data: Vec<u8>,
    /// Content of its box `av1C`.
    pub(crate) configuration: [u8; 4],
}

/// Writes boxes one after the other.
#[derive(Default)]
struct Boxes(Vec<u8>);

impl Boxes {
    fn bytes(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    fn u8(&mut self, value: u8) {
        self.0.push(value);
    }

    fn u16(&mut self, value: u16) {
        self.bytes(&value.to_be_bytes());
    }

    fn u32(&mut self, value: u32) {
        self.bytes(&value.to_be_bytes());
    }

    /// Writes a box. `content` writes what is in it.
    fn element(&mut self, kind: &Kind, content: impl FnOnce(&mut Self)) {
        let start = self.0.len();
        self.u32(0);
        self.bytes(kind);
        content(self);
        // The frames are not in these boxes, which are thus very short.
        let len = (self.0.len() - start) as u32;
        self.0[start..start + 4].copy_from_slice(&len.to_be_bytes());
    }

    /// Writes a box that starts with a version and flags.
    fn full_element(&mut self, kind: &Kind, version: u8, content: impl FnOnce(&mut Self)) {
        self.element(kind, |boxes| {
            boxes.u32(u32::from(version) << 24);
            content(boxes);
        });
    }
}

/// Writes a file with a picture, and its transparency if it has one.
pub(crate) fn write_file(
    (width, height): (u32, u32),
    color: &Frame,
    alpha: Option<&Frame>,
) -> Result<Vec<u8>, EncodeError> {
    let lens = [Some(color), alpha].map(|frame| frame.map_or(0, |frame| frame.data.len()));
    // The offsets always take the same place.
    let headers_len = write_headers((width, height), color, alpha, [0; 2]).len();
    let end = headers_len + lens[0] + lens[1];
    if u32::try_from(end).is_err() {
        return Err(EncodeError::TooLarge);
    }
    let offsets = [headers_len as u32, (headers_len + lens[0]) as u32];

    let mut file = memory::with_room(end)?;
    file.extend_from_slice(&write_headers((width, height), color, alpha, offsets));
    for frame in [Some(color), alpha].into_iter().flatten() {
        file.extend_from_slice(&frame.data);
    }
    Ok(file)
}

/// Writes all that is before the frames, which are at the given offsets.
fn write_headers((width, height): (u32, u32), color: &Frame, alpha: Option<&Frame>, offsets: [u32; 2]) -> Vec<u8> {
    let frames = || [(COLOR, Some(color)), (ALPHA, alpha)].into_iter().zip(offsets);
    let frames = || frames().filter_map(|((id, frame), offset)| Some((id, frame?, offset)));
    let count = frames().count() as u16;

    let mut file = Boxes::default();
    file.element(b"ftyp", |ftyp| {
        ftyp.bytes(b"avif\0\0\0\0avifmif1miaf");
        if frames().all(|(_, frame, _)| frame.configuration[1] <= MAX_BASELINE_LEVEL) {
            ftyp.bytes(b"MA1B");
        }
    });
    file.full_element(b"meta", 0, |meta| {
        meta.full_element(b"hdlr", 0, |hdlr| {
            hdlr.bytes(b"\0\0\0\0pict");
            hdlr.bytes(&[0; 13]); // Reserved, then an empty name.
        });
        meta.full_element(b"pitm", 0, |pitm| pitm.u16(COLOR));
        meta.full_element(b"iloc", 0, |iloc| {
            iloc.u16(0x4400); // 4 bytes for the offsets and the lengths.
            iloc.u16(count);
            for (id, frame, offset) in frames() {
                iloc.u16(id);
                iloc.u16(0); // In this file.
                iloc.u16(1); // In one part.
                iloc.u32(offset);
                iloc.u32(frame.data.len() as u32);
            }
        });
        meta.full_element(b"iinf", 0, |iinf| {
            iinf.u16(count);
            for (id, ..) in frames() {
                iinf.full_element(b"infe", 2, |infe| {
                    infe.u16(id);
                    infe.u16(0); // Not encrypted.
                    infe.bytes(b"av01\0"); // With an empty name.
                });
            }
        });
        if alpha.is_some() {
            meta.full_element(b"iref", 0, |iref| {
                iref.element(b"auxl", |auxl| {
                    auxl.u16(ALPHA);
                    auxl.u16(1);
                    auxl.u16(COLOR);
                });
            });
        }
        meta.element(b"iprp", |iprp| {
            write_properties(iprp, (width, height), color, alpha);
        });
    });
    // What it has comes after these boxes.
    let len = [Some(color), alpha].into_iter().flatten().map(|frame| frame.data.len());
    file.u32((8 + len.sum::<usize>()) as u32);
    file.bytes(b"mdat");
    file.0
}

/// Writes the content of `iprp`.
fn write_properties(iprp: &mut Boxes, (width, height): (u32, u32), color: &Frame, alpha: Option<&Frame>) {
    /// A reader that does not know the property must refuse the file.
    const ESSENTIAL: u8 = 0x80;

    iprp.element(b"ipco", |ipco| {
        ipco.full_element(b"ispe", 0, |ispe| {
            ispe.u32(width);
            ispe.u32(height);
        });
        ipco.full_element(b"pixi", 0, |pixi| pixi.bytes(&[3, 8, 8, 8]));
        ipco.element(b"av1C", |av1c| av1c.bytes(&color.configuration));
        ipco.element(b"colr", |colr| {
            colr.bytes(b"nclx");
            for code in SRGB {
                colr.u16(code);
            }
            colr.u16(MATRIX.into());
            colr.u8(0x80); // Full range.
        });
        if let Some(alpha) = alpha {
            ipco.full_element(b"pixi", 0, |pixi| pixi.bytes(&[1, 8]));
            ipco.element(b"av1C", |av1c| av1c.bytes(&alpha.configuration));
            ipco.full_element(b"auxC", 0, |auxc| {
                auxc.bytes(b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha\0");
            });
        }
    });
    iprp.full_element(b"ipma", 0, |ipma| {
        // Numbers of the properties above, from 1.
        let of_color = (COLOR, [1, 2, 3 | ESSENTIAL, 4]);
        let of_alpha = alpha.map(|_| (ALPHA, [1, 5, 6 | ESSENTIAL, 7]));
        ipma.u32(1 + u32::from(alpha.is_some()));
        for (id, properties) in [Some(of_color), of_alpha].into_iter().flatten() {
            ipma.u16(id);
            ipma.u8(properties.len() as u8);
            ipma.bytes(&properties);
        }
    });
}
