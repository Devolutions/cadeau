//! Copies of recordings where something is hidden.

mod area;
mod check;
mod sound;

use core::fmt;
use core::ops::{ControlFlow, Range};
use std::path::{Path, PathBuf};
use std::{env, error};

pub use area::RedactArea;
use area::{is_during, regions, with_margin, HiddenArea};
use sound::{SilentPacket, SoundFile};
use xmf_webm::{Packet, SegmentHeader, TagTarget, Track};

use crate::rewrite::Input;
use crate::{
    rewrite_file, CopyEncoder, EncodeError, EncoderSettings, Error, FileHeader, Group, PictureBuffer, PictureEncoder,
    PictureFormat, Progress, Rewrite, RewriteError, VideoCodec,
};

/// Hides parts of a finished recording in a copy: areas of the pictures, texts and tags.
///
/// The areas become black before the pictures are encoded again, so the copy does not have what was there. Only the groups of pictures
/// that an area touches are encoded again, with a little loss. The others are copied without a change.
///
/// An area is hidden longer than asked, never shorter: for whole pictures, since a picture stays on the screen until the next one,
/// and from 100 ms before.
///
/// During the time of an area, pictures where nothing changes outside of the areas are left out, except key frames. When somebody types
/// a password, their number would tell its length. Faint changes, such as a highlight under the mouse, count as nothing: they are only
/// shown with the next picture that stays.
///
/// # What stays
///
/// - The original. This never changes it.
/// - The same content elsewhere: in another area or at another time, in texts, in the sound, in previews that were made before.
/// - Pictures where something else changes. In a VP8 recording of the lowest quality, some stay on a still screen too, since the encoder
///   improves it with each one.
/// - The hidden content changed how the rest of these pictures was first encoded, in a way that cannot be seen. With the exact screen,
///   somebody could try passwords until everything is the same.
///
/// # Examples
///
/// ```no_run
/// use std::ops::ControlFlow;
///
/// use xmf_media::{RedactArea, Redactor};
///
/// # fn main() -> Result<(), xmf_media::RedactError> {
/// let mut redactor = Redactor::open("recording.webm")?;
/// redactor.add_area(&RedactArea {
///     x: 100,
///     y: 200,
///     width: 300,
///     height: 40,
///     start_ns: 5_000_000_000,
///     end_ns: 9_000_000_000,
///     ..RedactArea::default()
/// })?;
/// let summary = redactor.run("redacted.webm", |_| ControlFlow::Continue(()))?;
/// println!("{} texts are still there", summary.remaining_texts);
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Redactor {
    path: PathBuf,
    codec: VideoCodec,
    size: (u32, u32),
    duration_ns: Option<u64>,
    areas: Vec<HiddenArea>,
    /// When the texts are removed.
    text_times: Vec<Range<u64>>,
    /// When there is no sound.
    silent_times: Vec<Range<u64>>,
    has_unknown_sound: bool,
    removes_tags: bool,
}

/// What [`Redactor::run`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct RedactSummary {
    /// Pictures that were encoded again.
    pub encoded_pictures: u64,
    /// Pictures that are not in the copy, because only the hidden areas changed.
    pub left_out_pictures: u64,
    /// Pictures that are not in the copy, because they cannot be decoded. The one before stays on the screen.
    pub lost_pictures: u64,
    /// Events, subtitles and chapters of the time of an area that are still in the copy. They can tell what is hidden.
    pub remaining_texts: u64,
}

/// Error returned by [`Redactor`].
#[derive(Debug)]
#[non_exhaustive]
pub enum RedactError {
    /// The area is empty, or not entirely in the pictures.
    InvalidArea,
    /// The time is empty, or after the end of the recording.
    InvalidTime,
    /// There is nothing to hide.
    Nothing,
    /// An area is not black in the copy, or some sound is not silent. The copy is removed.
    NotHidden,
    /// The copy cannot be made.
    Rewrite(RewriteError),
}

impl fmt::Display for RedactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidArea => "the area is not in the pictures",
            Self::InvalidTime => "the time is not in the recording",
            Self::Nothing => "there is nothing to hide",
            Self::NotHidden => "an area or some sound is not hidden in the copy",
            Self::Rewrite(_) => "failed to make the copy",
        })
    }
}

impl error::Error for RedactError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::Rewrite(error) => Some(error),
            _ => None,
        }
    }
}

impl From<RewriteError> for RedactError {
    fn from(error: RewriteError) -> Self {
        Self::Rewrite(error)
    }
}

