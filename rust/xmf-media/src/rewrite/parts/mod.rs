//! Copies whose parts are encoded at the same time.
//!
//! The calling thread reads the recording and writes the copy. The others only decode and encode. The copy does not depend on their
//! number: each part has its own decoder and encoder, and what comes out of them is written in the order of the recording.

mod threads;

use core::num::NonZeroUsize;
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::thread;

use threads::{Limits, Shared, Stop, Threads};
use xmf_webm::{Track, TrackNumber};

use super::input::{Input, InputPacket, VideoPacket};
use super::plan::{Plan, PlannedPart};
use super::reencoder::{GroupEnd, Reencoder, Stage};
use super::writer::{Output, OwnedPacket};
use super::{report, Group, PictureEncoder, PictureFormat, Rewrite, RewriteError, Summary};
use crate::{Colors, EncodeError, VideoCodec};

/// Largest number of threads.
const MAX_THREADS: usize = 8;

/// Largest number of threads inside a decoder or an encoder.
const MAX_CODEC_THREADS: usize = 4;

/// Memory for the decoders and the encoders, in bytes, when the number of threads is automatic.
const CODEC_MEMORY: u64 = if cfg!(target_pointer_width = "64") {
    2 << 30
} else {
    500 << 20
};

/// How many bytes can wait to be decoded or written.
const LIMITS: Limits = if cfg!(target_pointer_width = "64") {
    Limits {
        input: 256 << 20,
        output: 256 << 20,
    }
} else {
    Limits {
        input: 64 << 20,
        output: 64 << 20,
    }
};

/// How to encode the parts of a recording at the same time. See [`Rewrite::parts`].
#[derive(Clone)]
pub struct Parts {
    /// Creates the encoders.
    pub encoders: Arc<dyn PartEncoders>,
    /// Largest number of threads. More than 8 count as 8. With 1, the calling thread does everything.
    ///
    /// Without a number, it is half of the processors, and fewer when the pictures are so large that memory could be short.
    pub threads: Option<NonZeroUsize>,
}

/// Creates the encoders for the parts of a recording, from several threads.
pub trait PartEncoders: Send + Sync {
    /// Creates an encoder. Its first packet must be a key frame.
    ///
    /// Each part starts with a new one. This is also called when the format changes in the middle of a part.
    ///
    /// # Errors
    ///
    /// Fails when there is no encoder for this format. The copy then stops.
    fn create_encoder(&self, part: &Part, format: &PictureFormat) -> Result<Box<dyn PictureEncoder>, EncodeError>;
}

/// Part of a recording: some groups that follow each other. Where it starts only depends on the recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Part {
    /// Its number, from 0.
    pub index: usize,
    /// Whether the recording has other parts.
    pub is_only: bool,
    /// Whether pictures of another size came before, in the whole recording. A change in the middle of an earlier group may not be
    /// known.
    pub follows_other_size: bool,
    /// Number of threads that the encoder may use. The packets must not depend on it.
    pub encoder_threads: usize,
}

/// Returns the number of threads for a recording, whose largest pictures have so many pixels.
fn automatic_threads(processors: usize, pixels: u64, memory: u64) -> usize {
    /// What a decoder and an encoder need. Measured: 17 to 26.
    const BYTES_PER_PIXEL: u64 = 30;

    let most = memory / pixels.saturating_mul(BYTES_PER_PIXEL).max(1);
    let most = usize::try_from(most).unwrap_or(usize::MAX);
    (processors / 2).clamp(1, MAX_THREADS).min(most).max(1)
}

/// Copies a recording whose groups are all encoded.
pub(super) fn run<R: Rewrite>(
    parts: &Parts,
    rewrite: &mut R,
    plan: &Plan,
    input: &mut Input,
    output: Output,
) -> Result<Summary, RewriteError> {
    run_with(parts, rewrite, plan, input, output, LIMITS)
}

