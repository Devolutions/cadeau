//! Copies of recordings without encoding them again: cuts, joins, repairs and other keys.

use std::cell::RefCell;
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::rc::Rc;

use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::{JsError, JsValue};
use xmf_media::Container;
use xmf_mp4::file::{CutStart, Layout, Movie, WriteError};
use xmf_webm::{
    convert_to_webm as convert_matroska, cut, join, split, Encryption, ParseError, Problem, ProblemKind, Reader,
    Recovery, RemuxError, RemuxOptions, SegmentHeader, SplitLimits, TrackEncoding, UnsupportedTracks,
};

use super::copy::{buffered, RecordingCopy, Times};
use super::js::{js_error, message, to_ms, to_ns, to_number};
use super::key::{key, random_u64};
use super::sink::Output;
use super::storage::{FileAccess, Input, RecordingSource};

#[wasm_bindgen(typescript_custom_section)]
const TYPES: &str = r"
/** Gives the output of a part, from its number, which starts at 1. */
export type PartOutput = (part: number) => FileAccess;
";

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(typescript_type = "PartOutput")]
    pub type PartOutput;
    #[wasm_bindgen(method, catch)]
    fn call(this: &PartOutput, this_arg: &JsValue, part: f64) -> Result<FileAccess, JsValue>;
}

fn open(source: RecordingSource) -> Result<Reader<Input>, JsError> {
    Reader::new_matroska(Input::new(source)?).map_err(js_error)
}

/// A file whose packets can be copied.
enum File {
    Matroska(Box<Reader<Input>>),
    Mp4(Box<Movie<Input>>),
}

impl File {
    fn open(source: RecordingSource) -> Result<Self, JsError> {
        let mut input = Input::new(source)?;
        let is_mp4 = matches!(Container::detect(&mut input), Ok(Container::Mp4));
        input.rewind().map_err(js_error)?;
        Ok(if is_mp4 {
            let reader = xmf_mp4::file::Reader::new(input).map_err(js_error)?;
            Self::Mp4(Box::new(reader.into_movie()))
        } else {
            Self::Matroska(Box::new(Reader::new_matroska(input).map_err(js_error)?))
        })
    }
}

/// Copies what is between two times of a WebM or MP4 file, in milliseconds. Without an end, this goes to the end.
///
/// The copy starts at the last key frame at or before the start. Its `times` are the start and the end in the original. It still has
/// a little of what is outside of the two times, so it must not be used to hide something.
///
/// With `exact`, an MP4 file tells players to start at the exact time. Browsers do it, but some players show what is before. WebM
/// files cannot do this, and it is then an error.
#[wasm_bindgen(js_name = cutRecording)]
pub fn cut_recording(
    source: RecordingSource,
    start: f64,
    end: Option<f64>,
    output: Option<FileAccess>,
    exact: Option<bool>,
) -> Result<RecordingCopy, JsError> {
    let (start_ns, end_ns) = (to_ns(start)?, end.map(to_ns).transpose()?);
    let is_exact = exact.unwrap_or(false);
    let (output, times) = match File::open(source)? {
        File::Matroska(_) if is_exact => return Err(JsError::new("only an MP4 file can start at an exact time")),
        File::Matroska(mut reader) => {
            let (output, part) = cut(&mut reader, start_ns, end_ns, buffered(output)?).map_err(js_error)?;
            (output, [part.start_ns, part.end_ns])
        }
        File::Mp4(mut movie) => {
            let start = if is_exact { CutStart::Exact } else { CutStart::KeyFrame };
            let part = movie
                .cut(start_ns, end_ns, start)
                .ok_or_else(|| JsError::new("there is nothing between the two times"))?;
            let output = movie.write(buffered(output)?, Layout::IndexFirst).map_err(js_error)?;
            (output, [part.start_ns, part.end_ns])
        }
    };
    Ok(RecordingCopy::from_buffered(output)?.with_parts([times]))
}

