//! Cuts, joins and splits recordings without encoding them again.
//!
//! The times of Opus need care. The first samples of a track are not played: its delay tells how many, and a block is thus
//! played earlier than its timestamp by that much. "Played" times are those without the delay, and can be negative.

mod checksum;
mod clock;
mod convert;
mod copy;
mod cut;
mod in_place;
mod join;
mod repair;
mod scan;
mod shorten;
mod sorter;
mod split;

use std::ffi::OsStr;
use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::{error, fmt};

pub use checksum::check_checksums;
pub use convert::{convert_to_webm, left_out_of_webm, UnsupportedTracks};
pub use copy::{copy_header, CopyWriter};
pub use cut::cut;
pub use in_place::{ChangeError, Changes};
pub use join::join;
pub use repair::{Problem, ProblemKind, Recovery};
pub use shorten::shorten;
pub use split::{split, SplitLimits};

use self::repair::Judge;
use crate::header::{SegmentHeader, Track};
use crate::metadata::{SimpleTag, Tag};
use crate::reader::{AnyReader, Packet, Reader};
use crate::remux::{open_input, LeftOutTrack, RemuxError};
use crate::{ParseError, TrackEncoding, ZlibDecoder};

/// Part of a recording that was copied, or removed. The times are those of the recording, in nanoseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Part {
    /// Where it starts. For a copy, this is the time of its first frame, and the origin of its times.
    pub start_ns: u64,
    /// Where it ends.
    pub end_ns: u64,
}

/// Error returned when recordings cannot be joined.
#[derive(Debug)]
#[non_exhaustive]
pub struct JoinError {
    /// Position of the recording that caused it, or `None` if it is the output.
    pub input: Option<usize>,
    /// What happened.
    pub error: RemuxError,
}

impl fmt::Display for JoinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.input {
            Some(input) => write!(f, "cannot join recording number {}", input + 1),
            None => write!(f, "cannot write the joined recording"),
        }
    }
}

impl error::Error for JoinError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        Some(&self.error)
    }
}

/// What the functions for files keep. By default, it is what WebM allows, as with [`Reader::new`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct FileOptions {
    /// Keeps all that a Matroska file has, as with [`Reader::new_complete`]. The copy is then a Matroska file too, so its name should
    /// end with `.mkv`, `.mka` or `.mks`. This changes nothing for a WebM file.
    pub keep_matroska: bool,
}

impl FileOptions {
    /// Chooses to [keep all](Self::keep_matroska) when the name of the output is one of a Matroska file.
    pub fn from_output(path: impl AsRef<Path>) -> Self {
        let extension = path.as_ref().extension();
        let is_matroska = |extension: &OsStr| {
            ["mkv", "mka", "mks", "mk3d"]
                .iter()
                .any(|name| extension.eq_ignore_ascii_case(name))
        };
        Self {
            keep_matroska: extension.is_some_and(is_matroska),
        }
    }

    fn open(self, file: File) -> Result<Reader<File>, ParseError> {
        if self.keep_matroska {
            Reader::new_complete(file)
        } else {
            Reader::new(file)
        }
    }
}

/// Copies what is between two times of the recording at `input` to a file at `output`, which is created or replaced.
///
/// This is [`cut`] for files. The input is never modified. The output is not touched when the input is invalid, when there is
/// nothing to copy, or when it is the same file. When the copy fails later, the output is left incomplete.
///
/// # Errors
///
/// - [`RemuxError::Open`] when a file cannot be opened, or when both paths lead to the same file. On Windows, this
///   includes an input that is open for writing elsewhere.
/// - The cases listed by [`cut`] and [`Reader::new`].
pub fn cut_file(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    start_ns: u64,
    end_ns: Option<u64>,
) -> Result<Part, RemuxError> {
    cut_file_with(input, output, start_ns, end_ns, FileOptions::default())
}

/// Does the same as [`cut_file`], with options.
///
/// # Errors
///
/// Fails in the same cases as [`cut_file`].
pub fn cut_file_with(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    start_ns: u64,
    end_ns: Option<u64>,
    options: FileOptions,
) -> Result<Part, RemuxError> {
    let input = InputFile::open(input.as_ref())?;
    let mut reader = options.open(input.file)?;
    reader.set_raw(true);
    let plan = cut::Plan::new(&mut reader, start_ns, end_ns)?;
    let output = input.id.create_other(output.as_ref())?;
    plan.write(&mut reader, output).map(|(_, part)| part)
}

