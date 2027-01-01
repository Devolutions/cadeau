//! Writes the boxes that describe a whole file: `ftyp` and `moov`.

use crate::boxes::{kind, put_box, put_full_box, put_u16, put_u32, put_u64, to_u32, FourCc};
use crate::codec::{encode_opus_entry, entry_size, Codec};
use crate::event;
use crate::file::CoverFormat;
use crate::header::Dimensions;
use crate::index::{Chunk, SampleIndex};
use crate::opus;
use crate::tags::put_tags;

/// Flags of a sample that depends on others: a player cannot start there.
pub(crate) const DELTA_SAMPLE_FLAGS: u32 = 0x0101_0000;

/// Flags of a key frame.
pub(crate) const KEY_SAMPLE_FLAGS: u32 = 0x0200_0000;

/// Transformation that changes nothing.
pub(crate) const IDENTITY_MATRIX: [u32; 9] = [1 << 16, 0, 0, 0, 1 << 16, 0, 0, 0, 1 << 30];

/// `und`, for undetermined, as three letters of 5 bits.
pub(crate) const UNDETERMINED_LANGUAGE: u16 = 0x55C4;

/// What a track has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrackKind {
    Video(Codec),
    Audio,
    Events,
}

impl TrackKind {
    /// Flags of the samples that do not have their own.
    pub(crate) fn sample_flags(self) -> u32 {
        match self {
            Self::Video(_) => DELTA_SAMPLE_FLAGS,
            Self::Audio | Self::Events => KEY_SAMPLE_FLAGS,
        }
    }
}

/// What a `moov` says about a track besides its samples.
#[derive(Debug, Clone)]
pub(crate) struct TrackHeader {
    pub(crate) kind: TrackKind,
    /// Units per second of all the times and durations.
    pub(crate) timescale: u32,
    pub(crate) display: Display,
    /// Sample entries.
    pub(crate) descriptions: Vec<Vec<u8>>,
    /// Time of the first sample. It is before the start of the file if it is negative. Always zero for the video.
    pub(crate) start: i64,
    /// Sound at the start of the first sample that the decoder adds. The times are those that the samples would have
    /// without it, as in WebM.
    pub(crate) delay: u32,
}

/// How to show the pictures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Display {
    /// Rotation and position.
    pub(crate) matrix: [u32; 9],
    /// Fixed point number with 16 bits after the point.
    pub(crate) width: u32,
    /// Fixed point number with 16 bits after the point.
    pub(crate) height: u32,
}

impl Display {
    /// Shows pictures as they are.
    fn new(size: Dimensions) -> Self {
        Self {
            matrix: IDENTITY_MATRIX,
            width: size.width.min(0xFFFF) << 16,
            height: size.height.min(0xFFFF) << 16,
        }
    }
}

impl TrackHeader {
    /// Creates the header of a video that has a single sample entry.
    pub(crate) fn video(codec: Codec, timescale: u32, entry: Vec<u8>) -> Self {
        Self {
            kind: TrackKind::Video(codec),
            timescale,
            display: Display::new(entry_size(&entry).unwrap_or(Dimensions::new(0, 0))),
            descriptions: vec![entry],
            start: 0,
            delay: 0,
        }
    }

    /// Creates the header of a sound that starts with the file.
    pub(crate) fn opus(head: &opus::Head<'_>) -> Self {
        Self {
            kind: TrackKind::Audio,
            timescale: opus::TIMESCALE,
            display: Display::new(Dimensions::new(0, 0)),
            descriptions: vec![encode_opus_entry(head)],
            start: 0,
            delay: head.pre_skip.into(),
        }
    }

    /// Creates the header of the events. They have the time scale of the video.
    pub(crate) fn events(timescale: u32) -> Self {
        Self {
            kind: TrackKind::Events,
            timescale,
            display: Display::new(Dimensions::new(0, 0)),
            descriptions: vec![event::encode_entry()],
            start: 0,
            delay: 0,
        }
    }

    /// Changes the type of the only sample entry.
    pub(crate) fn set_format(&mut self, format: FourCc) {
        if let [entry] = self.descriptions.as_mut_slice() {
            entry[4..8].copy_from_slice(&format);
        }
    }
}

pub(crate) fn encode_file_type(codec: Codec) -> Vec<u8> {
    let mut bytes = Vec::new();
    put_box(&mut bytes, kind::FTYP, |out| {
        out.extend_from_slice(b"isom");
        put_u32(out, 0x200);
        // `iso6` covers what the fragments need.
        for brand in [Some(*b"isom"), Some(*b"iso6"), codec.brand(), Some(*b"mp41")] {
            brand.into_iter().for_each(|brand| out.extend_from_slice(&brand));
        }
    });
    bytes
}

