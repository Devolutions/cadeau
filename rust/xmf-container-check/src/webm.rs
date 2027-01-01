//! Reads and copies WebM and Matroska files with `xmf-webm`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufReader, BufWriter, Write};
use std::path::Path;

use xmf_webm::{
    Chapter as FileChapter, CodecId, Frame, Muxer, Packet as FilePacket, Reader, RemuxOptions, SegmentHeader,
    SimpleTag, Tag, TagTarget, TextCue, TextKind, Track, TrackSettings,
};

use crate::movie::{screen_text, Attachment, Chapter, Data, Kind, Movie, Packet, Tags, SCREEN};
use crate::{protect, Failure};

type Input = Reader<BufReader<File>>;

/// Opens a file, with its key if it is encrypted.
pub(crate) fn open(path: &Path) -> Result<Input, Failure> {
    let mut reader = open_locked(path)?;
    if let Some(id) = protect::key_id(reader.header()) {
        reader.add_cipher(&id, protect::cipher(&id).ok_or("unknown key")?);
    }
    Ok(reader)
}

/// Opens a file, without its key.
pub(crate) fn open_locked(path: &Path) -> Result<Input, Failure> {
    Ok(Reader::new_complete(BufReader::new(File::open(path)?))?)
}

pub(crate) fn create(path: &Path) -> Result<BufWriter<File>, Failure> {
    let mut options = File::options();
    let file = options.read(true).write(true).create(true).truncate(true).open(path)?;
    Ok(BufWriter::new(file))
}

/// Codec IDs of Matroska, with the names of FFmpeg.
const CODECS: [(&str, &str); 42] = [
    ("V_VP8", "vp8"),
    ("V_VP9", "vp9"),
    ("V_AV1", "av1"),
    ("V_MPEG4/ISO/AVC", "h264"),
    ("V_MPEGH/ISO/HEVC", "hevc"),
    ("V_MPEGI/ISO/VVC", "vvc"),
    ("V_MPEG1", "mpeg1video"),
    ("V_MPEG2", "mpeg2video"),
    ("V_MPEG4/ISO/SP", "mpeg4"),
    ("V_MPEG4/ISO/ASP", "mpeg4"),
    ("V_MPEG4/ISO/AP", "mpeg4"),
    ("V_MPEG4/MS/V3", "msmpeg4v3"),
    ("V_FFV1", "ffv1"),
    ("V_PRORES", "prores"),
    ("V_MJPEG", "mjpeg"),
    ("V_THEORA", "theora"),
    ("V_UNCOMPRESSED", "rawvideo"),
    ("V_DIRAC", "dirac"),
    ("A_OPUS", "opus"),
    ("A_VORBIS", "vorbis"),
    ("A_AAC", "aac"),
    ("A_MPEG/L3", "mp3"),
    ("A_MPEG/L2", "mp2"),
    ("A_AC3", "ac3"),
    ("A_EAC3", "eac3"),
    ("A_DTS", "dts"),
    ("A_TRUEHD", "truehd"),
    ("A_MLP", "mlp"),
    ("A_FLAC", "flac"),
    ("A_ALAC", "alac"),
    ("A_WAVPACK4", "wavpack"),
    ("A_TTA1", "tta"),
    ("S_TEXT/UTF8", "subrip"),
    ("S_TEXT/ASS", "ass"),
    ("S_TEXT/SSA", "ass"),
    ("S_TEXT/WEBVTT", "webvtt"),
    ("D_WEBVTT/SUBTITLES", "webvtt"),
    ("D_WEBVTT/CAPTIONS", "webvtt"),
    ("D_WEBVTT/DESCRIPTIONS", "webvtt"),
    ("D_WEBVTT/METADATA", "webvtt"),
    ("S_VOBSUB", "dvd_subtitle"),
    ("S_DVBSUB", "dvb_subtitle"),
];

