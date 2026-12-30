//! Reader for untrusted MP4 files, tolerant to a damaged end.
//!
//! Sizes and offsets are checked against the length of the file before they are used, every step moves forward, and the
//! samples cannot be larger than the file in total, so that memory and time stay proportional to the length of the file.

mod fragments;
mod source;
mod tables;

use std::io::{self, Read, Seek};
use std::{error, fmt};

use crate::boxes::kind;
use crate::h264;
use crate::index::{SampleCursor, SampleIndex};
use crate::movie::TrackHeader;
use fragments::{read_fragment, FragmentDefaults};
pub(crate) use source::Source;
use tables::read_movie;

/// Error returned when a file cannot be read.
#[derive(Debug)]
#[non_exhaustive]
pub enum ParseError {
    /// The input failed.
    Io(io::Error),
    /// The file ends before its frames, or in the middle of what describes them.
    Truncated {
        /// Offset of the incomplete data.
        offset: u64,
    },
    /// The file is not a valid MP4 file, or it uses features that are not supported.
    Invalid {
        /// Offset of the invalid data.
        offset: u64,
        /// What is wrong.
        reason: &'static str,
    },
}

impl ParseError {
    fn invalid(offset: u64, reason: &'static str) -> Self {
        Self::Invalid { offset, reason }
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(_) => write!(f, "failed to read the input"),
            Self::Truncated { offset } => write!(f, "the file is truncated at offset {offset}"),
            Self::Invalid { offset, reason } => write!(f, "invalid file at offset {offset}: {reason}"),
        }
    }
}

impl error::Error for ParseError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for ParseError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

type Result<T, E = ParseError> = std::result::Result<T, E>;

/// Video track of a file, with the samples that are entirely in it.
#[derive(Debug)]
pub(crate) struct Movie {
    pub(crate) track: TrackHeader,
    pub(crate) index: SampleIndex,
    /// Number of the track in the file.
    track_id: u32,
    /// Present when fragments may follow.
    defaults: Option<FragmentDefaults>,
    /// Time of the first sample, since fragments may start at any time.
    first_time: Option<u64>,
}

impl Movie {
    /// Adds a sample to the last chunk, unless its data is not entirely in the file, which is where reading stops.
    fn push_sample(&mut self, sample: InputSample, file_len: u64) -> Result<Pushed> {
        let InputSample {
            offset,
            len,
            duration,
            is_keyframe,
        } = sample;
        if len == 0 {
            return Err(ParseError::invalid(offset, "a sample is empty"));
        }
        if offset > file_len || u64::from(len) > file_len - offset {
            return Ok(Pushed::OutOfFile);
        }
        if self.index.data_len() + u64::from(len) > file_len {
            return Err(ParseError::invalid(offset, "the samples are larger than the file"));
        }
        if !self.index.push_sample(len, duration, is_keyframe) {
            return Err(ParseError::invalid(offset, "there are too many samples"));
        }
        Ok(Pushed::Added)
    }
}

/// Sample whose position is not checked yet.
#[derive(Debug, Clone, Copy)]
struct InputSample {
    offset: u64,
    len: u32,
    duration: u32,
    is_keyframe: bool,
}

/// Result of [`Movie::push_sample`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pushed {
    Added,
    OutOfFile,
}

/// What reading a sequence of top level boxes gives.
#[derive(Debug, Default)]
struct Scan {
    movie: Option<Movie>,
    /// Start of the payload of the first `mdat`, and its end when it is in the file.
    media_data: Option<(u64, u64)>,
    /// Why reading stopped before the end, or why a `moov` was ignored.
    damage: Option<ParseError>,
}

/// Reads the description and the samples of a file.
///
/// A file that was interrupted, or damaged, gives the samples that come before the damage.
pub(crate) fn read_file<R: Read + Seek>(source: &mut Source<R>) -> Result<Movie> {
    let len = source.len();
    let mut scan = scan(source, 0, len)?;
    let has_samples = |movie: &Option<Movie>| movie.as_ref().is_some_and(|movie| !movie.index.is_empty());
    if !has_samples(&scan.movie) {
        // A file that lost its index, or whose finalization was interrupted, still has its fragments in its media data.
        if let Some((start, end)) = scan.media_data {
            let first = source.element(start, end).ok().flatten();
            if first.is_some_and(|element| element.kind == kind::MOOV) {
                let nested = self::scan(source, start, end)?;
                if nested.movie.is_some() {
                    scan = nested;
                }
            }
        }
    }
    let Some(mut movie) = scan.movie else {
        return Err(match scan.damage {
            Some(error) => error,
            None => ParseError::Truncated { offset: len },
        });
    };
    detect_parameter_sets(source, &mut movie)?;
    Ok(movie)
}