/// When a track is played.
struct Schedule {
    /// Time before the track starts, in units of the movie.
    gap: u64,
    /// First time that is played, in units of the track.
    first: u64,
    /// How long it is played, in units of the movie.
    duration: u64,
}

impl Schedule {
    fn new(track: &TrackHeader, index: &SampleIndex, timescale: u32) -> Self {
        let first = u64::from(track.delay) + 0i64.saturating_sub(track.start).max(0).unsigned_abs();
        let duration = rescale(index.duration().saturating_sub(first), track.timescale, timescale);
        Self {
            gap: rescale(track.start.max(0).unsigned_abs(), track.timescale, timescale),
            first,
            duration,
        }
    }

    fn end(&self) -> u64 {
        self.gap.saturating_add(self.duration)
    }
}

/// Converts a time to another time scale.
pub(crate) fn rescale(time: u64, from: u32, to: u32) -> u64 {
    if from == to {
        return time;
    }
    let (from, to) = (u128::from(from), u128::from(to));
    u64::try_from((u128::from(time) * to + from / 2) / from).unwrap_or(u64::MAX)
}

/// Number of a track in the file. The video is the first one.
pub(crate) fn track_id(position: usize) -> u32 {
    to_u32(position + 1)
}

/// Seconds from the start of 1904, where the dates of MP4 files start, to the one of 2001.
const START_OF_2001: i64 = 3_061_152_000;

/// Converts nanoseconds since 2001 to what a file has: seconds since 1904, or zero if the date is not known.
pub(crate) fn encode_date(date_utc_ns: Option<i64>) -> u64 {
    let seconds = date_utc_ns.map(|date| date.div_euclid(1_000_000_000) + START_OF_2001);
    seconds.and_then(|seconds| u64::try_from(seconds).ok()).unwrap_or(0)
}

/// Does the opposite of [`encode_date`]. Returns `None` if the date is not known, or too far.
pub(crate) fn decode_date(seconds: u64) -> Option<i64> {
    let seconds = i64::try_from(seconds).ok().filter(|seconds| *seconds != 0)?;
    (seconds - START_OF_2001).checked_mul(1_000_000_000)
}

/// Encodes a `moov` whose samples are in the fragments that follow it. The video is the first track.
pub(crate) fn encode_fragmented_movie(
    tracks: &[&TrackHeader],
    tags: &[(String, String)],
    covers: &[(CoverFormat, Vec<u8>)],
    date: u64,
) -> Vec<u8> {
    let empty = SampleIndex::default();
    let with_samples: Vec<_> = tracks.iter().map(|track| (*track, &empty)).collect();
    let mut bytes = Vec::new();
    put_box(&mut bytes, kind::MOOV, |out| {
        put_movie(out, &with_samples, date);
        put_box(out, kind::MVEX, |out| {
            for (position, track) in tracks.iter().enumerate() {
                put_full_box(out, kind::TREX, 0, 0, |out| {
                    put_u32(out, track_id(position));
                    put_u32(out, 1); // First sample entry.
                    put_u32(out, 0); // Duration.
                    put_u32(out, 0); // Size.
                    put_u32(out, track.kind.sample_flags());
                });
            }
        });
        put_tags(out, tags, covers);
    });
    bytes
}

/// Encodes a `moov` that has the position of all the samples. Returns `None` if it is 4 GiB or more.
///
/// The video is the first track.
pub(crate) fn encode_movie(
    tracks: &[(&TrackHeader, &SampleIndex)],
    tags: &[(String, String)],
    covers: &[(CoverFormat, Vec<u8>)],
    date: u64,
) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    put_box(&mut bytes, kind::MOOV, |out| {
        put_movie(out, tracks, date);
        put_tags(out, tags, covers);
    });
    u32::try_from(bytes.len()).is_ok().then_some(bytes)
}

/// Version of a box whose times are on 32 bits if possible. The largest value means that the duration is unknown.
pub(crate) fn time_version(duration: u64) -> u8 {
    u8::from(duration >= u64::from(u32::MAX))
}

pub(crate) fn put_time(out: &mut Vec<u8>, version: u8, time: u64) {
    match u32::try_from(time) {
        Ok(time) if version == 0 => put_u32(out, time),
        _ => put_u64(out, time),
    }
}

pub(crate) fn put_dates(out: &mut Vec<u8>, version: u8, date: u64) {
    put_time(out, version, date); // Creation.
    put_time(out, version, date); // Modification.
}

