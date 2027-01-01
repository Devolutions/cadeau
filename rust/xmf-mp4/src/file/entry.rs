//! Sample entries: what a file tells about the codec of a track.

use super::protection::{EntryKey, NewProtection, Protection};
use crate::boxes::{boxes, kind, to_u32, FourCc, BOX_HEADER_LEN};
use crate::codec::parse_colour;
use crate::file::codec::{CodecName, PcmFormat};
use crate::file::MediaKind;
use crate::header::{Colour, Dimensions};
use crate::{opus, vpx};

/// Size, type, reserved bytes, and the number of the file that has the data.
const COMMON_LEN: usize = 16;

/// Length of a `tx3g` entry before its boxes.
const TIMED_TEXT_LEN: usize = COMMON_LEN + 30;

/// Length of a video entry before its boxes.
const VIDEO_LEN: usize = 86;

/// Length of a sound entry before its boxes, without what QuickTime adds.
const AUDIO_LEN: usize = 36;

/// Description of the samples of a track: their codec, and what a decoder must know before the first one.
///
/// It is as in the file. What this crate does not know is still there, and stays in copies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SampleEntry {
    kind: MediaKind,
    /// The whole box, with a size on 32 bits.
    bytes: Vec<u8>,
    /// Where the boxes in the entry start.
    boxes_start: usize,
    /// How the samples are encrypted in the input, when this entry is the one of a copy without encryption.
    removed_protection: Option<Vec<u8>>,
}

/// What a sound entry tells.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct AudioSettings {
    /// Number of channels.
    pub channels: u32,
    /// Samples per second. It is zero if the entry does not tell it, as when it is too large for its field.
    pub sample_rate: f64,
    /// Number of bits of a sample, or zero if this is not known. It only has a meaning without compression.
    pub bits_per_sample: u32,
}

impl AudioSettings {
    /// Groups a number of channels and a number of samples per second.
    #[must_use]
    pub const fn new(channels: u32, sample_rate: f64) -> Self {
        Self {
            channels,
            sample_rate,
            bits_per_sample: 0,
        }
    }
}

/// Rational number.
pub type Ratio = (u32, u32);

/// Position and size of the part of the pictures that is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct CleanAperture {
    /// Width of this part.
    pub width: Ratio,
    /// Height of this part.
    pub height: Ratio,
    /// How far its middle is on the right of the middle of the picture. The first number is signed.
    pub horizontal_offset: (i32, u32),
    /// How far its middle is below the middle of the picture. The first number is signed.
    pub vertical_offset: (i32, u32),
}

/// Where the pictures for both eyes are, in a 3D video that has them in one picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum StereoLayout {
    /// The one for the left eye is at the top.
    TopBottom,
    /// The one for the left eye is on the left.
    SideBySide,
}

impl CleanAperture {
    /// Returns what is left of pictures when some pixels are removed on the left, at the top, on the right and at the bottom.
    ///
    /// Returns `None` if nothing is left.
    #[must_use]
    pub fn cropped(size: Dimensions, [left, top, right, bottom]: [u32; 4]) -> Option<Self> {
        let crop = |size: u32, start: u32, end: u32| {
            let rest = size.checked_sub(start)?.checked_sub(end).filter(|rest| *rest > 0)?;
            let offset = i32::try_from(i64::from(start) - i64::from(end)).ok()?;
            Some(((rest, 1), (offset, 2)))
        };
        let (width, horizontal_offset) = crop(size.width, left, right)?;
        let (height, vertical_offset) = crop(size.height, top, bottom)?;
        Some(Self {
            width,
            height,
            horizontal_offset,
            vertical_offset,
        })
    }
}

/// Screen on which the pictures were made, for HDR.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MasteringDisplay {
    /// Coordinates of red, green and blue, in units of 0.00002.
    pub primaries: [[u16; 2]; 3],
    /// Coordinates of white, in units of 0.00002.
    pub white_point: [u16; 2],
    /// In units of 0.0001 candela per square metre.
    pub max_luminance: u32,
    /// In units of 0.0001 candela per square metre.
    pub min_luminance: u32,
}

/// Light of the pictures, for HDR, in candelas per square metre.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContentLight {
    /// Of the brightest pixel.
    pub max_content: u16,
    /// Average of the brightest picture.
    pub max_average: u16,
}

