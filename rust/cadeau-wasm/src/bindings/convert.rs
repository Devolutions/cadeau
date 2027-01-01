//! What decodes recordings to make something else: other codecs, previews, hidden areas and still parts.

use core::ops::ControlFlow;

use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::{Clamped, JsError, JsValue};
use xmf_aes::Aes128;
use xmf_media::{
    ActivityDetector, Container, Converter, ConverterSettings, FileSource, MaxSize, PictureChecker, Preview,
    PreviewMode, PreviewPicture, Progress, RedactArea, RedactStyle, Redactor, Silence, StillFinder, StillPart,
};
use xmf_record::{write_clip, ClipSettings, Destination, FileKey};
use xmf_webm::{shorten, Encryption, Reader, Recovery};

use super::copy::{buffered, RecordingCopy};
use super::js::{date_utc_ns, js_error, to_ms, to_ns, to_number};
use super::key::{key, random_u64, random_uid};
use super::sink::Output;
use super::storage::{FileAccess, Input, RecordingSource};
use crate::codec::video_codec;
use crate::pixels::swap_red_blue;

#[wasm_bindgen(typescript_custom_section)]
const TYPES: &str = r"
/** Tells how much is done, from 0 to 1. Returning `false` stops the work, which then fails. */
export type ProgressCallback = (done: number) => boolean | void;
";

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(typescript_type = "ProgressCallback")]
    pub type ProgressCallback;
    #[wasm_bindgen(method, catch)]
    fn call(this: &ProgressCallback, this_arg: &JsValue, done: f64) -> Result<JsValue, JsValue>;
}

/// Tells the progress to a page, and whether to go on.
///
/// An exception also stops the work. It is not the one that the page then receives.
fn report(callback: Option<&ProgressCallback>, progress: Progress) -> ControlFlow<()> {
    let Some(callback) = callback else {
        return ControlFlow::Continue(());
    };
    let done = to_number(progress.done) / to_number(progress.total.max(1));
    match callback.call(&JsValue::UNDEFINED, done) {
        Ok(answer) if answer != false => ControlFlow::Continue(()),
        _ => ControlFlow::Break(()),
    }
}

/// Opens a recording for the functions that read it several times at once.
fn file_source(source: RecordingSource) -> Result<FileSource, JsError> {
    Ok(match Input::new(source)? {
        Input::Memory(file) => FileSource::from_reader(file),
        Input::File(file) => FileSource::from_reader(file),
    })
}

/// Encodes the pictures of a recording again with another codec, and copies the rest.
///
/// `format` is that of the new file. By default, H.264 goes to MP4, and the others to WebM, which cannot have H.264. `mkv` is a Matroska
/// file, which keeps all the sounds, texts, chapters, tags and attached files, but which browsers do not play.
///
/// `quality` is from 1 to 10, and is 5 by default. The `notes` of the copy tell what is lost.
#[wasm_bindgen(js_name = convertRecording)]
pub fn convert_recording(
    source: RecordingSource,
    codec: &str,
    #[wasm_bindgen(unchecked_param_type = "\"webm\" | \"mp4\" | \"mkv\" | undefined")] format: Option<String>,
    quality: Option<u32>,
    progress: Option<ProgressCallback>,
    output: Option<FileAccess>,
) -> Result<RecordingCopy, JsError> {
    let codec = video_codec(codec)?;
    let container = match format.as_deref() {
        None => Container::for_output(None, codec),
        Some("webm") => Container::WebM,
        Some("mp4") => Container::Mp4,
        Some("mkv") => Container::Matroska,
        Some(other) => return Err(JsError::new(&format!("unknown format {other}"))),
    };
    let mut converter = Converter::open(file_source(source)?).map_err(js_error)?;
    let mut settings = ConverterSettings::new(codec);
    settings.container = Some(container);
    settings.quality = quality.unwrap_or(settings.quality);
    settings.date_utc_ns = date_utc_ns();
    settings.first_track_uid = Some(random_uid()?);
    let losses = converter.losses(codec, container);
    let output = converter.run_to(Output::new(output)?, settings, |done| report(progress.as_ref(), done));
    let mut copy = RecordingCopy::new(output.map_err(js_error)?);
    let losses = [
        (losses.sound, "the sound is lost"),
        (losses.text, "some texts are lost"),
        (losses.chapters, "the chapters are lost"),
        (losses.tags, "some tags are lost"),
        (losses.other_video, "the other videos are lost"),
        (losses.transparency, "the transparency is lost"),
        (losses.colors, "some of the colors are lost"),
        (losses.attachments, "some attachments or covers are lost"),
    ];
    let losses = losses.into_iter().filter(|(is_lost, _)| *is_lost);
    copy.notes = losses.map(|(_, note)| note.to_owned()).collect();
    if converter.lost_pictures() > 0 {
        copy.notes
            .push(format!("{} pictures were damaged", converter.lost_pictures()));
    }
    Ok(copy)
}