impl Redactor {
    /// Opens a WebM or MP4 file. Its content tells its format, not its name.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be read, when it is encrypted, and when its first video cannot be encoded again: it is transparent, or
    /// there are others.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, RedactError> {
        // The current folder can change before the copy.
        let path = env::current_dir()
            .map_err(|error| RewriteError::Input(Error::Open(error)))?
            .join(path);
        let mut input = Input::open(&path)?;
        // This fails for the files that cannot be copied, such as encrypted ones.
        input.header()?;
        let tracks = input.tracks();
        let redactor = Self {
            codec: input.codec(),
            size: input.size(),
            duration_ns: input.duration_ns().filter(|duration_ns| *duration_ns > 0),
            path,
            areas: Vec::new(),
            text_times: Vec::new(),
            silent_times: Vec::new(),
            has_unknown_sound: tracks
                .values()
                .any(|track| sound::is_sound(track) && !sound::can_be_silent(track)),
            removes_tags: false,
        };
        input.check_can_encode(&mut Hiding::new(&redactor, |_| ControlFlow::Continue(())))?;
        Ok(redactor)
    }

    /// Returns the width and the height of the pictures, as the file tells them. They can change during a recording.
    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Returns the duration, or `None` if the file does not tell it.
    #[must_use]
    pub fn duration_ns(&self) -> Option<u64> {
        self.duration_ns
    }

    /// Makes an area black during a time. Its sides move to even positions, so that it can be a little larger.
    ///
    /// Where the pictures have another size than the one of the area, they become entirely black, since its position has no meaning
    /// there. When the size changes in the middle, add an area for each part of the time.
    ///
    /// # Errors
    ///
    /// Fails with [`RedactError::InvalidArea`] or [`RedactError::InvalidTime`], as this is probably a mistake: nothing would be hidden
    /// there.
    pub fn add_area(&mut self, area: &RedactArea) -> Result<(), RedactError> {
        self.check_time(&(area.start_ns..area.end_ns))?;
        let area = HiddenArea::new(area, self.size).ok_or(RedactError::InvalidArea)?;
        self.areas.push(area);
        Ok(())
    }

    /// Removes the events, subtitles and chapters of a time, also those that only have a part in it.
    ///
    /// Without this, they stay, and [`RedactSummary::remaining_texts`] counts those of the time of an area. A text without a duration
    /// only counts for the moment when it starts.
    ///
    /// # Errors
    ///
    /// Fails with [`RedactError::InvalidTime`].
    pub fn remove_texts(&mut self, time_ns: Range<u64>) -> Result<(), RedactError> {
        self.check_time(&time_ns)?;
        self.text_times
            .push(with_margin(time_ns).ok_or(RedactError::InvalidTime)?);
        Ok(())
    }

    /// Replaces the sound of a time by silence. The packets have the same times, and the other ones are copied without a change.
    ///
    /// The silence starts and ends up to 40 ms earlier and later with packets of 20 ms, which are the usual ones: the decoder also
    /// mixes a part of a packet in the next one. Nothing happens if there is no sound at that time.
    ///
    /// # Errors
    ///
    /// Fails with [`RedactError::InvalidTime`], and with [`RewriteError::Unsupported`] if the file has other sound than Opus with one or
    /// two channels.
    pub fn silence_sound(&mut self, time_ns: Range<u64>) -> Result<(), RedactError> {
        self.check_time(&time_ns)?;
        if self.has_unknown_sound {
            return Err(RewriteError::Unsupported("only Opus sound can be replaced by silence").into());
        }
        self.silent_times.push(time_ns);
        Ok(())
    }

    /// Removes the title of the file and all its tags, which have no time. The names of the tracks stay.
    pub fn remove_tags(&mut self) {
        self.removes_tags = true;
    }

    fn check_time(&self, time: &Range<u64>) -> Result<(), RedactError> {
        let is_after_end = self.duration_ns.is_some_and(|duration_ns| time.start >= duration_ns);
        if time.is_empty() || is_after_end {
            return Err(RedactError::InvalidTime);
        }
        Ok(())
    }

    /// Writes the copy, and checks that the areas are black and the sound silent in it.
    ///
    /// The copy only appears when it is complete and right, as with [`rewrite_file`]. It cannot be the recording.
    ///
    /// `progress` is called often. [`ControlFlow::Break`] stops with [`RewriteError::Cancelled`].
    ///
    /// # Errors
    ///
    /// Fails with [`RedactError::Nothing`] if there is no area, sound, text or tag to hide, with [`RedactError::InvalidTime`] if the file does
    /// not tell its duration and an area is after its end, with [`RedactError::NotHidden`], and when the copy cannot be made.
    pub fn run(
        &self,
        output: impl AsRef<Path>,
        progress: impl FnMut(Progress) -> ControlFlow<()>,
    ) -> Result<RedactSummary, RedactError> {
        let has_times = !(self.areas.is_empty() && self.text_times.is_empty() && self.silent_times.is_empty());
        if !has_times && !self.removes_tags {
            return Err(RedactError::Nothing);
        }
        let mut hiding = Hiding::new(self, progress);
        let result = rewrite_file(&self.path, output, &mut hiding);
        if let Some(error) = hiding.refusal {
            return Err(error);
        }
        let summary = result?;
        Ok(RedactSummary {
            encoded_pictures: summary.encoded_pictures,
            left_out_pictures: summary.left_out_pictures,
            lost_pictures: summary.lost_pictures,
            remaining_texts: hiding.remaining_texts,
        })
    }
}

/// The work of [`Redactor::run`].
struct Hiding<'a, P> {
    redactor: &'a Redactor,
    progress: P,
    remaining_texts: u64,
    silence: SilentPacket,
    /// Why the copy is refused.
    refusal: Option<RedactError>,
}