/// Puts WebM files one after the other, or MP4 files. They must have the same tracks. The `times` of the copy are the starts of the
/// files in it.
#[wasm_bindgen(js_name = joinRecordings)]
pub fn join_recordings(sources: Vec<RecordingSource>, output: Option<FileAccess>) -> Result<RecordingCopy, JsError> {
    let (mut readers, mut movies) = (Vec::new(), Vec::new());
    for source in sources {
        match File::open(source)? {
            File::Matroska(reader) => readers.push(*reader),
            File::Mp4(movie) => movies.push(*movie),
        }
    }
    if !readers.is_empty() && !movies.is_empty() {
        return Err(JsError::new("WebM and MP4 files cannot be in the same file"));
    }
    let mut movies = movies.into_iter();
    let (output, starts) = if let Some(mut joined) = movies.next() {
        let mut starts = vec![0];
        for movie in movies {
            starts.push(joined.duration_ns());
            joined.append(movie).map_err(js_error)?;
        }
        let output = joined.write(buffered(output)?, Layout::IndexFirst).map_err(js_error)?;
        (output, starts)
    } else {
        join(&mut readers, buffered(output)?).map_err(js_error)?
    };
    let mut copy = RecordingCopy::from_buffered(output)?;
    copy.times = starts.into_iter().map(to_ms).collect();
    Ok(copy)
}

/// Output that another function drops, and whose bytes are needed after.
#[derive(Debug, Clone)]
struct Shared(Rc<RefCell<BufWriter<Output>>>);

impl Shared {
    fn new(output: Output) -> Self {
        Self(Rc::new(RefCell::new(BufWriter::new(output))))
    }

    /// Returns `None` if there is another copy, or if the last bytes cannot be written.
    fn into_inner(self) -> Option<Output> {
        Rc::into_inner(self.0)?.into_inner().into_inner().ok()
    }
}

impl Write for Shared {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.borrow_mut().flush()
    }
}

impl Seek for Shared {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.0.borrow_mut().seek(position)
    }
}

/// The outputs of the parts.
struct Parts {
    outputs: Option<PartOutput>,
    written: Vec<Shared>,
    /// An error of the page, which is not one of the recording.
    refusal: Option<JsError>,
}

impl Parts {
    /// Returns `None` if the page gives no output. The reason is then in `refusal`.
    fn next(&mut self) -> Option<Shared> {
        #[allow(clippy::cast_precision_loss)] // There are not so many parts.
        let number = (self.written.len() + 1) as f64;
        let file = self
            .outputs
            .as_ref()
            .map(|outputs| outputs.call(&JsValue::UNDEFINED, number));
        let output = file
            .transpose()
            .map_err(|error| JsError::new(&message(&error)))
            .and_then(Output::new);
        match output {
            Ok(output) => {
                let output = Shared::new(output);
                self.written.push(output.clone());
                Some(output)
            }
            Err(error) => {
                self.refusal = Some(error);
                None
            }
        }
    }
}

/// Copies a WebM or MP4 file to several ones, each with at most a duration in milliseconds and a size in bytes.
///
/// A file starts at a key frame, and only goes over a limit if there is none before. The `times` of a copy are its start and its end in
/// the original.
#[wasm_bindgen(js_name = splitRecording)]
pub fn split_recording(
    source: RecordingSource,
    max_duration: Option<f64>,
    max_size: Option<f64>,
    outputs: Option<PartOutput>,
) -> Result<Vec<RecordingCopy>, JsError> {
    let max_duration_ns = max_duration.map(to_ns).transpose()?;
    let max_size = max_size.map(to_size).transpose()?;
    let mut files = Parts {
        outputs,
        written: Vec::new(),
        refusal: None,
    };
    let result: Result<Vec<Times>, JsError> = match File::open(source)? {
        File::Matroska(mut reader) => {
            let limits = SplitLimits {
                max_duration_ns,
                max_size,
            };
            split(&mut reader, limits, |_| files.next().ok_or(RemuxError::NothingToCopy))
                .map(|parts| parts.iter().map(|part| [part.start_ns, part.end_ns]).collect())
                .map_err(js_error)
        }
        File::Mp4(mut movie) => {
            let limits = xmf_mp4::file::SplitLimits {
                max_duration_ns,
                max_size,
            };
            movie
                .split(limits, |_| files.next().ok_or(WriteError::NoPackets))
                .map(|parts| parts.iter().map(|part| [part.start_ns, part.end_ns]).collect())
                .map_err(js_error)
        }
    };
    if let Some(error) = files.refusal {
        return Err(error);
    }
    let copies = files.written.into_iter().zip(result?).map(|(output, times)| {
        let output = output
            .into_inner()
            .ok_or_else(|| JsError::new("the end of a part cannot be written"))?;
        Ok(RecordingCopy::new(output).with_parts([times]))
    });
    copies.collect()
}

