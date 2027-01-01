//! Moves to times of a file, as a player does when somebody clicks on its time bar.

use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::process::Command;

use crate::movie::{Kind, Movie};
use crate::write::difference;
use crate::{webm, Difference, Failure};

/// Times to look for, as parts of the duration.
const PARTS: [f64; 6] = [0.0, 0.217, 0.5, 0.773, 0.981, 1.2];

/// Times of the first packet after moving to each of the times, and whether it is a key frame.
type Found = Vec<Option<(i64, bool)>>;

fn seek_webm(path: &Path, times: &[i64]) -> Result<Found, Failure> {
    let mut reader = webm::open(path)?;
    let tracks = reader.header().tracks.clone();
    let Some(index) = tracks.iter().position(xmf_webm::Track::is_video) else {
        return Ok(Vec::new());
    };
    let mut found = Vec::new();
    for time in times {
        let sought = reader.seek(u64::try_from(*time)?)?;
        let mut first = None;
        while let Some(packet) = reader.next_frame()? {
            if usize::from(packet.frame.track.get()) == index + 1 {
                first = Some((packet.frame.timestamp_ns, packet.frame.is_keyframe));
                break;
            }
        }
        if sought != first.map(|(time, _)| time) {
            return Err(format!("the reader says {sought:?} and gives {first:?}").into());
        }
        found.push(first.map(|(time, is_key)| (i64::try_from(time).unwrap_or(i64::MAX), is_key)));
    }
    Ok(found)
}

fn seek_mp4(path: &Path, times: &[i64]) -> Result<Found, Failure> {
    let recording = xmf_mp4::Recording::parse(BufReader::new(File::open(path)?))?;
    let mut frames = recording.into_frames();
    let mut found = Vec::new();
    for time in times {
        let sought = frames.seek(u64::try_from(*time)?);
        let mut first = None;
        while let Some(frame) = frames.next_frame()? {
            if frame.track == xmf_mp4::Track::Video {
                first = Some((frame.timestamp_ns, frame.is_keyframe));
                break;
            }
        }
        if sought != first.map(|(time, _)| time) {
            return Err(format!("the reader says {sought:?} and gives {first:?}").into());
        }
        found.push(first.map(|(time, is_key)| (i64::try_from(time).unwrap_or(i64::MAX), is_key)));
    }
    Ok(found)
}

#[allow(clippy::cast_precision_loss)] // FFmpeg only uses microseconds.
fn seek_ffmpeg(path: &Path, time: i64) -> Result<Option<(i64, bool)>, Failure> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-fflags",
            "+noparse",
            "-select_streams",
            "v:0",
            "-read_intervals",
        ])
        .arg(format!("{:.6}%+#1", time as f64 / 1e9))
        .args(["-show_entries", "packet=pts_time,flags", "-of", "csv=p=0"])
        .arg(path)
        .output()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let Some((time, flags)) = text.lines().next().and_then(|line| line.split_once(',')) else {
        return Ok(None);
    };
    #[allow(clippy::cast_possible_truncation)]
    let time_ns = (time.parse::<f64>()? * 1e6).round() as i64 * 1000;
    Ok(Some((time_ns, flags.starts_with('K'))))
}

/// Compares where our reader and FFmpeg move with the last key frame before the time, in the packets of the file.
pub(crate) fn check(path: &Path, movie: &Movie, has_ffmpeg: bool) -> Result<Vec<Difference>, Failure> {
    let videos = movie.tracks.iter().filter(|track| track.kind == Some(Kind::Video));
    let Some(packets) = videos.map(|track| &track.packets).next() else {
        return Ok(Vec::new());
    };
    let keys: Vec<i64> = packets
        .iter()
        .filter(|packet| packet.is_key)
        .map(|packet| packet.time_ns)
        .collect();
    let (Some(first), Some(last)) = (keys.first(), packets.last()) else {
        return Ok(Vec::new());
    };
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    let part = |part: f64| (last.time_ns as f64 * part) as i64 + 400_000;
    let mut times: Vec<i64> = PARTS.iter().map(|value| part(*value)).collect();
    // Exactly a key frame. The times of MP4 files are not whole nanoseconds.
    times.push(keys[keys.len() / 2] + 12_000);
    let is_mp4 = path.extension().is_some_and(|extension| extension == "mp4");
    let ours = if is_mp4 {
        seek_mp4(path, &times)
    } else {
        seek_webm(path, &times)
    };
    let ours = match ours {
        Ok(ours) => ours,
        Err(error) => return Ok(vec![crate::run::failure("moving to a time fails", &*error)]),
    };
    let mut found = Vec::new();
    // Starting FFmpeg takes time: in a short file, this only looks for the middle, and for the key frame.
    let is_long = last.time_ns > 60_000_000_000;
    for (index, (time, ours)) in times.iter().zip(ours).enumerate() {
        let expected = keys.iter().rev().find(|key| *key <= time).unwrap_or(first);
        let is_right = |found: Option<(i64, bool)>| {
            found.is_some_and(|(time, is_key)| is_key && (time - expected).abs() <= 1_000_000)
        };
        let detail = |found: Option<(i64, bool)>| format!("for {time}, {found:?} instead of {expected}");
        if !is_right(ours) {
            found.push(difference("our reader moves to another picture", detail(ours)));
        }
        if has_ffmpeg && (is_long || matches!(index, 2 | 6)) {
            let theirs = seek_ffmpeg(path, *time)?;
            if !is_right(theirs) {
                found.push(difference("FFmpeg moves to another picture", detail(theirs)));
            }
        }
    }
    found.dedup_by(|a, b| a.what == b.what);
    Ok(found)
}
