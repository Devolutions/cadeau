//! The names of the codecs in both types of files, and what goes with them.

use xmf_bitstream::mpeg_audio;
use xmf_mp4::file::{CodecName, MediaKind, PcmFormat, SampleEntry};

use super::sound::aac_config;

/// Codecs whose private data is the same in both types of files, or that have none.
const SAME_CODECS: [(CodecName, &str); 20] = [
    (CodecName::H264, "V_MPEG4/ISO/AVC"),
    (CodecName::Hevc, "V_MPEGH/ISO/HEVC"),
    (CodecName::Vvc, "V_MPEGI/ISO/VVC"),
    (CodecName::Av1, "V_AV1"),
    (CodecName::Vp8, "V_VP8"),
    (CodecName::Vp9, "V_VP9"),
    (CodecName::Mpeg4Video, "V_MPEG4/ISO/ASP"),
    (CodecName::Mpeg2Video, "V_MPEG2"),
    (CodecName::Mpeg1Video, "V_MPEG1"),
    (CodecName::MotionJpeg, "V_MJPEG"),
    (CodecName::Aac, "A_AAC"),
    (CodecName::Mp3, "A_MPEG/L3"),
    (CodecName::Mp2, "A_MPEG/L2"),
    (CodecName::Ac3, "A_AC3"),
    (CodecName::Eac3, "A_EAC3"),
    (CodecName::Dts, "A_DTS"),
    (CodecName::TrueHd, "A_TRUEHD"),
    (CodecName::Flac, "A_FLAC"),
    (CodecName::Alac, "A_ALAC"),
    (CodecName::Vorbis, "A_VORBIS"),
];

/// Other names of the same codecs in Matroska files.
const OTHER_NAMES: [(&str, CodecName); 7] = [
    // Players find the layer in the packets.
    ("A_MPEG/L1", CodecName::Mp2),
    ("V_MPEG4/ISO/SP", CodecName::Mpeg4Video),
    ("V_MPEG4/ISO/AP", CodecName::Mpeg4Video),
    ("A_AC3/BSID9", CodecName::Ac3),
    ("A_AC3/BSID10", CodecName::Ac3),
    ("A_DTS/EXPRESS", CodecName::Dts),
    ("A_DTS/LOSSLESS", CodecName::Dts),
];

/// What Matroska calls the codecs without a name: their private data is the sample entry of an MP4 file. Other programs know it too.
const QUICKTIME_VIDEO: &str = "V_QUICKTIME";
const QUICKTIME_SOUND: &str = "A_QUICKTIME";

/// The codecs of Windows, whose private data is the structure that WAV files have.
const WINDOWS_SOUND: &str = "A_MS/ACM";

/// Numbers of codecs in this structure.
const WINDOWS_CODECS: [(u16, CodecName); 6] = [
    (6, CodecName::ALaw),
    (7, CodecName::MuLaw),
    (0x50, CodecName::Mp2),
    (0x55, CodecName::Mp3),
    (0x2000, CodecName::Ac3),
    (0x2001, CodecName::Dts),
];

/// Codec of a track, as a Matroska file has it.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct MatroskaCodec {
    pub(super) id: &'static str,
    pub(super) private_data: Option<Vec<u8>>,
    pub(super) change: Change,
}

/// How packets differ in both types of files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Change {
    Nothing,
    /// The pictures of ProRes do not have their size and their name at the start.
    ProRes,
    /// The bytes of the numbers, which have this many, are in the other order.
    Swapped(usize),
    /// Numbers of 8 bits start at 0 instead of -128.
    Unsigned,
}

impl Change {
    /// Returns a packet of an MP4 file as a Matroska file has it.
    pub(super) fn apply(self, packet: &[u8]) -> Vec<u8> {
        match self {
            Self::Nothing => packet.to_vec(),
            Self::ProRes => match packet {
                [_, _, _, _, b'i', b'c', b'p', b'f', picture @ ..] => picture.to_vec(),
                _ => packet.to_vec(),
            },
            Self::Swapped(len) => packet
                .chunks_exact(len)
                .flat_map(|number| number.iter().rev())
                .copied()
                .collect(),
            Self::Unsigned => packet.iter().map(|number| number ^ 0x80).collect(),
        }
    }
}

/// Returns the sample entry that a Matroska file has for a codec without a name.
pub(super) fn quicktime_entry<'a>(id: &[u8], private_data: Option<&'a [u8]>) -> Option<&'a [u8]> {
    let is_quicktime = [QUICKTIME_VIDEO, QUICKTIME_SOUND]
        .iter()
        .any(|name| name.as_bytes() == id);
    private_data.filter(|_| is_quicktime)
}

