//! Makes sample entries: what a file tells about a codec.

use std::{error, fmt};

use xmf_bitstream::av1;

use super::dolby;
use crate::boxes::{kind, put_box, put_full_box, put_u16, put_u32, to_u32, FourCc};
use crate::codec::{encode_entry, Description};
use crate::file::{
    AudioSettings, CleanAperture, CodecName, ContentLight, MasteringDisplay, MediaKind, PcmFormat, Ratio, SampleEntry,
    StereoLayout,
};
use crate::header::{Colour, Dimensions};
use crate::{opus, vpx};

/// Codec of a track, and what a decoder must know before the first packet.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct TrackFormat {
    /// The codec. Not all of them can be in a file made here: see [`FormatError`].
    pub codec: CodecName,
    /// What a decoder must know, in the same form as [`SampleEntry::decoder_config`] returns it. This is also the private data of
    /// Matroska for most codecs.
    ///
    /// VP8, VP9, AV1, AC-3, E-AC-3, TrueHD, MP3 and sound without compression do not need it.
    pub config: Option<Vec<u8>>,
    /// The size of the pictures, or the channels of the sound.
    pub settings: MediaSettings,
    /// What the file has as it is, for a format made by [`from_entry`](TrackFormat::from_entry).
    pub(super) entry: Option<SampleEntry>,
}

/// What depends on the type of a track.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum MediaSettings {
    /// Pictures.
    Video(VideoSettings),
    /// Sound.
    Audio(AudioSettings),
    /// Subtitles, and other texts.
    Text,
}

/// What a file tells about pictures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct VideoSettings {
    /// Size of the pictures, in pixels.
    pub size: Dimensions,
    /// Width of a pixel compared with its height. Absent when they are the same.
    pub pixel_aspect_ratio: Option<Ratio>,
    /// The part of the pictures that is shown, if this is not all of them.
    pub clean_aperture: Option<CleanAperture>,
    /// Where the pictures for both eyes are, for a 3D video.
    pub stereo_layout: Option<StereoLayout>,
    /// The colours, if they are known.
    pub colour: Option<Colour>,
    /// Screen on which HDR pictures were made.
    pub mastering_display: Option<MasteringDisplay>,
    /// How bright HDR pictures are.
    pub content_light: Option<ContentLight>,
}

/// Error returned when a track cannot be described.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum FormatError {
    /// An MP4 file cannot have this codec, or this crate does not know how to describe it.
    Unsupported(CodecName),
    /// The [configuration](TrackFormat::config) is missing or not valid, or the other settings.
    InvalidSettings(CodecName),
    /// The first packet, which tells the settings of some codecs, is not valid.
    InvalidPacket(CodecName),
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(codec) => write!(f, "an MP4 file cannot have this codec: {codec}"),
            Self::InvalidSettings(codec) => write!(f, "the settings of a track are not valid: {codec}"),
            Self::InvalidPacket(codec) => write!(f, "the first packet of a track is not valid: {codec}"),
        }
    }
}

impl error::Error for FormatError {}

impl VideoSettings {
    /// Creates the settings of pictures for which nothing else is known.
    #[must_use]
    pub const fn new(size: Dimensions) -> Self {
        Self {
            size,
            pixel_aspect_ratio: None,
            clean_aperture: None,
            stereo_layout: None,
            colour: None,
            mastering_display: None,
            content_light: None,
        }
    }
}

impl TrackFormat {
    /// Creates the format of a video.
    #[must_use]
    pub const fn video(codec: CodecName, config: Option<Vec<u8>>, settings: VideoSettings) -> Self {
        Self {
            codec,
            config,
            settings: MediaSettings::Video(settings),
            entry: None,
        }
    }

    /// Creates the format of a sound.
    #[must_use]
    pub const fn audio(codec: CodecName, config: Option<Vec<u8>>, settings: AudioSettings) -> Self {
        Self {
            codec,
            config,
            settings: MediaSettings::Audio(settings),
            entry: None,
        }
    }

