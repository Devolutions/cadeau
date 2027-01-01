//! Finds what is wrong in a recording, and copies what can be read.

use std::collections::BTreeSet;
use std::io::{Read, Seek, Write};
use std::mem;

use super::clock::SoundClock;
use super::scan::{is_block_at, scan, search, Layout, Scan, ScannedCluster};
use super::sorter::{Output, OwnedFrame};
use super::{check_tracks, prepare_header};
use crate::av1::Av1Config;
use crate::encryption::has_frame_header;
use crate::header::{CodecId, Dimensions, SegmentHeader, Track, TrackSettings, VideoSettings};
use crate::mux::Frame;
use crate::order::can_reorder;
use crate::parse::{
    read_cues, read_header, valid, AnySource, Detail, FrameRange, Input, InputHeader, InputTrack, ParseError, Source,
};
use crate::reader::{AnyReader, BlockInfo, Cursor, Packet, Reader};
use crate::remux::{Mismatch, RemuxError};
use crate::vp9::Vp9Config;

/// Shorter holes in the sound are normal: an encoder can leave out up to 400 ms of silence.
const MIN_SOUND_GAP_NS: u64 = 500_000_000;

/// How late a frame can be compared with those of the other tracks, for files that are not sorted. FFmpeg allows as much.
const REPAIR_WINDOW_NS: u64 = 10_000_000_000;

/// How much of an Opus packet tells its duration.
const OPUS_START_LEN: usize = 2;

/// What is wrong in a recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ProblemKind {
    /// The recording has no duration and no index. This is normal for a live recording, and for one that was interrupted.
    Unfinished,
    /// The end is missing.
    Truncated,
    /// The recording is finished, but has no index. Players can be slow to seek.
    NoIndex,
    /// The index does not lead to the right frames.
    WrongIndex,
    /// The header cannot be read, or not completely.
    DamagedHeader,
    /// A part cannot be read. Its size is 0 when only a size in the file is wrong, and nothing is lost.
    DamagedData,
    /// Pictures cannot be decoded, since what they need is lost.
    MissingKeyframe,
    /// Timestamps go back, or are wrong. The duration tells by how much.
    WrongTime,
    /// Another recording starts, or the time starts again. The copy stops there.
    AnotherRecording,
    /// There is no sound for a while. Players can stop there.
    SoundGap,
    /// Pictures are damaged. Only the caller can tell this.
    InvalidPicture,
    /// There is something after the end. Players ignore it.
    ExtraBytes,
    /// The checksum of an element is not the one of its content. Only [`check_checksums`](crate::check_checksums) finds this.
    WrongChecksum,
}

/// Something wrong at a place of a recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Problem {
    /// What is wrong.
    pub kind: ProblemKind,
    /// Where it is in the file.
    pub offset: u64,
    /// How many bytes it is about, or 0 if it is only a place.
    pub size: u64,
    /// When it is in the recording.
    pub time_ns: u64,
    /// How long it lasts, or 0 if this is not known.
    pub duration_ns: u64,
}

impl Problem {
    pub(super) fn new(kind: ProblemKind, offset: u64, size: u64, time_ns: u64) -> Self {
        Self {
            kind,
            offset,
            size,
            time_ns,
            duration_ns: 0,
        }
    }

    /// Sets when it ends.
    pub(super) fn until(self, end_ns: u64) -> Self {
        Self {
            duration_ns: end_ns.saturating_sub(self.time_ns),
            ..self
        }
    }
}

/// Reads a recording that may be damaged, tells what is wrong, and copies the rest.
///
/// After a part that is damaged, this goes on at the next cluster that makes sense. What is lost is thus usually up to the next
/// keyframe.
///
/// # Examples
///
/// ```no_run
/// use std::fs::File;
///
/// use xmf_webm::Recovery;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let mut recovery = Recovery::new(File::open("damaged.webm")?)?;
/// for problem in recovery.check()? {
///     println!("{:?} at {} s", problem.kind, problem.time_ns / 1_000_000_000);
/// }
/// recovery.repair(File::create("repaired.webm")?)?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct Recovery<R> {
    /// What can be read, or the position and the reason of the error in the header.
    content: Result<Content<R>, (u64, &'static str)>,
    /// Problems of the structure of the file.
    problems: Vec<Problem>,
}

#[derive(Debug)]
struct Content<R: ?Sized> {
    clusters: Vec<ScannedCluster>,
    wrong_times: BTreeSet<u64>,
    /// Duration that the file tells, if its end is there.
    duration_ns: Option<u64>,
    /// Whether something before the first cluster is lost, which can be another one.
    is_start_lost: bool,
    // The last one, for `AnyContent`.
    reader: Reader<R>,
}

