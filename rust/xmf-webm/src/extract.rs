//! Saves one track of a WebM or Matroska file in the usual file format of its codec, without decoding it.

use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::{error, fmt, mem};

use crate::edit::InputFile;
use crate::{
    AudioSettings, CodecId, ParseError, Reader, RemuxError, TextCue, TextKind, Track, TrackNumber, TrackSettings,
    ZlibDecoder,
};
use xmf_bitstream::{aac, av1};

const NS_PER_MS: u64 = 1_000_000;

/// Most bytes of the lines of ASS subtitles, which must all be in memory to sort them.
const MAX_TEXTS: usize = 64 * 1024 * 1024;

/// Memory that a line takes, without its text.
const LINE_LEN: usize = 32;

/// Format of a file with a single track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RawFormat {
    /// H.264 with start codes.
    H264,
    /// HEVC with start codes.
    Hevc,
    /// IVF, for VP8, VP9 and AV1.
    Ivf,
    /// MPEG-1 or MPEG-2 video.
    MpegVideo,
    /// AAC in ADTS packets.
    Aac,
    /// MP3.
    Mp3,
    /// MPEG audio of the two first layers.
    Mp2,
    /// AC-3.
    Ac3,
    /// E-AC-3.
    Eac3,
    /// DTS.
    Dts,
    /// TrueHD or MLP.
    TrueHd,
    /// FLAC.
    Flac,
    /// Sound that is not compressed.
    Wav,
    /// Subtitles without styles.
    Srt,
    /// WebVTT.
    WebVtt,
    /// ASS or SSA subtitles.
    Ass,
}

impl RawFormat {
    /// Returns the format for a track, or `None` if there is no usual one, as for Opus, or if the settings of the track are wrong.
    #[must_use]
    pub fn of(track: &Track) -> Option<Self> {
        let is_video = matches!(track.settings, TrackSettings::Video(_));
        let is_text = matches!(track.settings, TrackSettings::Text);
        let id = match &track.codec_id {
            CodecId::Vp8 | CodecId::Vp9 | CodecId::Av1 => return is_video.then_some(Self::Ivf),
            CodecId::Srt => return is_text.then_some(Self::Srt),
            CodecId::WebVtt(TextKind::Metadata) => return None,
            CodecId::WebVtt(_) => return is_text.then_some(Self::WebVtt),
            CodecId::Other(id) => id.as_slice(),
            _ => return None,
        };
        let format = match id {
            b"V_MPEG4/ISO/AVC" => Self::H264,
            b"V_MPEGH/ISO/HEVC" => Self::Hevc,
            b"V_MPEG1" | b"V_MPEG2" => Self::MpegVideo,
            b"A_MPEG/L3" => Self::Mp3,
            b"A_MPEG/L1" | b"A_MPEG/L2" => Self::Mp2,
            b"A_EAC3" => Self::Eac3,
            b"A_TRUEHD" | b"A_MLP" => Self::TrueHd,
            b"A_FLAC" => Self::Flac,
            b"A_PCM/INT/LIT" | b"A_PCM/INT/BIG" | b"A_PCM/FLOAT/IEEE" => Self::Wav,
            b"S_TEXT/ASS" | b"S_TEXT/SSA" => Self::Ass,
            b"A_AAC" => Self::Aac,
            id if id.starts_with(b"A_AC3") => Self::Ac3,
            id if id.starts_with(b"A_DTS") => Self::Dts,
            _ => return None,
        };
        Writer::new(format, track).map(|_| format)
    }

    /// Returns the usual end of the name of such a file, without its dot.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
            Self::Ivf => "ivf",
            Self::MpegVideo => "mpv",
            Self::Aac => "aac",
            Self::Mp3 => "mp3",
            Self::Mp2 => "mp2",
            Self::Ac3 => "ac3",
            Self::Eac3 => "eac3",
            Self::Dts => "dts",
            Self::TrueHd => "thd",
            Self::Flac => "flac",
            Self::Wav => "wav",
            Self::Srt => "srt",
            Self::WebVtt => "vtt",
            Self::Ass => "ass",
        }
    }
}