    /// Creates the format of a text: [`CodecName::TimedText`], or [`CodecName::WebVtt`] with the start of a WebVTT file as the
    /// configuration, if there is more in it than its name.
    #[must_use]
    pub const fn text(codec: CodecName, config: Option<Vec<u8>>) -> Self {
        Self {
            codec,
            config,
            settings: MediaSettings::Text,
            entry: None,
        }
    }

    /// Creates the format that a sample entry of another file describes, which is the value of [`SampleEntry::as_bytes`]. This works for any
    /// codec: the file has the entry as it is. Matroska files keep such entries for the codecs that have no name there.
    ///
    /// # Errors
    ///
    /// Fails if this is not the entry of a video or a sound, or if it is encrypted.
    pub fn from_entry(kind: MediaKind, mut entry: Vec<u8>) -> Result<Self, FormatError> {
        const THIS_FILE: [u8; 2] = [0, 1];

        let invalid = |codec| FormatError::InvalidSettings(codec);
        if let Some(reference) = entry.get_mut(14..16) {
            reference.copy_from_slice(&THIS_FILE);
        }
        let entry = SampleEntry::parse(kind, entry, false).ok_or_else(|| invalid(CodecName::Unknown))?;
        let codec = entry.codec();
        let settings = match kind {
            MediaKind::Video => {
                let size = entry.dimensions().filter(|size| size.width > 0 && size.height > 0);
                let mut settings = VideoSettings::new(size.ok_or_else(|| invalid(codec))?);
                settings.pixel_aspect_ratio = entry.pixel_aspect_ratio();
                settings.clean_aperture = entry.clean_aperture();
                settings.stereo_layout = entry.stereo_layout();
                settings.colour = entry.colour();
                settings.mastering_display = entry.mastering_display();
                settings.content_light = entry.content_light();
                MediaSettings::Video(settings)
            }
            MediaKind::Audio => MediaSettings::Audio(entry.audio().ok_or_else(|| invalid(codec))?),
            _ => return Err(FormatError::Unsupported(codec)),
        };
        if entry.is_encrypted() {
            return Err(invalid(codec));
        }
        Ok(Self {
            codec,
            config: entry.decoder_config(),
            settings,
            entry: Some(entry),
        })
    }

    /// Returns what the track has.
    #[must_use]
    pub const fn kind(&self) -> MediaKind {
        match self.settings {
            MediaSettings::Video(_) => MediaKind::Video,
            MediaSettings::Audio(_) => MediaKind::Audio,
            MediaSettings::Text => MediaKind::Text,
        }
    }

    /// Returns whether key frames can have other settings than the first one, which the entry must tell.
    pub(super) fn follows_key_frames(&self) -> bool {
        self.entry.is_none() && matches!(self.codec, CodecName::Vp8 | CodecName::Vp9)
    }

    /// Returns whether [`entry`](Self::entry) reads the packet.
    pub(super) fn needs_packet(&self) -> bool {
        match self.codec {
            _ if self.entry.is_some() => false,
            CodecName::Vp8 | CodecName::Vp9 | CodecName::Ac3 | CodecName::Eac3 | CodecName::TrueHd => true,
            CodecName::Av1 => self.config.is_none(),
            _ => false,
        }
    }

    /// Makes the sample entry. `packet` is the first one, or a key frame.
    pub(super) fn entry(&self, packet: &[u8]) -> Result<SampleEntry, FormatError> {
        if let Some(entry) = &self.entry {
            return Ok(entry.clone());
        }
        let bytes = match &self.settings {
            MediaSettings::Video(settings) => self.video_entry(settings, packet)?,
            MediaSettings::Audio(settings) => self.audio_entry(settings, packet)?,
            MediaSettings::Text => self.text_entry()?,
        };
        SampleEntry::parse(self.kind(), bytes, true).ok_or_else(|| self.invalid())
    }

    /// Returns the version of the list of entries.
    pub(super) fn entries_version(&self) -> u8 {
        match &self.settings {
            MediaSettings::Audio(settings) if self.entry.is_none() => u8::from(has_rate_box(self.codec, settings)),
            _ => 0,
        }
    }