/// Writes the recording at `input` again as a WebM file at `output`, which is created or replaced. Returns the tracks that were
/// left out.
///
/// This is [`convert_to_webm`] for files. `zlib` reads tracks that are compressed. The input is never modified. The output is not
/// touched when a track is refused, when there is nothing to copy, or when it is the same file. When the copy fails later, the
/// output is left incomplete.
///
/// # Errors
///
/// - [`RemuxError::Open`] when a file cannot be opened, or when both paths lead to the same file. On Windows, this
///   includes an input that is open for writing elsewhere.
/// - The cases listed by [`convert_to_webm`] and [`Reader::new`].
pub fn convert_file_to_webm(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    unsupported: UnsupportedTracks,
    zlib: impl ZlibDecoder + Send + Sync + 'static,
) -> Result<Vec<LeftOutTrack>, RemuxError> {
    let input = InputFile::open(input.as_ref())?;
    let mut reader = Reader::new_matroska(input.file)?;
    reader.set_zlib_decoder(zlib);
    let plan = convert::Plan::new(&mut reader, unsupported)?;
    let output = input.id.create_other(output.as_ref())?;
    plan.write(&mut reader, output).map(|(_, left_out)| left_out)
}

/// Writes recordings one after the other in a file at `output`, which is created or replaced.
///
/// This is [`join`] for files. Returns the time at which each of them starts in the output, in nanoseconds. The inputs are never
/// modified. The output is not touched when they cannot be joined, or when it is one of them. When the copy fails later, the
/// output is left incomplete.
///
/// # Errors
///
/// - [`RemuxError::Open`] when a file cannot be opened, or when the output is also an input. On Windows, this includes an
///   input that is open for writing elsewhere.
/// - The cases listed by [`join`] and [`Reader::new`].
pub fn join_files<P: AsRef<Path>>(inputs: &[P], output: impl AsRef<Path>) -> Result<Vec<u64>, JoinError> {
    join_files_with(inputs, output, FileOptions::default())
}

/// Does the same as [`join_files`], with options.
///
/// # Errors
///
/// Fails in the same cases as [`join_files`].
pub fn join_files_with<P: AsRef<Path>>(
    inputs: &[P],
    output: impl AsRef<Path>,
    options: FileOptions,
) -> Result<Vec<u64>, JoinError> {
    let mut readers = Vec::with_capacity(inputs.len());
    let mut ids = Vec::with_capacity(inputs.len());
    for (index, path) in inputs.iter().enumerate() {
        let open = || {
            let input = InputFile::open(path.as_ref())?;
            let mut reader = options.open(input.file)?;
            reader.set_raw(true);
            Ok((reader, input.id))
        };
        let (reader, id) = open().map_err(|error| JoinError {
            input: Some(index),
            error,
        })?;
        readers.push(reader);
        ids.push(id);
    }
    let mut readers: Vec<_> = readers.iter_mut().map(Reader::as_dyn).collect();
    let plan = join::Plan::new(&mut readers)?;
    let to_error = |error| JoinError { input: None, error };
    for id in &ids {
        id.check_is_other(output.as_ref()).map_err(to_error)?;
    }
    let output = create(output.as_ref()).map_err(to_error)?;
    plan.write(&mut readers, output).map(|(_, starts)| starts)
}

/// Splits the recording at `input` in several files, which are created or replaced.
///
/// This is [`split`] for files. `path` returns the path of each file from its number, which starts at 1. The input is never
/// modified.
///
/// # Errors
///
/// - [`RemuxError::Open`] when a file cannot be opened, or when a path leads to the input. On Windows, this includes an
///   input that is open for writing elsewhere.
/// - The cases listed by [`split`] and [`Reader::new`]. The files that were made before the error stay.
pub fn split_file(
    input: impl AsRef<Path>,
    limits: SplitLimits,
    path: impl FnMut(usize) -> PathBuf,
) -> Result<Vec<Part>, RemuxError> {
    split_file_with(input, limits, path, FileOptions::default())
}