/// What the `esds` box of a stream tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct StreamDescriptor<'entry> {
    /// Number of the codec.
    pub(super) object_type: u8,
    /// What a decoder must know.
    pub(super) config: Option<&'entry [u8]>,
}

impl SampleEntry {
    /// Reads a whole box. `has_iso_version` tells that a version 1 is the one of ISO files, and not of QuickTime.
    ///
    /// Returns `None` if it is not an entry with a size on 32 bits.
    pub(crate) fn parse(kind: MediaKind, bytes: Vec<u8>, has_iso_version: bool) -> Option<Self> {
        let (_, whole) = boxes(&bytes).next()?;
        if whole.len() != bytes.len() || bytes.len() < COMMON_LEN {
            return None;
        }
        let version = bytes.get(COMMON_LEN + 1).copied().unwrap_or(0);
        let boxes_start = match kind {
            MediaKind::Video => VIDEO_LEN,
            MediaKind::Audio => match version {
                1 if !has_iso_version => AUDIO_LEN + 16,
                2 if !has_iso_version => AUDIO_LEN + 36,
                _ => AUDIO_LEN,
            },
            _ => match &bytes[4..8] {
                b"enct" | b"encs" | b"encm" => {
                    let start = protection_start(&bytes).unwrap_or(bytes.len());
                    match original_format(&bytes[start..]) {
                        Some(b"tx3g") => TIMED_TEXT_LEN,
                        Some(b"wvtt") => COMMON_LEN,
                        _ => start,
                    }
                }
                b"tx3g" => TIMED_TEXT_LEN,
                b"wvtt" => COMMON_LEN,
                // Others can have boxes after texts of any length.
                _ => bytes.len(),
            },
        };
        Some(Self {
            kind,
            boxes_start,
            bytes,
            removed_protection: None,
        })
    }

    /// Returns the whole box, as it is in the file.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Returns the type of the box.
    #[must_use]
    pub fn stored_format(&self) -> [u8; 4] {
        self.array(4).unwrap_or_default()
    }

    /// Returns what the track has.
    #[must_use]
    pub fn kind(&self) -> MediaKind {
        self.kind
    }

    /// Returns the number of the file that has the samples, among those of the track.
    pub(super) fn data_reference(&self) -> u16 {
        self.array(14).map_or(0, u16::from_be_bytes)
    }

    /// Returns the type of the box, without encryption: what decrypted samples would have.
    #[must_use]
    pub fn format(&self) -> [u8; 4] {
        let stored = self.stored_format();
        self.protection_box()
            .and_then(|protection| find(protection, kind::FRMA)?.try_into().ok())
            .unwrap_or(stored)
    }

    /// Returns whether the samples are encrypted.
    #[must_use]
    pub fn is_encrypted(&self) -> bool {
        is_encrypted_format(self.stored_format())
    }

    /// Returns how the samples are encrypted, or `None` if they are not, or in a way that this crate does not know.
    #[must_use]
    pub fn protection(&self) -> Option<Protection> {
        let key = EntryKey::parse(self.protection_box()?)?;
        Some(key.protection())
    }

    /// Returns the content of the `sinf`.
    fn protection_box(&self) -> Option<&[u8]> {
        self.find_box(kind::SINF).filter(|_| self.is_encrypted())
    }

    /// Returns how the samples are encrypted in the file that has them, or `None` if they are not. It is empty if the file does not tell.
    pub(super) fn stored_protection(&self) -> Option<&[u8]> {
        match &self.removed_protection {
            Some(removed) => Some(removed),
            None if self.is_encrypted() => Some(self.protection_box().unwrap_or_default()),
            None => None,
        }
    }

    /// Returns the entry of the samples once they are decrypted. The samples of the input are still encrypted.
    pub(super) fn without_protection(&self) -> Self {
        let Some(protection) = self.protection_box() else {
            return self.clone();
        };
        let mut clear = Self {
            removed_protection: Some(protection.to_vec()),
            ..self.clone()
        };
        clear.bytes = self.bytes_without_protection();
        clear.set_header(self.format());
        clear
    }

