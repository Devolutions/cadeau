//! Changes MP4 files without decoding them, and copies between MP4 and WebM.

use std::io::{self, Seek, Write};

use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::{JsCast, JsError, JsValue};
use xmf_media::{matroska_to_movie, movie_to_matroska, Container, LeftOut, LeftOutReason, MatroskaOptions};
use xmf_mp4::file::{
    Chapter, Cover, CoverFormat, Encryption, KeyId, Layout, MediaKind, Movie, Reader, SampleEntry, SegmentOptions,
    Track, TrackRole, WriteError,
};
use xmf_webm::UnsupportedTracks;

use super::copy::{buffered, RecordingCopy};
use super::js::{js_error, message, to_ms, to_ns};
use super::key::{key, random_u64, random_uid};
use super::storage::{FileAccess, Input, RecordingSource};

#[wasm_bindgen(typescript_custom_section)]
const TYPES: &str = r"
/** Receives each of the files of a movie. They have to be in the same folder. */
export type SaveFile = (name: string, data: Uint8Array) => void;
";

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(typescript_type = "SaveFile")]
    pub type SaveFile;
    #[wasm_bindgen(method, catch)]
    fn call(this: &SaveFile, this_arg: &JsValue, name: &str, data: Vec<u8>) -> Result<JsValue, JsValue>;
}

/// A file that the page gets once it is complete.
struct SegmentFile<'a> {
    name: String,
    data: Vec<u8>,
    save: &'a SaveFile,
}

impl Write for SegmentFile<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.data.write(data)
    }

    /// This is the end of the file.
    fn flush(&mut self) -> io::Result<()> {
        let data = core::mem::take(&mut self.data);
        let result = self.save.call(&JsValue::UNDEFINED, &self.name, data);
        result.map(drop).map_err(|error| io::Error::other(message(&error)))
    }
}

/// A track of an MP4 file.
#[wasm_bindgen]
#[derive(Debug)]
pub struct Mp4Track {
    /// Its number in the file. It is not its position.
    #[wasm_bindgen(readonly)]
    pub id: u32,
    kind: &'static str,
    codec: Option<String>,
    language: Option<String>,
    name: Option<String>,
    roles: Vec<&'static str>,
    /// Whether a key is needed to play it.
    #[wasm_bindgen(readonly, js_name = isEncrypted)]
    pub is_encrypted: bool,
}

impl From<&Track> for Mp4Track {
    fn from(track: &Track) -> Self {
        Self {
            id: track.id,
            kind: match track.kind {
                MediaKind::Video => "video",
                MediaKind::Audio => "audio",
                MediaKind::Text => "text",
                _ => "other",
            },
            codec: track.entries.first().map(SampleEntry::media_type_codec),
            language: track.language.clone(),
            name: track.name.clone(),
            roles: track.roles().into_iter().filter_map(role_name).collect(),
            is_encrypted: track.entries.iter().any(SampleEntry::is_encrypted),
        }
    }
}

fn role_name(role: TrackRole) -> Option<&'static str> {
    Some(match role {
        TrackRole::Forced => "forced",
        TrackRole::HearingImpaired => "hearing-impaired",
        TrackRole::VisualImpaired => "visual-impaired",
        TrackRole::Commentary => "commentary",
        TrackRole::Dubbed => "dubbed",
        _ => return None,
    })
}

#[wasm_bindgen]
impl Mp4Track {
    /// "video", "audio", "text" or "other".
    #[wasm_bindgen(getter)]
    pub fn kind(&self) -> String {
        self.kind.to_owned()
    }

    /// The codec as `MediaSource.isTypeSupported` needs it, such as "avc1.64001f".
    #[wasm_bindgen(getter)]
    pub fn codec(&self) -> Option<String> {
        self.codec.clone()
    }

    /// Such as "eng" or "en-US".
    #[wasm_bindgen(getter)]
    pub fn language(&self) -> Option<String> {
        self.language.clone()
    }

    /// Name for people.
    #[wasm_bindgen(getter)]
    pub fn name(&self) -> Option<String> {
        self.name.clone()
    }

    /// For whom the track is, or what for, if the file tells it: "forced" (subtitles that players must show), "hearing-impaired",
    /// "visual-impaired", "commentary" or "dubbed".
    #[wasm_bindgen(getter)]
    pub fn roles(&self) -> Vec<String> {
        self.roles.iter().map(|role| (*role).to_owned()).collect()
    }
}

fn key_id(id: &[u8]) -> Result<KeyId, JsError> {
    id.try_into()
        .map_err(|_| JsError::new("the ID of a key has 16 bytes in an MP4 file"))
}

/// Makes a copy of an MP4 file with some changes. The pictures and the sound stay as they are.
#[wasm_bindgen]
pub struct Mp4Editor(Movie<Input>);

#[wasm_bindgen]
impl Mp4Editor {
    /// Opens a file, which is never changed.
    #[wasm_bindgen(constructor)]
    pub fn new(source: RecordingSource) -> Result<Mp4Editor, JsError> {
        let reader = Reader::new(Input::new(source)?).map_err(js_error)?;
        Ok(Self(reader.into_movie()))
    }