/// Why a track could not be saved.
#[derive(Debug)]
#[non_exhaustive]
pub enum ExtractError {
    /// A file cannot be opened, or both are the same one.
    Open(io::Error),
    /// The input cannot be read.
    Read(ParseError),
    /// The output cannot be written.
    Write(io::Error),
    /// There is no track with this number, or no [format](RawFormat::of) for it.
    Unsupported,
    /// The format cannot have as much data, or such a packet.
    TooLarge,
}

impl fmt::Display for ExtractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open(error) => write!(f, "cannot open a file: {error}"),
            Self::Read(error) => write!(f, "cannot read the file: {error}"),
            Self::Write(error) => write!(f, "cannot write the track: {error}"),
            Self::Unsupported => f.write_str("no file format can have this track alone"),
            Self::TooLarge => f.write_str("the track is too large for its file format"),
        }
    }
}

impl error::Error for ExtractError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Read(error) => Some(error),
            Self::Open(error) | Self::Write(error) => Some(error),
            Self::Unsupported | Self::TooLarge => None,
        }
    }
}

impl From<io::Error> for ExtractError {
    fn from(error: io::Error) -> Self {
        Self::Write(error)
    }
}

/// Saves all the packets of a track, from a [complete](Reader::new_complete) reader, whose position changes.
///
/// Raw formats have no times, except IVF, SRT, WebVTT and ASS: pauses and delays of the other ones are lost.
///
/// # Errors
///
/// Fails when the track has no [format](RawFormat::of), when it is encrypted or damaged, and when the output fails.
pub fn extract_track<R: Read + Seek, W: Write + Seek>(
    reader: &mut Reader<R>,
    number: TrackNumber,
    mut output: W,
) -> Result<W, ExtractError> {
    let tracks = reader.header().tracks.clone();
    let index = usize::from(number.get())
        .checked_sub(1)
        .ok_or(ExtractError::Unsupported)?;
    let track = tracks.get(index).filter(|track| track.encryption.is_none());
    let track = track.ok_or(ExtractError::Unsupported)?;
    let format = RawFormat::of(track).ok_or(ExtractError::Unsupported)?;
    let mut writer = Writer::new(format, track).ok_or(ExtractError::Unsupported)?;
    let origin = output.stream_position()?;
    writer.start(&mut output)?;
    reader.rewind();
    let mut buffer = Vec::new();
    while let Some(packet) = reader.next_frame().map_err(ExtractError::Read)? {
        let frame = packet.frame;
        if frame.track != number {
            continue;
        }
        buffer.clear();
        writer.packet(
            frame.timestamp_ns,
            packet.duration_ns,
            frame.is_keyframe,
            frame.data,
            &mut buffer,
        )?;
        output.write_all(&buffer)?;
    }
    writer.finish(&mut output, origin)?;
    output.flush()?;
    Ok(output)
}

/// Saves the track at a position in the header of a [complete](Reader::new_complete) reader to a file at `output`, which is created or
/// replaced.
///
/// The output is not touched when there is no such track, and when it has no [format](RawFormat::of) or is encrypted. After another error, it
/// can be incomplete.
///
/// # Errors
///
/// - [`ExtractError::Open`] when a file cannot be opened, or when both paths lead to the same file. On Windows, this includes an input that
///   is open for writing elsewhere.
/// - The cases listed by [`extract_track`] and [`Reader::new_complete`].
pub fn extract_track_to_file(
    input: impl AsRef<Path>,
    index: usize,
    output: impl AsRef<Path>,
    zlib: impl ZlibDecoder + Send + Sync + 'static,
) -> Result<(), ExtractError> {
    let to_error = |error| match error {
        RemuxError::Open(error) => ExtractError::Open(error),
        RemuxError::Parse(error) => ExtractError::Read(error),
        error => ExtractError::Open(io::Error::other(error)),
    };
    let InputFile { file, id } = InputFile::open(input.as_ref()).map_err(to_error)?;
    let mut reader = Reader::new_complete(file).map_err(ExtractError::Read)?;
    reader.set_zlib_decoder(zlib);
    let track = reader.header().tracks.get(index);
    let is_possible = track.is_some_and(|track| track.encryption.is_none() && RawFormat::of(track).is_some());
    let number = reader.header().track_number(index).filter(|_| is_possible);
    let number = number.ok_or(ExtractError::Unsupported)?;
    if let Some(encoding) = reader.track_encoding(number) {
        return Err(ExtractError::Read(ParseError::Encoded {
            track: number,
            encoding,
        }));
    }
    let output = id.create_other(output.as_ref()).map_err(to_error)?;
    extract_track(&mut reader, number, output)?;
    Ok(())
}

