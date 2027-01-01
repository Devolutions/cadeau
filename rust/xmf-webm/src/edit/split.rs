//! Makes several files from one.

use std::io::{Read, Seek, Write};

use super::{check_tracks, copy_encrypted, cut, enable_tracks, ignore_damage, Part};
use crate::header::{CodecId, EncodedHeader, OutputKind, Track};
use crate::reader::{AnyReader, Reader};
use crate::remux::RemuxError;

/// When to start another file. Without any limit, there is only one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SplitLimits {
    /// Longest duration of a file, in nanoseconds.
    pub max_duration_ns: Option<u64>,
    /// Largest size of a file, in bytes.
    pub max_size: Option<u64>,
}

/// Copies a recording to several files, which are together the same as the whole recording.
///
/// Each file starts at a keyframe, and is as long as the limits allow. A file only goes over a limit when there is no
/// keyframe before, or when the [files inside](Reader::attachments) a Matroska recording take more than half of `max_size`: all the
/// files have them, and the limit is then for the rest. `create` returns the output for a file, from its number, which starts at 1. The files are made by [`cut`],
/// and [`join`](super::join()) can put them together again.
///
/// This changes the position of the reader, and which of its tracks are enabled: all of them are copied.
///
/// # Errors
///
/// Fails when `create` fails, and in the same cases as [`cut`].
pub fn split<R: Read + Seek, W: Write + Seek>(
    reader: &mut Reader<R>,
    limits: SplitLimits,
    mut create: impl FnMut(usize) -> Result<W, RemuxError>,
) -> Result<Vec<Part>, RemuxError> {
    copy_encrypted(reader, |reader| {
        check_tracks(reader)?;
        let starts = find_starts(reader, limits)?;
        let texts = cut::long_texts(reader, &starts, u64::MAX)?;
        let ends = starts.iter().skip(1).copied().map(Some).chain([None]);
        let mut parts = Vec::with_capacity(starts.len());
        for (index, (start_ns, end_ns)) in starts.iter().zip(ends).enumerate() {
            let mut plan = cut::Plan::without_texts(reader, *start_ns, end_ns)?;
            plan.add_texts(&texts);
            parts.push(plan.write(reader, create(index + 1)?)?.1);
        }
        Ok(parts)
    })
}

/// Place where a file can start.
#[derive(Debug, Clone, Copy)]
struct Point {
    time_ns: u64,
    /// Size of what comes before in the recording.
    size: u64,
}

/// Returns the time at which each file starts.
fn find_starts(reader: &mut AnyReader<'_>, limits: SplitLimits) -> Result<Vec<u64>, RemuxError> {
    /// Sound that each file repeats at its start: more than 100 ms at the usual bit rates.
    const PRE_ROLL_SIZE: u64 = 2_048;

    let (points, end) = find_points(reader)?;
    // What each file has besides its frames.
    let header_size = EncodedHeader::new(reader.header(), OutputKind::Seekable)?.bytes.len() as u64;
    let is_opus = |track: &&Track| track.codec_id == CodecId::Opus;
    let sound_count = reader.header().tracks.iter().filter(is_opus).count() as u64;
    let header = reader.header();
    let attachments = reader.attachments().iter().filter(|_| header.is_matroska);
    let attached_size = attachments.fold(0, |size: u64, attachment| size.saturating_add(attachment.size));
    // With large ones, there would be a file for each keyframe. They are then left out of the limit.
    let attached_size = Some(attached_size).filter(|size| limits.max_size.map_or(true, |max| *size <= max / 2));
    let fixed_size = header_size + sound_count * PRE_ROLL_SIZE + attached_size.unwrap_or(0);
    let fits = |start: Point, end: Point| {
        let duration_ns = end.time_ns.saturating_sub(start.time_ns);
        let size = (end.size - start.size).saturating_add(fixed_size);
        limits.max_duration_ns.map_or(true, |max| duration_ns <= max) && limits.max_size.map_or(true, |max| size <= max)
    };
    let mut starts = vec![0];
    let mut start = Point { time_ns: 0, size: 0 };
    let mut previous = start;
    // Before the first keyframe, there can only be sound and text, which are not a file alone.
    for point in points.into_iter().skip(1).chain([end]) {
        if !fits(start, point) && previous.time_ns > start.time_ns {
            start = previous;
            starts.push(start.time_ns);
        }
        previous = point;
    }
    Ok(starts)
}

/// Returns the keyframes, and the end of the recording.
fn find_points(reader: &mut AnyReader<'_>) -> Result<(Vec<Point>, Point), RemuxError> {
    /// More than what a block takes besides its data: IDs, sizes, times, and some padding for sound.
    const BLOCK_OVERHEAD: u64 = 16;
    /// The same for additional data.
    const ADDITION_OVERHEAD: u64 = 32;
    /// The same for the duration of a text.
    const TEXT_OVERHEAD: u64 = 32;
    /// Header of a cluster, and its cue point.
    const CLUSTER_OVERHEAD: u64 = 64;
    let main = reader.header().effective_cues_track();
    let has_video = reader.header().has_video();
    let mut points = Vec::new();
    let mut size = 0;
    let mut end_ns = reader.duration_ns().unwrap_or(0);
    enable_tracks(reader, |_, _| true);
    reader.rewind();
    loop {
        let block = match reader.next_block() {
            Ok(Some(block)) => block,
            Ok(None) => break,
            Err(error) => {
                ignore_damage(error)?;
                continue;
            }
        };
        if block.track == main && block.is_keyframe {
            if has_video {
                size += CLUSTER_OVERHEAD;
            }
            points.push(Point {
                time_ns: block.timestamp_ns,
                size,
            });
        }
        let is_text = reader.header().track(block.track).is_some_and(Track::is_extra);
        size += block.frames.iter().map(|frame| frame.len as u64).sum::<u64>();
        let additions = block.additions.iter();
        size += additions
            .map(|addition| addition.range.len as u64 + ADDITION_OVERHEAD)
            .sum::<u64>();
        size += if is_text { TEXT_OVERHEAD } else { BLOCK_OVERHEAD };
        if !block.is_invisible {
            end_ns = end_ns.max(block.timestamp_ns);
        }
    }
    Ok((points, Point { time_ns: end_ns, size }))
}