/// Copies a WebM or MP4 file, so that players can seek in it. This is for live recordings, and for those that were interrupted.
///
/// With `indexFirst`, a WebM file has its index at the start, so that a player can seek before it has the whole file. An MP4 file
/// always has it there.
#[wasm_bindgen(js_name = finishRecording)]
pub fn finish_recording(
    source: RecordingSource,
    index_first: bool,
    output: Option<FileAccess>,
) -> Result<RecordingCopy, JsError> {
    let mut input = Input::new(source)?;
    let output = buffered(output)?;
    RecordingCopy::from_buffered(match Container::detect(&mut input).map_err(js_error)? {
        Container::Mp4 => {
            let recording = xmf_mp4::Recording::parse(input).map_err(js_error)?;
            recording.remux(output).map_err(js_error)?
        }
        _ => {
            let mut options = RemuxOptions::default();
            options.keep_all = true;
            options.cues_first = index_first;
            let recording = xmf_webm::Recording::parse_with(input, options).map_err(js_error)?;
            recording.remux(output).map_err(js_error)?
        }
    })
}

/// Makes a WebM file from a Matroska file, without encoding anything again.
///
/// With `leaveOut`, the tracks that WebM cannot have are left out, and `notes` tells which ones. Otherwise, they are an error.
#[wasm_bindgen(js_name = matroskaToWebm)]
pub fn matroska_to_webm(
    source: RecordingSource,
    leave_out: bool,
    output: Option<FileAccess>,
) -> Result<RecordingCopy, JsError> {
    let unsupported = if leave_out {
        UnsupportedTracks::LeaveOut
    } else {
        UnsupportedTracks::Refuse
    };
    let mut reader = open(source)?;
    let (output, left_out) = convert_matroska(&mut reader, buffered(output)?, unsupported).map_err(js_error)?;
    let mut copy = RecordingCopy::from_buffered(output)?;
    let note = |track: xmf_webm::LeftOutTrack| {
        let codec = String::from_utf8_lossy(&track.codec_id).into_owned();
        format!("track {} is left out: {codec}", track.number)
    };
    copy.notes = left_out.into_iter().map(note).collect();
    Ok(copy)
}

/// Something wrong in a recording.
#[wasm_bindgen]
#[derive(Debug)]
pub struct RecordingProblem(Problem);

#[wasm_bindgen]
impl RecordingProblem {
    /// What is wrong: "unfinished", "truncated", "noIndex", "wrongIndex", "damagedHeader", "damagedData", "missingKeyframe",
    /// "wrongTime", "anotherRecording", "soundGap", "invalidPicture" or "extraBytes".
    #[wasm_bindgen(getter)]
    pub fn kind(&self) -> String {
        match self.0.kind {
            ProblemKind::Unfinished => "unfinished",
            ProblemKind::Truncated => "truncated",
            ProblemKind::NoIndex => "noIndex",
            ProblemKind::WrongIndex => "wrongIndex",
            ProblemKind::DamagedHeader => "damagedHeader",
            ProblemKind::DamagedData => "damagedData",
            ProblemKind::MissingKeyframe => "missingKeyframe",
            ProblemKind::WrongTime => "wrongTime",
            ProblemKind::AnotherRecording => "anotherRecording",
            ProblemKind::SoundGap => "soundGap",
            ProblemKind::InvalidPicture => "invalidPicture",
            ProblemKind::ExtraBytes => "extraBytes",
            _ => "other",
        }
        .to_owned()
    }

    /// Where it is in the file, in bytes.
    #[wasm_bindgen(getter)]
    pub fn offset(&self) -> f64 {
        to_number(self.0.offset)
    }

    /// How many bytes it is about, or 0 if it is only a place.
    #[wasm_bindgen(getter)]
    pub fn size(&self) -> f64 {
        to_number(self.0.size)
    }

    /// When it is in the recording, in milliseconds.
    #[wasm_bindgen(getter)]
    pub fn timestamp(&self) -> f64 {
        to_ms(self.0.time_ns)
    }

    /// How long it lasts in milliseconds, or 0 if this is not known.
    #[wasm_bindgen(getter)]
    pub fn duration(&self) -> f64 {
        to_ms(self.0.duration_ns)
    }
}