/// Writes the packets of a track.
enum Writer {
    /// As they are, after the private data that the format has.
    Raw(Vec<u8>),
    Nal(NalConfig),
    Ivf {
        head: [u8; 32],
        count: u32,
        /// For AV1, what the decoder needs before the first packet.
        units: Option<Vec<u8>>,
    },
    Adts {
        /// The seven bytes, without the size of the packet.
        head: [u8; 7],
    },
    Wav {
        head: [u8; 44],
        len: u64,
        /// Size of the samples whose bytes are in the other order.
        swapped: usize,
        /// Whether the samples of one byte have a sign, unlike in this format.
        is_signed_byte: bool,
    },
    Srt(u64),
    WebVtt(Vec<u8>),
    Ass {
        head: Vec<u8>,
        /// The lines and their positions, which are not in the order of the file.
        lines: Vec<(u64, String)>,
        len: usize,
    },
}

impl Writer {
    fn new(format: RawFormat, track: &Track) -> Option<Self> {
        let private_data = track.codec_private.as_deref().unwrap_or_default();
        Some(match format {
            RawFormat::H264 => Self::Nal(NalConfig::of_h264(private_data)?),
            RawFormat::Hevc => Self::Nal(NalConfig::of_hevc(private_data)?),
            RawFormat::Ivf => {
                let TrackSettings::Video(settings) = &track.settings else {
                    return None;
                };
                let name = match track.codec_id {
                    CodecId::Vp8 => b"VP80",
                    CodecId::Vp9 => b"VP90",
                    _ => b"AV01",
                };
                let mut head = [0; 32];
                head[..4].copy_from_slice(b"DKIF");
                head[6] = 32;
                head[8..12].copy_from_slice(name);
                let side = |size: u32| u16::try_from(size).ok().map(u16::to_le_bytes);
                head[12..14].copy_from_slice(&side(settings.size.width)?);
                head[14..16].copy_from_slice(&side(settings.size.height)?);
                // Times are in milliseconds.
                head[16..20].copy_from_slice(&1_000u32.to_le_bytes());
                head[20..24].copy_from_slice(&1u32.to_le_bytes());
                let units = || av1::units_of_record(private_data).unwrap_or_default().to_vec();
                Self::Ivf {
                    head,
                    count: 0,
                    units: (track.codec_id == CodecId::Av1).then(units),
                }
            }
            RawFormat::Aac => Self::Adts {
                head: adts_head(&aac::Config::parse(private_data)?)?,
            },
            RawFormat::Wav => Self::wav(track)?,
            RawFormat::Flac => Self::Raw(Some(private_data).filter(|data| data.starts_with(b"fLaC"))?.to_vec()),
            RawFormat::MpegVideo => Self::Raw(private_data.to_vec()),
            RawFormat::Srt => Self::Srt(0),
            RawFormat::WebVtt => {
                let has_head = private_data.starts_with(b"WEBVTT");
                let head = if has_head { trim_end(private_data) } else { b"WEBVTT" };
                Self::WebVtt([head, b"\n"].concat())
            }
            RawFormat::Ass => Self::Ass {
                head: trim_end(private_data).to_vec(),
                lines: Vec::new(),
                len: 0,
            },
            _ => Self::Raw(Vec::new()),
        })
    }

