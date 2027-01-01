//! Reads and copies MP4 files with `xmf-mp4`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufReader, BufWriter, Write};
use std::path::Path;

use xmf_mp4::file::{CodecName, CoverFormat, CutStart, MediaKind, Reader, SampleEntry};
use xmf_mp4::{MovieHeader, Muxer, Recording, VideoTrack};

use crate::movie::{screen_text, Attachment, Chapter, Data, Kind, Movie, Packet, Tags, Track, SCREEN};
use crate::webm::{color_names, unix_date_text};
use crate::Failure;

/// Returns the name of a codec as `ffprobe` writes it.
fn codec_name(track: &xmf_mp4::file::Track) -> String {
    let Some(entry) = track.entries.first() else {
        return "?no entry".to_owned();
    };
    let name = match entry.codec() {
        CodecName::H264 => "h264",
        CodecName::Hevc => "hevc",
        CodecName::Vvc => "vvc",
        CodecName::Av1 => "av1",
        CodecName::Vp8 => "vp8",
        CodecName::Vp9 => "vp9",
        CodecName::Mpeg1Video => "mpeg1video",
        CodecName::Mpeg2Video => "mpeg2video",
        CodecName::Mpeg4Video => "mpeg4",
        CodecName::H263 => "h263",
        CodecName::MotionJpeg => "mjpeg",
        CodecName::ProRes => "prores",
        CodecName::DnxHd => "dnxhd",
        CodecName::Aac => "aac",
        CodecName::Mp3 => "mp3",
        CodecName::Mp2 => "mp2",
        CodecName::Ac3 => "ac3",
        CodecName::Eac3 => "eac3",
        CodecName::Dts => "dts",
        CodecName::TrueHd => "truehd",
        CodecName::Flac => "flac",
        CodecName::Alac => "alac",
        CodecName::Opus => "opus",
        CodecName::Vorbis => "vorbis",
        CodecName::AmrNarrow => "amr_nb",
        CodecName::AmrWide => "amr_wb",
        CodecName::ALaw => "pcm_alaw",
        CodecName::MuLaw => "pcm_mulaw",
        CodecName::TimedText | CodecName::QuickTimeText => "mov_text",
        CodecName::WebVtt => "webvtt",
        CodecName::Ttml => "ttml",
        CodecName::DvdSubtitles => "dvd_subtitle",
        CodecName::Pcm(format) => {
            let sign = match (format.is_float, format.is_signed) {
                (true, _) => 'f',
                (_, true) => 's',
                _ => 'u',
            };
            let order = match (format.bits, format.is_big_endian) {
                (8, _) => "",
                (_, true) => "be",
                _ => "le",
            };
            return format!("pcm_{sign}{}{order}", format.bits);
        }
        _ => return format!("?{}", String::from_utf8_lossy(&entry.format())),
    };
    name.to_owned()
}

