//! Copies of recordings with other pictures.

mod attached;
mod buffer;
mod copy_encoder;
mod error;
mod extras;
mod input;
mod mp4_writer;
mod parts;
mod plan;
mod reencoder;
mod run;
mod writer;

use core::ops::{ControlFlow, Range};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use attached::AttachedFiles;
pub(crate) use attached::Covers;
pub use buffer::{PictureBuffer, PictureFormat};
pub use copy_encoder::CopyEncoder;
pub use error::RewriteError;
pub(crate) use extras::{add_to_webm, cue_to_event, event_to_cue, ForeignTracks, Mp4Extras, EVENT_DURATION_NS};
pub(crate) use input::{is_layer, Input, InputPacket, LAYER_ID};
pub use parts::{Part, PartEncoders, Parts};
pub(crate) use plan::Plan;
use run::Run;
pub use writer::FileHeader;
use writer::Output;
use xmf_webm::{Packet, Track};

use crate::source::{OutputFile, SharedFile};
use crate::{EncodeError, EncodedPicture, FileSource};

/// What to do with a recording. See [`rewrite_file`].
pub trait Rewrite {
    /// Tells whether to encode the pictures of a group again. Otherwise, their packets are copied without a change.
    ///
    /// This is called once for each group, in order, before anything is written. The groups before one that is encoded can be encoded
    /// too: some encoders make frames that are not shown, and that can already have what comes later.
    fn needs_encoding(&mut self, group: &Group) -> bool;

    /// Tells whether the copy can be made although it loses something. Otherwise, this is an error.
    fn accepts(&mut self, _loss: Loss) -> bool {
        false
    }

    /// Tells whether groups that follow each other have the same encoder, as when everything is encoded. The encoder then chooses
    /// where the next key frames are. Otherwise, each group has its own encoder, and starts with a key frame.
    fn keeps_encoder(&self) -> bool {
        false
    }

    /// Tells whether the copy is a Matroska file with everything that the recording has: several sounds, all kinds of texts, all the
    /// chapters, and attached files. This is asked before all the rest.
    ///
    /// The [header](Self::header) is then always [`FileHeader::WebM`], also for an MP4 file, with a video track whose codec has to be
    /// replaced. H.264 is possible. Otherwise, a copy has only what a WebM file can have.
    fn is_matroska(&self) -> bool {
        false
    }

    /// Tells whether an MP4 file gets the pictures that programs show for the recording: the covers of an MP4 file, or the attached
    /// pictures of a Matroska file. They can show a part of the recording, and do not go through [`change`](Self::change).
    fn keeps_covers(&self) -> bool {
        false
    }

    /// Returns how to encode several parts of the recording at the same time, or `None` for one encoder after the other.
    ///
    /// This is asked once, and only used when all the groups are encoded and the pictures stay as they are: [`PartEncoders`] then
    /// creates the encoders, and [`create_encoder`](Self::create_encoder), [`change`](Self::change) and
    /// [`is_left_out`](Self::is_left_out) are not called. The other methods are always called on the same thread. The copy does not
    /// depend on the number of threads.
    ///
    /// A part has at least 60 seconds, and starts with a key frame of the recording.
    fn parts(&self) -> Option<Parts> {
        None
    }

    /// Creates an encoder. Its first packet must be a key frame.
    ///
    /// `group` is the one of its first picture. This is also called when the format changes in the middle of a group. When other
    /// groups are copied, the encoder must write the [colors of the stream](PictureFormat::colors): with others, players can show
    /// the parts that are copied differently.
    ///
    /// # Errors
    ///
    /// Fails when there is no encoder for this format. The copy then stops.
    fn create_encoder(&mut self, group: &Group, format: &PictureFormat)
        -> Result<Box<dyn PictureEncoder>, EncodeError>;

    /// Changes a picture before it is encoded. The encoder never sees the original.
    ///
    /// `shown` is when the picture is on the screen, in nanoseconds: until the next picture that can be decoded.
    fn change(&mut self, _picture: &mut PictureBuffer, _shown: Range<u64>) {}

