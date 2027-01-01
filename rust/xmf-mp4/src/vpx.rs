//! VP8 and VP9: what a file tells about them. The samples are the packets of the encoder.
//!
//! This follows "VP Codec ISO Media File Format Binding".

use xmf_bitstream::vp9::{level_of, KeyFrame, Subsampling};
use xmf_bitstream::{vp8, Size};

use crate::boxes::{kind, put_full_box, put_u16, FourCc};
use crate::codec::Description;
use crate::header::{Colour, Dimensions};

pub(crate) const VP8_FORMAT: FourCc = *b"vp08";
pub(crate) const VP9_FORMAT: FourCc = *b"vp09";

/// The file must tell a level, which depends on the frame rate. Few screens are faster than this.
const FRAMES_PER_SECOND: u32 = 60;

/// Code point of what is not known.
const UNSPECIFIED: u8 = 2;

/// Follows the format of the key frames.
#[derive(Debug, Clone)]
pub(crate) struct Packager {
    format: FourCc,
    /// What the caller tells. The frames have less.
    colour: Option<Colour>,
    last: Option<Settings>,
}

/// What the `vpcC` box and the sample entry tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Settings {
    size: Size,
    profile: u8,
    bit_depth: u8,
    subsampling: Subsampling,
    matrix: u8,
    is_full_range: bool,
}

impl Settings {
    fn new(format: FourCc, frame: &[u8]) -> Result<Self, &'static str> {
        if format == VP8_FORMAT {
            Self::of_vp8(frame).ok_or("a key frame is invalid")
        } else {
            Self::of_vp9(frame)
        }
    }

    fn describe(&self, format: FourCc, colour: Option<Colour>) -> Description {
        Description {
            format,
            size: Dimensions::new(self.size.width, self.size.height),
            config: self.encode(colour),
        }
    }

    fn of_vp8(frame: &[u8]) -> Option<Self> {
        Some(Self {
            size: vp8::key_frame_size(frame)?,
            profile: 0,
            bit_depth: 8,
            subsampling: Subsampling::Yuv420,
            matrix: UNSPECIFIED,
            is_full_range: false,
        })
    }

    fn of_vp9(frame: &[u8]) -> Result<Self, &'static str> {
        let frame = KeyFrame::parse(frame).ok_or("a key frame is invalid")?;
        Ok(Self {
            size: frame.size,
            profile: frame.profile,
            bit_depth: frame.bit_depth,
            subsampling: frame.subsampling.ok_or("a file cannot have this format of samples")?,
            matrix: frame.colour.matrix,
            is_full_range: frame.colour.is_full_range,
        })
    }

    /// Encodes the `vpcC` box.
    fn encode(&self, colour: Option<Colour>) -> Vec<u8> {
        const VERSION: u8 = 1;
        const HIGHEST_LEVEL: u8 = 62;

        let code = |value: u16| u8::try_from(value).unwrap_or(UNSPECIFIED);
        let (codes, is_full_range) = match colour {
            Some(colour) => (
                [
                    code(colour.primaries),
                    code(colour.transfer_characteristics),
                    code(colour.matrix_coefficients),
                ],
                colour.is_full_range,
            ),
            None => ([UNSPECIFIED, UNSPECIFIED, self.matrix], self.is_full_range),
        };
        let subsampling = match self.subsampling {
            Subsampling::Yuv420 => 1,
            Subsampling::Yuv422 => 2,
            Subsampling::Yuv444 => 3,
        };
        let mut config = Vec::new();
        put_full_box(&mut config, kind::VPCC, VERSION, 0, |out| {
            out.push(self.profile);
            out.push(level_of(self.size, FRAMES_PER_SECOND).unwrap_or(HIGHEST_LEVEL));
            out.push(self.bit_depth << 4 | subsampling << 1 | u8::from(is_full_range));
            out.extend_from_slice(&codes);
            put_u16(out, 0); // Length of what a decoder needs before the frames.
        });
        config
    }
}

/// Describes a key frame. `colour` is what the caller tells. Returns `None` if the frame is not a valid key frame.
pub(crate) fn describe(format: FourCc, frame: &[u8], colour: Option<Colour>) -> Option<Description> {
    let settings = Settings::new(format, frame).ok()?;
    Some(settings.describe(format, colour))
}

impl Packager {
    pub(crate) fn new(format: FourCc, colour: Option<Colour>) -> Self {
        Self {
            format,
            colour,
            last: None,
        }
    }

    /// See [`crate::codec::Packager::package`].
    pub(crate) fn package(
        &mut self,
        data: &[u8],
        is_keyframe: bool,
        sample: &mut Vec<u8>,
    ) -> Result<Option<Description>, &'static str> {
        let mut description = None;
        if is_keyframe {
            let settings = Settings::new(self.format, data)?;
            if self.last != Some(settings) {
                self.last = Some(settings);
                description = Some(settings.describe(self.format, self.colour));
            }
        }
        sample.clear();
        sample.extend_from_slice(data);
        Ok(description)
    }
}

/// Returns the colours that the content of a `vpcC` box tells, if it tells some.
pub(crate) fn parse_colour(content: &[u8]) -> Option<Colour> {
    let &[1, _, _, _, _, _, format, primaries, transfer, matrix, ..] = content else {
        return None;
    };
    let is_known = [primaries, transfer, matrix].iter().any(|code| *code != UNSPECIFIED);
    is_known.then(|| Colour {
        primaries: primaries.into(),
        transfer_characteristics: transfer.into(),
        matrix_coefficients: matrix.into(),
        is_full_range: format & 1 != 0,
    })
}
