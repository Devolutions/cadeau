//! Copies files from paths to others.

use std::path::{Path, PathBuf};
use std::{error, fmt, fs, io};

use super::edit::{CutStart, Mismatch, Part, SplitLimits};
use super::movie::{Layout, Movie, WriteError};
use super::reader::Reader;
use super::segments::SegmentOptions;
use crate::disk::{create, FileId, InputFile};
use crate::ParseError;

/// Error returned when a file cannot be copied to another one.
#[derive(Debug)]
#[non_exhaustive]
pub enum FileError {
    /// The input or the output file could not be opened.
    Open(io::Error),
    /// The input cannot be read.
    Parse(ParseError),
    /// The output cannot be written, or the input has something that cannot be copied.
    Write(WriteError),
    /// There is nothing to copy.
    Nothing,
    /// The file cannot come after the others.
    Mismatch(Mismatch),
    /// There is a key for a file that is not encrypted.
    NotEncrypted,
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open(_) => write!(f, "failed to open a file"),
            Self::Parse(_) => write!(f, "failed to read the file"),
            Self::Write(_) => write!(f, "failed to copy the file"),
            Self::Nothing => write!(f, "there is nothing to copy"),
            Self::Mismatch(_) => write!(f, "the files are too different"),
            Self::NotEncrypted => write!(f, "the file is not encrypted"),
        }
    }
}

impl error::Error for FileError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Open(error) => Some(error),
            Self::Parse(error) => Some(error),
            Self::Write(error) => Some(error),
            Self::Nothing | Self::NotEncrypted => None,
            Self::Mismatch(error) => Some(error),
        }
    }
}

impl From<ParseError> for FileError {
    fn from(error: ParseError) -> Self {
        Self::Parse(error)
    }
}

impl From<WriteError> for FileError {
    fn from(error: WriteError) -> Self {
        match error {
            WriteError::Read(error) => Self::Parse(error),
            WriteError::NoPackets => Self::Nothing,
            error => Self::Write(error),
        }
    }
}

/// Error returned when files cannot be joined.
#[derive(Debug)]
#[non_exhaustive]
pub struct JoinError {
    /// Position of the file that caused it, or `None` if it is not about one of them.
    pub input: Option<usize>,
    /// What happened.
    pub error: FileError,
}

impl fmt::Display for JoinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.input {
            Some(input) => write!(f, "cannot join file number {}", input + 1),
            None => write!(f, "cannot join the files"),
        }
    }
}

impl error::Error for JoinError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        Some(&self.error)
    }
}

/// How [`copy_file`] makes a file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct CopyOptions {
    /// Where the index is.
    pub layout: Layout,
    /// [Numbers](super::Track::id) of the tracks to copy, or nothing for all of them.
    pub tracks: Option<Vec<u32>>,
}

/// Copies the MP4 or QuickTime file at `input` to a file at `output`, which is created or replaced.
///
/// The input is never modified. The output is not touched when the input is invalid, when there is nothing to copy, or when it is
/// the same file. When the copy fails later, the output is left incomplete. The same goes for the other functions.
///
/// # Errors
///
/// - [`FileError::Open`] when a file cannot be opened, or when both paths lead to the same file. On Windows, this includes an
///   input that is open for writing elsewhere.
/// - The cases of [`Reader::new`] and [`Movie::write`].
pub fn copy_file(input: impl AsRef<Path>, output: impl AsRef<Path>, options: &CopyOptions) -> Result<(), FileError> {
    copy_file_changed(input, output, options, |_| Ok(()))
}

/// Does the same as [`copy_file`], after `change` has changed the movie, such as its tags or its [encryption](Movie::encrypt). An error of
/// `change` stops the copy before the output is touched.
///
/// # Errors
///
/// Those of [`copy_file`] and of `change`.
pub fn copy_file_changed(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    options: &CopyOptions,
    change: impl FnOnce(&mut Movie<fs::File>) -> Result<(), FileError>,
) -> Result<(), FileError> {
    let (mut movie, id) = open(input.as_ref())?;
    change(&mut movie)?;
    if let Some(ids) = &options.tracks {
        movie.retain_tracks(|track| ids.contains(&track.id));
    }
    movie.check()?;
    let output = id.create_other(output.as_ref()).map_err(FileError::Open)?;
    movie.write(output, options.layout)?;
    Ok(())
}

