//! Names of the codecs.

use std::fmt;

use crate::boxes::FourCc;

/// Codec of a track. This crate stores all of them, but only knows some of them by their name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
#[allow(missing_docs)] // They are the usual names.
pub enum CodecName {
    H264,
    Hevc,
    Vvc,
    Av1,
    Vp8,
    Vp9,
    Mpeg1Video,
    Mpeg2Video,
    /// MPEG-4 part 2, also named DivX and Xvid.
    Mpeg4Video,
    H263,
    MotionJpeg,
    ProRes,
    DnxHd,
    /// The codec without loss of FFmpeg.
    Ffv1,
    /// Pictures without compression, or in a simple format of QuickTime.
    RawVideo,
    Aac,
    Mp3,
    /// MPEG audio, layer 1 or 2.
    Mp2,
    Ac3,
    Eac3,
    Ac4,
    Dts,
    TrueHd,
    Flac,
    Alac,
    Opus,
    Vorbis,
    AmrNarrow,
    AmrWide,
    /// Sound without compression.
    Pcm(PcmFormat),
    MuLaw,
    ALaw,
    /// Timed text of 3GPP (`tx3g`).
    TimedText,
    /// Text of QuickTime.
    QuickTimeText,
    WebVtt,
    /// TTML, also with pictures.
    Ttml,
    Cea608,
    Cea708,
    /// Subtitles of DVD, which are pictures.
    DvdSubtitles,
    TimeCode,
    /// Any other codec. [`SampleEntry::format`](super::SampleEntry::format) has its type.
    Unknown,
}

/// Format of the samples of a sound without compression.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct PcmFormat {
    /// Bits of each sample.
    pub bits: u32,
    /// Whether they are floating point numbers, and not integers.
    pub is_float: bool,
    /// Whether they are signed. It is always so for floating point numbers.
    pub is_signed: bool,
    /// Whether the highest byte is the first one.
    pub is_big_endian: bool,
}

impl PcmFormat {
    /// The format of unsigned numbers of 8 bits, as in WAV files. MP4 files only have them in the way of QuickTime.
    pub const UNSIGNED_BYTES: Self = Self {
        bits: 8,
        is_float: false,
        is_signed: false,
        is_big_endian: true,
    };

    /// Returns the format of signed integers.
    #[must_use]
    pub const fn new_integer(bits: u32, is_big_endian: bool) -> Self {
        Self {
            bits,
            is_float: false,
            is_signed: true,
            is_big_endian,
        }
    }

    /// Returns the format of floating point numbers.
    #[must_use]
    pub const fn new_float(bits: u32, is_big_endian: bool) -> Self {
        Self {
            bits,
            is_float: true,
            is_signed: true,
            is_big_endian,
        }
    }

    /// Returns the format for a type of QuickTime.
    pub(super) fn from_quicktime(format: FourCc, bits: u32, is_little_endian: bool) -> Option<Self> {
        let bits_or = |default| {
            if matches!(bits, 8 | 16 | 24 | 32) {
                bits
            } else {
                default
            }
        };
        let (bits, is_float, is_signed, is_big_endian) = match &format {
            b"sowt" => (bits_or(16), false, true, false),
            b"twos" => (bits_or(16), false, true, true),
            b"in24" => (24, false, true, !is_little_endian),
            b"in32" => (32, false, true, !is_little_endian),
            b"fl32" => (32, true, true, !is_little_endian),
            b"fl64" => (64, true, true, !is_little_endian),
            b"raw " | b"NONE" => {
                let bits = bits_or(8);
                (bits, false, bits != 8, true)
            }
            _ => return None,
        };
        Some(Self {
            bits,
            is_float,
            is_signed,
            is_big_endian,
        })
    }
}