/// Tells what is wrong in a WebM file, without decoding its pictures.
#[wasm_bindgen(js_name = checkRecording)]
pub fn check_recording(source: RecordingSource) -> Result<Vec<RecordingProblem>, JsError> {
    let mut recovery = Recovery::new(Input::new(source)?).map_err(js_error)?;
    let problems = recovery.check().map_err(js_error)?;
    Ok(problems.into_iter().map(RecordingProblem).collect())
}

/// Copies what can be read of a WebM file. If its header is damaged, `sameSettings` is another recording with the same settings, whose
/// header is used. The `notes` tell what was wrong.
#[wasm_bindgen(js_name = repairRecording)]
pub fn repair_recording(
    source: RecordingSource,
    same_settings: Option<RecordingSource>,
    output: Option<FileAccess>,
) -> Result<RecordingCopy, JsError> {
    let input = Input::new(source)?;
    let recovery = match same_settings {
        Some(other) => Recovery::with_header_of(input, Input::new(other)?),
        None => Recovery::new(input),
    };
    let (output, problems) = recovery
        .map_err(js_error)?
        .repair(buffered(output)?)
        .map_err(js_error)?;
    let mut copy = RecordingCopy::from_buffered(output)?;
    let note = |problem: Problem| {
        let problem = RecordingProblem(problem);
        format!("{} at {} ms", problem.kind(), problem.timestamp())
    };
    copy.notes = problems.into_iter().map(note).collect();
    Ok(copy)
}

/// Copies a WebM file with another key. Without an old key, the file must not be encrypted, and without a new one, the copy is not.
///
/// A key has 16 bytes. The ID of the new one, from 1 to 64 bytes, is in the file, where anyone can read it. The other random numbers come
/// from `crypto.getRandomValues`.
#[wasm_bindgen(js_name = changeKey)]
pub fn change_key(
    source: RecordingSource,
    old_key: Option<Vec<u8>>,
    new_key: Option<Vec<u8>>,
    new_key_id: Option<Vec<u8>>,
    output: Option<FileAccess>,
) -> Result<RecordingCopy, JsError> {
    /// The same limit as in the native library.
    const MAX_ID_LEN: usize = 64;
    if old_key.is_none() && new_key.is_none() {
        return Err(JsError::new("there must be an old key or a new one"));
    }
    let old_key = old_key.as_deref().map(key).transpose()?;
    let new_key = new_key.as_deref().map(key).transpose()?;
    let mut options = RemuxOptions::default();
    options.keep_all = true;
    let mut recording = xmf_webm::Recording::parse_with(Input::new(source)?, options).map_err(js_error)?;
    let id = old_key_id(recording.header(), old_key.is_some()).map_err(js_error)?;
    if let (Some(id), Some(key)) = (id, old_key) {
        recording.add_cipher(&id, key);
    }
    if let Some(key) = new_key {
        let id = new_key_id.unwrap_or_default();
        if !(1..=MAX_ID_LEN).contains(&id.len()) {
            return Err(JsError::new("the ID of the new key must have from 1 to 64 bytes"));
        }
        recording.encrypt(Encryption::new(id), key, random_u64()?);
    }
    RecordingCopy::from_buffered(recording.remux(buffered(output)?).map_err(js_error)?)
}

/// Returns the ID of the key of a file. Fails unless there is one key for all the encrypted tracks, and the caller has it only if
/// there are some.
fn old_key_id(header: &SegmentHeader, has_key: bool) -> Result<Option<Vec<u8>>, ParseError> {
    let mut id: Option<&Vec<u8>> = None;
    for (index, track) in header.tracks.iter().enumerate() {
        let (Some(encryption), Some(number)) = (&track.encryption, header.track_number(index)) else {
            continue;
        };
        if !has_key || id.is_some_and(|id| *id != encryption.key_id) {
            return Err(ParseError::Encoded {
                track: number,
                encoding: TrackEncoding::Encrypted,
            });
        }
        id = Some(&encryption.key_id);
    }
    match header.track_number(0) {
        // The caller thinks that this file is encrypted.
        Some(track) if has_key && id.is_none() => Err(ParseError::WrongKey { track }),
        _ => Ok(id.cloned()),
    }
}

/// Converts a size, whose fraction is ignored.
fn to_size(value: f64) -> Result<u64, JsError> {
    /// The largest integer that JavaScript represents exactly.
    const MAX: f64 = 9_007_199_254_740_991.0;
    if !(0.0..=MAX).contains(&value) {
        return Err(JsError::new("the size is negative or too large"));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // It is in the range.
    let value = value as u64;
    Ok(value)
}