    /// Returns the bytes of the entry for samples that are encrypted when they are written.
    pub(super) fn with_protection(&self, protection: &NewProtection, handler: FourCc) -> Self {
        let (format, added) = protection.entry_parts(self, handler);
        let mut encrypted = self.clone();
        // The entry of a damaged file can have a protection that its type does not tell.
        encrypted.bytes = self.bytes_without_protection();
        encrypted.bytes.extend_from_slice(&added);
        encrypted.set_header(format);
        encrypted
    }

    /// Returns the entry without its `sinf`, and without what is not a box at the end, which some old entries have.
    fn bytes_without_protection(&self) -> Vec<u8> {
        let (fields, children) = self.bytes.split_at(self.boxes_start.min(self.bytes.len()));
        let mut bytes = fields.to_vec();
        // Where an entry of a damaged file is too short, readers would look for the boxes too far.
        bytes.resize(self.boxes_start, 0);
        for (_, whole) in boxes(children).filter(|(kind, _)| *kind != kind::SINF) {
            bytes.extend_from_slice(whole);
        }
        bytes
    }

    /// Writes the size and the type again.
    fn set_header(&mut self, format: FourCc) {
        let len = to_u32(self.bytes.len());
        self.bytes[..4].copy_from_slice(&len.to_be_bytes());
        self.bytes[4..8].copy_from_slice(&format);
    }

    /// Returns the size of the initialization vector of each sample, if they are encrypted in a way that this crate knows.
    pub(super) fn iv_len(&self) -> Option<u8> {
        Some(EntryKey::parse(self.protection_box()?)?.iv_len())
    }

    /// Returns the codec.
    #[must_use]
    pub fn codec(&self) -> CodecName {
        if let Some(format) = self.pcm_format() {
            return CodecName::Pcm(format);
        }
        let object_type = self.stream_descriptor().map(|stream| stream.object_type);
        CodecName::new(self.format(), object_type)
    }

    /// Iterates over the boxes in the entry, as pairs of a type and a content.
    ///
    /// Those that QuickTime puts in another box are there too.
    pub fn boxes(&self) -> impl Iterator<Item = ([u8; 4], &[u8])> {
        let direct = boxes(self.bytes.get(self.boxes_start..).unwrap_or_default());
        direct
            .map(|(kind, content)| (kind, &content[BOX_HEADER_LEN..]))
            .flat_map(|(kind, content)| {
                let nested = if kind == kind::WAVE { content } else { &[] };
                let nested = boxes(nested).map(|(kind, content)| (kind, &content[BOX_HEADER_LEN..]));
                [(kind, content)].into_iter().chain(nested)
            })
    }

    /// Returns the content of the first box of a type.
    #[must_use]
    pub fn find_box(&self, kind: [u8; 4]) -> Option<&[u8]> {
        self.boxes()
            .find(|(other, _)| *other == kind)
            .map(|(_, content)| content)
    }

    /// Returns the box that has what the decoder needs, such as `avcC`, as a type and a content.
    ///
    /// See [`decoder_config`](Self::decoder_config) for the usual form of this data.
    #[must_use]
    pub fn config_box(&self) -> Option<([u8; 4], &[u8])> {
        const KINDS: [FourCc; 14] = [
            kind::AVCC,
            *b"hvcC",
            *b"vvcC",
            kind::AV1C,
            kind::VPCC,
            kind::DOPS,
            *b"esds",
            *b"dfLa",
            *b"alac",
            *b"dac3",
            *b"dec3",
            *b"vttC",
            *b"pcmC",
            *b"glbl",
        ];
        self.boxes().find(|(kind, _)| KINDS.contains(kind))
    }

    /// Returns what a decoder must know before the first sample, in the form that is usual for the codec outside of MP4.
    ///
    /// - H.264, HEVC, VVC and AV1: the record that is in `avcC`, `hvcC`, `vvcC` or `av1C`.
    /// - AAC and other codecs with an `esds` box: the specific part, which is the `AudioSpecificConfig` for AAC.
    /// - Opus: the header of an Ogg file. FLAC: the start of a FLAC file. ALAC: the magic cookie.
    #[must_use]
    pub fn decoder_config(&self) -> Option<Vec<u8>> {
        let (kind, content) = self.config_box()?;
        match &kind {
            b"esds" => parse_stream_descriptor(content)?.config.map(<[u8]>::to_vec),
            &kind::DOPS => opus::Head::from_box(content).map(|head| head.to_bytes()),
            b"dfLa" => Some([b"fLaC", content.get(4..)?].concat()),
            b"alac" | b"vvcC" => content.get(4..).map(<[u8]>::to_vec),
            &kind::VPCC | b"dac3" | b"dec3" | b"pcmC" => None,
            _ => Some(content.to_vec()),
        }
    }