    /// Tells whether to leave out a picture, after [`change`](Self::change). The last one that was not left out then stays on the screen.
    ///
    /// Each picture comes with the time when it is on the screen, which for `last` is until the start of the other one. The first
    /// picture of a group always stays.
    fn is_left_out(&mut self, _picture: (&PictureBuffer, Range<u64>), _last: (&PictureBuffer, Range<u64>)) -> bool {
        false
    }

    /// Changes the header of the copy, or replaces it for another codec or container.
    ///
    /// `header` is the one of the recording. `packet` is the first one of the video, for the settings that some codecs need. The
    /// video goes to the first video track, and the other tracks must keep their numbers. An MP4 file can have
    /// a sound in Opus and the events, from the first tracks of these kinds, if its header says so.
    ///
    /// # Errors
    ///
    /// Fails when there is no header for this packet. The copy then stops.
    fn header(&mut self, header: FileHeader, _packet: &[u8]) -> Result<FileHeader, RewriteError> {
        Ok(header)
    }

    /// Tells whether to leave out the transparency of the pictures that are copied, as the new pictures have none. The
    /// [header](Self::header) must then not tell that the video is transparent.
    fn drops_transparency(&self) -> bool {
        false
    }

    /// Changes a packet of sound or text, or leaves it out with `None`.
    ///
    /// The sound and the events of an MP4 file have the form that they have in WebM: an event is a [`TextCue`](xmf_webm::TextCue)
    /// whose identifier is its kind.
    fn other_packet<'a>(&'a mut self, _track: &Track, packet: Packet<'a>) -> Option<Packet<'a>> {
        Some(packet)
    }

    /// Receives the progress, first with 0, and then often. [`ControlFlow::Break`] stops the copy, and nothing stays of it.
    fn progress(&mut self, _progress: Progress) -> ControlFlow<()> {
        ControlFlow::Continue(())
    }

    /// Checks the copy once it is complete, before it gets its name. `summary` is what [`rewrite_file`] and [`rewrite_to`] return if this
    /// succeeds.
    ///
    /// # Errors
    ///
    /// Fails when the copy is not right, for example with [`RewriteError::Refused`]. It is then removed.
    fn check(&mut self, _copy: &FileSource, _summary: &Summary) -> Result<(), RewriteError> {
        Ok(())
    }
}

/// Encodes the pictures of a group.
pub trait PictureEncoder {
    /// Encodes a picture. The packet has the form that the container takes, such as H.264 with start codes.
    ///
    /// `shown` is when the picture is on the screen, in nanoseconds from the first picture of this encoder. It is never empty. The
    /// first picture of an encoder must become a key frame.
    ///
    /// # Errors
    ///
    /// Fails when the picture cannot be encoded, or if the encoder leaves it out. The copy then stops.
    fn encode(&mut self, picture: &PictureBuffer, shown: Range<u64>) -> Result<EncodedPicture<'_>, EncodeError>;
}

/// A key frame and the pictures up to the next one, which can be decoded without the rest of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Group {
    /// Time of the first picture, in nanoseconds.
    pub start_ns: u64,
    /// When the next group starts, or the end of the file. The last picture stays on the screen until then.
    pub end_ns: u64,
    /// Number of packets.
    pub packets: u64,
    /// Size of the packets.
    pub bytes: u64,
}

impl Group {
    /// Returns the average bitrate, in kbit/s.
    #[must_use]
    pub fn bitrate(&self) -> u32 {
        const NS_PER_MS: u128 = 1_000_000;
        self.average(u128::from(self.bytes) * 8 * NS_PER_MS)
    }

    /// Returns the average number of pictures per second.
    #[must_use]
    pub fn frame_rate(&self) -> u32 {
        const NS_PER_S: u128 = 1_000_000_000;
        self.average(u128::from(self.packets) * NS_PER_S)
    }

    fn average(&self, amount: u128) -> u32 {
        let duration_ns = self.end_ns.saturating_sub(self.start_ns).max(1);
        u32::try_from(amount.div_ceil(duration_ns.into())).unwrap_or(u32::MAX)
    }
}

