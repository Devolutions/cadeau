//! Reads and copies MP4 files with `xmf-mp4`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufReader, BufWriter};
use std::path::Path;

use xmf_mp4::{MovieHeader, Muxer, Recording, VideoTrack};

use crate::movie::{Data, Kind, Movie, Packet, Tags, Track};
use crate::webm::color_names;
use crate::Failure;

/// Returns the frame as the file has it: each unit after its size, without the parameter sets and the delimiters.
fn length_prefixed(stream: &[u8]) -> Vec<u8> {
    let starts: Vec<usize> = (0..stream.len().saturating_sub(2))
        .filter(|start| stream[*start..].starts_with(&[0, 0, 1]))
        .collect();
    let mut frame = Vec::new();
    for (index, start) in starts.iter().enumerate() {
        let end = starts.get(index + 1).copied().unwrap_or(stream.len());
        let mut unit = &stream[start + 3..end];
        while index + 1 < starts.len() && unit.last() == Some(&0) {
            unit = &unit[..unit.len() - 1]; // Of a start code of four bytes.
        }
        if !matches!(unit.first().map(|byte| byte & 31), None | Some(7..=9)) {
            frame.extend(u32::try_from(unit.len()).unwrap_or(0).to_be_bytes());
            frame.extend(unit);
        }
    }
    frame
}

/// Reads a file.
///
/// # Errors
///
/// Fails when the file cannot be read.
pub fn read(path: &Path) -> Result<Movie, Failure> {
    let recording = Recording::parse(BufReader::new(File::open(path)?))?;
    let size = recording.dimensions();
    let mut properties = BTreeMap::from([
        ("width".to_owned(), size.width.to_string()),
        ("height".to_owned(), size.height.to_string()),
    ]);
    if let Some(colour) = recording.colour() {
        let codes = [
            1 + u16::from(colour.is_full_range),
            colour.matrix_coefficients,
            colour.transfer_characteristics,
            colour.primaries,
        ];
        for (name, value) in color_names(codes.map(|code| Some(code.into()))) {
            properties.extend(value.map(|value| (name.to_owned(), value)));
        }
    }
    // `ffprobe` has the same names for these codecs.
    let video_codec = format!("{:?}", recording.codec()).to_lowercase();
    let mut tracks = vec![Track {
        kind: Some(Kind::Video),
        codec: video_codec.clone(),
        properties,
        flags: BTreeSet::from(["default".to_owned()]),
        ..Track::default()
    }];
    let mut delay = 0;
    if let Some(audio) = recording.audio() {
        delay = i64::try_from(audio.codec_delay_ns())?;
        let channels = audio.channels().unwrap_or(0).to_string();
        tracks.push(Track {
            kind: Some(Kind::Audio),
            codec: "opus".to_owned(),
            properties: BTreeMap::from([
                ("channels".to_owned(), channels),
                ("sample_rate".to_owned(), "48000".to_owned()), // Always, for Opus.
            ]),
            flags: BTreeSet::from(["default".to_owned()]),
            ..Track::default()
        });
    }
    if recording.has_events() {
        tracks.push(Track {
            kind: Some(Kind::Data),
            codec: "?events".to_owned(),
            ..Track::default()
        });
    }
    let tags = recording.tags().iter();
    let mut movie = Movie {
        duration_ns: Some(recording.duration_ns().try_into()?),
        tags: tags
            .map(|(name, value)| (name.to_uppercase(), value.clone()))
            .collect::<Tags>(),
        tracks,
        ..Movie::default()
    };
    let mut frames = recording.into_frames();
    while let Some(frame) = frames.next_frame()? {
        let (codec, data, delay) = match frame.track {
            xmf_mp4::Track::Video if video_codec == "h264" => ("h264", length_prefixed(frame.data), 0),
            xmf_mp4::Track::Video => (video_codec.as_str(), frame.data.to_vec(), 0),
            xmf_mp4::Track::Audio => ("opus", frame.data.to_vec(), delay),
            _ => ("?events", frame.data.to_vec(), 0),
        };
        let packet = Packet {
            time_ns: i64::try_from(frame.timestamp_ns)? - delay,
            duration_ns: None,
            is_key: frame.is_keyframe,
            discard_ns: frame.discard_padding_ns.try_into()?,
            data: Data::new(&data),
            has_addition: false,
        };
        let track = movie.tracks.iter_mut().find(|track| track.codec == codec);
        track.ok_or("a frame has no track")?.packets.push(packet);
    }
    Ok(movie)
}

/// Copies the frames one by one from the reader to the writer.
///
/// # Errors
///
/// Fails when the reader or the writer does.
pub fn copy(input: &Path, output: &Path) -> Result<(), Failure> {
    let recording = Recording::parse(BufReader::new(File::open(input)?))?;
    let mut video = VideoTrack::new(recording.codec());
    video.colour = recording.colour();
    let mut header = MovieHeader::new(video);
    header.audio = recording.audio();
    header.events = recording.has_events();
    header.tags = recording.tags().to_vec();

    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(output)?;
    let mut muxer = Muxer::new_seekable(BufWriter::new(file), header)?;
    let mut frames = recording.into_frames();
    while let Some(frame) = frames.next_frame()? {
        muxer.write_frame(frame)?;
    }
    muxer.finalize()?;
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