    fn wav(track: &Track) -> Option<Self> {
        let (TrackSettings::Audio(settings), CodecId::Other(id)) = (&track.settings, &track.codec_id) else {
            return None;
        };
        let is_float = id == b"A_PCM/FLOAT/IEEE";
        let bits = settings.bit_depth.unwrap_or(16);
        if bits % 8 != 0 || !(8..=64).contains(&bits) || is_float && bits < 32 {
            return None;
        }
        let is_big = id == b"A_PCM/INT/BIG" && bits > 8;
        let bits = u16::try_from(bits).ok()?;
        Some(Self::Wav {
            head: wav_head(settings, bits, is_float)?,
            len: 0,
            swapped: if is_big { usize::from(bits / 8) } else { 1 },
            is_signed_byte: id == b"A_PCM/INT/BIG" && bits == 8,
        })
    }

    fn start(&self, output: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Raw(head) | Self::WebVtt(head) => output.write_all(head),
            // The last one is written when the parameters are not in the stream.
            Self::Nal(_) | Self::Srt(_) | Self::Ass { .. } | Self::Adts { .. } => Ok(()),
            Self::Ivf { head, .. } => output.write_all(head),
            Self::Wav { head, .. } => output.write_all(head),
        }
    }

    fn packet(
        &mut self,
        time_ns: u64,
        duration_ns: Option<u64>,
        is_keyframe: bool,
        data: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<(), ExtractError> {
        let end_ns = time_ns.saturating_add(duration_ns.unwrap_or(0));
        match self {
            Self::Raw(_) => out.extend_from_slice(data),
            Self::Nal(config) => config.put(data, is_keyframe, out),
            Self::Ivf { count, units, .. } => {
                let mut start = Vec::new();
                if let Some(units) = units {
                    // Matroska files have no delimiters, which streams need.
                    if data.first().map_or(true, |first| first >> 3 & 0xF != 2) {
                        start.extend_from_slice(&[0x12, 0]);
                    }
                    let has_sequence = || av1::Packet::parse(data)?.sequence_header();
                    if *count == 0 && has_sequence().is_none() {
                        start.append(units);
                    }
                }
                let len = u32::try_from(start.len() + data.len()).map_err(|_| ExtractError::TooLarge)?;
                out.extend_from_slice(&len.to_le_bytes());
                out.extend_from_slice(&(time_ns / NS_PER_MS).to_le_bytes());
                out.extend_from_slice(&start);
                out.extend_from_slice(data);
                *count = count.saturating_add(1);
            }
            Self::Adts { head } => {
                let len = u16::try_from(data.len() + head.len()).ok().filter(|len| *len < 1 << 13);
                let [high, low] = len.ok_or(ExtractError::TooLarge)?.to_be_bytes();
                let mut head = *head;
                head[3] |= high >> 3;
                head[4] = high << 5 | low >> 3;
                head[5] |= low << 5;
                out.extend_from_slice(&head);
                out.extend_from_slice(data);
            }
            Self::Wav {
                len,
                swapped,
                is_signed_byte,
                ..
            } => {
                out.extend_from_slice(data);
                if *is_signed_byte {
                    out.iter_mut().for_each(|sample| *sample ^= 0x80);
                }
                if *swapped > 1 {
                    out.chunks_exact_mut(*swapped).for_each(<[u8]>::reverse);
                }
                *len += data.len() as u64;
            }
            Self::Srt(count) => {
                *count += 1;
                let text = one_block(&String::from_utf8_lossy(data));
                let (start, end) = (timestamp(time_ns, ','), timestamp(end_ns, ','));
                out.extend_from_slice(format!("{count}\n{start} --> {end}\n{text}\n\n").as_bytes());
            }
            Self::WebVtt(_) => {
                if let Some(cue) = TextCue::parse(data) {
                    let (start, end) = (timestamp(time_ns, '.'), timestamp(end_ns, '.'));
                    let text = one_block(cue.text);
                    let name = one_block(cue.identifier);
                    let name = if name.is_empty() { name } else { format!("{name}\n") };
                    let settings = format!(" {}", cue.settings);
                    let settings = settings.trim_end();
                    out.extend_from_slice(format!("\n{name}{start} --> {end}{settings}\n{text}\n").as_bytes());
                }
            }
            Self::Ass { lines, len, .. } => {
                let text = String::from_utf8_lossy(data);
                // The position, the layer, and the rest of the line without its times.
                let mut fields = text.splitn(3, ',');
                let fields = (fields.next(), fields.next(), fields.next());
                if let (Some(position), Some(layer), Some(rest)) = fields {
                    let (start, end) = (ass_time(time_ns), ass_time(end_ns));
                    let rest = rest.replace(['\r', '\n'], " ");
                    let line = format!("Dialogue: {layer},{start},{end},{rest}\n");
                    *len += line.len() + LINE_LEN;
                    if *len > MAX_TEXTS {
                        return Err(ExtractError::TooLarge);
                    }
                    lines.push((position.trim().parse().unwrap_or(u64::MAX), line));
                }
            }
        }
        Ok(())
    }

    /// Writes what is only known at the end.
    fn finish<W: Write + Seek>(self, output: &mut W, origin: u64) -> Result<(), ExtractError> {
        match self {
            Self::Ivf { count, .. } => {
                output.seek(SeekFrom::Start(origin + 24))?;
                output.write_all(&count.to_le_bytes())?;
            }
            Self::Wav { len, .. } => {
                // Parts of this format start at even positions.
                output.write_all(&[0][..usize::from(len % 2 != 0)])?;
                let size = u32::try_from(len + len % 2 + 36).map_err(|_| ExtractError::TooLarge)?;
                output.seek(SeekFrom::Start(origin + 4))?;
                output.write_all(&size.to_le_bytes())?;
                output.seek(SeekFrom::Start(origin + 40))?;
                let len = u32::try_from(len).map_err(|_| ExtractError::TooLarge)?;
                output.write_all(&len.to_le_bytes())?;
            }
            Self::Ass { head, mut lines, .. } => {
                output.write_all(&head)?;
                output.write_all(b"\n")?;
                if !head.windows(8).any(|text| text == b"[Events]") {
                    output.write_all(
                        b"\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
                    )?;
                }
                lines.sort_by_key(|(position, _)| *position);
                for (_, line) in lines {
                    output.write_all(line.as_bytes())?;
                }
            }
            _ => return Ok(()),
        }
        output.seek(SeekFrom::End(0))?;
        Ok(())
    }
}