fn properties(track: &xmf_mp4::file::Track) -> BTreeMap<String, String> {
    let mut values: Vec<(&str, Option<String>)> = vec![
        ("language", track.language.clone().filter(|language| language != "und")),
        ("title", track.name.clone()),
    ];
    let entry = track.entries.first();
    if track.kind == MediaKind::Video {
        let size = entry.and_then(SampleEntry::dimensions);
        values.push(("width", size.map(|size| size.width.to_string())));
        values.push(("height", size.map(|size| size.height.to_string())));
        let shape = entry.and_then(SampleEntry::pixel_aspect_ratio);
        values.push((
            "sample_aspect_ratio",
            shape.map(|(width, height)| format!("{width}:{height}")),
        ));
        // FFmpeg counts to the left.
        let rotation = track.display.rotation().filter(|degrees| *degrees != 0);
        values.push((
            "rotation",
            rotation.map(|degrees| (if degrees == 270 { 90 } else { -i64::from(degrees) }).to_string()),
        ));
        let light = entry.and_then(SampleEntry::content_light);
        values.push(("max_content", light.map(|light| light.max_content.to_string())));
        values.push(("max_average", light.map(|light| light.max_average.to_string())));
        if let Some(screen) = entry.and_then(SampleEntry::mastering_display) {
            let positions = screen.primaries.iter().chain([&screen.white_point]).flatten();
            let positions = positions.map(|position| f64::from(*position) / 50_000.0);
            let brightness = [screen.max_luminance, screen.min_luminance].map(|value| f64::from(value) / 10_000.0);
            let all = positions.chain(brightness).map(|value| Some(screen_text(value)));
            values.extend(SCREEN.into_iter().zip(all));
        }
        if let Some(colour) = entry.and_then(SampleEntry::colour) {
            let codes = [
                1 + u16::from(colour.is_full_range),
                colour.matrix_coefficients,
                colour.transfer_characteristics,
                colour.primaries,
            ];
            values.extend(color_names(codes.map(|code| Some(code.into()))));
        }
    }
    if track.kind == MediaKind::Audio {
        let audio = entry.and_then(SampleEntry::audio);
        values.push(("channels", audio.map(|audio| audio.channels.to_string())));
        values.push(("sample_rate", audio.map(|audio| audio.sample_rate.to_string())));
    }
    let named = values
        .into_iter()
        .filter_map(|(name, value)| Some((name.to_owned(), value?)));
    named.collect()
}