/// Returns the name of FFmpeg for a codec. After `?`, it is not known exactly.
fn codec_name(track: &Track) -> String {
    let id = String::from_utf8_lossy(track.codec_id.as_bytes());
    if let Some((_, name)) = CODECS.iter().find(|(other, _)| *other == id) {
        return (*name).to_owned();
    }
    let depth = match &track.settings {
        TrackSettings::Audio(audio) => audio.bit_depth.unwrap_or(0),
        _ => 0,
    };
    match &*id {
        "A_PCM/INT/LIT" if depth == 8 => "pcm_u8".to_owned(),
        "A_PCM/INT/LIT" => format!("pcm_s{depth}le"),
        "A_PCM/INT/BIG" => format!("pcm_s{depth}be"),
        "A_PCM/FLOAT/IEEE" => format!("pcm_f{depth}le"),
        id if id.starts_with("A_AAC") => "aac".to_owned(),
        id => format!("?{id}"),
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn add_tags(tags: &mut Tags, simple_tags: &[SimpleTag]) {
    for tag in simple_tags {
        let name = text(&tag.name).to_uppercase();
        tags.insert(name.clone(), text(&tag.value));
        for inner in &tag.simple_tags {
            tags.insert(
                format!("{name}/{}", text(&inner.name).to_uppercase()),
                text(&inner.value),
            );
        }
    }
}

const PRIMARIES: [(u64, &str); 6] = [
    (1, "bt709"),
    (5, "bt470bg"),
    (6, "smpte170m"),
    (9, "bt2020"),
    (11, "smpte431"),
    (12, "smpte432"),
];
const TRANSFERS: [(u64, &str); 6] = [
    (1, "bt709"),
    (6, "smpte170m"),
    (13, "iec61966-2-1"),
    (14, "bt2020-10"),
    (16, "smpte2084"),
    (18, "arib-std-b67"),
];
const MATRICES: [(u64, &str); 6] = [
    (0, "gbr"),
    (1, "bt709"),
    (5, "bt470bg"),
    (6, "smpte170m"),
    (9, "bt2020nc"),
    (10, "bt2020c"),
];
const RANGES: [(u64, &str); 2] = [(1, "tv"), (2, "pc")];

/// Writes a date, from its seconds since 1970.
pub(crate) fn unix_date_text(seconds: i64) -> String {
    const SECONDS_TO_2001: i64 = 978_307_200;
    date_text((seconds - SECONDS_TO_2001) * 1_000_000_000)
}

/// Writes a date, from its nanoseconds since 2001, as FFmpeg does.
fn date_text(date_ns: i64) -> String {
    let microseconds = date_ns.div_euclid(1000);
    let seconds = microseconds.div_euclid(1_000_000);
    let (mut days, time) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    let is_leap = |year: i64| (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let mut year = 2001;
    while days >= 365 + i64::from(is_leap(year)) {
        days -= 365 + i64::from(is_leap(year));
        year += 1;
    }
    let mut month = 1;
    for len in [31, 28 + i64::from(is_leap(year)), 31, 30, 31, 30, 31, 31, 30, 31, 30] {
        if days < len {
            break;
        }
        days -= len;
        month += 1;
    }
    let (hour, minute, second) = (time / 3600, time / 60 % 60, time % 60);
    let fraction = microseconds.rem_euclid(1_000_000);
    format!(
        "{year}-{month:02}-{:02}T{hour:02}:{minute:02}:{second:02}.{fraction:06}Z",
        days + 1
    )
}

/// Names the range, the matrix, the transfer function and the primaries as FFmpeg does.
pub(crate) fn color_names(codes: [Option<u64>; 4]) -> [(&'static str, Option<String>); 4] {
    [
        ("color_range", name_of(codes[0], &RANGES)),
        ("color_space", name_of(codes[1], &MATRICES)),
        ("color_transfer", name_of(codes[2], &TRANSFERS)),
        ("color_primaries", name_of(codes[3], &PRIMARIES)),
    ]
}

fn name_of(value: Option<u64>, names: &[(u64, &str)]) -> Option<String> {
    let value = value?;
    let known = names.iter().find(|(code, _)| *code == value);
    Some(known.map_or_else(|| value.to_string(), |(_, name)| (*name).to_owned()))
}

/// Returns `width:height` without common factors.
fn ratio(width: u64, height: u64) -> String {
    let (mut a, mut b) = (width, height);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    let divisor = a.max(1);
    format!("{}:{}", width / divisor, height / divisor)
}

fn track(track: &Track) -> crate::movie::Track {
    let mut properties = BTreeMap::new();
    let mut set = |name: &str, value: Option<String>| {
        if let Some(value) = value {
            properties.insert(name.to_owned(), value);
        }
    };
    // Matroska says that this is English, but FFmpeg only gives what is there.
    set(
        "language",
        // English is the default.
        Some(track.language.as_deref().map_or_else(|| "eng".to_owned(), text)).filter(|language| language != "und"),
    );
    set("title", track.name.as_deref().map(text));
    let kind = match &track.settings {
        TrackSettings::Video(video) => {
            let (width, height) = (video.size.width, video.size.height);
            set("width", Some(width.to_string()));
            set("height", Some(height.to_string()));
            let shown = video.display_size.unwrap_or(video.size);
            let shape = (
                u64::from(shown.width) * u64::from(height),
                u64::from(shown.height) * u64::from(width),
            );
            set("sample_aspect_ratio", Some(ratio(shape.0, shape.1)));
            if let Some(colour) = &video.colour {
                let codes = [
                    colour.range,
                    colour.matrix_coefficients,
                    colour.transfer_characteristics,
                    colour.primaries,
                ];
                for (name, value) in color_names(codes) {
                    set(name, value);
                }
                set("max_content", colour.max_cll.map(|value| value.to_string()));
                set("max_average", colour.max_fall.map(|value| value.to_string()));
                let mastering = colour.mastering_metadata.as_ref();
                if let Some(mastering) = mastering {
                    let colors = [mastering.red, mastering.green, mastering.blue, mastering.white_point];
                    let positions = colors
                        .iter()
                        .flat_map(|color| [color.map(|color| color.x), color.map(|color| color.y)]);
                    let all = positions.chain([mastering.luminance_max, mastering.luminance_min]);
                    for (name, value) in SCREEN.into_iter().zip(all) {
                        set(name, value.map(|value| screen_text(value.into())));
                    }
                }
            }
            if let Some(projection) = &video.projection {
                if projection.kind == 0 && projection.pose_roll != 0.0 {
                    set("rotation", Some(format!("{}", projection.pose_roll)));
                }
            }
            Kind::Video
        }
        TrackSettings::Audio(audio) => {
            let rate = audio.output_sampling_frequency.unwrap_or(audio.sampling_frequency);
            set("sample_rate", Some(format!("{rate}")));
            set("channels", Some(audio.channels.to_string()));
            Kind::Audio
        }
        _ => Kind::Text,
    };
    let mut tags = Tags::new();
    if let TrackSettings::Video(video) = &track.settings {
        if video.has_alpha {
            tags.insert("ALPHA_MODE".to_owned(), "1".to_owned());
        }
    }
    let is_metadata = matches!(track.codec_id, CodecId::WebVtt(TextKind::Metadata));
    let purpose = &track.purpose;
    let is_set = |flag: Option<bool>| flag == Some(true);
    let flags = [
        ("default", track.is_default),
        ("forced", track.is_forced),
        ("hearing_impaired", is_set(purpose.hearing_impaired)),
        ("visual_impaired", is_set(purpose.visual_impaired)),
        ("descriptions", is_set(purpose.text_descriptions)),
        ("original", is_set(purpose.original)),
        ("comment", is_set(purpose.commentary)),
        ("metadata", is_metadata),
    ];
    crate::movie::Track {
        kind: Some(kind),
        codec: codec_name(track),
        properties,
        flags: flags
            .iter()
            .filter(|(_, is_set)| *is_set)
            .map(|(name, _)| (*name).to_owned())
            .collect::<BTreeSet<_>>(),
        private: track.codec_private.as_deref().map(Data::new),
        tags,
        packets: Vec::new(),
    }
}

/// Reads a file.
///
/// # Errors
///
/// Fails when the file cannot be opened, or when a frame cannot be read.
pub fn read(path: &Path) -> Result<Movie, Failure> {
    let mut reader = open(path)?;
    let header = reader.header().clone();
    let mut movie = Movie {
        duration_ns: reader.duration_ns().and_then(|duration| duration.try_into().ok()),
        tracks: header.tracks.iter().map(track).collect(),
        ..Movie::default()
    };
    if let Some(title) = &header.title {
        movie.tags.insert("TITLE".to_owned(), text(title));
    }
    if let Some(date) = header.date_utc_ns {
        movie.tags.insert("CREATION_TIME".to_owned(), date_text(date));
    }
    for chapter in &header.chapters {
        let title = chapter.titles.first();
        movie.chapters.push(Chapter {
            start_ns: chapter.start_ns.try_into()?,
            end_ns: chapter.end_ns.map(TryInto::try_into).transpose()?,
            tags: title
                .map(|title| ("TITLE".to_owned(), text(&title.text)))
                .into_iter()
                .collect(),
        });
    }
    for tag in &header.tags {
        if tag.targets.is_empty() {
            add_tags(&mut movie.tags, &tag.simple_tags);
        }
        for target in &tag.targets {
            let tags = match target {
                TagTarget::Track(number) => {
                    let index = usize::from(number.get()) - 1;
                    movie.tracks.get_mut(index).map(|track| &mut track.tags)
                }
                TagTarget::Chapter(uid) => {
                    let index = header.chapters.iter().position(|chapter| chapter.uid == Some(*uid));
                    index.map(|index| &mut movie.chapters[index].tags)
                }
                _ => None,
            };
            if let Some(tags) = tags {
                add_tags(tags, &tag.simple_tags);
            }
        }
    }
    for index in 0..reader.attachments().len() {
        let attachment = reader.attachments()[index].clone();
        let mut content = vec![0; attachment.size.try_into()?];
        let len = reader.read_attachment(index, 0, &mut content)?;
        movie.attachments.push(Attachment {
            name: text(&attachment.name),
            media_type: text(&attachment.media_type),
            data: Data::new(&content[..len]),
        });
    }
    while let Some(packet) = reader.next_frame()? {
        let index = usize::from(packet.frame.track.get()) - 1;
        let track = &header.tracks[index];
        let mut data = packet.frame.data;
        let delay_ms = i64::try_from((track.codec_delay_ns + 500_000) / 1_000_000)?;
        if matches!(track.codec_id, CodecId::WebVtt(_)) {
            if let Some(cue) = TextCue::parse(data) {
                data = cue.text.as_bytes();
            }
        }
        movie.tracks[index].packets.push(Packet {
            // FFmpeg removes the delay of the codec, which it rounds.
            time_ns: i64::try_from(packet.frame.timestamp_ns)? - delay_ms * 1_000_000,
            duration_ns: packet.duration_ns.map(TryInto::try_into).transpose()?,
            is_key: packet.frame.is_keyframe,
            discard_ns: packet.frame.discard_padding_ns.unwrap_or(0),
            data: Data::new(data),
            has_addition: !packet.additions.is_empty(),
        });
    }
    Ok(movie)
}

/// Copies the frames one by one from the reader to the writer.
///
/// # Errors
///
/// Fails when the reader or the writer does.
pub fn copy(input: &Path, output: &Path) -> Result<(), Failure> {
    copy_with(input, |header| Ok(Muxer::new_seekable(create(output)?, header)?))
}

/// Does the same with the writer for live streams.
///
/// # Errors
///
/// Fails when the reader or the writer does.
pub fn copy_live(input: &Path, output: &Path) -> Result<(), Failure> {
    copy_with(input, |header| Ok(Muxer::new_live(create(output)?, header)?))
}

fn copy_with<W: Write>(
    input: &Path,
    create: impl FnOnce(SegmentHeader) -> Result<Muxer<W>, Failure>,
) -> Result<(), Failure> {
    let mut reader = open(input)?;
    let mut header = reader.header().clone();
    header.has_sorted_blocks = true;
    let mut latest = vec![0; header.tracks.len()];
    let key_id = protect::key_id(&header);
    let last = header.tracks.len().checked_sub(1);
    let signatures = last.filter(|last| header.tracks[*last].is_signatures());
    if let Some(signatures) = signatures.and_then(|index| header.track_number(index)) {
        // The writer makes new ones.
        reader.set_track_enabled(signatures, false);
    }
    // Signed files cannot have attached ones.
    let has_attachments = header.is_matroska && signatures.is_none();
    let mut muxer = create(header)?;
    if let Some(id) = key_id {
        muxer.set_cipher(protect::cipher(&id).ok_or("unknown key")?, 1)?;
    }
    if signatures.is_some() {
        muxer.set_signer(protect::signer()?)?;
    }
    if has_attachments {
        let attachments = reader.attachments().to_vec();
        muxer.write_attachments(&attachments, |index, offset, buffer| {
            reader.read_attachment(index, offset, buffer)
        })?;
    }
    if let Some(duration) = reader.duration_ns() {
        muxer.set_end(duration);
    }
    // The writer wants the tracks together in the order of their times. Pictures that come after later ones keep their place.
    let mut packets = Vec::new();
    while let Some(packet) = reader.next_frame()? {
        let latest = &mut latest[usize::from(packet.frame.track.get()) - 1];
        *latest = packet.frame.timestamp_ns.max(*latest);
        let data = packet.frame.data.to_vec();
        packets.push((
            *latest,
            Frame {
                data: &[],
                ..packet.frame
            },
            data,
            packet.duration_ns,
            packet.additions.to_vec(),
        ));
    }
    packets.sort_by_key(|(time, ..)| *time);
    for (_, frame, data, duration_ns, additions) in &packets {
        let mut packet = FilePacket::new(Frame { data, ..*frame });
        packet.duration_ns = *duration_ns;
        packet.additions = additions;
        muxer.write_packet(packet)?;
    }
    muxer.finalize()?;
    Ok(())
}

/// Copies a file with two chapters, and a tag about the first one.
///
/// # Errors
///
/// Fails when the reader or the writer does.
pub fn copy_with_chapters(input: &Path, output: &Path) -> Result<(), Failure> {
    copy_with(input, |header| {
        let mut muxer = Muxer::new_seekable(create(output)?, header)?;
        let mut chapter = FileChapter::new(0, "Start");
        chapter.uid = Some(1234);
        muxer.add_chapter(chapter)?;
        muxer.add_chapter(FileChapter::new(1_500_000_000, "Été 漢"))?;
        let mut tag = Tag::new("COMMENT", "about a chapter");
        tag.targets.push(TagTarget::Chapter(1234));
        muxer.add_tag(tag)?;
        Ok(muxer)
    })
}

/// Copies all the file with the function that repairs recordings.
///
/// # Errors
///
/// Fails when the function does.
pub fn remux(input: &Path, output: &Path) -> Result<(), Failure> {
    let mut options = RemuxOptions::default();
    options.keep_matroska = true;
    Ok(xmf_webm::remux_file_with(input, output, options)?)
}

/// Copies what is between two times.
///
/// # Errors
///
/// Fails when the function does.
pub fn cut(input: &Path, output: &Path, start_ns: u64, end_ns: u64) -> Result<(), Failure> {
    xmf_webm::cut(&mut open_locked(input)?, start_ns, Some(end_ns), create(output)?)?;
    Ok(())
}

/// Writes the file twice, one after the other.
///
/// # Errors
///
/// Fails when the function does.
pub fn join(input: &Path, output: &Path) -> Result<(), Failure> {
    xmf_webm::join(&mut [open_locked(input)?, open_locked(input)?], create(output)?)?;
    Ok(())
}