/// Content of any file. See [`AnyReader`].
type AnyContent<'input> = Content<dyn Input + 'input>;

/// What a file has, before its frames are read.
struct Survey {
    /// The header, or the position and the reason of the error in it.
    input: Result<InputHeader, (u64, &'static str)>,
    /// Whether the header is the one of another recording.
    is_guess: bool,
    scan: Scan,
    problems: Vec<Problem>,
}

impl Survey {
    fn new(source: &mut AnySource<'_>, other: Option<InputHeader>, detail: Detail) -> Result<Self, RemuxError> {
        let mut problems = Vec::new();
        let mut is_guess = false;
        let (mut header, start) = match read_header(source, detail) {
            Ok(mut header) if has_tracks(&header) => {
                if let Some(other) = other {
                    complete_tracks(&mut header.tracks, other.tracks)?;
                }
                let start = header.clusters_position();
                (header, start)
            }
            Err(ParseError::Io(error)) => return Err(ParseError::Io(error).into()),
            result => {
                let error = result
                    .err()
                    .unwrap_or_else(|| ParseError::invalid(0, "there are no tracks"));
                let Some(start) = first_cluster(source)? else {
                    return Err(error.into());
                };
                let (offset, reason) = match error {
                    ParseError::Invalid { offset, reason } => (offset, reason),
                    ParseError::Truncated { offset } => (offset, "the header is incomplete"),
                    _ => (0, "the header cannot be read"),
                };
                let size = start.saturating_sub(offset);
                problems.push(Problem::new(ProblemKind::DamagedHeader, offset, size, 0));
                let found = InputHeader::find(source, start, detail)?.filter(has_tracks);
                let header = match (found, other) {
                    (Some(mut found), Some(other)) => {
                        complete_tracks(&mut found.tracks, other.tracks)?;
                        found
                    }
                    (Some(found), None) => found,
                    (None, Some(other)) => {
                        is_guess = true;
                        other.with_only_tracks()
                    }
                    (None, None) => {
                        return Ok(Self {
                            input: Err((offset, reason)),
                            is_guess,
                            scan: Scan::default(),
                            problems,
                        })
                    }
                };
                (header, start)
            }
        };

        let is_reordered = |track: &&InputTrack| track.description.as_ref().is_some_and(can_reorder);
        let layout = Layout {
            start,
            stop: header.segment_stop(),
            timecode_scale_ns: header.info.timecode_scale_ns,
            tracks: Some(header.tracks.iter().map(|track| track.number).collect()),
            reordered_tracks: header
                .tracks
                .iter()
                .filter(is_reordered)
                .map(|track| track.number)
                .collect(),
        };
        let mut scan = scan(source, &layout)?;
        problems.append(&mut scan.problems);
        problems.extend(correct_times(&mut scan.clusters, &layout));

        let has_header = problems
            .iter()
            .all(|problem| problem.kind != ProblemKind::DamagedHeader);
        // The end can be there although the size of the file is wrong.
        scan.has_end |= scan.cues.is_some();
        if has_header && header.is_unfinished {
            problems.insert(0, Problem::new(ProblemKind::Unfinished, 0, 0, 0));
        } else if has_header && scan.has_end {
            problems.extend(check_index(source, &header, scan.cues, &scan.clusters, &layout)?);
        } else if has_header
            && !problems
                .iter()
                .any(|problem| problem.offset + problem.size == source.len())
        {
            let last_ns = scan.clusters.last().map_or(0, |cluster| layout.to_ns(cluster.last));
            problems.push(Problem::new(ProblemKind::Truncated, source.len(), 0, last_ns));
        }

        let mut metadata: BTreeSet<_> = mem::take(&mut header.later_positions).into_iter().collect();
        metadata.extend(mem::take(&mut scan.metadata));
        for position in metadata {
            header.read_later(source, position)?;
        }
        header.forget_end();
        Ok(Self {
            input: Ok(header),
            is_guess,
            scan,
            problems,
        })
    }
}

/// Tells whether a picture can be decoded.
type IsRight<'a> = &'a mut dyn FnMut(&Track, Packet<'_>) -> bool;

/// Finds the pictures that are damaged.
pub(super) struct Judge<'a> {
    is_right: IsRight<'a>,
    /// Whether to leave them out, with those after them, up to a keyframe.
    leaves_out: bool,
}

impl<'a> Judge<'a> {
    pub(super) fn that_keeps(is_right: IsRight<'a>) -> Self {
        Self {
            is_right,
            leaves_out: false,
        }
    }