    const fn invalid(&self) -> FormatError {
        FormatError::InvalidSettings(self.codec)
    }

    fn required_config(&self) -> Result<&[u8], FormatError> {
        let config = self.config.as_deref().filter(|config| !config.is_empty());
        config.ok_or_else(|| self.invalid())
    }

    /// Returns the configuration if it starts with a number of version, which is always 1.
    fn versioned_config(&self, min_len: usize) -> Result<&[u8], FormatError> {
        let config = self.required_config()?;
        if config.len() < min_len || config[0] != 1 {
            return Err(self.invalid());
        }
        Ok(config)
    }

    fn video_entry(&self, settings: &VideoSettings, packet: &[u8]) -> Result<Vec<u8>, FormatError> {
        let invalid_packet = FormatError::InvalidPacket(self.codec);
        let mut size = settings.size;
        let mut config = Vec::new();
        let format = match self.codec {
            CodecName::H264 => {
                let record = self.versioned_config(7)?;
                put_box(&mut config, kind::AVCC, |out| out.extend_from_slice(record));
                // Without parameter sets here, they are in the packets.
                if record[5] & 0x1F == 0 {
                    *b"avc3"
                } else {
                    *b"avc1"
                }
            }
            CodecName::Hevc => {
                let record = self.versioned_config(23)?;
                put_box(&mut config, *b"hvcC", |out| out.extend_from_slice(record));
                if has_all_hevc_sets(record) {
                    *b"hvc1"
                } else {
                    *b"hev1"
                }
            }
            CodecName::Vvc => {
                let record = self.required_config()?;
                put_full_box(&mut config, *b"vvcC", 0, 0, |out| out.extend_from_slice(record));
                *b"vvi1"
            }
            CodecName::Av1 => {
                let record = match &self.config {
                    Some(record) => record.clone(),
                    None => {
                        let packet = av1::Packet::parse(packet).ok_or(invalid_packet)?;
                        packet.configuration_record().ok_or(invalid_packet)?
                    }
                };
                av1::units_of_record(&record).ok_or_else(|| self.invalid())?;
                put_box(&mut config, kind::AV1C, |out| out.extend_from_slice(&record));
                *b"av01"
            }
            CodecName::Vp8 | CodecName::Vp9 => {
                let format = match self.codec {
                    CodecName::Vp8 => vpx::VP8_FORMAT,
                    _ => vpx::VP9_FORMAT,
                };
                let description = vpx::describe(format, packet, settings.colour).ok_or(invalid_packet)?;
                config = description.config;
                size = description.size;
                format
            }
            CodecName::Mpeg4Video | CodecName::Mpeg2Video | CodecName::Mpeg1Video | CodecName::MotionJpeg => {
                let object_type = match self.codec {
                    CodecName::Mpeg4Video => 0x20,
                    CodecName::Mpeg2Video => 0x61,
                    CodecName::Mpeg1Video => 0x6A,
                    _ => 0x6C,
                };
                const VIDEO: u8 = 4;
                put_stream_descriptor(
                    &mut config,
                    object_type,
                    VIDEO,
                    self.config.as_deref().unwrap_or_default(),
                );
                *b"mp4v"
            }
            // Its first versions have everything in the packets.
            CodecName::Ffv1 => {
                if let Some(record) = &self.config {
                    put_box(&mut config, *b"glbl", |out| out.extend_from_slice(record));
                }
                *b"FFV1"
            }
            _ => return Err(FormatError::Unsupported(self.codec)),
        };
        if !size.is_valid() {
            return Err(self.invalid());
        }
        put_video_boxes(&mut config, settings);
        let description = Description { format, size, config };
        Ok(encode_entry(&description, size, settings.colour))
    }