fn run_with<R: Rewrite>(
    parts: &Parts,
    rewrite: &mut R,
    plan: &Plan,
    input: &mut Input,
    output: Output,
    limits: Limits,
) -> Result<Summary, RewriteError> {
    let threads = match parts.threads {
        Some(threads) => threads.get().min(MAX_THREADS),
        None => {
            let processors = thread::available_parallelism().map_or(1, NonZeroUsize::get);
            automatic_threads(processors, plan.largest_picture(input.size()), CODEC_MEMORY)
        }
    };
    let planned = plan.parts();
    let running = threads.min(planned.len()).max(1);
    let work = Work {
        encoders: &*parts.encoders,
        plan,
        codec_threads: (threads / running).clamp(1, MAX_CODEC_THREADS),
        parts: &planned,
        codec: input.codec(),
        file_colors: input.colors(),
    };
    let writer = Writer {
        rewrite,
        plan,
        tracks: input.tracks(),
        output,
        started: 0,
        lost_pictures: 0,
        reported: 0,
    };
    if running == 1 {
        return writer.run(input, &mut Inline::new(&work));
    }

    let shared = Shared::new(limits);
    thread::scope(|scope| {
        // The threads also end when this fails or panics.
        let _stop = Stop(&shared);
        let start = |index| {
            let builder = thread::Builder::new().name(format!("xmf-part-{index}"));
            builder.spawn_scoped(scope, || shared.work(&work)).is_ok()
        };
        if (0..running).take_while(|index| start(*index)).count() == 0 {
            // For example in a browser.
            return writer.run(input, &mut Inline::new(&work));
        }
        writer.run(input, &mut Threads::new(&shared))
    })
}

/// What all the threads need to know.
struct Work<'a> {
    encoders: &'a dyn PartEncoders,
    plan: &'a Plan,
    parts: &'a [PlannedPart],
    /// Number of threads inside each decoder and encoder.
    codec_threads: usize,
    codec: VideoCodec,
    file_colors: Colors,
}

/// What a part receives. Each one gives one [`Actions`].
enum PartInput {
    Packet {
        time_ns: u64,
        is_key_frame: bool,
        data: Vec<u8>,
        /// Whether packets before this one cannot be read.
        follows_damage: bool,
    },
    /// There are no more packets.
    End,
}

impl PartInput {
    fn len(&self) -> usize {
        match self {
            Self::Packet { data, .. } => data.len(),
            Self::End => 0,
        }
    }
}

/// What to do with the output, in order.
#[derive(Default)]
struct Actions {
    list: Vec<Action>,
    /// What the whole part did, at its end.
    summary: Option<Summary>,
}

enum Action {
    Write {
        time_ns: u64,
        is_key_frame: bool,
        data: Vec<u8>,
    },
    HoldFrom(Option<u64>),
}

impl Actions {
    fn len(&self) -> usize {
        let len = |action: &Action| match action {
            Action::Write { data, .. } => data.len(),
            Action::HoldFrom(_) => 0,
        };
        self.list.iter().map(len).sum()
    }
}

type PartResult = Result<Actions, RewriteError>;

/// Decodes and encodes one part.
struct PartEncoder<'a> {
    work: &'a Work<'a>,
    planned: &'a PlannedPart,
    part: Part,
    /// Number of groups of the recording that were started.
    started: usize,
    reencoder: Reencoder,
}

/// Collects what a [`PartEncoder`] does.
struct Collector<'a> {
    encoders: &'a dyn PartEncoders,
    part: &'a Part,
    actions: Vec<Action>,
}

impl Stage for Collector<'_> {
    fn create_encoder(&mut self, _: &Group, format: &PictureFormat) -> Result<Box<dyn PictureEncoder>, EncodeError> {
        self.encoders.create_encoder(self.part, format)
    }

    fn write(&mut self, time_ns: u64, is_key_frame: bool, data: &[u8]) -> Result<(), RewriteError> {
        self.actions.push(Action::Write {
            time_ns,
            is_key_frame,
            data: data.to_vec(),
        });
        Ok(())
    }

    fn hold_from(&mut self, time_ns: Option<u64>) {
        self.actions.push(Action::HoldFrom(time_ns));
    }
}