/// Returns the codec of a track of a Matroska file, and what a decoder must know. Returns `None` if an MP4 file cannot have it.
pub(super) fn from_matroska(
    id: &[u8],
    private_data: Option<&[u8]>,
    [channels, rate, bits]: [u32; 3],
) -> Option<(CodecName, Option<Vec<u8>>)> {
    let id = std::str::from_utf8(id).ok()?;
    let config = private_data.filter(|data| !data.is_empty()).map(<[u8]>::to_vec);
    let same = SAME_CODECS
        .iter()
        .find(|(_, name)| *name == id)
        .map(|(codec, _)| *codec);
    let other = OTHER_NAMES
        .iter()
        .find(|(name, _)| *name == id)
        .map(|(_, codec)| *codec);
    Some(match (same.or(other), id) {
        // These read it from the packets, and the data of the file can be something else.
        (Some(codec @ (CodecName::Vp8 | CodecName::Vp9)), _) => (codec, None),
        (Some(codec), _) => (codec, config),
        (None, "A_OPUS") => (CodecName::Opus, config),
        (None, "A_PCM/INT/LIT") if bits == 8 => (CodecName::Pcm(PcmFormat::UNSIGNED_BYTES), None),
        (None, "A_PCM/INT/LIT") if bits > 8 => (CodecName::Pcm(PcmFormat::new_integer(bits, false)), None),
        (None, "A_PCM/INT/BIG") if bits > 8 => (CodecName::Pcm(PcmFormat::new_integer(bits, true)), None),
        (None, "A_PCM/FLOAT/IEEE") => (CodecName::Pcm(PcmFormat::new_float(bits, false)), None),
        (None, _) if id.starts_with("A_AAC/") => {
            let config = config.or_else(|| aac_config(id, rate, channels));
            (CodecName::Aac, config)
        }
        (None, WINDOWS_SOUND) => {
            let number = u16::from_le_bytes(config?.get(..2)?.try_into().ok()?);
            let (_, codec) = WINDOWS_CODECS.iter().find(|(known, _)| *known == number)?;
            (*codec, None)
        }
        _ => return None,
    })
}

/// Returns the codec of an MP4 track as Matroska files have it. Returns `None` if what a decoder needs is missing.
///
/// `packet` is the first one, which is only needed for MPEG sound.
pub(super) fn to_matroska(entry: &SampleEntry, packet: &[u8]) -> Option<MatroskaCodec> {
    let codec = entry.codec();
    let new = |id, private_data| MatroskaCodec {
        id,
        private_data,
        change: Change::Nothing,
    };
    if let Some((_, name)) = SAME_CODECS.iter().find(|(known, _)| *known == codec) {
        // The one of MP4 files for VP8 and VP9 is not the one of Matroska.
        let config = entry
            .decoder_config()
            .filter(|_| !matches!(codec, CodecName::Vp8 | CodecName::Vp9));
        let is_needed = matches!(
            codec,
            CodecName::H264
                | CodecName::Hevc
                | CodecName::Vvc
                | CodecName::Av1
                | CodecName::Aac
                | CodecName::Flac
                | CodecName::Alac
                | CodecName::Vorbis
        );
        let name = match codec {
            // Many files have the wrong layer.
            CodecName::Mp3 | CodecName::Mp2 => match mpeg_audio::Header::parse(packet).map(|header| header.layer) {
                Some(1) => "A_MPEG/L1",
                Some(2) => "A_MPEG/L2",
                Some(_) => "A_MPEG/L3",
                None => name,
            },
            // These two have the fields of a picture apart.
            CodecName::MotionJpeg if matches!(&entry.format(), b"mjpa" | b"mjpb") => return Some(quicktime(entry)),
            _ => name,
        };
        let is_known = !is_needed || config.as_ref().is_some_and(|config| !config.is_empty());
        return is_known.then(|| new(name, config));
    }
    Some(match codec {
        CodecName::Opus => new("A_OPUS", Some(entry.decoder_config()?)),
        // The data is the type of the codec, which has several ones.
        CodecName::ProRes => MatroskaCodec {
            change: Change::ProRes,
            ..new("V_PRORES", Some(entry.format().to_vec()))
        },
        CodecName::Pcm(format) => {
            let len = usize::try_from(format.bits / 8).ok()?;
            let (name, change) = match (format.is_float, format.is_signed, format.bits) {
                (true, _, 32 | 64) if format.is_big_endian => ("A_PCM/FLOAT/IEEE", Change::Swapped(len)),
                (true, _, 32 | 64) => ("A_PCM/FLOAT/IEEE", Change::Nothing),
                (false, true, 8) => ("A_PCM/INT/LIT", Change::Unsigned),
                (false, false, 8) => ("A_PCM/INT/LIT", Change::Nothing),
                (false, true, 16 | 24 | 32) if format.is_big_endian => ("A_PCM/INT/BIG", Change::Nothing),
                (false, true, 16 | 24 | 32) => ("A_PCM/INT/LIT", Change::Nothing),
                _ => return Some(quicktime(entry)),
            };
            MatroskaCodec {
                change,
                ..new(name, None)
            }
        }
        CodecName::ALaw | CodecName::MuLaw => new(WINDOWS_SOUND, Some(wave_format(entry)?)),
        CodecName::Unknown if &entry.format() == b"FFV1" => new("V_FFV1", entry.decoder_config()),
        _ => quicktime(entry),
    })
}