/// What a copy can lose. See [`Rewrite::accepts`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Loss {
    /// The first video is transparent, and its new pictures are not. The [header](Rewrite::header) must then not tell that it is.
    Transparency,
    /// There are several videos. Only the first one is encoded again. The others are like
    /// [sound and text](Rewrite::other_packet), so WebM keeps them, and they still show what is changed in the first one. MP4 loses
    /// them, even if nothing is encoded again.
    OtherVideos,
    /// An MP4 file of another program has sound that is not Opus, or several ones. This does not depend on the pictures.
    Sound,
    /// An MP4 file of another program has subtitles, chapters or other texts, or a Matroska file has texts that WebM does not have, such as
    /// SRT. This does not depend on the pictures.
    Text,
    /// A Matroska file has attached files. This does not depend on the pictures.
    Attachments,
}

/// How much of the work is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Progress {
    /// From 0 to `total`. It never goes back.
    pub done: u64,
    /// The whole work, which does not change. The unit has no meaning.
    pub total: u64,
}

impl Progress {
    /// Precise enough for a recording of a day.
    const TOTAL: u64 = 1_000_000_000;

    /// Creates the progress for a part of the work, from 0 to 1.
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )] // It is only a display.
    pub(crate) fn new(part: f64) -> Self {
        Self {
            done: (part.clamp(0.0, 1.0) * Self::TOTAL as f64) as u64,
            total: Self::TOTAL,
        }
    }

    /// Returns the progress of a work that this one is a part of, such as the half from 0.5 to 1.
    #[allow(clippy::cast_precision_loss)] // It is only a display.
    pub(crate) fn scaled(self, part: Range<f64>) -> Self {
        let done = self.done as f64 / self.total.max(1) as f64;
        Self::new(part.start + done * (part.end - part.start))
    }
}

/// Tells the progress, and stops the copy if asked.
pub(crate) fn report(rewrite: &mut impl Rewrite, progress: Progress) -> Result<(), RewriteError> {
    match rewrite.progress(progress) {
        ControlFlow::Continue(()) => Ok(()),
        ControlFlow::Break(()) => Err(RewriteError::Cancelled),
    }
}

/// What [`rewrite_file`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct Summary {
    /// Pictures that were encoded again.
    pub encoded_pictures: u64,
    /// Pictures that [`Rewrite::is_left_out`] left out.
    pub left_out_pictures: u64,
    /// Packets of the video that are not in the copy, because they cannot be decoded: they are damaged, or need another one that
    /// is, or come before the first key frame. In the groups that are copied, only those that the container cannot read are counted.
    /// The number of packets in a damaged part of a WebM file is not known, so they are not counted.
    pub lost_pictures: u64,
}

/// Copies a recording, from its path or a [`FileSource`], to another file, with some of its pictures, or all of them, encoded again.
///
/// Each group is either copied without a change, or decoded, [changed](Rewrite::change) and encoded. The packets of a group that is
/// encoded are never copied. After one that cannot be decoded, the others are left out up to the next key frame, since they would give
/// wrong pictures. A picture that another one replaces at the same time is left out too. The times stay the same. Sound, texts, chapters and tags are copied,
/// except the tags that count what is in the file.
///
/// The copy is first written in a new file with `.part` after its name, or `.part2` and so on if there is one. It only gets its name once it is complete, and then replaces a
/// file that has the same one. When this fails, that other file is still there, and the part is removed.
///
/// # Errors
///
/// Fails when a file cannot be read or written, when both are the same, when the recording has no picture that can be decoded, when
/// a track is encrypted, when [`Rewrite`] stops the copy or [refuses](Rewrite::check) it, and when it does not
/// [accept](Rewrite::accepts) a loss.
pub fn rewrite_file(
    input: impl Into<FileSource>,
    output: impl AsRef<Path>,
    rewrite: &mut impl Rewrite,
) -> Result<Summary, RewriteError> {
    let output = output.as_ref();
    let source = input.into();
    let mut input = Input::open_for(&source, rewrite.is_matroska())?;
    let plan = Plan::new(&mut input, rewrite)?;
    input.check_is_other(output)?;

    // Until the end, the part is removed when this returns.
    let (file, mut part) = PartFile::create(output).map_err(RewriteError::Create)?;
    let summary = write_copy((&source, &mut input), plan, OutputFile::File(file), rewrite)?;
    rewrite.check(&FileSource::from(&part.path), &summary)?;
    replace(&part.path, output).map_err(RewriteError::Create)?;
    part.is_complete = true;
    Ok(summary)
}