    /// Duration in milliseconds.
    #[wasm_bindgen(getter)]
    pub fn duration(&self) -> f64 {
        to_ms(self.0.duration_ns())
    }

    /// The tracks that the copy has.
    #[wasm_bindgen(getter)]
    pub fn tracks(&self) -> Vec<Mp4Track> {
        self.0.tracks().map(Mp4Track::from).collect()
    }

    /// Removes the other tracks. They are the `id` of the tracks.
    #[wasm_bindgen(js_name = keepTracks)]
    pub fn keep_tracks(&mut self, ids: &[u32]) -> Result<(), JsError> {
        if let Some(id) = ids.iter().find(|id| !self.0.tracks().any(|track| track.id == **id)) {
            return Err(JsError::new(&format!("there is no track {id}")));
        }
        self.0.retain_tracks(|track| ids.contains(&track.id));
        Ok(())
    }

    /// Names and values of the tags, in turn.
    #[wasm_bindgen(getter)]
    pub fn tags(&self) -> Vec<String> {
        let tags = self.0.tags().into_iter();
        tags.flat_map(|(name, value)| [name, value]).collect()
    }

    /// Replaces all the tags with names and values, in turn. Other programs know `TITLE`, `ARTIST`, `DATE`, `COMMENT` and `DESCRIPTION`, among
    /// others.
    #[wasm_bindgen(js_name = setTags)]
    pub fn set_tags(&mut self, names_and_values: Vec<String>) -> Result<(), JsError> {
        if names_and_values.len() % 2 != 0 {
            return Err(JsError::new("a tag has a name and a value"));
        }
        let mut tags = Vec::new();
        let mut texts = names_and_values.into_iter();
        while let (Some(name), Some(value)) = (texts.next(), texts.next()) {
            if name.is_empty() {
                return Err(JsError::new("a tag has a name and a value"));
            }
            tags.push((name, value));
        }
        self.0.set_tags(&tags);
        Ok(())
    }

    /// The picture that programs show for the file, in PNG, JPEG or BMP.
    #[wasm_bindgen(getter)]
    pub fn cover(&self) -> Option<Vec<u8>> {
        self.0.covers().first().map(|cover| cover.data.to_vec())
    }

    /// Replaces this picture, or removes it. A file can have several ones, which are all replaced.
    #[wasm_bindgen(js_name = setCover)]
    pub fn set_cover(&mut self, picture: Option<Vec<u8>>) -> Result<(), JsError> {
        let Some(data) = picture else {
            self.0.set_covers(&[]);
            return Ok(());
        };
        let format = CoverFormat::detect(&data).ok_or_else(|| JsError::new("the cover must be in PNG, JPEG or BMP"))?;
        self.0.set_covers(&[Cover { format, data: &data }]);
        Ok(())
    }

    /// Times of the chapters in milliseconds.
    #[wasm_bindgen(js_name = chapterTimes)]
    pub fn chapter_times(&mut self) -> Result<Vec<f64>, JsError> {
        let chapters = self.0.read_chapters().map_err(js_error)?;
        Ok(chapters.iter().map(|chapter| to_ms(chapter.start_ns)).collect())
    }

    /// Titles of the chapters.
    #[wasm_bindgen(js_name = chapterTitles)]
    pub fn chapter_titles(&mut self) -> Result<Vec<String>, JsError> {
        let chapters = self.0.read_chapters().map_err(js_error)?;
        Ok(chapters.into_iter().map(|chapter| chapter.title).collect())
    }

    /// Replaces the chapters, with their times in milliseconds and as many titles. A chapter ends where the next one starts. Those after the
    /// end of the file are left out.
    #[wasm_bindgen(js_name = setChapters)]
    pub fn set_chapters(&mut self, times: &[f64], titles: Vec<String>) -> Result<(), JsError> {
        if times.len() != titles.len() {
            return Err(JsError::new("each chapter has a time and a title"));
        }
        let mut chapters = Vec::new();
        for (time, title) in times.iter().zip(titles) {
            chapters.push(Chapter {
                start_ns: to_ns(*time)?,
                title,
            });
        }
        self.0.set_chapters(&chapters);
        Ok(())
    }

    /// Writes the copy without encryption. `id` is the one of the key, in 16 bytes, and can be called for each key. Without the key that a
    /// track needs, writing is an error. Nothing tells whether a key is the right one.
    pub fn decrypt(&mut self, id: &[u8], old_key: &[u8]) -> Result<(), JsError> {
        self.0.add_key(key_id(id)?, key(old_key)?);
        self.0.decrypt();
        Ok(())
    }

    /// Writes the copy with encryption (the scheme `cenc`, which Encrypted Media Extensions know). The ID and the key have 16 bytes. Anyone
    /// can still read the tags and the chapters. Call `decrypt` before, if the file is already encrypted.
    pub fn encrypt(&mut self, id: &[u8], new_key: &[u8]) -> Result<(), JsError> {
        let encryption = Encryption::cenc(key_id(id)?, random_u64()?);
        self.0.encrypt(encryption, key(new_key)?);
        Ok(())
    }