    fn audio_entry(&self, settings: &AudioSettings, packet: &[u8]) -> Result<Vec<u8>, FormatError> {
        const AUDIO: u8 = 5;

        let invalid_packet = FormatError::InvalidPacket(self.codec);
        let mut settings = *settings;
        let mut boxes = Vec::new();
        let mut full_box = |kind, content: &[u8]| {
            put_full_box(&mut boxes, kind, 0, 0, |out| out.extend_from_slice(content));
        };
        let format = match self.codec {
            CodecName::Aac => {
                put_stream_descriptor(&mut boxes, 0x40, AUDIO, self.required_config()?);
                *b"mp4a"
            }
            CodecName::Mp3 | CodecName::Mp2 => {
                // The lower rates are an extension of the format.
                let object_type = if settings.sample_rate < 32_000.0 { 0x69 } else { 0x6B };
                put_stream_descriptor(&mut boxes, object_type, AUDIO, &[]);
                *b"mp4a"
            }
            CodecName::Dts => {
                put_stream_descriptor(&mut boxes, 0xA9, AUDIO, &[]);
                *b"mp4a"
            }
            CodecName::Vorbis => {
                put_stream_descriptor(&mut boxes, 0xDD, AUDIO, self.required_config()?);
                *b"mp4a"
            }
            CodecName::Ac3 => {
                let config = dolby::ac3_config(packet).ok_or(invalid_packet)?;
                put_box(&mut boxes, *b"dac3", |out| out.extend_from_slice(&config));
                *b"ac-3"
            }
            CodecName::Eac3 => {
                let config = dolby::eac3_config(packet).ok_or(invalid_packet)?;
                put_box(&mut boxes, *b"dec3", |out| out.extend_from_slice(&config));
                *b"ec-3"
            }
            CodecName::TrueHd => {
                let config = dolby::truehd_config(packet).ok_or(invalid_packet)?;
                put_box(&mut boxes, *b"dmlp", |out| out.extend_from_slice(&config));
                *b"mlpa"
            }
            CodecName::Flac => {
                // The name of the format, then at least the first block, which has 38 bytes.
                let blocks = self
                    .required_config()?
                    .strip_prefix(b"fLaC")
                    .ok_or_else(|| self.invalid())?;
                if blocks.len() < 38 || blocks[0] & 0x7F != 0 {
                    return Err(self.invalid());
                }
                full_box(*b"dfLa", blocks);
                *b"fLaC"
            }
            CodecName::Alac => {
                let config = self.required_config()?;
                if config.len() < 24 {
                    return Err(self.invalid());
                }
                full_box(*b"alac", config);
                *b"alac"
            }
            CodecName::Opus => {
                let head = opus::Head::parse(self.required_config()?).ok_or_else(|| self.invalid())?;
                head.put_box(&mut boxes);
                settings.channels = head.channels.into();
                settings.sample_rate = opus::TIMESCALE.into();
                *b"Opus"
            }
            // Only QuickTime has these, which players also know in other files.
            CodecName::ALaw => *b"alaw",
            CodecName::MuLaw => *b"ulaw",
            CodecName::Pcm(PcmFormat::UNSIGNED_BYTES) => {
                settings.bits_per_sample = 8;
                *b"raw "
            }
            CodecName::Pcm(format) => {
                let is_allowed = match (format.is_float, format.bits) {
                    (true, bits) => matches!(bits, 32 | 64),
                    (false, bits) => format.is_signed && matches!(bits, 16 | 24 | 32),
                };
                if !is_allowed {
                    return Err(FormatError::Unsupported(self.codec));
                }
                settings.bits_per_sample = format.bits;
                let bits = u8::try_from(format.bits).unwrap_or(0);
                full_box(*b"pcmC", &[u8::from(!format.is_big_endian), bits]);
                if let Some(layout) = channel_layout(settings.channels) {
                    full_box(*b"chnl", &layout);
                }
                if format.is_float {
                    *b"fpcm"
                } else {
                    *b"ipcm"
                }
            }
            _ => return Err(FormatError::Unsupported(self.codec)),
        };
        encode_audio_entry(self.codec, format, &settings, &boxes).ok_or_else(|| self.invalid())
    }