/// Does the same as [`rewrite_file`], but writes the copy to `output`, which it returns. This is for browsers, which have no paths.
///
/// `output` must be empty, and must not be the recording. It is read once the copy is complete, to [check](Rewrite::check) it. It needs
/// no buffer.
///
/// # Errors
///
/// Fails in the cases of [`rewrite_file`]. What was written then has no use, and `output` is dropped.
pub fn rewrite_to<W: Read + Write + Seek + Send + 'static>(
    input: impl Into<FileSource>,
    output: W,
    rewrite: &mut impl Rewrite,
) -> Result<(W, Summary), RewriteError> {
    let source = input.into();
    let mut input = Input::open_for(&source, rewrite.is_matroska())?;
    let plan = Plan::new(&mut input, rewrite)?;
    let output = SharedFile::new(output);
    let summary = write_copy((&source, &mut input), plan, OutputFile::from_shared(&output), rewrite)?;
    rewrite.check(&FileSource::from_shared(&output), &summary)?;
    let output = output.into_inner().ok_or_else(|| {
        // `check` can keep the source.
        RewriteError::Create(io::Error::other("the copy is still in use"))
    })?;
    Ok((output, summary))
}

fn write_copy<R: Rewrite>(
    (source, input): (&FileSource, &mut Input),
    plan: Plan,
    output: OutputFile,
    rewrite: &mut R,
) -> Result<Summary, RewriteError> {
    let header = input.header()?;
    let extra_tracks = input.extra_tracks();
    let files = if rewrite.is_matroska() {
        input.attached_files(source)?
    } else if rewrite.keeps_covers() {
        AttachedFiles::Covers(Covers::read(source)?.covers)
    } else {
        AttachedFiles::None
    };
    let writer = Output::new(BufWriter::new(output), header, extra_tracks, files);
    let parts = rewrite.parts();
    match parts.filter(|_| plan.groups.iter().all(|planned| planned.is_encoded)) {
        Some(parts) => parts::run(&parts, rewrite, &plan, input, writer),
        None => Run::new(rewrite, plan, input, writer).run(input),
    }
}

/// Renames a file. On Windows, another program that has just opened the old one, such as a virus scanner, can prevent this for a
/// moment. It would be a pity to lose a long work.
fn replace(from: &Path, to: &Path) -> io::Result<()> {
    const MAX_RETRIES: u32 = 10;
    const DELAY: Duration = Duration::from_millis(100);

    for _ in 0..MAX_RETRIES {
        match fs::rename(from, to) {
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => thread::sleep(DELAY),
            result => return result,
        }
    }
    fs::rename(from, to)
}

/// File that is removed unless it is complete.
#[derive(Debug)]
struct PartFile {
    path: PathBuf,
    is_complete: bool,
}

impl PartFile {
    /// Creates a file next to `output`. Those that exist can be of another program, or of a copy that is not finished.
    fn create(output: &Path) -> io::Result<(File, Self)> {
        const MAX_COUNT: u32 = 1000;

        let mut number = 1;
        loop {
            let mut path = OsString::from(output);
            path.push(".part");
            if number > 1 {
                path.push(number.to_string());
            }
            match File::options().write(true).create_new(true).open(&path) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists && number < MAX_COUNT => number += 1,
                result => {
                    let path = path.into();
                    let is_complete = false;
                    return result.map(|file| (file, Self { path, is_complete }));
                }
            }
        }
    }
}

impl Drop for PartFile {
    fn drop(&mut self) {
        if !self.is_complete {
            // Nothing more can be done if this fails.
            let _ = fs::remove_file(&self.path);
        }
    }
}