    pub(super) fn that_leaves_out(is_right: IsRight<'a>) -> Self {
        Self {
            is_right,
            leaves_out: true,
        }
    }
}

/// Receives the frames, and returns whether to go on.
type Sink<'a> = &'a mut dyn FnMut(OwnedFrame) -> Result<bool, RemuxError>;

impl<R: Read + Seek> Recovery<R> {
    /// Reads the headers of the file and of all its blocks.
    ///
    /// # Errors
    ///
    /// Fails when the input fails, and when nothing in it looks like a WebM file. A damaged header is not an error yet: see
    /// [`header`](Self::header).
    pub fn new(input: R) -> Result<Self, RemuxError> {
        Self::open(Source::new(input)?, None, Detail::All)
    }

    /// Same as [`new`](Self::new), and keeps all that a Matroska file has, like [`Reader::new_complete`].
    ///
    /// # Errors
    ///
    /// Fails in the same cases as [`new`](Self::new).
    pub fn new_complete(input: R) -> Result<Self, RemuxError> {
        Self::open(Source::new(input)?, None, Detail::Complete)
    }

    /// Same as [`new`](Self::new), with the tracks of another recording in case those of this one cannot be read.
    ///
    /// That recording must have been made with the same settings. The result would be wrong otherwise, and not everything can
    /// be checked. Only its tracks are used, not its title, date, tags and chapters.
    ///
    /// # Errors
    ///
    /// Also fails when the other recording cannot be read, and with [`RemuxError::WrongHeader`] when it has other tracks, or
    /// when the first keyframe does not have its codec and its size.
    pub fn with_header_of<H: Read + Seek>(input: R, other: H) -> Result<Self, RemuxError> {
        let other = read_header(&mut Source::new(other)?, Detail::All)?;
        Self::open(Source::new(input)?, Some(other), Detail::All)
    }

    fn open(mut source: Source<R>, other: Option<InputHeader>, detail: Detail) -> Result<Self, RemuxError> {
        let Survey {
            input,
            is_guess,
            scan,
            mut problems,
        } = Survey::new(source.as_dyn(), other, detail)?;
        let input = match input {
            Ok(input) => input,
            Err(error) => {
                return Ok(Self {
                    content: Err(error),
                    problems,
                })
            }
        };
        let file_len = source.len();
        let mut reader = Reader::with_input(source, input);
        // There is no key: the frames that are encrypted are copied as they are.
        reader.set_raw(true);
        if let Some(duration_ns) = reader.duration_ns() {
            let is_end = |problem: &&mut Problem| {
                matches!(problem.kind, ProblemKind::DamagedData | ProblemKind::Truncated)
                    && problem.offset + problem.size == file_len
            };
            for problem in problems.iter_mut().filter(is_end) {
                *problem = problem.until(duration_ns);
            }
        }
        let first = scan.clusters.first().map_or(0, |cluster| cluster.start);
        let is_start_lost = problems.iter().any(|problem| {
            matches!(problem.kind, ProblemKind::DamagedData | ProblemKind::DamagedHeader) && problem.offset < first
        });
        let mut content = Content {
            is_start_lost,
            duration_ns: reader.duration_ns().filter(|_| scan.has_end),
            clusters: scan.clusters,
            wrong_times: scan.wrong_times,
            reader,
        };
        if is_guess {
            content.as_dyn().check_first_frames()?;
        }
        Ok(Self {
            content: Ok(content),
            problems,
        })
    }

    /// Returns what [`repair`](Self::repair) uses as a header, or `None` if it cannot be read. The recording then needs
    /// [the header of another one](Self::with_header_of).
    pub fn header(&self) -> Option<&SegmentHeader> {
        self.content.as_ref().ok().map(|content| content.reader.header())
    }

    /// Returns what is wrong, in the order of the file. The pictures are not decoded.
    ///
    /// A long time between two pictures is not a problem: it is how a still screen is recorded. The frames of tracks that are
    /// compressed are not checked. The time from one packet of sound to the next tells how long those that are encrypted last.
    ///
    /// # Errors
    ///
    /// Fails when the input fails.
    pub fn check(&mut self) -> Result<Vec<Problem>, RemuxError> {
        self.check_all(None)
    }