/// Most bytes of the parameters that are repeated, in addition to as many as the pictures have. Damaged files could otherwise become huge.
const MAX_REPEATED: usize = 64 * 1024;

/// How the units of H.264 and HEVC are stored.
#[derive(Debug, PartialEq, Eq)]
struct NalConfig {
    /// Bytes of the size before each unit.
    size_len: usize,
    /// The parameters, with start codes.
    parameters: Vec<u8>,
    is_hevc: bool,
    /// Whether a packet was written. The first one always gets the parameters.
    is_started: bool,
    /// How many bytes of parameters can still be repeated.
    repeatable: usize,
}

impl NalConfig {
    /// Reads an `avcC` box.
    fn of_h264(data: &[u8]) -> Option<Self> {
        let &[1, _, _, _, sizes, count, ref rest @ ..] = data else {
            return None;
        };
        let mut rest = rest;
        let mut parameters = Vec::new();
        for _ in 0..count & 0x1F {
            put_unit(&mut parameters, take_sized(&mut rest)?);
        }
        let (count, mut rest) = rest.split_first()?;
        for _ in 0..*count {
            put_unit(&mut parameters, take_sized(&mut rest)?);
        }
        Some(Self {
            size_len: usize::from(sizes & 3) + 1,
            parameters,
            is_hevc: false,
            is_started: false,
            repeatable: MAX_REPEATED,
        })
    }

    /// Reads an `hvcC` box.
    fn of_hevc(data: &[u8]) -> Option<Self> {
        let head = data.get(..23)?;
        let mut rest = &data[23..];
        let mut parameters = Vec::new();
        for _ in 0..head[22] {
            let &[_, high, low, ref units @ ..] = rest else {
                return None;
            };
            rest = units;
            for _ in 0..u16::from_be_bytes([high, low]) {
                put_unit(&mut parameters, take_sized(&mut rest)?);
            }
        }
        Some(Self {
            size_len: usize::from(head[21] & 3) + 1,
            parameters,
            is_hevc: true,
            is_started: false,
            repeatable: MAX_REPEATED,
        })
    }

