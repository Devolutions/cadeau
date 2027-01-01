//! Copies of recordings where something is hidden.

mod area;
mod check;
mod layer;
mod sound;
mod style;
mod swallowed;

use core::fmt;
use core::ops::{ControlFlow, Range};
use std::error;
use std::io::{Read, Seek, Write};
use std::path::Path;

pub use area::RedactArea;
use area::{is_during, regions, with_margin, HiddenArea, Region};
use layer::{remove_layer, LayerReader};
use sound::{SilentPacket, SoundFile};
pub use style::RedactStyle;
use xmf_webm::{Packet, SegmentHeader, TagTarget, Track};

use crate::convert::first_samples;
use crate::rewrite::{is_layer, Input, InputPacket};
use crate::{
    rewrite_file, rewrite_to, CopyEncoder, EncodeError, EncoderSettings, Error, FileHeader, FileSource, Group, Loss,
    PictureBuffer, PictureEncoder, PictureFormat, Progress, Rewrite, RewriteError, Summary, VideoCodec, VideoFile,
};

/// Hides parts of a finished recording in a copy: areas of the pictures, sound, texts and tags.
///
/// The areas become black before the pictures are encoded again, so the copy does not have what was there. [Other styles](RedactStyle)
/// do not hide a secret. Only the groups of pictures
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
/// - The same content elsewhere: in another area or at another time, in texts and in the sound unless they are removed, in previews that
///   were made before.
/// - Pictures where something else changes. A few can stay on a still screen too, and more in a VP8 recording of the lowest quality, since
///   the encoder improves it with each one.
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
    source: FileSource,
    codec: VideoCodec,
    size: (u32, u32),
    duration_ns: Option<u64>,
    areas: Vec<HiddenArea>,
    /// When the texts are removed.
    text_times: Vec<Range<u64>>,
    /// When there is no sound.
    silent_times: Vec<Range<u64>>,
    has_unknown_sound: bool,
    /// Whether the file says that the pictures are transparent.
    is_transparent: bool,
    drops_transparency: bool,
    /// Whether a copy has less sound or texts than the file.
    loses_tracks: bool,
    drops_tracks: bool,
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
    /// There is an area, and some pictures are transparent, or their transparency cannot be read. The new ones would not be. See
    /// [`Redactor::drop_transparency`].
    Transparent,
    /// An MP4 file of another program has sound, texts or covers that the copy cannot have, such as AAC, or a Matroska file has attached files or
    /// texts that WebM does not have, such as SRT. See [`Redactor::drop_tracks`].
    LostTracks,
    /// An area is not black in the copy, some sound is not silent, or the list of the events has a text that is not in the copy. The
    /// copy is removed.
    NotHidden,
    /// The recording is damaged, and something is not hidden in the copy. Either some pictures cannot be decoded, so that the picture before
    /// stays on the screen or the times are not the same. Or the size of a frame is wrong, and its data has what follows in the file, such
    /// as texts, sound or pictures. The copy is removed.
    LostPictures,
    /// The copy cannot be made.
    Rewrite(RewriteError),
}