impl CodecName {
    /// `object_type` comes from an `esds` box.
    pub(super) fn new(format: FourCc, object_type: Option<u8>) -> Self {
        match &format {
            b"avc1" | b"avc2" | b"avc3" | b"avc4" => Self::H264,
            b"hvc1" | b"hev1" | b"dvh1" | b"dvhe" => Self::Hevc,
            b"vvc1" | b"vvi1" => Self::Vvc,
            b"av01" | b"dav1" => Self::Av1,
            b"vp08" => Self::Vp8,
            b"vp09" => Self::Vp9,
            b"mp4v" | b"mp4a" => object_type.map_or(Self::Unknown, Self::from_object_type),
            b"DIVX" | b"XVID" | b"FMP4" => Self::Mpeg4Video,
            b"s263" | b"h263" | b"H263" => Self::H263,
            b"jpeg" | b"mjpa" | b"mjpb" | b"mjpg" => Self::MotionJpeg,
            b"apch" | b"apcn" | b"apcs" | b"apco" | b"ap4h" | b"ap4x" => Self::ProRes,
            b"AVdn" | b"AVdh" => Self::DnxHd,
            b"FFV1" => Self::Ffv1,
            b"m2v1" | b"mpg2" | b"xdvb" | b"xdvc" | b"xdvd" | b"xdve" | b"xdvf" | b"hdv2" | b"hdv3" => Self::Mpeg2Video,
            b"mpg1" | b"m1v1" => Self::Mpeg1Video,
            b"2vuy" | b"yuv2" | b"yuvs" | b"v210" | b"v308" | b"v410" | b"rle " => Self::RawVideo,
            b".mp3" | b"ms\0U" => Self::Mp3,
            b".mp1" | b".mp2" => Self::Mp2,
            b"ac-3" | b"sac3" => Self::Ac3,
            b"ec-3" => Self::Eac3,
            b"ac-4" => Self::Ac4,
            b"dtsc" | b"dtse" | b"dtsh" | b"dtsl" | b"dtsx" => Self::Dts,
            b"mlpa" => Self::TrueHd,
            b"fLaC" => Self::Flac,
            b"alac" => Self::Alac,
            b"Opus" => Self::Opus,
            b"samr" => Self::AmrNarrow,
            b"sawb" => Self::AmrWide,
            b"ulaw" => Self::MuLaw,
            b"alaw" => Self::ALaw,
            b"tx3g" => Self::TimedText,
            b"text" => Self::QuickTimeText,
            b"wvtt" => Self::WebVtt,
            b"stpp" => Self::Ttml,
            b"c608" => Self::Cea608,
            b"c708" => Self::Cea708,
            b"mp4s" => Self::DvdSubtitles,
            b"tmcd" => Self::TimeCode,
            _ => Self::Unknown,
        }
    }

    /// Returns the codec that has a number in an `esds` box.
    fn from_object_type(number: u8) -> Self {
        match number {
            0x20 => Self::Mpeg4Video,
            0x21 => Self::H264,
            0x23 => Self::Hevc,
            0x40 | 0x66..=0x68 => Self::Aac,
            0x60..=0x65 => Self::Mpeg2Video,
            0x69 | 0x6B => Self::Mp3,
            0x6A => Self::Mpeg1Video,
            0x6C => Self::MotionJpeg,
            0xA5 => Self::Ac3,
            0xA6 => Self::Eac3,
            0xA9..=0xAC => Self::Dts,
            0xAD => Self::Opus,
            0xB1 => Self::Vp9,
            0xDD => Self::Vorbis,
            0xE0 => Self::DvdSubtitles,
            _ => Self::Unknown,
        }
    }
}

impl fmt::Display for CodecName {
    /// Writes a short name in lower case, which FFmpeg also has for most of them.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
            Self::Vvc => "vvc",
            Self::Av1 => "av1",
            Self::Vp8 => "vp8",
            Self::Vp9 => "vp9",
            Self::Mpeg1Video => "mpeg1video",
            Self::Mpeg2Video => "mpeg2video",
            Self::Mpeg4Video => "mpeg4",
            Self::H263 => "h263",
            Self::MotionJpeg => "mjpeg",
            Self::ProRes => "prores",
            Self::DnxHd => "dnxhd",
            Self::Ffv1 => "ffv1",
            Self::RawVideo => "rawvideo",
            Self::Aac => "aac",
            Self::Mp3 => "mp3",
            Self::Mp2 => "mp2",
            Self::Ac3 => "ac3",
            Self::Eac3 => "eac3",
            Self::Ac4 => "ac4",
            Self::Dts => "dts",
            Self::TrueHd => "truehd",
            Self::Flac => "flac",
            Self::Alac => "alac",
            Self::Opus => "opus",
            Self::Vorbis => "vorbis",
            Self::AmrNarrow => "amr_nb",
            Self::AmrWide => "amr_wb",
            Self::Pcm(format) => return write!(f, "{format}"),
            Self::MuLaw => "pcm_mulaw",
            Self::ALaw => "pcm_alaw",
            Self::TimedText => "mov_text",
            Self::QuickTimeText => "text",
            Self::WebVtt => "webvtt",
            Self::Ttml => "ttml",
            Self::Cea608 => "eia_608",
            Self::Cea708 => "eia_708",
            Self::DvdSubtitles => "dvd_subtitle",
            Self::TimeCode => "timecode",
            Self::Unknown => "unknown",
        };
        f.write_str(name)
    }
}

impl fmt::Display for PcmFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match (self.is_float, self.is_signed) {
            (true, _) => 'f',
            (false, true) => 's',
            (false, false) => 'u',
        };
        write!(f, "pcm_{kind}{}", self.bits)?;
        match (self.bits, self.is_big_endian) {
            (8, _) => Ok(()),
            (_, true) => write!(f, "be"),
            (_, false) => write!(f, "le"),
        }
    }
}