    /// Writes the copy. Players can start before they have all of it.
    ///
    /// With `fragmentDuration`, in milliseconds, the copy has fragments of at least this duration, which `MediaSource` needs.
    pub fn write(
        &mut self,
        fragment_duration: Option<f64>,
        output: Option<FileAccess>,
    ) -> Result<RecordingCopy, JsError> {
        let layout = match fragment_duration {
            Some(duration) => Layout::Fragments {
                min_duration_ns: to_ns(duration)?,
            },
            None => Layout::IndexFirst,
        };
        let output = self.0.write(buffered(output)?, layout).map_err(write_error)?;
        RecordingCopy::from_buffered(output)
    }

    /// Makes many small files for HLS and DASH, which any web server can send. `save` gets each of them. Players open `main.m3u8` or
    /// `manifest.mpd`.
    ///
    /// The files last at least `minDuration` milliseconds, 4000 by default, and those of a video start with a key frame. An encrypted movie has
    /// no files for HLS. Returns the `id` of the tracks that are left out, such as chapters.
    #[wasm_bindgen(js_name = writeSegments)]
    pub fn write_segments(&mut self, save: &SaveFile, min_duration: Option<f64>) -> Result<Vec<u32>, JsError> {
        let mut options = SegmentOptions::default();
        if let Some(duration) = min_duration {
            options.min_duration_ns = to_ns(duration)?;
        }
        let result = self.0.write_segments(&options, |name| {
            Ok(SegmentFile {
                name: name.to_owned(),
                data: Vec::new(),
                save,
            })
        });
        result.map_err(write_error)
    }
}

impl core::fmt::Debug for Mp4Editor {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Mp4Editor").finish_non_exhaustive()
    }
}

fn write_error(error: WriteError) -> JsError {
    match error {
        WriteError::MissingKey(_) => JsError::new("a track is encrypted with another key: call decrypt with it"),
        error => js_error(error),
    }
}

/// Copies an MP4 file to WebM, or a WebM or Matroska file to MP4, without decoding it. This takes much less time than `convertRecording`,
/// but the codec stays the same.
///
/// A WebM file can have VP8, VP9, AV1, Opus and Vorbis. A video or a sound that the copy cannot have is an error, unless `leaveOut` is `true`.
/// The `notes` tell what is left out.
#[wasm_bindgen(js_name = repackageRecording)]
pub fn repackage_recording(
    source: RecordingSource,
    leave_out: Option<bool>,
    output: Option<FileAccess>,
) -> Result<RecordingCopy, JsError> {
    let unsupported = if leave_out.unwrap_or(false) {
        UnsupportedTracks::LeaveOut
    } else {
        UnsupportedTracks::Refuse
    };
    let same: RecordingSource = JsValue::clone(source.as_ref()).unchecked_into();
    let mut input = Input::new(source)?;
    let is_mp4 = matches!(Container::detect(&mut input), Ok(Container::Mp4));
    input.rewind().map_err(js_error)?;
    let (output, left_out) = if is_mp4 {
        let mut reader = Reader::new(input).map_err(js_error)?;
        let mut options = MatroskaOptions::default();
        (options.is_webm, options.unsupported) = (true, unsupported);
        options.first_track_uid = Some(random_uid()?);
        movie_to_matroska(&mut reader, buffered(output)?, options).map_err(js_error)?
    } else {
        let mut reader = xmf_webm::Reader::new_matroska(input).map_err(js_error)?;
        let (mut movie, left_out) = matroska_to_movie(&mut reader, Input::new(same)?, unsupported).map_err(js_error)?;
        let output = movie.write(buffered(output)?, Layout::IndexFirst);
        (output.map_err(js_error)?, left_out)
    };
    let mut copy = RecordingCopy::from_buffered(output)?;
    copy.notes = left_out.iter().map(note).collect();
    Ok(copy)
}

fn note(left_out: &LeftOut) -> String {
    match left_out {
        LeftOut::Track {
            number, codec, reason, ..
        } => {
            let reason = match reason {
                LeftOutReason::Codec => "the file cannot have this codec",
                LeftOutReason::Settings => "its settings are not valid",
                LeftOutReason::Encrypted => "it is encrypted",
                LeftOutReason::Compressed => "its packets are compressed",
                LeftOutReason::External => "it is in another file",
                LeftOutReason::Changes => "its settings change",
                _ => "it is not supported",
            };
            format!("the track {number} ({codec}) is left out: {reason}")
        }
        LeftOut::Additions(number) => {
            format!("the additional data of the track {number} is lost, such as its transparency")
        }
        LeftOut::Attachment(name) => format!("the attached file {name} is lost"),
        LeftOut::Covers => "the covers are lost".to_owned(),
        _ => "something is lost".to_owned(),
    }
}