impl<'a, P: FnMut(Progress) -> ControlFlow<()>> Hiding<'a, P> {
    /// Part of the progress for the copy. The rest is for the check, which only decodes.
    const COPY_PART: f64 = 0.8;

    fn new(redactor: &'a Redactor, progress: P) -> Self {
        Self {
            redactor,
            progress,
            remaining_texts: 0,
            silence: SilentPacket::default(),
            refusal: None,
        }
    }

    /// Tells whether to remove a text, and counts those that stay.
    fn is_text_removed(&mut self, shown: &Range<u64>) -> bool {
        let is_removed = self.redactor.text_times.iter().any(|time| is_during(shown, time));
        if !is_removed && self.redactor.areas.iter().any(|area| is_during(shown, &area.time)) {
            self.remaining_texts += 1;
        }
        is_removed
    }

    fn change_header(&mut self, header: &mut SegmentHeader) {
        if self.redactor.removes_tags {
            header.title = None;
            header.tags.clear();
        }
        let starts: Vec<u64> = header.chapters.iter().map(|chapter| chapter.start_ns).collect();
        let mut removed = Vec::new();
        header.chapters.retain(|chapter| {
            let next_ns = starts
                .iter()
                .copied()
                .filter(|start_ns| *start_ns > chapter.start_ns)
                .min();
            let end_ns = chapter.end_ns.or(next_ns).unwrap_or(u64::MAX);
            let is_removed = self.is_text_removed(&(chapter.start_ns..end_ns));
            if is_removed {
                removed.extend(chapter.uid.map(TagTarget::Chapter));
            }
            !is_removed
        });
        // These can have the same text.
        let is_about_removed = |target: &TagTarget| removed.contains(target);
        header.tags.retain(|tag| !tag.targets.iter().any(is_about_removed));
    }
}

impl<P: FnMut(Progress) -> ControlFlow<()>> Rewrite for Hiding<'_, P> {
    fn needs_encoding(&mut self, group: &Group) -> bool {
        let shown = group.start_ns..group.end_ns;
        self.redactor.areas.iter().any(|area| is_during(&shown, &area.time))
    }

    fn create_encoder(
        &mut self,
        group: &Group,
        format: &PictureFormat,
    ) -> Result<Box<dyn PictureEncoder>, EncodeError> {
        let codec = self.redactor.codec;
        let settings = EncoderSettings::for_copy(codec, format, group.bitrate(), group.frame_rate())?;
        Ok(Box::new(CopyEncoder::new(codec, settings, None)?))
    }

    fn change(&mut self, picture: &mut PictureBuffer, shown: Range<u64>) {
        let format = *picture.format();
        for region in regions(&self.redactor.areas, &shown, (format.width, format.height)) {
            region.fill(&format, picture.planes_mut());
        }
    }

    fn is_left_out(
        &mut self,
        (picture, shown): (&PictureBuffer, Range<u64>),
        (last, last_shown): (&PictureBuffer, Range<u64>),
    ) -> bool {
        let size = (picture.format().width, picture.format().height);
        let mut regions_now = regions(&self.redactor.areas, &shown, size).peekable();
        // The last picture would stay on the screen, so it must hide the same areas.
        regions_now.peek().is_some()
            && regions_now.eq(regions(&self.redactor.areas, &last_shown, size))
            && picture.is_like(last)
    }

    fn header(&mut self, mut header: FileHeader, _packet: &[u8]) -> Result<FileHeader, RewriteError> {
        match &mut header {
            FileHeader::WebM(header) => self.change_header(header),
            FileHeader::Mp4(header) => {
                if self.redactor.removes_tags {
                    header.tags.clear();
                }
            }
        }
        Ok(header)
    }

    fn other_packet<'a>(&'a mut self, track: &Track, mut packet: Packet<'a>) -> Option<Packet<'a>> {
        let start_ns = packet.frame.timestamp_ns;
        if sound::is_sound(track) {
            if sound::is_silent(
                &self.redactor.silent_times,
                SoundFile::Recording,
                track,
                start_ns,
                packet.frame.data,
            ) {
                packet.frame.data = self.silence.like(packet.frame.data)?;
                packet.additions = &[];
            }
            return Some(packet);
        }
        let end_ns = start_ns.saturating_add(packet.duration_ns.unwrap_or(0));
        let is_removed = track.is_text() && self.is_text_removed(&(start_ns..end_ns));
        (!is_removed).then_some(packet)
    }

    fn progress(&mut self, progress: Progress) -> ControlFlow<()> {
        (self.progress)(progress.scaled(0.0..Self::COPY_PART))
    }

    fn check(&mut self, copy: &Path) -> Result<(), RewriteError> {
        let areas: Vec<_> = self.redactor.areas.iter().map(HiddenArea::to_check).collect();
        let silent_times = &self.redactor.silent_times;
        let progress = |progress: Progress| (self.progress)(progress.scaled(Self::COPY_PART..1.0));
        self.refusal = check::check(copy, &areas, silent_times, progress)?;
        match self.refusal {
            Some(_) => Err(RewriteError::Refused),
            None => Ok(()),
        }
    }
}