    /// Same as [`check`](Self::check), with a function that decodes the pictures.
    ///
    /// It receives the frames of the video tracks in order, except those that are encrypted, and those that cannot be decoded since
    /// what they need is lost. It returns whether the frame is right.
    ///
    /// # Errors
    ///
    /// Fails when the input fails.
    pub fn check_pictures(
        &mut self,
        mut is_right: impl FnMut(&Track, Packet<'_>) -> bool,
    ) -> Result<Vec<Problem>, RemuxError> {
        self.check_all(Some(Judge::that_keeps(&mut is_right)))
    }

    fn check_all(&mut self, judge: Option<Judge<'_>>) -> Result<Vec<Problem>, RemuxError> {
        let mut problems = self.problems.clone();
        if let Ok(content) = &mut self.content {
            problems.extend(content.as_dyn().walk(judge, None)?.problems);
        }
        problems.sort_by_key(|problem| problem.offset);
        Ok(problems)
    }

    /// Copies what can be read to `output`, which is returned with what [`check`](Self::check) returns.
    ///
    /// - The last frame before a damaged part is left out, since it can be damaged too. So are the pictures after it, up to the
    ///   next
    ///   keyframe. The previous picture stays during that time.
    /// - Times do not change, except those that are wrong. The copy has a duration and an index.
    /// - Frames that are encrypted are copied as they are, so the key is not needed.
    /// - All the tracks, chapters and tags that can be read are copied, except the tags that count what is in the file.
    ///
    /// # Errors
    ///
    /// Fails when the header cannot be read, with [`RemuxError::NothingToCopy`] when there are no frames, with
    /// [`ParseError::Encoded`] when a track is compressed, and when the input or the output fails.
    pub fn repair<W: Write + Seek>(&mut self, output: W) -> Result<(W, Vec<Problem>), RemuxError> {
        self.prepare()?;
        self.write(output, None)
    }

    /// Same as [`repair`](Self::repair), with a function that decodes the pictures, like for
    /// [`check_pictures`](Self::check_pictures).
    ///
    /// The pictures that are damaged are copied, since the next ones need them.
    ///
    /// # Errors
    ///
    /// Fails in the same cases as [`repair`](Self::repair).
    pub fn repair_and_check_pictures<W: Write + Seek>(
        &mut self,
        output: W,
        mut is_right: impl FnMut(&Track, Packet<'_>) -> bool,
    ) -> Result<(W, Vec<Problem>), RemuxError> {
        self.prepare()?;
        self.write(output, Some(Judge::that_keeps(&mut is_right)))
    }

    /// Same as [`repair_and_check_pictures`](Self::repair_and_check_pictures), without the pictures that are damaged.
    ///
    /// The pictures that come after them are left out too, up to the next keyframe, since they can look wrong. The previous
    /// picture stays during that time, which is the duration of the [problem](ProblemKind::InvalidPicture).
    ///
    /// # Errors
    ///
    /// Fails in the same cases as [`repair`](Self::repair). It is only known at the end that there is
    /// [nothing to copy](RemuxError::NothingToCopy) since all the pictures are damaged.
    pub fn repair_without_invalid_pictures<W: Write + Seek>(
        &mut self,
        output: W,
        mut is_right: impl FnMut(&Track, Packet<'_>) -> bool,
    ) -> Result<(W, Vec<Problem>), RemuxError> {
        self.prepare()?;
        self.write(output, Some(Judge::that_leaves_out(&mut is_right)))
    }

    /// Checks that there is something to copy.
    pub(super) fn prepare(&mut self) -> Result<(), RemuxError> {
        let content = self.content()?;
        check_tracks(&content.reader)?;
        let mut is_empty = true;
        content.walk(
            None,
            Some(&mut |_| {
                is_empty = false;
                Ok(false)
            }),
        )?;
        if is_empty {
            return Err(RemuxError::NothingToCopy);
        }
        Ok(())
    }

    fn content(&mut self) -> Result<&mut AnyContent<'_>, RemuxError> {
        let to_error = |(offset, reason): &mut (u64, &'static str)| ParseError::invalid(*offset, reason).into();
        match &mut self.content {
            Ok(content) => Ok(content),
            Err(error) => Err(to_error(error)),
        }
    }

    pub(super) fn write<W: Write + Seek>(
        &mut self,
        output: W,
        judge: Option<Judge<'_>>,
    ) -> Result<(W, Vec<Problem>), RemuxError> {
        let content = self.content()?;
        let mut header = content.reader.header().clone();
        if header.signature_track().is_some() {
            // The signatures are also for the tags. They stay right for what is not repaired.
            header.has_only_keyframe_cues = true;
            header.has_sorted_blocks = true;
            header.has_event_list = true;
        } else {
            // This is still the same recording.
            let ids = header.ids.clone();
            prepare_header(&mut header);
            header.ids = ids;
        }
        let mut output = Output::with_window(output, header, REPAIR_WINDOW_NS)?;
        content.reader.copy_attachments(output.muxer())?;
        let mut is_empty = true;
        let walk = content.walk(
            judge,
            Some(&mut |frame| {
                is_empty = false;
                output.push(frame)?;
                Ok(true)
            }),
        )?;
        if is_empty {
            return Err(RemuxError::NothingToCopy);
        }
        let output = output.finish(walk.end_ns.max(content.duration_ns.unwrap_or(0)))?;

        let mut problems = self.problems.clone();
        problems.extend(walk.problems);
        problems.sort_by_key(|problem| problem.offset);
        Ok((output, problems))
    }
}

/// What was found while reading the frames.
#[derive(Debug, Default)]
struct Walk {
    problems: Vec<Problem>,
    /// Where the recording ends.
    end_ns: u64,
    /// Latest time of all the tracks.
    latest_ns: u64,
}

#[derive(Debug, Default)]
struct TrackState {
    last_ns: Option<u64>,
    /// Frames whose time is wrong, until one that is right.
    wrong_time: Option<Problem>,
    /// Whether a keyframe is needed.
    is_waiting: bool,
    /// Whether something before this keyframe is lost.
    is_after_damage: bool,
    /// Time of the first keyframe after damage. The earlier pictures that come after it need what is lost.
    first_ns: u64,
    /// Pictures that cannot be decoded, until a keyframe.
    lost: Option<Problem>,
    /// Pictures that are damaged, until one that is right.
    invalid: Option<Problem>,
    /// Whether the pictures are left out since then.
    is_left_out: bool,
    /// When the next packet of sound is expected.
    next_sound_ns: Option<u64>,
    /// Only for Opus.
    clock: Option<SoundClock>,
}

impl<R: Read + Seek> Content<R> {
    /// Forgets the type of the input.
    fn as_dyn(&mut self) -> &mut AnyContent<'_> {
        self
    }
}

impl AnyContent<'_> {
    /// Reads all the frames that can be decoded. Their data is only read when something needs it.
    fn walk(&mut self, mut judge: Option<Judge<'_>>, mut sink: Option<Sink<'_>>) -> Result<Walk, RemuxError> {
        let Self {
            reader,
            clusters,
            wrong_times,
            is_start_lost,
            ..
        } = self;
        for index in 0..reader.header().tracks.len() {
            if let Some(track) = reader.header().track_number(index) {
                let is_readable = reader.track_encoding(track).is_none();
                reader.set_track_enabled(track, is_readable);
            }
        }
        let mut walk = Walk::default();
        let tracks = reader.header().tracks.clone();
        let to_state = |track: &Track| TrackState {
            is_waiting: track.is_video(),
            is_after_damage: *is_start_lost && can_reorder(track),
            clock: Some(track)
                .filter(|track| track.codec_id == CodecId::Opus)
                .map(SoundClock::new),
            ..TrackState::default()
        };
        let mut states: Vec<_> = tracks.iter().map(to_state).collect();
        for cluster in clusters {
            reader.set_cursor(Cursor::in_cluster(cluster.start, cluster.blocks, cluster.timecode));
            while let Some(block) = next_block(reader, cluster.stop)? {
                let index = block.track.index();
                let (Some(track), Some(state)) = (tracks.get(index), states.get_mut(index)) else {
                    continue;
                };
                let is_wrong = block
                    .frames
                    .first()
                    .is_some_and(|frame| wrong_times.contains(&frame.offset));
                let times = reader.frame_times(&block)?;
                for (index, (frame, time_ns)) in block.frames.iter().zip(times).enumerate() {
                    let step = Step {
                        block: &block,
                        frame: *frame,
                        track,
                        time_ns,
                        is_first: index == 0,
                        is_wrong,
                    };
                    if !walk.take(reader, state, step, &mut judge, &mut sink)? {
                        return Ok(walk);
                    }
                }
            }
            if cluster.is_damaged {
                for (track, state) in tracks.iter().zip(&mut states) {
                    state.is_waiting |= track.is_video();
                    state.is_after_damage |= can_reorder(track);
                    state.next_sound_ns = None;
                }
            }
        }
        for state in states {
            let end_ns = walk.end_ns;
            let until_end = |problem: Problem| problem.until(end_ns);
            walk.problems.extend(state.lost.map(until_end));
            walk.problems.extend(if state.is_left_out {
                state.invalid.map(until_end)
            } else {
                state.invalid
            });
            walk.problems.extend(state.wrong_time);
        }
        Ok(walk)
    }

    /// Checks that the first keyframe of each video track is what its settings tell, and that the first frame of the encrypted
    /// tracks can be encrypted: the copy would tell that it is, and players would then fail.
    fn check_first_frames(&mut self) -> Result<(), RemuxError> {
        let tracks = self.reader.header().tracks.clone();
        let needs_check = |track: &Track| track.is_video() || track.encryption.is_some();
        let mut is_checked: Vec<_> = tracks.iter().map(|track| !needs_check(track)).collect();
        for cluster in &self.clusters {
            let cursor = Cursor::in_cluster(cluster.start, cluster.blocks, cluster.timecode);
            self.reader.set_cursor(cursor);
            while let Some(block) = next_block(&mut self.reader, cluster.stop)? {
                let index = block.track.index();
                let Some(track) = tracks.get(index).filter(|_| block.is_keyframe && !is_checked[index]) else {
                    continue;
                };
                if let Some(frame) = block.frames.first() {
                    let data = self.reader.read_start(block.track, *frame, usize::MAX)?;
                    check_first_frame(track, data).map_err(wrong_header)?;
                }
                is_checked[index] = true;
            }
            if is_checked.iter().all(|is_checked| *is_checked) {
                break;
            }
        }
        Ok(())
    }
}

/// Frame of a recording, without its data.
struct Step<'a> {
    block: &'a BlockInfo,
    frame: FrameRange,
    track: &'a Track,
    time_ns: u64,
    /// Whether it is the first frame of its block.
    is_first: bool,
    /// Whether its time is known to be wrong.
    is_wrong: bool,
}

impl Step<'_> {
    fn problem(&self, kind: ProblemKind) -> Problem {
        Problem::new(kind, self.frame.offset, 0, self.time_ns)
    }