/// Does the same as [`split_file`], with options.
///
/// # Errors
///
/// Fails in the same cases as [`split_file`].
pub fn split_file_with(
    input: impl AsRef<Path>,
    limits: SplitLimits,
    mut path: impl FnMut(usize) -> PathBuf,
    options: FileOptions,
) -> Result<Vec<Part>, RemuxError> {
    let input = InputFile::open(input.as_ref())?;
    let mut reader = options.open(input.file)?;
    split(&mut reader, limits, |number| input.id.create_other(&path(number)))
}

/// Tells what is wrong in the recording at `path`, without changing it.
///
/// This is [`Recovery::check`] for files. An empty list means that nothing is wrong.
///
/// # Errors
///
/// - [`RemuxError::Open`] when the file cannot be opened. On Windows, this includes a file that is open for writing elsewhere.
/// - The cases listed by [`Recovery::new`].
pub fn check_file(path: impl AsRef<Path>) -> Result<Vec<Problem>, RemuxError> {
    Recovery::new(InputFile::open(path.as_ref())?.file)?.check()
}

/// Copies what can be read of the recording at `input` to a file at `output`, which is created or replaced. Returns what is wrong
/// in the input.
///
/// This is [`Recovery::repair`] for files. The input is never modified. The output is not touched when there is nothing to copy,
/// or when it is one of the other files. When the copy fails later, the output is left incomplete.
///
/// `header` is another recording with the same settings, in case the header of this one is lost: see
/// [`Recovery::with_header_of`].
///
/// # Errors
///
/// - [`RemuxError::Open`] when a file cannot be opened, or when the output is also an input. On Windows, this includes an
///   input that is open for writing elsewhere.
/// - The cases listed by [`Recovery::with_header_of`] and [`Recovery::repair`].
pub fn repair_file(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    header: Option<&Path>,
) -> Result<Vec<Problem>, RemuxError> {
    repair_file_with(
        input,
        output,
        header,
        FileOptions::default(),
        InvalidPictures::Unchecked,
    )
}

/// What to do with the pictures that cannot be decoded, when repairing a file.
#[non_exhaustive]
pub enum InvalidPictures<'a> {
    /// They are not looked for.
    Unchecked,
    /// They are found, and copied. The function returns `true` for the packets that can be decoded.
    Find(&'a mut dyn FnMut(&Track, Packet<'_>) -> bool),
    /// They are found, and left out.
    LeaveOut(&'a mut dyn FnMut(&Track, Packet<'_>) -> bool),
}