/// Picture of a recording.
#[wasm_bindgen]
#[derive(Debug)]
pub struct PreviewImage {
    /// In pixels.
    #[wasm_bindgen(readonly)]
    pub width: u32,
    /// In pixels.
    #[wasm_bindgen(readonly)]
    pub height: u32,
    /// Time of the picture in milliseconds.
    #[wasm_bindgen(readonly)]
    pub timestamp: f64,
    pixels: Vec<u8>,
}

#[wasm_bindgen]
impl PreviewImage {
    /// Takes the pixels in red, green, blue, alpha. This can only be done once.
    #[wasm_bindgen(js_name = takePixels)]
    pub fn take_pixels(&mut self) -> Clamped<Vec<u8>> {
        Clamped(core::mem::take(&mut self.pixels))
    }
}

impl PreviewImage {
    fn new(picture: &PreviewPicture<'_>) -> Self {
        let row = picture.width as usize * xmf_media::Picture::BYTES_PER_PIXEL;
        let rows = picture.data.chunks(picture.step as usize);
        let mut pixels = Vec::with_capacity(row * picture.height as usize);
        rows.for_each(|step| pixels.extend_from_slice(&step[..row]));
        swap_red_blue(&mut pixels);
        Self {
            width: picture.width,
            height: picture.height,
            timestamp: to_ms(picture.time_ns),
            pixels,
        }
    }
}

/// Makes pictures of a WebM or MP4 file at any time.
#[wasm_bindgen]
#[derive(Debug)]
pub struct RecordingPreview {
    preview: Preview,
    cipher: Option<Aes128>,
}

fn max_size(width: Option<u32>, height: Option<u32>) -> MaxSize {
    MaxSize { width, height }
}

#[wasm_bindgen]
impl RecordingPreview {
    /// Opens a recording, with its key of 16 bytes if it is encrypted.
    #[wasm_bindgen(constructor)]
    pub fn new(source: RecordingSource, key_bytes: Option<Vec<u8>>) -> Result<RecordingPreview, JsError> {
        let source = file_source(source)?;
        let cipher = key_bytes.as_deref().map(key).transpose()?;
        let preview = match &cipher {
            Some(cipher) => Preview::open_with_cipher(source, cipher.clone()),
            None => Preview::open(source),
        };
        Ok(Self {
            preview: preview.map_err(js_error)?,
            cipher,
        })
    }

    /// Duration in milliseconds, when the file tells it.
    #[wasm_bindgen(getter)]
    pub fn duration(&self) -> Option<f64> {
        self.preview.duration_ns().map(to_ms)
    }

    /// The picture that is shown at a time in milliseconds. It becomes smaller if it does not fit in the largest width and height.
    pub fn picture(
        &mut self,
        timestamp: f64,
        max_width: Option<u32>,
        max_height: Option<u32>,
    ) -> Result<PreviewImage, JsError> {
        let max = max_size(max_width, max_height);
        let picture = self.preview.picture(to_ns(timestamp)?, PreviewMode::Exact, max);
        picture.map(|picture| PreviewImage::new(&picture)).map_err(js_error)
    }

    /// A picture that is close to a time, and after the last one if possible. It is faster for many pictures.
    #[wasm_bindgen(js_name = nextPicture)]
    pub fn next_picture(
        &mut self,
        timestamp: f64,
        max_width: Option<u32>,
        max_height: Option<u32>,
    ) -> Result<PreviewImage, JsError> {
        let picture = self
            .preview
            .next_picture(to_ns(timestamp)?, max_size(max_width, max_height));
        picture.map(|picture| PreviewImage::new(&picture)).map_err(js_error)
    }

    /// The first picture that shows something, and not only one color.
    #[wasm_bindgen(js_name = firstPicture)]
    pub fn first_picture(&mut self, max_width: Option<u32>, max_height: Option<u32>) -> Result<PreviewImage, JsError> {
        let picture = self.preview.first_picture(max_size(max_width, max_height));
        picture.map(|picture| PreviewImage::new(&picture)).map_err(js_error)
    }