    /// Adds this frame to a problem that may have started before.
    fn add_to(&self, problem: &mut Option<Problem>, kind: ProblemKind) {
        let problem = problem.get_or_insert_with(|| self.problem(kind));
        problem.size += self.frame.len as u64;
    }
}

impl Walk {
    /// Returns whether to go on.
    fn take(
        &mut self,
        reader: &mut AnyReader<'_>,
        state: &mut TrackState,
        mut step: Step<'_>,
        judge: &mut Option<Judge<'_>>,
        sink: &mut Option<Sink<'_>>,
    ) -> Result<bool, RemuxError> {
        self.correct_time(state, &mut step);
        let Step { block, track, .. } = step;
        let time_ns = step.time_ns;
        if track.is_video() {
            if state.is_left_out && !block.is_keyframe {
                step.add_to(&mut state.invalid, ProblemKind::InvalidPicture);
                self.end_ns = self.end_ns.max(time_ns);
                return Ok(true);
            }
            if state.is_waiting && !block.is_keyframe {
                step.add_to(&mut state.lost, ProblemKind::MissingKeyframe);
                return Ok(true);
            }
            if state.is_waiting && state.is_after_damage {
                state.first_ns = time_ns;
                state.is_after_damage = false;
            }
            if time_ns < state.first_ns {
                step.add_to(&mut state.lost, ProblemKind::MissingKeyframe);
                return Ok(true);
            }
            state.is_waiting = false;
            self.problems
                .extend(state.lost.take().map(|problem| problem.until(time_ns)));
        }
        let padding_ns = block.discard_padding_ns;
        if let Some(clock) = &mut state.clock {
            let start = reader.read_start(block.track, step.frame, OPUS_START_LEN)?;
            let end_ns = time_ns.saturating_add(clock.duration_ns(time_ns, start));
            if let Some(next_ns) = state.next_sound_ns.filter(|next| time_ns > next + MIN_SOUND_GAP_NS) {
                let gap = Problem {
                    time_ns: next_ns,
                    ..step.problem(ProblemKind::SoundGap)
                };
                self.problems.push(gap.until(time_ns));
            }
            state.next_sound_ns = Some(end_ns);
            let padding_ns = u64::try_from(padding_ns.unwrap_or(0)).unwrap_or(0);
            let not_played_ns = track.codec_delay_ns.saturating_add(padding_ns);
            self.end_ns = self.end_ns.max(end_ns.saturating_sub(not_played_ns));
        } else if !track.is_extra() && !block.is_invisible {
            self.end_ns = self.end_ns.max(time_ns);
        }

        let judge = judge.as_mut().filter(|_| track.is_video() && track.has_plain_frames());
        if judge.is_none() && sink.is_none() {
            return Ok(true);
        }
        let mut additions = Vec::new();
        if step.is_first {
            reader.read_additions(&block.additions, &mut additions)?;
        }
        let data = reader.read_start(block.track, step.frame, usize::MAX)?;
        if let Some(judge) = judge {
            let packet = Packet {
                additions: &additions,
                duration_ns: block.duration_ns,
                is_invisible: block.is_invisible,
                ..Packet::new(Frame {
                    track: block.track,
                    timestamp_ns: time_ns,
                    is_keyframe: block.is_keyframe,
                    discard_padding_ns: padding_ns,
                    data,
                })
            };
            state.is_left_out = false;
            if (judge.is_right)(track, packet) {
                self.problems
                    .extend(state.invalid.take().map(|problem| problem.until(time_ns)));
            } else {
                step.add_to(&mut state.invalid, ProblemKind::InvalidPicture);
                if judge.leaves_out {
                    state.is_left_out = true;
                    return Ok(true);
                }
            }
        }
        let Some(sink) = sink else { return Ok(true) };
        sink(OwnedFrame {
            track: block.track,
            timestamp_ns: time_ns,
            duration_ns: block.duration_ns.filter(|_| track.is_extra()),
            is_keyframe: block.is_keyframe || padding_ns.is_some(),
            discard_padding_ns: padding_ns,
            data: data.to_vec(),
            additions,
            is_invisible: block.is_invisible,
        })
    }