    pub(super) fn stream_descriptor(&self) -> Option<StreamDescriptor<'_>> {
        parse_stream_descriptor(self.find_box(*b"esds")?)
    }

    /// Returns the size of the pictures, for a video.
    #[must_use]
    pub fn dimensions(&self) -> Option<Dimensions> {
        let [w1, w0, h1, h0] = self.array(32).filter(|_| self.kind == MediaKind::Video)?;
        Some(Dimensions::new(
            u16::from_be_bytes([w1, w0]).into(),
            u16::from_be_bytes([h1, h0]).into(),
        ))
    }

    /// Returns the colours, for a video that tells them.
    #[must_use]
    pub fn colour(&self) -> Option<Colour> {
        let descriptions = self.boxes().filter(|(kind, _)| *kind == kind::COLR);
        descriptions
            .filter_map(|(_, content)| parse_colour(content).or_else(|| parse_quicktime_colour(content)))
            .next()
            .or_else(|| vpx::parse_colour(self.find_box(kind::VPCC)?))
    }

    /// Returns the width of a pixel compared with its height, if the file tells it.
    #[must_use]
    pub fn pixel_aspect_ratio(&self) -> Option<Ratio> {
        let content = self.find_box(*b"pasp")?;
        let ratio = (integer(content, 0)?, integer(content, 4)?);
        (ratio.0 > 0 && ratio.1 > 0).then_some(ratio)
    }

    /// Returns the part of the pictures that is shown, if this is not all of them.
    #[must_use]
    pub fn clean_aperture(&self) -> Option<CleanAperture> {
        let content = self.find_box(*b"clap")?;
        let ratio = |offset| Some((integer(content, offset)?, integer(content, offset + 4)?));
        let signed = |(value, unit): Ratio| (i32::from_be_bytes(value.to_be_bytes()), unit);
        Some(CleanAperture {
            width: ratio(0)?,
            height: ratio(8)?,
            horizontal_offset: signed(ratio(16)?),
            vertical_offset: signed(ratio(24)?),
        })
    }

    /// Returns where the pictures for both eyes are, for a 3D video.
    #[must_use]
    pub fn stereo_layout(&self) -> Option<StereoLayout> {
        match self.find_box(*b"st3d")?.get(4)? {
            1 => Some(StereoLayout::TopBottom),
            2 => Some(StereoLayout::SideBySide),
            _ => None,
        }
    }

    /// Returns the screen on which HDR pictures were made.
    #[must_use]
    pub fn mastering_display(&self) -> Option<MasteringDisplay> {
        let content = self.find_box(*b"mdcv")?;
        let value = |index: usize| {
            let bytes = content.get(2 * index..)?.get(..2)?.try_into().ok()?;
            Some(u16::from_be_bytes(bytes))
        };
        let point = |index| Some([value(index)?, value(index + 1)?]);
        Some(MasteringDisplay {
            // The file has green, blue, then red.
            primaries: [point(4)?, point(0)?, point(2)?],
            white_point: point(6)?,
            max_luminance: integer(content, 16)?,
            min_luminance: integer(content, 20)?,
        })
    }

    /// Returns how bright HDR pictures are.
    #[must_use]
    pub fn content_light(&self) -> Option<ContentLight> {
        let [c1, c0, a1, a0] = self.find_box(*b"clli")?.get(..4)?.try_into().ok()?;
        Some(ContentLight {
            max_content: u16::from_be_bytes([c1, c0]),
            max_average: u16::from_be_bytes([a1, a0]),
        })
    }

    /// Returns the channels and the rate of a sound.
    ///
    /// Some codecs also tell them in [`decoder_config`](Self::decoder_config), which is then right.
    #[must_use]
    pub fn audio(&self) -> Option<AudioSettings> {
        if self.kind != MediaKind::Audio {
            return None;
        }
        if self.is_quicktime_v2() {
            return Some(AudioSettings {
                channels: integer(&self.bytes, 48)?,
                sample_rate: f64::from_be_bytes(self.array(40)?),
                bits_per_sample: integer(&self.bytes, 56)?,
            });
        }
        let [c1, c0, b1, b0] = self.array(24)?;
        // A box has the rates that are too large for the field.
        let large_rate = match &self.format() {
            // TrueHD has it in the field, without a point.
            b"mlpa" => integer(&self.bytes, 32),
            _ => self.find_box(*b"srat").and_then(|content| integer(content, 4)),
        };
        let sample_rate = match large_rate {
            Some(rate) => f64::from(rate),
            None => f64::from(integer(&self.bytes, 32)?) / f64::from(1 << 16),
        };
        Some(AudioSettings {
            channels: u16::from_be_bytes([c1, c0]).into(),
            sample_rate,
            bits_per_sample: match self.pcm_format() {
                Some(format) => format.bits,
                None => u16::from_be_bytes([b1, b0]).into(),
            },
        })
    }

    fn is_quicktime_v2(&self) -> bool {
        self.kind == MediaKind::Audio && self.boxes_start == AUDIO_LEN + 36
    }

    /// Returns the bits of a sample without compression. A box or the format can tell more than the field.
    fn bits_per_sample(&self) -> u32 {
        if self.kind != MediaKind::Audio {
            return 0;
        }
        if let Some(&[_, _, _, _, _, bits, ..]) = self.find_box(*b"pcmC") {
            return bits.into();
        }
        if self.is_quicktime_v2() {
            return integer(&self.bytes, 56).unwrap_or(0);
        }
        self.array(26).map_or(0, u16::from_be_bytes).into()
    }

    /// Returns the format of a sound without compression, for which the type of the entry does not tell all.
    #[must_use]
    pub fn pcm_format(&self) -> Option<PcmFormat> {
        const IS_LITTLE_ENDIAN: u8 = 1;

        let format = self.format();
        let bits = self.bits_per_sample();
        match &format {
            b"ipcm" | b"fpcm" => {
                let flags = *self.find_box(*b"pcmC")?.get(4)?;
                Some(PcmFormat {
                    bits,
                    is_float: &format == b"fpcm",
                    is_signed: true,
                    is_big_endian: flags & IS_LITTLE_ENDIAN == 0,
                })
            }
            b"lpcm" if self.is_quicktime_v2() => {
                let flags = integer(&self.bytes, 60)?;
                Some(PcmFormat {
                    bits,
                    is_float: flags & 1 != 0,
                    is_big_endian: flags & 2 != 0,
                    is_signed: flags & 4 != 0,
                })
            }
            _ => {
                // The codec has a box for the order of the bytes.
                let is_little_endian = self
                    .find_box(*b"enda")
                    .is_some_and(|content| content.get(1) == Some(&1));
                PcmFormat::from_quicktime(format, bits, is_little_endian)
            }
        }
    }

    /// Returns how many bytes make how many samples, for the sounds whose tables do not tell more.
    pub(crate) fn sound_unit(&self) -> Option<(u32, u32)> {
        let settings = self.audio()?;
        let format = self.format();
        if self.is_quicktime_v2() {
            let (len, samples) = (integer(&self.bytes, 64)?, integer(&self.bytes, 68)?);
            return (len > 0 && samples > 0).then_some((len, samples));
        }
        let sample_len = match &format {
            b"ulaw" | b"alaw" => Some(1),
            _ => self.pcm_format().map(|format| format.bits.div_ceil(8)),
        };
        if let Some(sample_len) = sample_len {
            let len = sample_len.checked_mul(settings.channels)?;
            return (len > 0).then_some((len, 1));
        }
        if self.boxes_start == AUDIO_LEN + 16 {
            let (samples, len) = (integer(&self.bytes, 36)?, integer(&self.bytes, 44)?);
            return (len > 0 && samples > 0).then_some((len, samples));
        }
        None
    }

    fn array<const N: usize>(&self, offset: usize) -> Option<[u8; N]> {
        self.bytes.get(offset..)?.get(..N)?.try_into().ok()
    }
}