    /// Makes a short video without sound: a WebM file in VP9, with pictures that are spread over the recording.
    ///
    /// There are 1 to 1000 pictures, and each one is shown for a duration in milliseconds, from 20 ms to one minute. The clip of an
    /// encrypted recording has the same key.
    pub fn clip(
        &mut self,
        pictures: u32,
        picture_duration: f64,
        max_width: Option<u32>,
        max_height: Option<u32>,
        output: Option<FileAccess>,
    ) -> Result<RecordingCopy, JsError> {
        let encryption = match (&self.cipher, self.preview.file().key_id()) {
            (Some(cipher), Some(id)) => Some(FileKey::new(Encryption::new(id), cipher.clone(), random_u64()?)),
            _ => None,
        };
        let settings = ClipSettings {
            pictures,
            picture_duration_ns: to_ns(picture_duration)?,
            max_size: max_size(max_width, max_height),
            encryption,
            date_utc_ns: date_utc_ns(),
            first_track_uid: Some(random_uid()?),
        };
        let output = Destination::<_, Vec<u8>>::File(buffered(output)?);
        match write_clip(&mut self.preview, settings, || Ok(output)).map_err(js_error)? {
            Destination::File(clip) => RecordingCopy::from_buffered(clip),
            Destination::Stream(clip) => Ok(RecordingCopy::from_bytes(Some(clip))),
        }
    }
}

/// Hides areas, sound, texts and tags in a copy of a recording. All the times are in milliseconds.
///
/// Look at the copy before you give it to somebody: what is not asked stays, such as the same content elsewhere.
#[wasm_bindgen]
#[derive(Debug)]
pub struct RecordingRedactor(Redactor);

/// Returns a range of times. Without an end, it goes to the end of the recording.
fn times(start: f64, end: Option<f64>) -> Result<core::ops::Range<u64>, JsError> {
    Ok(to_ns(start)?..end.map_or(Ok(u64::MAX), to_ns)?)
}

#[wasm_bindgen]
impl RecordingRedactor {
    /// Opens a recording, which cannot be encrypted.
    #[wasm_bindgen(constructor)]
    pub fn new(source: RecordingSource) -> Result<RecordingRedactor, JsError> {
        Redactor::open(file_source(source)?).map(Self).map_err(js_error)
    }

    /// Width in pixels.
    #[wasm_bindgen(getter)]
    pub fn width(&self) -> u32 {
        self.0.size().0
    }

    /// Height in pixels.
    #[wasm_bindgen(getter)]
    pub fn height(&self) -> u32 {
        self.0.size().1
    }

    /// Duration in milliseconds, when the file tells it.
    #[wasm_bindgen(getter)]
    pub fn duration(&self) -> Option<f64> {
        self.0.duration_ns().map(to_ms)
    }

    /// Hides an area of the pictures, in pixels.
    ///
    /// `style` is "black" by default. "blurNotSafe" and "squaresNotSafe" are only for how the picture looks: a program can read what was
    /// there.
    #[wasm_bindgen(js_name = addArea)]
    #[allow(clippy::too_many_arguments)] // A rectangle and a time.
    pub fn add_area(
        &mut self,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        start: f64,
        end: Option<f64>,
        style: Option<String>,
    ) -> Result<(), JsError> {
        let time = times(start, end)?;
        let style = match style.as_deref() {
            None | Some("black") => RedactStyle::Black,
            Some("blurNotSafe") => RedactStyle::BlurNotSafe,
            Some("squaresNotSafe") => RedactStyle::SquaresNotSafe,
            Some(_) => return Err(JsError::new("the style must be black, blurNotSafe or squaresNotSafe")),
        };
        let area = RedactArea {
            x,
            y,
            width,
            height,
            start_ns: time.start,
            end_ns: time.end,
            style,
            ..RedactArea::default()
        };
        self.0.add_area(&area).map_err(js_error)
    }

    /// Removes the events and the other texts of a time.
    #[wasm_bindgen(js_name = removeTexts)]
    pub fn remove_texts(&mut self, start: f64, end: Option<f64>) -> Result<(), JsError> {
        self.0.remove_texts(times(start, end)?).map_err(js_error)
    }

    /// Replaces the sound of a time by silence.
    #[wasm_bindgen(js_name = silenceSound)]
    pub fn silence_sound(&mut self, start: f64, end: Option<f64>) -> Result<(), JsError> {
        self.0.silence_sound(times(start, end)?).map_err(js_error)
    }

    /// Removes the tags and the other texts about the whole recording.
    #[wasm_bindgen(js_name = removeTags)]
    pub fn remove_tags(&mut self) {
        self.0.remove_tags();
    }

    /// Accepts that the copy of a transparent recording is opaque.
    #[wasm_bindgen(js_name = dropTransparency)]
    pub fn drop_transparency(&mut self) {
        self.0.drop_transparency();
    }

    /// Accepts that the copy of an MP4 file does not have its sound in AAC, its second sound, its subtitles and its chapters.
    #[wasm_bindgen(js_name = dropTracks)]
    pub fn drop_tracks(&mut self) {
        self.0.drop_tracks();
    }