    /// Keeps the frames of a track in order: a wrong time becomes the one of the frame before.
    fn correct_time(&mut self, state: &mut TrackState, step: &mut Step<'_>) {
        let earliest_ns = self.latest_ns.saturating_sub(REPAIR_WINDOW_NS);
        let last_ns = state.last_ns.unwrap_or(0).max(earliest_ns);
        let right_ns = if step.is_wrong {
            last_ns
        } else if can_reorder(step.track) {
            step.time_ns.max(earliest_ns)
        } else {
            step.time_ns.max(last_ns)
        };
        if right_ns == step.time_ns {
            self.problems.extend(state.wrong_time.take());
        } else {
            let new = Problem {
                time_ns: right_ns,
                ..step.problem(ProblemKind::WrongTime)
            };
            let problem = state.wrong_time.get_or_insert(new);
            problem.duration_ns = problem.duration_ns.max(right_ns.abs_diff(step.time_ns));
        }
        step.time_ns = right_ns;
        state.last_ns = Some(right_ns);
        self.latest_ns = self.latest_ns.max(right_ns);
    }
}

/// Returns the next block before `stop`, or `None` at the end of what can be read.
fn next_block(reader: &mut AnyReader<'_>, stop: u64) -> Result<Option<BlockInfo>, ParseError> {
    let is_before = |block: &BlockInfo| block.frames.first().is_some_and(|frame| frame.offset < stop);
    Ok(valid(reader.next_block())?.flatten().filter(is_before))
}