    /// Whether a unit has parameters, which a key frame needs before its slices.
    fn is_parameter(&self, unit: &[u8]) -> bool {
        let first = unit.first().copied().unwrap_or(0);
        if self.is_hevc {
            (32..=34).contains(&(first >> 1 & 0x3F))
        } else {
            matches!(first & 0x1F, 7 | 8)
        }
    }

    fn put(&mut self, mut data: &[u8], is_keyframe: bool, out: &mut Vec<u8>) {
        self.repeatable = self.repeatable.saturating_add(data.len());
        let mut units = Vec::new();
        // The end of a damaged packet is left out.
        while data.len() >= self.size_len {
            let (size, rest) = data.split_at(self.size_len);
            let size = size.iter().fold(0, |size, byte| size << 8 | u64::from(*byte));
            let size = usize::try_from(size).unwrap_or(usize::MAX).min(rest.len());
            let (unit, rest) = rest.split_at(size);
            if !unit.is_empty() {
                units.push(unit);
            }
            data = rest;
        }
        let has_parameters = units.iter().any(|unit| self.is_parameter(unit));
        // A delimiter must stay first.
        let is_delimiter = |unit: &&[u8]| {
            let first = unit[0];
            if self.is_hevc {
                first >> 1 & 0x3F == 35
            } else {
                first & 0x1F == 9
            }
        };
        let start = usize::from(units.first().is_some_and(is_delimiter));
        for unit in &units[..start] {
            put_unit(out, unit);
        }
        let is_first = !mem::replace(&mut self.is_started, true);
        if (is_keyframe && !has_parameters && self.parameters.len() <= self.repeatable) || is_first {
            out.extend_from_slice(&self.parameters);
            self.repeatable = self.repeatable.saturating_sub(self.parameters.len());
        }
        for unit in &units[start..] {
            put_unit(out, unit);
        }
    }
}

fn put_unit(out: &mut Vec<u8>, unit: &[u8]) {
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(unit);
}

/// Takes a unit after its size on two bytes.
fn take_sized<'a>(data: &mut &'a [u8]) -> Option<&'a [u8]> {
    let &[high, low, ref rest @ ..] = *data else {
        return None;
    };
    let size = usize::from(u16::from_be_bytes([high, low]));
    let unit = rest.get(..size)?;
    *data = &rest[size..];
    Some(unit)
}

fn adts_head(config: &aac::Config) -> Option<[u8; 7]> {
    const RATES: [u32; 13] = [
        96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000, 7_350,
    ];

    // Only four kinds of AAC have a place here, and only packets of 1024 samples.
    let profile = config.object_type.checked_sub(1).filter(|profile| *profile < 4)?;
    let rate = RATES.iter().position(|rate| *rate == config.sample_rate)?;
    let rate = u8::try_from(rate).ok()?;
    let channels = match config.channels? {
        channels @ 1..=6 => channels,
        8 => 7,
        _ => return None,
    };
    let second = profile << 6 | rate << 2 | channels >> 2;
    Some([0xFF, 0xF1, second, channels << 6, 0, 0x1F, 0xFC])
}