/// Reads the boxes from `position` to `stop`. Only the errors of the input are returned.
fn scan<R: Read + Seek>(source: &mut Source<R>, mut position: u64, stop: u64) -> Result<Scan> {
    let mut scan = Scan::default();
    while position < stop {
        let element = match source.element(position, stop) {
            Ok(Some(element)) => element,
            Ok(None) => {
                scan.damage.get_or_insert(ParseError::Truncated { offset: position });
                break;
            }
            Err(error @ ParseError::Io(_)) => return Err(error),
            Err(error) => {
                scan.damage.get_or_insert(error);
                break;
            }
        };
        if element.kind == kind::MDAT && scan.media_data.is_none() {
            scan.media_data = Some((element.start, element.end.min(stop)));
        }
        if element.end > stop {
            scan.damage.get_or_insert(ParseError::Truncated { offset: position });
            break;
        }
        let result = match element.kind {
            kind::MOOV => read_movie(source, element).map(|movie| replace_movie(&mut scan.movie, movie)),
            kind::MOOF => match &mut scan.movie {
                Some(movie) => read_fragment(source, element, movie),
                None => Ok(()),
            },
            _ => Ok(()),
        };
        match result {
            Ok(()) => {}
            Err(error @ ParseError::Io(_)) => return Err(error),
            Err(error) => {
                scan.damage.get_or_insert(error);
                // What follows a damaged fragment depends on it. A `moov` may be followed by a better one.
                if element.kind == kind::MOOF {
                    break;
                }
            }
        }
        position = element.end;
    }
    Ok(scan)
}

/// Keeps the best of two descriptions of the same file.
///
/// A live stream may repeat the description that it starts with. A file whose finalization was interrupted has the one
/// of its fragments, then the final one, which has all the samples.
fn replace_movie(current: &mut Option<Movie>, new: Movie) {
    if current.is_none() || !new.index.is_empty() {
        *current = Some(new);
    }
}

/// Changes the sample entry when the key frames have parameter sets that it does not have.
///
/// The fragments of an interrupted recording still refer to the description of its first frame, although the size of the
/// video may have changed since. A complete file has the right type of sample entry.
fn detect_parameter_sets<R: Read + Seek>(source: &mut Source<R>, movie: &mut Movie) -> Result<()> {
    let [entry] = movie.track.descriptions.as_slice() else {
        return Ok(());
    };
    let Some(config) = h264::DecoderConfig::from_entry(entry) else {
        return Ok(());
    };
    let mut cursor = SampleCursor::default();
    for chunk in movie.index.chunks() {
        // Each key frame starts a chunk in the files of this crate.
        let first = cursor.next(&movie.index);
        for _ in 1..chunk.sample_count {
            cursor.next(&movie.index);
        }
        if let Some(first) = first.filter(|sample| sample.is_keyframe) {
            if has_other_parameter_sets(source, first.offset, first.len, &config)? {
                movie.track.set_format(h264::FORMAT_WITH_SETS);
                break;
            }
        }
    }
    Ok(())
}

/// Returns whether a sample begins with parameter sets that are not in `config`. Stops at invalid data.
fn has_other_parameter_sets<R: Read + Seek>(
    source: &mut Source<R>,
    mut offset: u64,
    len: u32,
    config: &h264::DecoderConfig,
) -> Result<bool> {
    let length_size = config.length_size();
    let end = offset + u64::from(len);
    let mut unit = Vec::new();
    loop {
        let start = offset + length_size as u64;
        if start >= end {
            return Ok(false);
        }
        let mut unit_len = [0; 8];
        source.read_at(offset, &mut unit_len[8 - length_size..])?;
        let unit_len = u64::from_be_bytes(unit_len);
        if unit_len == 0 || unit_len > end - start {
            return Ok(false);
        }
        let [first_byte] = source.read_array(start)?;
        match h264::is_parameter_set(first_byte) {
            None => return Ok(false),
            Some(false) => {}
            Some(true) => {
                source.read_to(start, unit_len, &mut unit)?;
                if !config.contains(&unit) {
                    return Ok(true);
                }
            }
        }
        offset = start + unit_len;
    }
}