fn has_tracks(header: &InputHeader) -> bool {
    header.tracks.iter().any(|track| track.description.is_some())
}

fn wrong_header(mismatch: Mismatch) -> RemuxError {
    RemuxError::WrongHeader(mismatch)
}

/// Compares the tracks with those of another recording, and takes from it those that cannot be read.
fn complete_tracks(tracks: &mut [InputTrack], other: Vec<InputTrack>) -> Result<(), RemuxError> {
    if tracks.len() != other.len() {
        return Err(wrong_header(Mismatch::Video("the numbers of tracks are not the same")));
    }
    for other in other {
        let track = tracks.iter_mut().find(|track| track.number == other.number);
        let track = track.ok_or_else(|| wrong_header(Mismatch::Video("the numbers of tracks are not the same")))?;
        match (&track.description, &other.description) {
            (Some(ours), Some(theirs)) => {
                if track.storage != other.storage {
                    return Err(wrong_header(Mismatch::Encryption(
                        "the tracks are not encrypted in the same way",
                    )));
                }
                let is_same = ours.codec_id == theirs.codec_id
                    && ours.codec_private == theirs.codec_private
                    && ours.settings == theirs.settings;
                if !is_same {
                    let reason = "the settings of the tracks are not the same";
                    return Err(wrong_header(if ours.is_video() || theirs.is_video() {
                        Mismatch::Video(reason)
                    } else {
                        Mismatch::Audio(reason)
                    }));
                }
            }
            (None, Some(_)) => *track = other,
            _ => {}
        }
    }
    Ok(())
}

fn check_first_frame(track: &Track, data: &[u8]) -> Result<(), Mismatch> {
    if track.encryption.is_some() {
        let is_right = has_frame_header(data);
        return is_right
            .then_some(())
            .ok_or(Mismatch::Encryption("the frames are not encrypted"));
    }
    match &track.settings {
        TrackSettings::Video(settings) if track.has_plain_frames() => check_keyframe(track, settings, data),
        _ => Ok(()),
    }
}

/// Checks that a keyframe has the codec and the size of its track.
fn check_keyframe(track: &Track, settings: &VideoSettings, data: &[u8]) -> Result<(), Mismatch> {
    let size = match track.codec_id {
        CodecId::Vp8 => vp8_size(data),
        CodecId::Vp9 => Vp9Config::from_packet(data).map(|config| config.size()),
        CodecId::Av1 => Av1Config::from_packet(data).map(|config| config.size()),
        // Its frames are not known.
        _ => return Ok(()),
    };
    match size {
        None => Err(Mismatch::Video("the first keyframe has another codec")),
        Some(size) if size != settings.size => Err(Mismatch::Video("the first keyframe has another size")),
        Some(_) => Ok(()),
    }
}