impl fmt::Display for RedactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidArea => "the area is not in the pictures",
            Self::InvalidTime => "the time is not in the recording",
            Self::Nothing => "there is nothing to hide",
            Self::Transparent => "the pictures are transparent",
            Self::LostTracks => "the copy cannot have all the sound, texts and attached files of this recording",
            Self::NotHidden => "an area, some sound or a text is not hidden in the copy",
            Self::LostPictures => "the recording is damaged, and something would not be hidden in the copy",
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
    /// Opens a WebM or MP4 file, from its path or a [`FileSource`]. Its content tells its format, not its name.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be read, when it is encrypted, and when there are several videos.
    pub fn open(source: impl Into<FileSource>) -> Result<Self, RedactError> {
        // The current folder can change before the copy.
        let source = source.into().absolute();
        let source = source.map_err(|error| RewriteError::Input(Error::Open(error)))?;
        let mut input = Input::open(&source)?;
        // This fails for the files that cannot be copied, such as encrypted ones.
        input.header()?;
        let tracks = input.tracks();
        let foreign = input.foreign_tracks();
        if foreign.video {
            return Err(RewriteError::SEVERAL_VIDEOS.into());
        }
        let redactor = Self {
            codec: input.codec(),
            size: input.size(),
            duration_ns: input.duration_ns().filter(|duration_ns| *duration_ns > 0),
            source,
            areas: Vec::new(),
            text_times: Vec::new(),
            silent_times: Vec::new(),
            has_unknown_sound: tracks
                .values()
                .any(|track| sound::is_sound(track) && !sound::can_be_silent(track)),
            is_transparent: input.is_transparent(),
            drops_transparency: false,
            loses_tracks: foreign.sound || foreign.text || foreign.chapters || foreign.attachments,
            drops_tracks: false,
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

    /// Hides an area during a time. It becomes black, unless it has [another style](RedactStyle). Its sides move to even positions, so that it can be a little larger.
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

    /// Accepts to lose the transparency of the pictures. Without this, [`run`](Self::run) fails if they are transparent and there is an
    /// area to hide.
    ///
    /// The colors of the transparent pixels can then be seen, if the recording has some.
    pub fn drop_transparency(&mut self) {
        self.drops_transparency = true;
    }

    /// Accepts that the copy of a file of another program does not have all its sound and texts. Without this, [`run`](Self::run)
    /// fails with [`RedactError::LostTracks`] when an MP4 file has sound in another codec than Opus, a second sound, subtitles, chapters or
    /// covers, which can show what has to be hidden, and when a Matroska file has attached files, or texts that WebM does not have, such as SRT.
    pub fn drop_tracks(&mut self) {
        self.drops_tracks = true;
    }

    fn check_time(&self, time: &Range<u64>) -> Result<(), RedactError> {
        let is_after_end = self.duration_ns.is_some_and(|duration_ns| time.start >= duration_ns);
        if time.is_empty() || is_after_end {
            return Err(RedactError::InvalidTime);
        }
        Ok(())
    }

    /// Writes the copy, and checks that the areas are black and the sound silent in it, and that its
    /// [list of the events](SegmentHeader::has_event_list) has nothing else than its events.
    ///
    /// The copy only appears when it is complete and right, as with [`rewrite_file`]. It cannot be the recording.
    ///
    /// Browsers give a layer with the transparency to each picture that they record from a canvas, even if everything is opaque. With an
    /// area, this first reads these layers, and drops them if they are.
    ///
    /// `progress` is called often. [`ControlFlow::Break`] stops with [`RewriteError::Cancelled`].
    ///
    /// # Errors
    ///
    /// Fails with [`RedactError::Nothing`] if there is no area, sound, text or tag to hide, with [`RedactError::InvalidTime`] if the file does
    /// not tell its duration and an area is after its end, with [`RedactError::NotHidden`] or [`RedactError::LostPictures`], and when the copy cannot be made.
    pub fn run(
        &self,
        output: impl AsRef<Path>,
        progress: impl FnMut(Progress) -> ControlFlow<()>,
    ) -> Result<RedactSummary, RedactError> {
        self.hide(progress, |source, hiding| {
            rewrite_file(source, output, hiding).map(|summary| ((), summary))
        })
        .map(|((), summary)| summary)
    }

    /// Does the same as [`run`](Self::run), but writes the copy to `output`, which it returns. This is for browsers, which have no
    /// paths.
    ///
    /// # Errors
    ///
    /// Fails in the cases of [`run`](Self::run) and [`rewrite_to`]. **What was written can then show what should be hidden.**
    pub fn run_to<W: Read + Write + Seek + Send + 'static>(
        &self,
        output: W,
        progress: impl FnMut(Progress) -> ControlFlow<()>,
    ) -> Result<(W, RedactSummary), RedactError> {
        self.hide(progress, |source, hiding| rewrite_to(source, output, hiding))
    }

    /// Fails if the first picture shows that none can be encoded again.
    fn check_samples(&self) -> Result<(), RedactError> {
        if self.areas.is_empty() {
            return Ok(());
        }
        // If the picture cannot be decoded, the copy tells why.
        let samples = VideoFile::open(self.source.clone())
            .ok()
            .and_then(|mut file| first_samples(&mut file));
        match samples {
            Some((bit_depth, _)) if bit_depth > 8 => Err(RewriteError::from(EncodeError::TOO_MANY_BITS).into()),
            _ => Ok(()),
        }
    }

    fn hide<T, P: FnMut(Progress) -> ControlFlow<()>>(
        &self,
        progress: P,
        rewrite: impl FnOnce(FileSource, &mut Hiding<'_, P>) -> Result<(T, Summary), RewriteError>,
    ) -> Result<(T, RedactSummary), RedactError> {
        let has_times = !(self.areas.is_empty() && self.text_times.is_empty() && self.silent_times.is_empty());
        if !has_times && !self.removes_tags {
            return Err(RedactError::Nothing);
        }
        let mut hiding = Hiding::new(self, progress);
        if self.loses_tracks && !self.drops_tracks {
            return Err(RedactError::LostTracks);
        }
        self.check_samples()?;
        hiding.check_transparency()?;
        let result = rewrite(self.source.clone(), &mut hiding);
        if let Some(error) = hiding.refusal {
            return Err(error);
        }
        let (output, summary) = result?;
        let summary = RedactSummary {
            encoded_pictures: summary.encoded_pictures,
            left_out_pictures: summary.left_out_pictures,
            lost_pictures: summary.lost_pictures,
            remaining_texts: hiding.remaining_texts,
        };
        Ok((output, summary))
    }
}

/// Hides regions, which can have parts in common.
fn hide(regions: &[(Region, RedactStyle)], format: &PictureFormat, picture: &mut PictureBuffer) {
    let is_black = |style: RedactStyle| style == RedactStyle::Black;
    // Black comes first, since a blur would bring what is under it to what is around. It comes again at the end, since the blur also
    // brings something into it.
    let black = || regions.iter().filter(|(_, style)| is_black(*style));
    let others = regions.iter().filter(|(_, style)| !is_black(*style));
    for (region, style) in black().chain(others).chain(black()) {
        region.hide(*style, format, picture.planes_mut());
    }
}

/// The work of [`Redactor::run`].
struct Hiding<'a, P> {
    redactor: &'a Redactor,
    progress: P,
    remaining_texts: u64,
    silence: SilentPacket,
    drops_layers: bool,
    /// Progress when the copy starts.
    start: f64,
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
            drops_layers: false,
            start: 0.0,
            refusal: None,
        }
    }

    /// Decides what becomes of the transparency. Fails if some of it would be lost without a word.
    fn check_transparency(&mut self) -> Result<(), RedactError> {
        /// Part of the progress for reading the layers. They are small, but there are as many as pictures.
        const LAYER_PART: f64 = 0.2;

        // Without an area, the pictures are copied as they are.
        let is_kept = self.redactor.areas.is_empty() && !self.redactor.drops_transparency;
        if !self.redactor.is_transparent || is_kept {
            return Ok(());
        }
        if !self.redactor.drops_transparency {
            if !self.are_layers_opaque(LAYER_PART)? {
                return Err(RedactError::Transparent);
            }
            self.start = LAYER_PART;
        }
        self.drops_layers = true;
        Ok(())
    }

    fn are_layers_opaque(&mut self, part: f64) -> Result<bool, RewriteError> {
        let mut input = Input::open(&self.redactor.source)?;
        let mut layers = LayerReader::new(input.codec());
        let mut are_opaque = true;
        let duration_ns = input.duration_ns().unwrap_or(0);
        let mut last_ns = 0;
        #[allow(clippy::cast_precision_loss)] // It is only a display.
        let mut report = |done_ns: u64| {
            let done = done_ns as f64 / duration_ns.max(done_ns).max(1) as f64;
            // Without a duration, the end is not known.
            let done = if duration_ns == 0 { 0.0 } else { done };
            match (self.progress)(Progress::new(done).scaled(0.0..part)) {
                ControlFlow::Continue(()) => Ok(()),
                ControlFlow::Break(()) => Err(RewriteError::Cancelled),
            }
        };
        report(0)?;
        let result = input.read(|packet| {
            let InputPacket::Video(packet) = packet else {
                return Ok(());
            };
            // A picture without a layer is opaque.
            if let Some(layer) = packet.additions.iter().find(|data| is_layer(data)) {
                are_opaque &= layers.is_opaque(layer, packet.time_ns);
            }
            if !are_opaque {
                return Err(RewriteError::Refused);
            }
            // The times can go back in a damaged file.
            last_ns = packet.time_ns.max(last_ns);
            report(last_ns)
        });
        match result {
            Err(RewriteError::Refused) => Ok(false),
            result => result.map(|()| layers.is_end_opaque()),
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
        if self.drops_layers {
            header
                .tracks
                .iter_mut()
                .find(|track| track.is_video())
                .map(remove_layer);
        }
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
        let regions: Vec<_> = regions(&self.redactor.areas, &shown, (format.width, format.height)).collect();
        hide(&regions, &format, picture);
    }

    fn is_left_out(
        &mut self,
        (picture, shown): (&PictureBuffer, Range<u64>),
        (last, last_shown): (&PictureBuffer, Range<u64>),
    ) -> bool {
        let size = (picture.format().width, picture.format().height);
        let regions_now: Vec<_> = regions(&self.redactor.areas, &shown, size).collect();
        // Another style shows the changes, so nothing is left out for it.
        !regions_now.is_empty()
            && regions_now.iter().all(|(_, style)| *style == RedactStyle::Black)
            // The last picture would stay on the screen, so it must hide the same areas.
            && regions(&self.redactor.areas, &last_shown, size).eq(regions_now)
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

    fn accepts(&mut self, loss: Loss) -> bool {
        // All this was checked before.
        loss == Loss::Transparency
            || (self.redactor.drops_tracks && matches!(loss, Loss::Sound | Loss::Text | Loss::Attachments))
    }

    fn drops_transparency(&self) -> bool {
        self.drops_layers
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
        (self.progress)(progress.scaled(0.0..Self::COPY_PART).scaled(self.start..1.0))
    }

    fn check(&mut self, copy: &FileSource, summary: &Summary) -> Result<(), RewriteError> {
        let areas: Vec<_> = self.redactor.areas.iter().map(HiddenArea::to_check).collect();
        let silent_times = &self.redactor.silent_times;
        let progress =
            |progress: Progress| (self.progress)(progress.scaled(Self::COPY_PART..1.0).scaled(self.start..1.0));
        self.refusal = check::check(copy, &areas, silent_times, progress)?.map(|error| match error {
            RedactError::NotHidden if summary.lost_pictures > 0 => RedactError::LostPictures,
            error => error,
        });
        match self.refusal {
            Some(_) => Err(RewriteError::Refused),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // A panic is how a test fails.
mod tests {
    use xmf_color::{ChromaFormat, Plane};

    use super::*;
    use crate::{Colors, Picture};

    #[test]
    fn a_blur_does_not_spread_what_is_under_black() {
        const SIZE: (u32, u32) = (64, 48);
        let region = |x, y, width, height| {
            let area = RedactArea {
                x,
                y,
                width,
                height,
                end_ns: 1,
                ..RedactArea::default()
            };
            let area = HiddenArea::new(&area, SIZE).unwrap();
            regions(&[area], &(0..1), SIZE).next().unwrap().0
        };
        // The black area is inside of the others.
        let secret = region(20, 12, 16, 16);
        let around = region(4, 4, 50, 40);
        for style in [RedactStyle::BlurNotSafe, RedactStyle::SquaresNotSafe] {
            let regions = [(around, style), (secret, RedactStyle::Black)];
            let [first, second] = [60u8, 200].map(|level| {
                let luma: Vec<u8> = (0..SIZE.0 * SIZE.1)
                    .map(|index| {
                        let (x, y) = (index % SIZE.0, index / SIZE.0);
                        let is_secret = (20..36).contains(&x) && (12..28).contains(&y);
                        if is_secret {
                            level
                        } else {
                            100
                        }
                    })
                    .collect();
                let gray = vec![128; 32 * 24];
                let picture = Picture {
                    width: SIZE.0,
                    height: SIZE.1,
                    bit_depth: 8,
                    chroma: ChromaFormat::I420,
                    colors: Colors::SCREEN,
                    time_ns: 0,
                    planes: [(&luma, 64), (&gray, 32), (&gray, 32)].map(|(data, stride)| Plane { data, stride }),
                    alpha: None,
                };
                let mut picture = PictureBuffer::new(&picture, Colors::SCREEN);
                let format = *picture.format();
                hide(&regions, &format, &mut picture);
                picture
            });
            for (first, second) in first.planes().iter().zip(second.planes()) {
                assert!(first.data == second.data, "{style:?}");
            }
            let format = *first.format();
            assert!(secret.is_black(&format, first.planes()));
        }
    }
}