fn wav_head(settings: &AudioSettings, bits: u16, is_float: bool) -> Option<[u8; 44]> {
    let channels = u16::try_from(settings.channels).ok()?;
    let tone_len = channels.checked_mul(bits / 8)?;
    // The conversion never fails, and the value was checked.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let rate = settings.sampling_frequency.round() as u32;
    let byte_rate = rate.checked_mul(tone_len.into())?;
    let mut head = [0; 44];
    head[..4].copy_from_slice(b"RIFF");
    head[8..16].copy_from_slice(b"WAVEfmt ");
    head[16] = 16;
    head[20] = if is_float { 3 } else { 1 };
    head[22..24].copy_from_slice(&channels.to_le_bytes());
    head[24..28].copy_from_slice(&rate.to_le_bytes());
    head[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    head[32..34].copy_from_slice(&tone_len.to_le_bytes());
    head[34..36].copy_from_slice(&bits.to_le_bytes());
    head[36..40].copy_from_slice(b"data");
    Some(head)
}

/// Removes the spaces and line breaks at the end.
fn trim_end(text: &[u8]) -> &[u8] {
    let end = text.iter().rposition(|byte| !byte.is_ascii_whitespace());
    &text[..end.map_or(0, |end| end + 1)]
}

/// Removes the empty lines, which would end a subtitle.
fn one_block(text: &str) -> String {
    let lines = text.lines().map(str::trim_end).filter(|line| !line.is_empty());
    lines.collect::<Vec<_>>().join("\n")
}

fn timestamp(time_ns: u64, separator: char) -> String {
    let ms = time_ns / NS_PER_MS;
    let (seconds, ms) = (ms / 1_000, ms % 1_000);
    let (hours, minutes, seconds) = (seconds / 3_600, seconds / 60 % 60, seconds % 60);
    format!("{hours:02}:{minutes:02}:{seconds:02}{separator}{ms:03}")
}

/// Same as [`timestamp`], in hundredths.
fn ass_time(time_ns: u64) -> String {
    let hundredths = time_ns / (10 * NS_PER_MS);
    let (seconds, hundredths) = (hundredths / 100, hundredths % 100);
    let (hours, minutes, seconds) = (seconds / 3_600, seconds / 60 % 60, seconds % 60);
    format!("{hours}:{minutes:02}:{seconds:02}.{hundredths:02}")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)] // A panic is how a test fails.

    use super::*;

    #[test]
    fn units_get_start_codes_and_parameters() {
        let config = [1, 66, 0, 30, 0xFD, 0xE1, 0, 2, 0x67, 9, 1, 0, 1, 0x68];
        let mut config = NalConfig::of_h264(&config).unwrap();
        assert_eq!(config.parameters, [0, 0, 0, 1, 0x67, 9, 0, 0, 0, 1, 0x68]);
        let mut out = Vec::new();
        // A delimiter, a slice, and a unit that is cut.
        config.put(&[0, 1, 9, 0, 2, 0x65, 7, 0, 9, 0x41], true, &mut out);
        let expected = [
            &[0, 0, 0, 1, 9][..],
            &config.parameters,
            &[0, 0, 0, 1, 0x65, 7, 0, 0, 0, 1, 0x41],
        ];
        assert_eq!(out, expected.concat());
        out.clear();
        config.put(&[0, 2, 0x67, 1, 0, 1, 0x65], true, &mut out);
        assert_eq!(out, [0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x65]);
        for len in 0..14 {
            assert_eq!(
                NalConfig::of_h264(&[1, 66, 0, 30, 0xFD, 0xE1, 0, 2, 0x67, 9, 1, 0, 1, 0x68][..len]),
                None
            );
        }
    }

    #[test]
    fn aac_packets_get_a_header() {
        let config = aac::Config::parse(&[0x11, 0x90]).unwrap();
        // Low complexity, 48 kHz, stereo.
        assert_eq!(adts_head(&config), Some([0xFF, 0xF1, 0x4C, 0x80, 0, 0x1F, 0xFC]));
        let mut writer = Writer::Adts {
            head: adts_head(&config).unwrap(),
        };
        let mut out = Vec::new();
        writer.packet(0, None, true, &[5; 1000], &mut out).unwrap();
        assert_eq!(out[..8], [0xFF, 0xF1, 0x4C, 0x80, 0x7D, 0xFF, 0xFC, 5]);
        assert!(writer.packet(0, None, true, &[5; 8185], &mut out).is_err());
    }

    #[test]
    fn times_are_as_the_formats_want() {
        let time_ns = 3_723_045 * NS_PER_MS;
        assert_eq!(timestamp(time_ns, ','), "01:02:03,045");
        assert_eq!(ass_time(time_ns), "1:02:03.04");
        assert_eq!(one_block("a\r\n\r\n b \n"), "a\n b");
    }
}