/// Reads a file.
///
/// # Errors
///
/// Fails when the file cannot be read.
pub fn read(path: &Path) -> Result<Movie, Failure> {
    let mut reader = Reader::new(BufReader::new(File::open(path)?))?;
    let info = reader.info();
    let tags = reader
        .tags()
        .iter()
        .map(|(name, value)| (name.to_uppercase(), value.clone()));
    let mut movie = Movie {
        duration_ns: Some(reader.duration_ns().try_into()?),
        tags: tags.collect(),
        ..Movie::default()
    };
    if let Some(created) = info.created.filter(|created| *created > 0) {
        movie.tags.insert("CREATION_TIME".to_owned(), unix_date_text(created));
    }
    for cover in reader.covers() {
        let media_type = match cover.format {
            CoverFormat::Jpeg => "image/mjpeg",
            CoverFormat::Png => "image/png",
            _ => "image/bmp",
        };
        movie.attachments.push(Attachment {
            name: "cover".to_owned(),
            media_type: media_type.to_owned(),
            data: Data::new(cover.data),
        });
    }
    for chapter in reader.read_chapters()? {
        movie.chapters.push(Chapter {
            start_ns: chapter.start_ns.try_into()?,
            end_ns: None, // Only the start of the next one tells it.
            tags: Tags::from([("TITLE".to_owned(), chapter.title)]),
        });
    }
    // FFmpeg gives the text of the chapters as data.
    let chapters: Vec<u32> = reader
        .tracks()
        .iter()
        .flat_map(|track| &track.references)
        .filter(|(kind, _)| kind == b"chap")
        .flat_map(|(_, tracks)| tracks.clone())
        .collect();
    for track in reader.tracks() {
        let is_chapter = chapters.contains(&track.id);
        let mut tags = Tags::new();
        if let Some(created) = track.created.filter(|created| *created > 0) {
            tags.insert("CREATION_TIME".to_owned(), unix_date_text(created));
        }
        let config = track.entries.first().and_then(SampleEntry::decoder_config);
        movie.tracks.push(Track {
            kind: Some(match track.kind {
                _ if is_chapter => Kind::Data,
                MediaKind::Video => Kind::Video,
                MediaKind::Audio => Kind::Audio,
                MediaKind::Text => Kind::Text,
                _ => Kind::Data,
            }),
            codec: if is_chapter {
                "bin_data".to_owned()
            } else {
                codec_name(track)
            },
            properties: properties(track),
            flags: track
                .is_enabled
                .then(|| "default".to_owned())
                .into_iter()
                .collect::<BTreeSet<_>>(),
            private: config.as_deref().map(Data::new),
            tags,
            packets: Vec::new(),
        });
    }
    let tracks = reader.tracks().to_vec();
    while let Some(packet) = reader.next_packet()? {
        let track = &tracks[packet.track];
        // FFmpeg does not give the packets of the chapters, nor the empty text that ends a track.
        let is_end = track.kind == MediaKind::Text && packet.duration == 0;
        if chapters.contains(&track.id) || is_end {
            continue;
        }
        movie.tracks[packet.track].packets.push(Packet {
            time_ns: packet.presentation_ns,
            duration_ns: Some(tracks[packet.track].to_ns(packet.duration.into())),
            is_key: packet.is_keyframe,
            discard_ns: -1, // Only the edit list tells it.
            data: Data::new(packet.data),
            has_addition: false,
        });
    }
    // FFmpeg counts from the first packet.
    let starts = movie.tracks.iter().filter_map(|track| track.packets.first());
    let start = starts.map(|packet| packet.time_ns).min().unwrap_or(0).max(0);
    movie.duration_ns = movie.duration_ns.map(|duration| duration - start);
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

/// Does the same with the writer for live streams, which makes fragments.
///
/// # Errors
///
/// Fails when the reader or the writer does.
pub fn copy_live(input: &Path, output: &Path) -> Result<(), Failure> {
    copy_with(input, |header| Ok(Muxer::new_live(create(output)?, header)?))
}

/// Whether the file can be one of our recordings. The functions for these, such as [`copy`], leave out what they never have.
pub(crate) fn is_recording(movie: &Movie) -> bool {
    let is_known = |track: &Track| match track.kind {
        Some(Kind::Video) => matches!(&*track.codec, "h264" | "vp8" | "vp9" | "av1"),
        _ => matches!(&*track.codec, "opus" | "mov_text"),
    };
    movie.tracks.iter().all(is_known)
        && movie.tracks.iter().any(|track| track.kind == Some(Kind::Video))
        && movie.chapters.is_empty()
        && movie.attachments.is_empty()
}

pub(crate) fn create(path: &Path) -> Result<BufWriter<File>, Failure> {
    let mut options = File::options();
    options.read(true).write(true).create(true).truncate(true);
    Ok(BufWriter::new(options.open(path)?))
}

fn copy_with<W: Write>(
    input: &Path,
    create: impl FnOnce(MovieHeader) -> Result<Muxer<W>, Failure>,
) -> Result<(), Failure> {
    let recording = Recording::parse(BufReader::new(File::open(input)?))?;
    let mut video = VideoTrack::new(recording.codec());
    video.colour = recording.colour();
    let mut header = MovieHeader::new(video);
    header.audio = recording.audio();
    header.events = recording.has_events();
    header.tags = recording.tags().to_vec();
    header.date_utc_ns = recording.date_utc_ns();
    let end_ns = recording.duration_ns();

    let mut muxer = create(header)?;
    let mut frames = recording.into_frames();
    while let Some(frame) = frames.next_frame()? {
        muxer.write_frame(frame)?;
    }
    muxer.finalize_at(end_ns)?;
    Ok(())
}

/// Copies all the file with the function that repairs recordings.
///
/// # Errors
///
/// Fails when the function does.
pub fn remux(input: &Path, output: &Path) -> Result<(), Failure> {
    Ok(xmf_mp4::remux_file(input, output)?)
}

/// Copies what is between two times.
///
/// # Errors
///
/// Fails when the function does.
pub fn cut(input: &Path, output: &Path, start_ns: u64, end_ns: u64) -> Result<(), Failure> {
    xmf_mp4::file::cut_file(input, output, start_ns, Some(end_ns), CutStart::KeyFrame)?;
    Ok(())
}

/// Writes the file twice, one after the other.
///
/// # Errors
///
/// Fails when the function does.
pub fn join(input: &Path, output: &Path) -> Result<(), Failure> {
    xmf_mp4::file::join_files(&[input, input], output)?;
    Ok(())
}