    fn text_entry(&self) -> Result<Vec<u8>, FormatError> {
        let mut entry = Vec::new();
        match self.codec {
            CodecName::TimedText => put_entry(&mut entry, *b"tx3g", |out| {
                put_u32(out, 0);
                out.extend_from_slice(&[1, 0xFF]); // In the middle, at the bottom.
                out.extend_from_slice(&[0; 4]); // No background.
                out.extend_from_slice(&[0; 8]); // The whole track.
                super::text::put_style(out, 0, 0, 0);
                put_box(out, kind::FTAB, |out| {
                    const FONT: &[u8] = b"Sans-Serif";
                    put_u16(out, 1);
                    put_u16(out, super::text::FONT_ID);
                    out.extend_from_slice(&[10]);
                    out.extend_from_slice(FONT);
                });
            }),
            CodecName::WebVtt => put_entry(&mut entry, *b"wvtt", |out| {
                let config = self.config.as_deref().unwrap_or_default();
                let config = if config.is_empty() { b"WEBVTT" } else { config };
                put_box(out, *b"vttC", |out| out.extend_from_slice(config));
            }),
            _ => return Err(FormatError::Unsupported(self.codec)),
        }
        Ok(entry)
    }
}

fn put_entry(out: &mut Vec<u8>, format: FourCc, write: impl FnOnce(&mut Vec<u8>)) {
    put_box(out, format, |out| {
        out.extend_from_slice(&[0; 6]);
        put_u16(out, 1); // The data is in the file itself.
        write(out);
    });
}

/// Returns whether all the parameter sets that decoding needs are in the record, and none in the packets.
fn has_all_hevc_sets(record: &[u8]) -> bool {
    const IS_COMPLETE: u8 = 0x80;
    const KINDS: [u8; 3] = [32, 33, 34];

    let mut rest = &record[23..];
    let mut found = 0;
    for _ in 0..record[22] {
        let &[kind, c1, c0, ref sets @ ..] = rest else {
            return false;
        };
        found += usize::from(kind & IS_COMPLETE != 0 && KINDS.contains(&(kind & 0x3F)));
        rest = sets;
        for _ in 0..u16::from_be_bytes([c1, c0]) {
            let &[l1, l0, ref after @ ..] = rest else {
                return false;
            };
            rest = after
                .get(usize::from(u16::from_be_bytes([l1, l0]))..)
                .unwrap_or_default();
        }
    }
    found == KINDS.len()
}

/// Writes an `esds` box.
fn put_stream_descriptor(out: &mut Vec<u8>, object_type: u8, stream_type: u8, config: &[u8]) {
    fn put_descriptor(out: &mut Vec<u8>, tag: u8, content: &[u8]) {
        out.push(tag);
        let len = to_u32(content.len());
        for shift in [21, 14, 7] {
            out.push(0x80 | (len >> shift & 0x7F).to_le_bytes()[0]);
        }
        out.push((len & 0x7F).to_le_bytes()[0]);
        out.extend_from_slice(content);
    }

    // The size of the buffer and the rates are not known.
    let mut decoder = vec![object_type, stream_type << 2 | 1];
    decoder.extend_from_slice(&[0; 11]);
    if !config.is_empty() {
        put_descriptor(&mut decoder, 5, config);
    }
    let mut stream = vec![0; 3];
    put_descriptor(&mut stream, 4, &decoder);
    put_descriptor(&mut stream, 6, &[2]);
    put_full_box(out, *b"esds", 0, 0, |out| put_descriptor(out, 3, &stream));
}