    /// Writes the copy. Its `notes` tell what else changed, and how many texts are still there.
    pub fn run(
        &self,
        progress: Option<ProgressCallback>,
        output: Option<FileAccess>,
    ) -> Result<RecordingCopy, JsError> {
        let run = self
            .0
            .run_to(Output::new(output)?, |done| report(progress.as_ref(), done));
        let (output, summary) = run.map_err(js_error)?;
        let mut copy = RecordingCopy::new(output);
        let counts = [
            (summary.encoded_pictures, "pictures were encoded again"),
            (summary.left_out_pictures, "pictures were left out"),
            (summary.lost_pictures, "pictures were damaged"),
            (summary.remaining_texts, "texts are still there"),
        ];
        let counts = counts.into_iter().filter(|(count, _)| *count > 0);
        copy.notes = counts.map(|(count, note)| format!("{count} {note}")).collect();
        Ok(copy)
    }
}

/// Parts of a recording where nothing happens.
#[wasm_bindgen(js_name = StillParts)]
#[derive(Debug)]
pub struct JsStillParts(xmf_media::StillParts);

fn to_times(parts: &[StillPart]) -> Vec<f64> {
    parts
        .iter()
        .flat_map(|part| [part.start_ns, part.end_ns])
        .map(to_ms)
        .collect()
}

#[wasm_bindgen(js_class = StillParts)]
impl JsStillParts {
    /// Starts and ends of the still parts, in turn, in milliseconds.
    #[wasm_bindgen(getter)]
    pub fn still(&self) -> Vec<f64> {
        to_times(&self.0.still)
    }

    /// Starts and ends of the parts that cannot be decoded, in turn, in milliseconds.
    #[wasm_bindgen(getter)]
    pub fn unknown(&self) -> Vec<f64> {
        to_times(&self.0.unknown)
    }
}

fn silence(is_quiet: bool) -> Silence {
    if is_quiet {
        Silence::Quiet
    } else {
        Silence::Digital
    }
}

/// Finds the parts where the picture does not change and nothing is heard, for at least a time in milliseconds. It is 2 seconds by default.
///
/// With `quietIsSilent`, sound below -60 dBFS counts as silence.
#[wasm_bindgen(js_name = findStillParts)]
pub fn find_still_parts(
    source: RecordingSource,
    min_duration: Option<f64>,
    quiet_is_silent: bool,
    key_bytes: Option<Vec<u8>>,
) -> Result<JsStillParts, JsError> {
    let mut finder = StillFinder::new().with_silence(silence(quiet_is_silent));
    if let Some(min) = min_duration {
        finder = finder.with_min_ns(to_ns(min)?);
    }
    let source = file_source(source)?;
    let parts = match key_bytes {
        Some(bytes) => finder.find_with_cipher(source, key(&bytes)?),
        None => finder.find(source),
    };
    parts.map(JsStillParts).map_err(js_error)
}

/// Copies a WebM file with shorter pauses, of at most a time in milliseconds. The `times` of the copy are the starts and the ends in the
/// original of what is left out.
#[wasm_bindgen(js_name = shortenRecording)]
pub fn shorten_recording(
    source: RecordingSource,
    max_pause: f64,
    quiet_is_silent: bool,
    output: Option<FileAccess>,
) -> Result<RecordingCopy, JsError> {
    let mut reader = Reader::new(Input::new(source)?).map_err(js_error)?;
    let mut detector = ActivityDetector::new(silence(quiet_is_silent));
    let shortened = shorten(&mut reader, buffered(output)?, to_ns(max_pause)?, |track, packet| {
        detector.is_active(track, &packet)
    });
    let (output, removed) = shortened.map_err(js_error)?;
    Ok(RecordingCopy::from_buffered(output)?.with_parts(removed.iter().map(|part| [part.start_ns, part.end_ns])))
}

/// Copies what can be read and decoded of a WebM file. The pictures that are damaged, and those after them, are left out up to the next key
/// frame.
#[wasm_bindgen(js_name = repairPictures)]
pub fn repair_pictures(source: RecordingSource, output: Option<FileAccess>) -> Result<RecordingCopy, JsError> {
    let mut recovery = Recovery::new(Input::new(source)?).map_err(js_error)?;
    let mut checker = PictureChecker::new();
    let repaired =
        recovery.repair_without_invalid_pictures(buffered(output)?, |track, packet| checker.is_right(track, &packet));
    let (output, problems) = repaired.map_err(js_error)?;
    let mut copy = RecordingCopy::from_buffered(output)?;
    let note = |problem: xmf_webm::Problem| format!("{:?} at {} ms", problem.kind, to_ms(problem.time_ns));
    copy.notes = problems.into_iter().map(note).collect();
    Ok(copy)
}
