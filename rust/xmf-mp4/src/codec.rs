//! What depends on the codec of a track: how frames are stored, and how they are described.
//!
//! A codec is a variant of [`Codec`] and of [`Packager`], and a module that provides:
//!
//! - the conversion of a frame from the encoder into a sample of the file;
//! - its [`Description`], that is its sample entry type and its configuration box.
//!
//! Everything else, in this module and in the others, is the same for all codecs.

use crate::boxes::{boxes, kind, put_box, put_u16, put_u32, FourCc, BOX_HEADER_LEN};
use crate::h264;
use crate::header::{Colour, Dimensions};
use crate::{av1, opus, vpx};

/// Codec of a video track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Codec {
    /// H.264, also called AVC, stored as `avc1`.
    ///
    /// Frames are byte streams with start codes (Annex B), with the parameter sets in front of key frames.
    H264,
    /// AV1, stored as `av01`.
    ///
    /// Frames are temporal units, with a sequence header in key frames. This is what encoders return. The units that files
    /// should not have, such as temporal delimiters, are dropped.
    Av1,
    /// VP9, stored as `vp09`. Frames are what encoders return.
    Vp9,
    /// VP8, stored as `vp08`. Frames are what encoders return.
    ///
    /// Few players accept it in an MP4 file. WebM is better for it.
    Vp8,
}

impl Codec {
    /// Returns the codec of a sample entry, when it is supported.
    pub(crate) fn from_format(format: FourCc) -> Option<Self> {
        match &format {
            b"avc1" | b"avc3" => Some(Self::H264),
            &av1::FORMAT => Some(Self::Av1),
            &vpx::VP9_FORMAT => Some(Self::Vp9),
            &vpx::VP8_FORMAT => Some(Self::Vp8),
            _ => None,
        }
    }

    /// Brand that tells players which codec a file needs, if there is one.
    pub(crate) fn brand(self) -> Option<FourCc> {
        match self {
            Self::H264 => Some(*b"avc1"),
            Self::Av1 => Some(*b"av01"),
            Self::Vp9 | Self::Vp8 => None,
        }
    }
}

/// Codec of a sound track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AudioCodec {
    /// Opus. Frames are packets, without any framing.
    Opus,
}

/// Converts the frames of an encoder into samples.
#[derive(Debug)]
pub(crate) enum Packager {
    H264(h264::Packager),
    Av1(av1::Packager),
    Vpx(vpx::Packager),
}

impl Packager {
    /// `colour` is what the track tells.
    pub(crate) fn new(codec: Codec, colour: Option<Colour>) -> Self {
        match codec {
            Codec::H264 => Self::H264(h264::Packager::default()),
            Codec::Av1 => Self::Av1(av1::Packager::default()),
            Codec::Vp9 => Self::Vpx(vpx::Packager::new(vpx::VP9_FORMAT, colour)),
            Codec::Vp8 => Self::Vpx(vpx::Packager::new(vpx::VP8_FORMAT, colour)),
        }
    }

    /// Replaces the content of `sample` with a frame, in the form that the file needs.
    ///
    /// Returns a description for the first frame, which is a key frame, and for each key frame that changes it. Samples
    /// can be decoded with the first description alone, as they bring what changes. After an error, which says why the
    /// frame is invalid, the state is the same as before.
    pub(crate) fn package(
        &mut self,
        data: &[u8],
        is_keyframe: bool,
        sample: &mut Vec<u8>,
    ) -> Result<Option<Description>, &'static str> {
        match self {
            Self::H264(packager) => packager.package(data, is_keyframe, sample),
            Self::Av1(packager) => packager.package(data, is_keyframe, sample),
            Self::Vpx(packager) => packager.package(data, is_keyframe, sample),
        }
    }

    /// Returns the type of sample entry that suits all the frames, if it is not the one of the description.
    pub(crate) fn final_format(&self) -> Option<FourCc> {
        match self {
            Self::H264(packager) => packager.final_format(),
            Self::Av1(_) | Self::Vpx(_) => None,
        }
    }
}

/// Converts samples back to frames, with what their sample entry has.
#[derive(Debug)]
pub(crate) enum Unpacker {
    H264(h264::DecoderConfig),
    /// Has the units to add in front of key frames that lack them.
    Av1(Vec<u8>),
    /// The samples are the frames.
    Same,
}

impl Unpacker {
    /// Returns `None` if the sample entry is not valid.
    pub(crate) fn from_entry(codec: Codec, entry: &[u8]) -> Option<Self> {
        Some(match codec {
            Codec::H264 => Self::H264(h264::DecoderConfig::from_entry(entry)?),
            Codec::Av1 => Self::Av1(av1::entry_units(entry).unwrap_or_default().to_vec()),
            Codec::Vp9 | Codec::Vp8 => Self::Same,
        })
    }

    /// Replaces the content of `frame` with a sample. Returns `None` if the sample is not valid.
    pub(crate) fn unpack(&self, sample: &[u8], is_keyframe: bool, frame: &mut Vec<u8>) -> Option<()> {
        match self {
            Self::H264(config) => return config.unpack(sample, is_keyframe, frame),
            Self::Av1(units) => av1::unpack(units, sample, is_keyframe, frame),
            Self::Same => {
                frame.clear();
                frame.extend_from_slice(sample);
            }
        }
        Some(())
    }
}

/// What a decoder needs to know before the frames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Description {
    /// Type of the sample entry.
    pub(crate) format: FourCc,
    pub(crate) size: Dimensions,
    /// Box with the configuration of the decoder.
    pub(crate) config: Vec<u8>,
}

/// Length of a visual sample entry before the boxes that it contains.
pub(crate) const ENTRY_HEADER_LEN: usize = 86;