fn put_movie(out: &mut Vec<u8>, tracks: &[(&TrackHeader, &SampleIndex)], date: u64) {
    let timescale = tracks.first().map_or(1, |(video, _)| video.timescale);
    let schedules = tracks
        .iter()
        .map(|(track, index)| Schedule::new(track, index, timescale));
    let schedules: Vec<_> = schedules.collect();
    let duration = schedules.iter().map(Schedule::end).max().unwrap_or(0);
    let version = time_version(duration.max(date));
    put_full_box(out, kind::MVHD, version, 0, |out| {
        put_dates(out, version, date);
        put_u32(out, timescale);
        put_time(out, version, duration);
        put_u32(out, 1 << 16); // Speed.
        put_u16(out, 1 << 8); // Volume.
        out.extend_from_slice(&[0; 10]);
        IDENTITY_MATRIX.iter().for_each(|value| put_u32(out, *value));
        out.extend_from_slice(&[0; 24]);
        put_u32(out, track_id(tracks.len())); // Next track.
    });
    for (position, ((track, index), schedule)) in tracks.iter().zip(&schedules).enumerate() {
        put_box(out, kind::TRAK, |out| {
            put_track(out, track_id(position), track, index, schedule);
        });
    }
}

fn put_track(out: &mut Vec<u8>, track_id: u32, track: &TrackHeader, index: &SampleIndex, schedule: &Schedule) {
    const IS_ENABLED: u32 = 1;
    const IS_IN_MOVIE: u32 = 2;

    let flags = match track.kind {
        // Players would show them as subtitles.
        TrackKind::Events => IS_IN_MOVIE,
        _ => IS_ENABLED | IS_IN_MOVIE,
    };
    let is_audio = track.kind == TrackKind::Audio;
    let version = time_version(schedule.end());
    put_full_box(out, kind::TKHD, version, flags, |out| {
        put_dates(out, version, 0);
        put_u32(out, track_id);
        put_u32(out, 0);
        put_time(out, version, schedule.end());
        out.extend_from_slice(&[0; 12]); // Layer and group.
        put_u16(out, u16::from(is_audio) << 8); // Volume.
        put_u16(out, 0);
        track.display.matrix.iter().for_each(|value| put_u32(out, *value));
        put_u32(out, track.display.width);
        put_u32(out, track.display.height);
    });
    // The fragments of a track have their own times.
    if (schedule.gap, schedule.first) != (0, 0) && !index.is_empty() {
        put_box(out, kind::EDTS, |out| put_edits(out, schedule));
    }
    put_box(out, kind::MDIA, |out| {
        let version = time_version(index.duration());
        put_full_box(out, kind::MDHD, version, 0, |out| {
            put_dates(out, version, 0);
            put_u32(out, track.timescale);
            put_time(out, version, index.duration());
            put_u16(out, UNDETERMINED_LANGUAGE);
            put_u16(out, 0);
        });
        let (handler, name): (_, &[u8]) = match track.kind {
            TrackKind::Video(_) => (*b"vide", b"VideoHandler"),
            TrackKind::Audio => (*b"soun", b"SoundHandler"),
            TrackKind::Events => (*b"sbtl", event::TRACK_NAME),
        };
        put_full_box(out, kind::HDLR, 0, 0, |out| {
            put_u32(out, 0);
            out.extend_from_slice(&handler);
            out.extend_from_slice(&[0; 12]);
            out.extend_from_slice(name);
            out.push(0);
        });
        put_box(out, kind::MINF, |out| {
            match track.kind {
                TrackKind::Video(_) => put_full_box(out, kind::VMHD, 0, 1, |out| out.extend_from_slice(&[0; 8])),
                TrackKind::Audio => put_full_box(out, kind::SMHD, 0, 0, |out| out.extend_from_slice(&[0; 4])),
                TrackKind::Events => put_full_box(out, kind::NMHD, 0, 0, |_| {}),
            }
            put_box(out, kind::DINF, |out| {
                put_full_box(out, kind::DREF, 0, 0, |out| {
                    const SAME_FILE: u32 = 1;
                    put_u32(out, 1);
                    put_full_box(out, kind::URL, 0, SAME_FILE, |_| {});
                });
            });
            put_box(out, kind::STBL, |out| {
                put_sample_tables(out, track, index);
                if is_audio && !index.is_empty() {
                    put_pre_roll(out, index);
                }
            });
        });
    });
}