impl<'a> PartEncoder<'a> {
    fn new(work: &'a Work<'a>, index: usize) -> Self {
        let planned = &work.parts[index];
        Self {
            work,
            planned,
            part: Part {
                index,
                is_only: work.parts.len() == 1,
                follows_other_size: planned.follows_other_size,
                encoder_threads: work.codec_threads,
            },
            started: planned.groups.start,
            reencoder: Reencoder::new(work.codec, work.file_colors, work.codec_threads),
        }
    }

    fn take(&mut self, input: &PartInput) -> PartResult {
        let mut stage = Collector {
            encoders: self.work.encoders,
            part: &self.part,
            actions: Vec::new(),
        };
        let groups = &self.work.plan.groups;
        let mut summary = None;
        // The reader checked that the groups are those of the plan.
        let current = self
            .started
            .checked_sub(1)
            .filter(|last| self.planned.groups.contains(last));
        match input {
            PartInput::Packet {
                time_ns,
                is_key_frame,
                data,
                follows_damage,
            } => {
                if *follows_damage {
                    self.reencoder.lose_packets();
                }
                let mut current = current;
                if *is_key_frame {
                    if let Some(last) = current {
                        let end = GroupEnd::Next(*time_ns);
                        self.reencoder.finish_group(&mut stage, &groups[last].group, end)?;
                    }
                    // Nothing before a key frame matters.
                    self.reencoder.find_packets();
                    current = Some(self.started);
                    self.started += 1;
                }
                let current = current.ok_or(RewriteError::InputChanged)?;
                self.reencoder
                    .take(&mut stage, &groups[current].group, data, *time_ns)?;
            }
            PartInput::End => {
                if let Some(last) = current {
                    let end = match groups.get(last + 1) {
                        Some(next) => GroupEnd::Next(next.key_frame_ns),
                        None => GroupEnd::Last(self.work.plan.end_ns),
                    };
                    self.reencoder.finish_group(&mut stage, &groups[last].group, end)?;
                }
                summary = Some(self.reencoder.summary());
            }
        }
        Ok(Actions {
            list: stage.actions,
            summary,
        })
    }
}

/// What encodes the parts, for the [`Writer`].
trait Engine {
    /// Gives a packet to the last part, or ends it.
    fn send(&mut self, input: PartInput);

    /// Starts the next part.
    fn start_part(&mut self);

    /// Keeps a packet of sound or text until what comes before it is written.
    fn send_other(&mut self, packet: OwnedPacket);

    /// Returns what is next in the order of the recording. Waits for it if there is too much to keep, or with `is_end`.
    fn next(&mut self, is_end: bool) -> Next;

    /// Returns the number of packets that were encoded.
    fn done_packets(&self) -> u64;
}

enum Next {
    Part(PartResult),
    Other(OwnedPacket),
    /// Nothing is ready, but something is done, so the caller can tell the progress.
    Later,
    /// More packets are needed, or there is nothing left.
    Nothing,
}

/// Does everything on the calling thread.
struct Inline<'a> {
    work: &'a Work<'a>,
    started: usize,
    part: Option<PartEncoder<'a>>,
    ready: VecDeque<Next>,
    done_packets: u64,
}

impl<'a> Inline<'a> {
    fn new(work: &'a Work<'a>) -> Self {
        Self {
            work,
            started: 0,
            part: None,
            ready: VecDeque::new(),
            done_packets: 0,
        }
    }
}

impl Engine for Inline<'_> {
    fn send(&mut self, input: PartInput) {
        if let Some(part) = &mut self.part {
            self.ready.push_back(Next::Part(part.take(&input)));
            self.done_packets += u64::from(matches!(input, PartInput::Packet { .. }));
        }
    }

    fn start_part(&mut self) {
        self.part = Some(PartEncoder::new(self.work, self.started));
        self.started += 1;
    }

    fn send_other(&mut self, packet: OwnedPacket) {
        self.ready.push_back(Next::Other(packet));
    }

    fn next(&mut self, _: bool) -> Next {
        self.ready.pop_front().unwrap_or(Next::Nothing)
    }

    fn done_packets(&self) -> u64 {
        self.done_packets
    }
}