/// Position of the width of a visual sample entry. The height follows.
const ENTRY_SIZE_OFFSET: usize = 32;

/// Position of the index of the data reference in a sample entry.
const ENTRY_REFERENCE_OFFSET: usize = 14;

/// The only data reference that is written: the file itself.
const SELF_REFERENCE: u16 = 1;

/// Encodes a sample entry. The dimensions must be valid.
pub(crate) fn encode_entry(description: &Description, size: Dimensions, colour: Option<Colour>) -> Vec<u8> {
    let mut entry = Vec::new();
    put_box(&mut entry, description.format, |out| {
        out.extend_from_slice(&[0; 6]);
        put_u16(out, SELF_REFERENCE);
        out.extend_from_slice(&[0; 16]);
        out.extend_from_slice(&encode_size(size));
        put_u32(out, 72 << 16); // Horizontal resolution, in pixels per inch.
        put_u32(out, 72 << 16); // Vertical resolution.
        put_u32(out, 0);
        put_u16(out, 1); // Frames per sample.
        out.extend_from_slice(&[0; 32]); // Name of the compressor.
        put_u16(out, 24); // Depth: colour without transparency.
        put_u16(out, u16::MAX);
        out.extend_from_slice(&description.config);
        if let Some(colour) = colour {
            put_colour(out, colour);
        }
    });
    entry
}

/// Length of the sample entry of a sound before the boxes that it contains.
pub(crate) const AUDIO_ENTRY_HEADER_LEN: usize = 36;

/// Encodes the sample entry of a sound.
pub(crate) fn encode_opus_entry(head: &opus::Head<'_>) -> Vec<u8> {
    let mut entry = Vec::new();
    put_box(&mut entry, OPUS_FORMAT, |out| {
        out.extend_from_slice(&[0; 6]);
        put_u16(out, SELF_REFERENCE);
        out.extend_from_slice(&[0; 8]);
        put_u16(out, head.channels.into());
        put_u16(out, 16); // Bits per sample.
        put_u32(out, 0);
        put_u32(out, opus::TIMESCALE << 16);
        head.put_box(out);
    });
    entry
}

/// Type of the sample entry of Opus.
pub(crate) const OPUS_FORMAT: FourCc = *b"Opus";

/// Returns the header of Opus in a sample entry.
pub(crate) fn entry_opus_head(entry: &[u8]) -> Option<opus::Head<'_>> {
    let mut children = boxes(entry.get(AUDIO_ENTRY_HEADER_LEN..)?);
    let (_, head) = children.find(|(kind, _)| *kind == kind::DOPS)?;
    opus::Head::from_box(&head[BOX_HEADER_LEN..])
}

/// Makes a sample entry that was read refer to the file itself. It must have its whole header.
pub(crate) fn reset_data_reference(entry: &mut [u8]) {
    entry[ENTRY_REFERENCE_OFFSET..ENTRY_REFERENCE_OFFSET + 2].copy_from_slice(&SELF_REFERENCE.to_be_bytes());
}

/// Returns the size in a visual sample entry.
pub(crate) fn entry_size(entry: &[u8]) -> Option<Dimensions> {
    match entry.get(ENTRY_SIZE_OFFSET..ENTRY_SIZE_OFFSET + 4)? {
        &[w1, w0, h1, h0] => Some(Dimensions::new(
            u16::from_be_bytes([w1, w0]).into(),
            u16::from_be_bytes([h1, h0]).into(),
        )),
        _ => None,
    }
}

/// Returns the colour description in a visual sample entry.
pub(crate) fn entry_colour(entry: &[u8]) -> Option<Colour> {
    let descriptions = entry_boxes(entry).filter(|(kind, _)| *kind == kind::COLR);
    descriptions
        .filter_map(|(_, description)| parse_colour(&description[BOX_HEADER_LEN..]))
        .next()
        .or_else(|| {
            let (_, config) = entry_boxes(entry).find(|(kind, _)| *kind == kind::VPCC)?;
            vpx::parse_colour(&config[BOX_HEADER_LEN..])
        })
}

/// Reads the content of a `colr` box. Returns `None` when it is a colour profile.
pub(crate) fn parse_colour(content: &[u8]) -> Option<Colour> {
    let &[p1, p0, t1, t0, m1, m0, range, ..] = content.strip_prefix(b"nclx")? else {
        return None;
    };
    Some(Colour {
        primaries: u16::from_be_bytes([p1, p0]),
        transfer_characteristics: u16::from_be_bytes([t1, t0]),
        matrix_coefficients: u16::from_be_bytes([m1, m0]),
        is_full_range: range & 0x80 != 0,
    })
}

/// Iterates over the boxes in a visual sample entry.
pub(crate) fn entry_boxes(entry: &[u8]) -> impl Iterator<Item = (FourCc, &[u8])> {
    boxes(entry.get(ENTRY_HEADER_LEN..).unwrap_or_default())
}

fn encode_size(size: Dimensions) -> [u8; 4] {
    let encode = |size: u32| u16::try_from(size).unwrap_or(u16::MAX).to_be_bytes();
    let ([w1, w0], [h1, h0]) = (encode(size.width), encode(size.height));
    [w1, w0, h1, h0]
}

fn put_colour(out: &mut Vec<u8>, colour: Colour) {
    put_box(out, kind::COLR, |out| {
        out.extend_from_slice(b"nclx");
        put_u16(out, colour.primaries);
        put_u16(out, colour.transfer_characteristics);
        put_u16(out, colour.matrix_coefficients);
        out.push(u8::from(colour.is_full_range) << 7);
    });
}