/// Writes when the parts of a track are played: nothing until it starts, then all of it without its delay.
fn put_edits(out: &mut Vec<u8>, schedule: &Schedule) {
    const NOTHING: u64 = u64::MAX;
    const NORMAL_SPEED: u32 = 1 << 16;
    let gap = (schedule.gap > 0).then_some((schedule.gap, NOTHING));
    // Zero would mean up to the end.
    let edits: Vec<_> = gap
        .into_iter()
        .chain([(schedule.duration.max(1), schedule.first)])
        .collect();
    let is_small = |time: u64| time == NOTHING || i32::try_from(time).is_ok();
    let version = u8::from(
        !edits
            .iter()
            .all(|(duration, time)| is_small(*duration) && is_small(*time)),
    );
    put_full_box(out, kind::ELST, version, 0, |out| {
        put_u32(out, to_u32(edits.len()));
        for (duration, time) in edits {
            put_time(out, version, duration);
            if time == NOTHING && version == 0 {
                put_u32(out, u32::MAX);
            } else {
                put_time(out, version, time);
            }
            put_u32(out, NORMAL_SPEED);
        }
    });
}

/// Writes how many samples a player must decode before the one where it starts.
fn put_pre_roll(out: &mut Vec<u8>, index: &SampleIndex) {
    const GROUPING: FourCc = *b"roll";
    // The usual duration. Silence can have longer packets, and the last one can be shorter.
    let usual = index.runs().iter().max_by_key(|run| run.count);
    let sample_len = usual.map_or(0, |run| run.duration).max(1);
    let count = i16::try_from(opus::PRE_ROLL.div_ceil(sample_len)).unwrap_or(i16::MAX);
    put_full_box(out, kind::SGPD, 1, 0, |out| {
        out.extend_from_slice(&GROUPING);
        put_u32(out, 2); // Length of a description.
        put_u32(out, 1); // Number of descriptions.
        out.extend_from_slice(&(-count).to_be_bytes());
    });
    put_full_box(out, kind::SBGP, 0, 0, |out| {
        out.extend_from_slice(&GROUPING);
        put_u32(out, 1);
        put_u32(out, index.len());
        put_u32(out, 1); // First description.
    });
}

fn put_sample_tables(out: &mut Vec<u8>, track: &TrackHeader, index: &SampleIndex) {
    put_full_box(out, kind::STSD, 0, 0, |out| {
        put_u32(out, to_u32(track.descriptions.len()));
        track.descriptions.iter().for_each(|entry| out.extend_from_slice(entry));
    });
    put_full_box(out, kind::STTS, 0, 0, |out| {
        put_u32(out, to_u32(index.runs().len()));
        for run in index.runs() {
            put_u32(out, run.count);
            put_u32(out, run.duration);
        }
    });
    // Without this box, all the samples are key frames.
    let keyframes = index.keyframes().filter(|_| matches!(track.kind, TrackKind::Video(_)));
    if let Some(keyframes) = keyframes {
        put_full_box(out, kind::STSS, 0, 0, |out| {
            put_u32(out, to_u32(keyframes.len()));
            keyframes.iter().for_each(|number| put_u32(out, *number));
        });
    }

    let chunks = index.chunks();
    put_chunk_runs(out, chunks.iter().map(|chunk| (chunk.sample_count, chunk.description)));
    put_full_box(out, kind::STSZ, 0, 0, |out| {
        put_u32(out, 0); // Samples have different sizes.
        put_u32(out, index.len());
        index.sizes().iter().for_each(|size| put_u32(out, *size));
    });
    put_chunk_offsets(out, chunks);
}

/// Writes how many samples each chunk has, and the position of their description.
pub(crate) fn put_chunk_runs(out: &mut Vec<u8>, chunks: impl Iterator<Item = (u32, u32)>) {
    put_full_box(out, kind::STSC, 0, 0, |out| {
        let count_offset = out.len();
        put_u32(out, 0);
        let mut count = 0u32;
        let mut previous = None;
        for (number, chunk) in (1u32..).zip(chunks) {
            if previous != Some(chunk) {
                previous = Some(chunk);
                count += 1;
                put_u32(out, number);
                put_u32(out, chunk.0);
                put_u32(out, chunk.1 + 1);
            }
        }
        out[count_offset..count_offset + 4].copy_from_slice(&count.to_be_bytes());
    });
}

/// Writes where the chunks are, on 64 bits if needed.
pub(crate) fn put_chunk_offsets(out: &mut Vec<u8>, chunks: &[Chunk]) {
    let is_large = chunks.iter().any(|chunk| u32::try_from(chunk.offset).is_err());
    put_full_box(out, if is_large { kind::CO64 } else { kind::STCO }, 0, 0, |out| {
        put_u32(out, to_u32(chunks.len()));
        for chunk in chunks {
            match u32::try_from(chunk.offset) {
                Ok(offset) if !is_large => put_u32(out, offset),
                _ => put_u64(out, chunk.offset),
            }
        }
    });
}