/// Keeps the whole description of a codec that has no name in Matroska files.
fn quicktime(entry: &SampleEntry) -> MatroskaCodec {
    MatroskaCodec {
        id: match entry.kind() {
            MediaKind::Video => QUICKTIME_VIDEO,
            _ => QUICKTIME_SOUND,
        },
        private_data: Some(entry.as_bytes().to_vec()),
        change: Change::Nothing,
    }
}

/// Makes the `WAVEFORMATEX` of a sound that has a byte for each sample.
fn wave_format(entry: &SampleEntry) -> Option<Vec<u8>> {
    const BITS: u16 = 8;
    const EXTRA_LEN: u16 = 0;

    let codec = entry.codec();
    let (number, _) = WINDOWS_CODECS.iter().find(|(_, known)| *known == codec)?;
    let settings = entry.audio()?;
    let channels = u16::try_from(settings.channels).ok()?;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // It stops at the limits.
    let rate = settings.sample_rate as u32;
    let bytes_per_second = rate.checked_mul(channels.into())?;
    let mut format = Vec::new();
    format.extend(number.to_le_bytes());
    format.extend(channels.to_le_bytes());
    format.extend(rate.to_le_bytes());
    format.extend(bytes_per_second.to_le_bytes());
    for field in [channels, BITS, EXTRA_LEN] {
        format.extend(field.to_le_bytes());
    }
    Some(format)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codecs_have_their_private_data() {
        let read = |id: &str, data: Option<&[u8]>| from_matroska(id.as_bytes(), data, [2, 48_000, 16]);
        assert_eq!(
            read("A_AAC", Some(&[0x11, 0x90])),
            Some((CodecName::Aac, Some(vec![0x11, 0x90])))
        );
        assert_eq!(
            read("A_AAC/MPEG4/LC", None),
            Some((CodecName::Aac, Some(vec![0x11, 0x90])))
        );
        assert_eq!(read("V_VP9", Some(&[1, 1, 0])), Some((CodecName::Vp9, None)));
        assert_eq!(
            read("A_PCM/INT/BIG", None),
            Some((CodecName::Pcm(PcmFormat::new_integer(16, true)), None))
        );
        assert_eq!(
            from_matroska(b"A_PCM/INT/LIT", None, [1, 8000, 8]),
            Some((CodecName::Pcm(PcmFormat::UNSIGNED_BYTES), None))
        );
        assert_eq!(read("A_MS/ACM", Some(&[7, 0, 1, 0])), Some((CodecName::MuLaw, None)));
        assert_eq!(read("A_MS/ACM", Some(&[1, 0, 1, 0])), None);
        assert_eq!(read("A_MS/ACM", Some(&[7])), None);
        assert_eq!(read("V_THEORA", None), None);
        assert_eq!(from_matroska(&[0xFF], None, [0; 3]), None);
    }

    #[test]
    fn packets_change_when_the_files_differ() {
        assert_eq!(Change::Nothing.apply(&[1, 2]), [1, 2]);
        assert_eq!(Change::ProRes.apply(b"\0\0\0\x0Aicpf\x07\x08"), [7, 8]);
        assert_eq!(Change::ProRes.apply(b"\0\0\0\x0Aother"), b"\0\0\0\x0Aother");
        assert_eq!(
            Change::Swapped(4).apply(&[1, 2, 3, 4, 5, 6, 7, 8, 9]),
            [4, 3, 2, 1, 8, 7, 6, 5]
        );
        assert_eq!(Change::Unsigned.apply(&[0x80, 0, 0x7F]), [0, 0x80, 0xFF]);
    }
}