/// Reads the size of a keyframe of VP8.
pub(super) fn vp8_size(data: &[u8]) -> Option<Dimensions> {
    const SIZE_MASK: u16 = 0x3FFF;

    match data {
        [tag, _, _, 0x9D, 0x01, 0x2A, a, b, c, d, ..] if tag & 1 == 0 => Some(Dimensions {
            width: (u16::from_le_bytes([*a, *b]) & SIZE_MASK).into(),
            height: (u16::from_le_bytes([*c, *d]) & SIZE_MASK).into(),
        }),
        _ => None,
    }
}

/// Finds the first cluster of a file whose header cannot be read.
fn first_cluster(source: &mut AnySource<'_>) -> Result<Option<u64>, ParseError> {
    let mut from = 0;
    while let Some(position) = search(source, from, None)? {
        let (id, _) = source.read_id(position, None)?;
        if id == crate::ebml::id::CLUSTER {
            return Ok(Some(position));
        }
        // It is the start of the recording.
        from = position + 1;
    }
    Ok(None)
}

/// Corrects the times of the clusters that are alone in being wrong. Removes everything after the time starts again.
fn correct_times(clusters: &mut Vec<ScannedCluster>, layout: &Layout) -> Vec<Problem> {
    let window = layout.cluster_window();
    let mut problems = Vec::new();
    // Time of the last block so far.
    let mut last: Option<i64> = None;
    let mut index = 0;
    while let Some(cluster) = clusters.get(index) {
        let next = clusters.get(index + 1).map(ScannedCluster::time);
        let follows = |time: i64| last.map_or(true, |last| time.saturating_add(window) >= last);
        let time = cluster.time();
        let goes_back = !follows(time);
        let jumps = next.is_some_and(|next| next.saturating_add(window) < time && follows(next));
        if goes_back && next.is_some_and(|next| !follows(next)) {
            let time_ns = layout.to_ns(last.unwrap_or(0));
            let end = clusters.last().map_or(cluster.stop, |last| last.stop);
            let size = end - cluster.start;
            problems.push(Problem::new(
                ProblemKind::AnotherRecording,
                cluster.start,
                size,
                time_ns,
            ));
            clusters.truncate(index);
            break;
        }
        if goes_back || jumps {
            // Its frames follow the previous ones. Without them, they are before the next ones.
            let shift = match (last, next) {
                (Some(last), _) => last.saturating_sub(time),
                (None, next) => next.unwrap_or(0).saturating_sub(cluster.last.max(time)),
            };
            let cluster = &mut clusters[index];
            let time = time.saturating_add(shift).max(0);
            let problem = Problem::new(ProblemKind::WrongTime, cluster.start, 0, layout.to_ns(time));
            problems.push(Problem {
                duration_ns: layout.to_ns(shift.saturating_abs()),
                ..problem
            });
            cluster.timecode = cluster.timecode.saturating_add_signed(shift);
            cluster.first = cluster.first.saturating_add(shift).max(0);
            cluster.last = cluster.last.saturating_add(shift).max(0);
            cluster.has_wrong_time = true;
        }
        last = last.max(Some(clusters[index].last));
        index += 1;
    }
    problems
}

/// Checks that players find the cues, and that these lead to blocks that have their times.
fn check_index(
    source: &mut AnySource<'_>,
    header: &InputHeader,
    found: Option<u64>,
    clusters: &[ScannedCluster],
    layout: &Layout,
) -> Result<Option<Problem>, ParseError> {
    let missing = Problem::new(ProblemKind::NoIndex, 0, 0, 0);
    let Some(position) = found.or(header.cues_position) else {
        return Ok(Some(missing));
    };
    let Some(cues) = valid(read_cues(source, position, header.segment_start, None))? else {
        return Ok(Some(missing));
    };
    if cues.points.is_empty() {
        return Ok(Some(missing));
    }
    let size = source.child(position, source.len())?.end - position;
    if header.cues_position.is_some_and(|expected| expected != position) {
        return Ok(Some(Problem::new(ProblemKind::WrongIndex, position, size, 0)));
    }
    for cue in cues.points {
        let cluster = clusters.binary_search_by_key(&cue.cluster_position, |cluster| cluster.start);
        let is_right = match cluster.ok().map(|index| &clusters[index]) {
            None => false,
            Some(cluster) if cluster.has_wrong_time => true,
            Some(cluster) => match cue.block_position {
                Some(block) => is_block_at(source, cluster, cluster.payload.saturating_add(block), cue.timecode)?,
                None => (cluster.first..=cluster.last).contains(&cue.timecode),
            },
        };
        if !is_right {
            let time_ns = layout.to_ns(cue.timecode);
            return Ok(Some(Problem::new(ProblemKind::WrongIndex, position, size, time_ns)));
        }
    }
    Ok(None)
}