/// Reads the recording and writes the copy.
struct Writer<'a, R> {
    rewrite: &'a mut R,
    plan: &'a Plan,
    tracks: BTreeMap<TrackNumber, Track>,
    output: Output,
    /// Number of groups that were started.
    started: usize,
    /// Pictures that no decoder sees.
    lost_pictures: u64,
    /// Number of packets of the last progress.
    reported: u64,
}

impl<R: Rewrite> Writer<'_, R> {
    fn run(mut self, input: &mut Input, engine: &mut impl Engine) -> Result<Summary, RewriteError> {
        let parts = self.plan.parts();
        let mut starts = parts.iter().map(|part| part.groups.start).peekable();
        let mut summary = Summary::default();
        let mut follows_damage = false;
        input.read(|packet| {
            match packet {
                InputPacket::Video(VideoPacket {
                    data,
                    time_ns,
                    is_key_frame,
                    ..
                }) => {
                    if is_key_frame {
                        self.plan.next_group(self.started, time_ns)?;
                        if starts.next_if_eq(&self.started).is_some() {
                            if self.started > 0 {
                                engine.send(PartInput::End);
                            }
                            engine.start_part();
                        }
                        self.started += 1;
                    }
                    if self.started == 0 {
                        self.lost_pictures += 1;
                        return Ok(());
                    }
                    engine.send(PartInput::Packet {
                        time_ns,
                        is_key_frame,
                        data: data.to_vec(),
                        follows_damage: core::mem::take(&mut follows_damage),
                    });
                }
                InputPacket::Other(packet) => {
                    let track = self.tracks.get(&packet.frame.track);
                    if let Some(packet) = track.and_then(|track| self.rewrite.other_packet(track, packet)) {
                        engine.send_other(OwnedPacket::new(&packet));
                    }
                }
                InputPacket::Damage { lost_pictures } => {
                    self.lost_pictures += lost_pictures;
                    follows_damage = true;
                }
                InputPacket::OtherDamage => {}
            }
            self.write(engine, false, &mut summary)
        })?;
        if self.started != self.plan.groups.len() {
            return Err(RewriteError::InputChanged);
        }
        engine.send(PartInput::End);
        self.write(engine, true, &mut summary)?;
        self.output.finish(self.plan.end_ns)?;
        summary.lost_pictures += self.lost_pictures;
        Ok(summary)
    }

    /// Writes what is ready, and waits if there is too much to keep.
    fn write(&mut self, engine: &mut impl Engine, is_end: bool, summary: &mut Summary) -> Result<(), RewriteError> {
        loop {
            match engine.next(is_end) {
                Next::Part(result) => {
                    let actions = result?;
                    for action in actions.list {
                        match action {
                            Action::Write {
                                time_ns,
                                is_key_frame,
                                data,
                            } => self
                                .output
                                .write_video(self.rewrite, time_ns, is_key_frame, &data, &[])?,
                            Action::HoldFrom(time_ns) => self.output.hold_from(time_ns),
                        }
                    }
                    if let Some(part) = actions.summary {
                        summary.encoded_pictures += part.encoded_pictures;
                        summary.lost_pictures += part.lost_pictures;
                    }
                }
                Next::Other(packet) => self.output.write_other(packet.packet())?,
                Next::Later => self.report(engine)?,
                Next::Nothing => return self.report(engine),
            }
        }
    }

    fn report(&mut self, engine: &impl Engine) -> Result<(), RewriteError> {
        let done = engine.done_packets();
        if done == self.reported {
            return Ok(());
        }
        self.reported = done;
        // All the groups are encoded, so all the packets are the same work.
        let work = self.plan.groups.first().map_or(0, |group| group.packet_work());
        report(self.rewrite, self.plan.progress(done * work))
    }
}

#[cfg(test)]
mod tests;