/// Same as [`repair_file`], with a function that decodes the pictures, like for [`Recovery::check_pictures`].
///
/// # Errors
///
/// Fails in the same cases as [`repair_file`].
pub fn repair_file_and_check_pictures(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    header: Option<&Path>,
    mut is_right: impl FnMut(&Track, Packet<'_>) -> bool,
) -> Result<Vec<Problem>, RemuxError> {
    let pictures = InvalidPictures::Find(&mut is_right);
    repair_file_with(input, output, header, FileOptions::default(), pictures)
}

/// Same as [`repair_file_and_check_pictures`], without the pictures that are damaged, like
/// [`Recovery::repair_without_invalid_pictures`].
///
/// # Errors
///
/// Fails in the same cases as [`repair_file`]. The output is incomplete when all the pictures are damaged and there is nothing else.
pub fn repair_file_without_invalid_pictures(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    header: Option<&Path>,
    mut is_right: impl FnMut(&Track, Packet<'_>) -> bool,
) -> Result<Vec<Problem>, RemuxError> {
    let pictures = InvalidPictures::LeaveOut(&mut is_right);
    repair_file_with(input, output, header, FileOptions::default(), pictures)
}

/// Does the same as [`repair_file`], [`repair_file_and_check_pictures`] or [`repair_file_without_invalid_pictures`], with options.
///
/// With another recording for its header, this only keeps what WebM allows.
///
/// # Errors
///
/// Fails in the same cases as [`repair_file`].
pub fn repair_file_with(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    header: Option<&Path>,
    options: FileOptions,
    pictures: InvalidPictures<'_>,
) -> Result<Vec<Problem>, RemuxError> {
    let (input, output) = (input.as_ref(), output.as_ref());
    let judge = match pictures {
        InvalidPictures::Unchecked => None,
        InvalidPictures::Find(is_right) => Some(Judge::that_keeps(is_right)),
        InvalidPictures::LeaveOut(is_right) => Some(Judge::that_leaves_out(is_right)),
    };
    let input = InputFile::open(input)?;
    // On Windows, creating the output only fails for the files that are still open.
    let header = header.map(InputFile::open).transpose()?;
    let mut recovery = match &header {
        Some(header) => Recovery::with_header_of(input.file, &header.file)?,
        None if options.keep_matroska => Recovery::new_complete(input.file)?,
        None => Recovery::new(input.file)?,
    };
    recovery.prepare()?;
    if let Some(header) = &header {
        header.id.check_is_other(output)?;
    }
    let output = input.id.create_other(output)?;
    recovery.write(output, judge).map(|(_, problems)| problems)
}

/// Copies the recording at `input` to a file at `output`, which is created or replaced, with still parts that last
/// `max_pause_ns` at most. Returns the parts that were removed.
///
/// This is [`shorten`] for files, which tells what `is_active` does. The input is never modified. The output is not touched
/// when there is nothing to copy, or when it is the same file. When the copy fails later, the output is left incomplete.
///
/// # Errors
///
/// - [`RemuxError::Open`] when a file cannot be opened, or when both paths lead to the same file. On Windows, this
///   includes an input that is open for writing elsewhere.
/// - The cases listed by [`shorten`] and [`Reader::new`].
pub fn shorten_file(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    max_pause_ns: u64,
    is_active: impl FnMut(&Track, Packet<'_>) -> bool,
) -> Result<Vec<Part>, RemuxError> {
    shorten_file_with(input, output, max_pause_ns, is_active, FileOptions::default())
}

/// Does the same as [`shorten_file`], with options.
///
/// # Errors
///
/// Fails in the same cases as [`shorten_file`].
pub fn shorten_file_with(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    max_pause_ns: u64,
    mut is_active: impl FnMut(&Track, Packet<'_>) -> bool,
    options: FileOptions,
) -> Result<Vec<Part>, RemuxError> {
    let input = InputFile::open(input.as_ref())?;
    let mut reader = options.open(input.file)?;
    let plan = shorten::Plan::new(&mut reader, max_pause_ns, &mut is_active)?;
    let output = input.id.create_other(output.as_ref())?;
    plan.write(&mut reader, output).map(|(_, removed)| removed)
}

pub(crate) struct InputFile {
    pub(crate) file: File,
    pub(crate) id: FileId,
}

/// What tells whether another path leads to the same file. On Windows, creating that file fails anyway while it is open.
pub(crate) struct FileId {
    #[cfg(unix)]
    metadata: std::fs::Metadata,
}

impl InputFile {
    pub(crate) fn open(path: &Path) -> Result<Self, RemuxError> {
        let file = open_input(path).map_err(RemuxError::Open)?;
        let id = FileId {
            #[cfg(unix)]
            metadata: file.metadata().map_err(RemuxError::Open)?,
        };
        Ok(Self { file, id })
    }
}

impl FileId {
    #[cfg_attr(not(unix), allow(clippy::unused_self, clippy::unnecessary_wraps))]
    fn check_is_other(&self, path: &Path) -> Result<(), RemuxError> {
        #[cfg(unix)]
        crate::remux::check_is_another_file(&self.metadata, path).map_err(RemuxError::Open)?;
        let _ = path;
        Ok(())
    }

    pub(crate) fn create_other(&self, path: &Path) -> Result<BufWriter<File>, RemuxError> {
        self.check_is_other(path)?;
        create(path)
    }
}

/// The muxer flushes the output when it finalizes the file.
fn create(path: &Path) -> Result<BufWriter<File>, RemuxError> {
    File::create(path).map(BufWriter::new).map_err(RemuxError::Open)
}

/// Reads the encrypted frames as they are in the file during a copy.
fn copy_encrypted<T>(reader: &mut AnyReader<'_>, copy: impl FnOnce(&mut AnyReader<'_>) -> T) -> T {
    reader.set_raw(true);
    let result = copy(reader);
    reader.set_raw(false);
    result
}

/// Fails if a track is encrypted, even if the reader has the key.
fn check_is_clear(reader: &AnyReader<'_>) -> Result<(), ParseError> {
    let header = reader.header();
    let is_encrypted = |track: &Track| track.encryption.is_some();
    let track = header.tracks.iter().position(is_encrypted);
    match track.and_then(|index| header.track_number(index)) {
        Some(track) => Err(ParseError::Encoded {
            track,
            encoding: TrackEncoding::Encrypted,
        }),
        None => Ok(()),
    }
}

/// Fails if a track cannot be read.
fn check_tracks(reader: &AnyReader<'_>) -> Result<(), ParseError> {
    let header = reader.header();
    let tracks = (0..header.tracks.len()).filter_map(|index| header.track_number(index));
    for track in tracks {
        // Some of the functions need the size or the first bytes of a frame without the rest.
        let zlib = Some(TrackEncoding::Compressed).filter(|_| reader.is_decompressed(track));
        if let Some(encoding) = reader.track_encoding(track).or(zlib) {
            return Err(ParseError::Encoded { track, encoding });
        }
    }
    Ok(())
}

/// Enables the tracks at the positions for which `is_enabled` returns `true`, and disables the others. The signatures are never
/// enabled.
fn enable_tracks(reader: &mut AnyReader<'_>, is_enabled: impl Fn(&SegmentHeader, usize) -> bool) {
    for index in 0..reader.header().tracks.len() {
        if let Some(track) = reader.header().track_number(index) {
            let is_signatures = reader.header().signature_track() == Some(track);
            let is_enabled = !is_signatures && is_enabled(reader.header(), index);
            reader.set_track_enabled(track, is_enabled);
        }
    }
}

/// Goes over a damaged part of the file, like when remuxing. The reader continues after it, or stops.
fn ignore_damage(error: ParseError) -> Result<(), ParseError> {
    match error {
        ParseError::Invalid { .. } => Ok(()),
        error => Err(error),
    }
}

/// Gives a copy the same details in its index as the recording.
fn keep_index_style(header: &mut SegmentHeader, reader: &mut AnyReader<'_>) -> Result<(), ParseError> {
    let style = reader.index_style()?;
    header.has_detailed_cues |= style.has_detailed_cues;
    header.has_previous_sizes |= style.has_previous_sizes;
    Ok(())
}

/// Sets what is the same for all the copies that change something.
fn prepare_header(header: &mut SegmentHeader) {
    header.has_only_keyframe_cues = true;
    header.has_sorted_blocks = true;
    header.has_event_list = true;
    header.remove_signatures();
    header.remove_ids();
    for tag in &mut header.tags {
        remove_statistics(&mut tag.simple_tags);
    }
    header.tags.retain(|tag| !tag.simple_tags.is_empty());
}

/// Removes the tags of FFmpeg and mkvmerge that would be wrong for a file with other frames.
fn remove_statistics(tags: &mut Vec<SimpleTag>) {
    let is_statistic = |tag: &SimpleTag| {
        let name = tag.name.as_slice();
        name.starts_with(b"_STATISTICS_")
            || [&b"BPS"[..], b"DURATION", b"NUMBER_OF_FRAMES", b"NUMBER_OF_BYTES"].contains(&name)
    };
    tags.retain(|tag| !is_statistic(tag));
}

/// Changes what tags are about. Those that are not about anything anymore are removed.
fn retarget(
    tags: impl IntoIterator<Item = Tag>,
    target: impl Fn(crate::TagTarget) -> Option<crate::TagTarget>,
) -> Vec<Tag> {
    let retarget = |mut tag: Tag| {
        let has_target = !tag.targets.is_empty();
        tag.targets = tag.targets.into_iter().filter_map(&target).collect();
        (!has_target || !tag.targets.is_empty()).then_some(tag)
    };
    tags.into_iter().filter_map(retarget).collect()
}

/// Converts a time so that it can be compared with those that may be negative. The reader has no larger time.
fn signed(time_ns: u64) -> i64 {
    i64::try_from(time_ns).unwrap_or(i64::MAX)
}

/// Converts a time that is not negative, unless it was rounded.
fn unsigned(time_ns: i64) -> u64 {
    u64::try_from(time_ns).unwrap_or(0)
}