/// Reads the form of a `colr` box that QuickTime has. It does not tell the range, which is then the usual one.
fn parse_quicktime_colour(content: &[u8]) -> Option<Colour> {
    let &[p1, p0, t1, t0, m1, m0, ..] = content.strip_prefix(b"nclc")? else {
        return None;
    };
    Some(Colour {
        primaries: u16::from_be_bytes([p1, p0]),
        transfer_characteristics: u16::from_be_bytes([t1, t0]),
        matrix_coefficients: u16::from_be_bytes([m1, m0]),
        is_full_range: false,
    })
}

/// Returns the format of an entry before it was encrypted, from its `sinf`.
fn original_format(protection: &[u8]) -> Option<&[u8]> {
    let (_, whole) = boxes(protection).next()?;
    let mut parts = boxes(whole.get(BOX_HEADER_LEN..)?);
    let (_, format) = parts.find(|(part, _)| *part == kind::FRMA)?;
    format.get(BOX_HEADER_LEN..BOX_HEADER_LEN + 4)
}

/// Returns whether a type of entries tells that the samples are encrypted.
pub(super) fn is_encrypted_format(format: FourCc) -> bool {
    matches!(&format, b"encv" | b"enca" | b"enct" | b"encs" | b"encm" | b"drmi")
}