/// Writes what an entry tells about the pictures, besides their colours.
fn put_video_boxes(out: &mut Vec<u8>, settings: &VideoSettings) {
    if let Some((width, height)) = settings.pixel_aspect_ratio.filter(|(width, height)| width != height) {
        put_box(out, *b"pasp", |out| {
            put_u32(out, width);
            put_u32(out, height);
        });
    }
    if let Some(aperture) = &settings.clean_aperture {
        put_box(out, *b"clap", |out| {
            for (value, unit) in [aperture.width, aperture.height] {
                put_u32(out, value);
                put_u32(out, unit);
            }
            for (value, unit) in [aperture.horizontal_offset, aperture.vertical_offset] {
                out.extend_from_slice(&value.to_be_bytes());
                put_u32(out, unit);
            }
        });
    }
    if let Some(layout) = settings.stereo_layout {
        put_full_box(out, *b"st3d", 0, 0, |out| {
            out.push(match layout {
                StereoLayout::TopBottom => 1,
                StereoLayout::SideBySide => 2,
            });
        });
    }
    if let Some(display) = &settings.mastering_display {
        put_box(out, *b"mdcv", |out| {
            let [red, green, blue] = display.primaries;
            for value in [green, blue, red, display.white_point].into_iter().flatten() {
                put_u16(out, value);
            }
            put_u32(out, display.max_luminance);
            put_u32(out, display.min_luminance);
        });
    }
    if let Some(light) = &settings.content_light {
        put_box(out, *b"clli", |out| {
            put_u16(out, light.max_content);
            put_u16(out, light.max_average);
        });
    }
}

/// Returns where the speakers are, in the usual order of sound without compression: that of WAV files.
fn channel_layout(channels: u32) -> Option<Vec<u8>> {
    /// The channels are not objects.
    const IS_CHANNELS: u8 = 1;
    /// The positions follow, rather than the number of a usual layout.
    const EXPLICIT: u8 = 0;

    let positions: &[u8] = match channels {
        1 => &[2],
        2 => &[0, 1],
        6 => &[0, 1, 2, 3, 8, 9],
        8 => &[0, 1, 2, 3, 8, 9, 13, 14],
        _ => return None,
    };
    Some([&[IS_CHANNELS, EXPLICIT], positions].concat())
}

/// Returns whether the rate is in a box, which needs another version of the entry. Codecs with a configuration have it there, and
/// players know this better.
fn has_rate_box(codec: CodecName, settings: &AudioSettings) -> bool {
    matches!(codec, CodecName::Pcm(_)) && settings.sample_rate > f64::from(u16::MAX)
}

fn encode_audio_entry(codec: CodecName, format: FourCc, settings: &AudioSettings, boxes: &[u8]) -> Option<Vec<u8>> {
    const MAX_RATE: f64 = 10_000_000.0;

    let channels = u16::try_from(settings.channels).ok().filter(|channels| *channels > 0)?;
    let rate = settings.sample_rate;
    if !(1.0..=MAX_RATE).contains(&rate) {
        return None;
    }
    // Checked above: it is positive and below 2^24.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let to_integer = |value: f64| value.round() as u32;
    let has_rate_box = has_rate_box(codec, settings);
    let rate_field = match codec {
        // It has all the bits of the field.
        CodecName::TrueHd => to_integer(rate),
        // The largest one that fits, divided by two as often as needed.
        CodecName::Flac | CodecName::Pcm(_) => {
            let mut rate = to_integer(rate);
            while rate > u32::from(u16::MAX) {
                rate /= 2;
            }
            rate << 16
        }
        _ if rate < 65_536.0 => to_integer(rate * 65_536.0),
        _ => 0,
    };
    let bits = match codec {
        CodecName::Flac | CodecName::Alac | CodecName::Pcm(_) if settings.bits_per_sample > 0 => {
            u16::try_from(settings.bits_per_sample).ok()?
        }
        _ => 16,
    };
    let mut entry = Vec::new();
    put_entry(&mut entry, format, |out| {
        put_u16(out, u16::from(has_rate_box));
        out.extend_from_slice(&[0; 6]);
        put_u16(out, channels);
        put_u16(out, bits);
        put_u32(out, 0);
        put_u32(out, rate_field);
        if has_rate_box {
            put_full_box(out, *b"srat", 0, 0, |out| put_u32(out, to_integer(rate)));
        }
        out.extend_from_slice(boxes);
    });
    Some(entry)
}