/// Copies what is between two times of a file, in nanoseconds. The index of the copy is at the start.
///
/// This is [`Movie::cut`] for files.
///
/// # Errors
///
/// Fails in the same cases as [`copy_file`]. [`FileError::Nothing`] means that there is nothing between the times.
pub fn cut_file(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    start_ns: u64,
    end_ns: Option<u64>,
    start: CutStart,
) -> Result<Part, FileError> {
    let (mut movie, id) = open(input.as_ref())?;
    movie.check()?;
    let part = movie.cut(start_ns, end_ns, start).ok_or(FileError::Nothing)?;
    let output = id.create_other(output.as_ref()).map_err(FileError::Open)?;
    movie.write(output, Layout::IndexFirst)?;
    Ok(part)
}

/// Copies files one after the other to a file at `output`. Returns the time at which each of them starts in it, in nanoseconds. The
/// index of the copy is at the start.
///
/// This is [`Movie::append`] for files.
///
/// # Errors
///
/// Fails in the same cases as [`copy_file`], when a file cannot follow the previous ones, and when there is no file.
pub fn join_files<P: AsRef<Path>>(inputs: &[P], output: impl AsRef<Path>) -> Result<Vec<u64>, JoinError> {
    let mut starts = Vec::with_capacity(inputs.len());
    let mut ids = Vec::with_capacity(inputs.len());
    let mut joined: Option<Movie<fs::File>> = None;
    for (index, path) in inputs.iter().enumerate() {
        let mut append = || {
            let (movie, id) = open(path.as_ref())?;
            movie.check()?;
            ids.push(id);
            if let Some(joined) = &mut joined {
                starts.push(joined.duration_ns());
                return joined.append(movie).map_err(FileError::Mismatch);
            }
            starts.push(0);
            joined = Some(movie);
            Ok(())
        };
        append().map_err(|error| JoinError {
            input: Some(index),
            error,
        })?;
    }
    let write = || {
        let mut movie = joined.ok_or(FileError::Nothing)?;
        movie.check()?;
        for id in &ids {
            id.check_is_other(output.as_ref()).map_err(FileError::Open)?;
        }
        let output = create(output.as_ref()).map_err(FileError::Open)?;
        movie.write(output, Layout::IndexFirst)?;
        Ok(starts)
    };
    write().map_err(|error| JoinError { input: None, error })
}

/// Splits a file in several ones. `path` returns the path of each of them from its number, which starts at 1.
///
/// This is [`Movie::split`] for files.
///
/// # Errors
///
/// Fails in the same cases as [`copy_file`]. The files that were made before the error stay.
pub fn split_file(
    input: impl AsRef<Path>,
    limits: SplitLimits,
    mut path: impl FnMut(usize) -> PathBuf,
) -> Result<Vec<Part>, FileError> {
    let (mut movie, id) = open(input.as_ref())?;
    let mut failure = None;
    let parts = movie.split(limits, |number| {
        id.create_other(&path(number)).map_err(|error| {
            let kind = error.kind();
            failure = Some(error);
            WriteError::Write(kind.into())
        })
    });
    match failure {
        Some(error) => Err(FileError::Open(error)),
        None => Ok(parts?),
    }
}

/// Writes a file as many small ones for HLS and DASH, in `folder`, which is created if it does not exist. Returns the numbers of the tracks that are
/// left out.
///
/// This is [`Movie::write_segments`] for files. Those that have the same names are replaced, and others stay.
///
/// # Errors
///
/// Fails in the same cases as [`copy_file`]. The files that were made before the error stay.
pub fn segment_file(
    input: impl AsRef<Path>,
    folder: impl AsRef<Path>,
    options: &SegmentOptions,
) -> Result<Vec<u32>, FileError> {
    let (mut movie, id) = open(input.as_ref())?;
    let folder = folder.as_ref();
    fs::create_dir_all(folder).map_err(FileError::Open)?;
    let mut failure = None;
    let left_out = movie.write_segments(options, |name| {
        id.create_other(&folder.join(name)).map_err(|error| {
            let kind = error.kind();
            failure = Some(error);
            kind.into()
        })
    });
    match failure {
        Some(error) => Err(FileError::Open(error)),
        None => Ok(left_out?),
    }
}

fn open(path: &Path) -> Result<(Movie<fs::File>, FileId), FileError> {
    let InputFile { file, id } = InputFile::open(path).map_err(FileError::Open)?;
    Ok((Reader::new(file)?.into_movie(), id))
}