/// Returns where the `sinf` at the end of an entry starts. What comes before depends on the type of the entry.
fn protection_start(entry: &[u8]) -> Option<usize> {
    let kinds = entry.windows(4).enumerate().skip(COMMON_LEN + 4);
    let mut starts = kinds.filter(|(_, window)| **window == kind::SINF).map(|(at, _)| at - 4);
    starts.find(|start| integer(entry, *start).and_then(|len| usize::try_from(len).ok()) == Some(entry.len() - start))
}

/// Reads an integer of 32 bits.
fn integer(bytes: &[u8], offset: usize) -> Option<u32> {
    let bytes = bytes.get(offset..)?.get(..4)?;
    bytes.try_into().ok().map(u32::from_be_bytes)
}

/// Returns the content of the first box of a type.
fn find(content: &[u8], kind: FourCc) -> Option<&[u8]> {
    let mut children = boxes(content).filter(|(other, _)| *other == kind);
    children.next().map(|(_, content)| &content[BOX_HEADER_LEN..])
}

/// Reads the content of an `esds` box.
fn parse_stream_descriptor(content: &[u8]) -> Option<StreamDescriptor<'_>> {
    const STREAM: u8 = 3;
    const DECODER: u8 = 4;
    const DECODER_CONFIG: u8 = 5;

    let (tag, stream, _) = descriptor(content.get(4..)?)?;
    let decoder = if tag == STREAM {
        let flags = *stream.get(2)?;
        let mut start = 3;
        if flags & 0x80 != 0 {
            start += 2; // Another stream that is needed.
        }
        if flags & 0x40 != 0 {
            start += 1 + usize::from(*stream.get(start)?); // Address.
        }
        if flags & 0x20 != 0 {
            start += 2; // Clock.
        }
        find_descriptor(stream.get(start..)?, DECODER)?
    } else {
        // Some old files start here.
        (tag == DECODER).then_some(stream)?
    };
    Some(StreamDescriptor {
        object_type: *decoder.first()?,
        config: decoder
            .get(13..)
            .and_then(|children| find_descriptor(children, DECODER_CONFIG))
            .filter(|config| !config.is_empty()),
    })
}

fn find_descriptor(mut bytes: &[u8], tag: u8) -> Option<&[u8]> {
    loop {
        let (other, content, rest) = descriptor(bytes)?;
        if other == tag {
            return Some(content);
        }
        bytes = rest;
    }
}

/// Returns the tag and the content of the first descriptor, and what follows it.
fn descriptor(bytes: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (tag, mut rest) = bytes.split_first()?;
    let mut len = 0;
    for _ in 0..4 {
        let (byte, after) = rest.split_first()?;
        rest = after;
        len = len << 7 | usize::from(byte & 0x7F);
        if byte & 0x80 == 0 {
            break;
        }
    }
    // The size of the last one is wrong in some files.
    let (content, rest) = rest.split_at(len.min(rest.len()));
    Some((*tag, content, rest))
}
