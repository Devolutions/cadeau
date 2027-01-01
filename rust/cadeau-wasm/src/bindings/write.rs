//! Writer of files whose pictures and sound the page encodes.

use std::io::BufWriter;

use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::JsError;
use xmf_media::{AudioCodec, Colors, Container};
use xmf_webm::Encryption;

use super::copy::{buffered, RecordingCopy};
use super::js::{date_utc_ns, js_error, to_ns};
use super::key::{key, random_u64};
use super::sink::Output;
use super::storage::FileAccess;
use crate::codec::video_codec;
use crate::write::{self, FileWriterOptions, SoundTrack, WriterKey};
use crate::Error;

/// Settings of a `FileWriter`.
#[wasm_bindgen(js_name = FileWriterOptions)]
#[derive(Debug)]
pub struct JsFileWriterOptions {
    options: FileWriterOptions,
    /// The key and its ID.
    key: Option<([u8; 16], Vec<u8>)>,
    is_live: bool,
}

#[wasm_bindgen(js_class = FileWriterOptions)]
impl JsFileWriterOptions {
    /// `format` is "webm" or "mp4", and `codec` is "vp8", "vp9", "av1" or "h264". A WebM cannot have H.264. The size is the one of the first
    /// picture.
    #[wasm_bindgen(constructor)]
    pub fn new(format: &str, codec: &str, width: u32, height: u32) -> Result<JsFileWriterOptions, JsError> {
        let container = match format {
            "webm" => Container::WebM,
            "mp4" => Container::Mp4,
            _ => return Err(JsError::new("the format must be \"webm\" or \"mp4\"")),
        };
        Ok(Self {
            options: FileWriterOptions::new(container, video_codec(codec)?, width, height),
            key: None,
            is_live: false,
        })
    }

    /// Whether `takeOutput` gives the file as a stream. Players can start it at any time, but cannot seek in it.
    #[wasm_bindgen(setter)]
    pub fn set_live(&mut self, is_live: bool) {
        self.is_live = is_live;
    }

    /// Tells the colors, when the encoder does not. The matrix is a code of H.273, such as 1 for BT.709 and 6 for BT.601. With the full
    /// range, black is 0 rather than 16.
    #[wasm_bindgen(js_name = setColors)]
    pub fn set_colors(&mut self, matrix: u32, is_full_range: bool) {
        self.options.colors = Colors {
            matrix,
            range: Some(if is_full_range {
                xmf_color::Range::Full
            } else {
                xmf_color::Range::Studio
            }),
        };
    }

    /// Whether `addPicture` can have a transparency. Only a WebM with VP8 or VP9 can.
    #[wasm_bindgen(setter)]
    pub fn set_alpha(&mut self, has_alpha: bool) {
        self.options.has_alpha = has_alpha;
    }

    /// Whether `addEvent` can be used.
    #[wasm_bindgen(setter)]
    pub fn set_events(&mut self, has_events: bool) {
        self.options.has_events = has_events;
    }

    /// Whether the index is at the start of a WebM file, so that a page can seek in it before it has all of it.
    #[wasm_bindgen(setter, js_name = indexFirst)]
    pub fn set_index_first(&mut self, is_first: bool) {
        self.options.has_index_first = is_first;
    }

    /// Adds a sound. `codec` is "opus", or "vorbis" for a WebM. `header` is what a decoder needs: `description` in WebCodecs, and `header` of
    /// our `SoundEncoder`.
    #[wasm_bindgen(js_name = setSound)]
    pub fn set_sound(&mut self, codec: &str, rate: u32, channels: u32, header: Vec<u8>) -> Result<(), JsError> {
        let codec = match codec {
            "opus" => AudioCodec::Opus,
            "vorbis" => AudioCodec::Vorbis,
            _ => return Err(JsError::new("the codec of the sound must be \"opus\" or \"vorbis\"")),
        };
        self.options.sound = Some(SoundTrack {
            codec,
            sample_rate: rate,
            channels,
            header,
        });
        Ok(())
    }

    /// Adds or replaces a text about the whole file, such as "TITLE".
    #[wasm_bindgen(js_name = setTag)]
    pub fn set_tag(&mut self, name: String, value: String) -> Result<(), JsError> {
        if name.is_empty() || value.is_empty() {
            return Err(JsError::new("a tag has a name and a value"));
        }
        self.options.tags.retain(|(other, _)| *other != name);
        self.options.tags.push((name, value));
        Ok(())
    }

    /// Encrypts a WebM with a key of 16 bytes. Its ID, from 1 to 64 bytes, is in the file, where anyone can read it.
    #[wasm_bindgen(js_name = setKey)]
    pub fn set_key(&mut self, key: &[u8], id: Vec<u8>) -> Result<(), JsError> {
        let key = key.try_into().map_err(|_| JsError::new("a key has 16 bytes"))?;
        if !(1..=64).contains(&id.len()) {
            return Err(JsError::new("the ID of a key has 1 to 64 bytes"));
        }
        self.key = Some((key, id));
        Ok(())
    }
}

/// Writes pictures and sound that the page encodes, for instance with WebCodecs, to a WebM or an MP4.
///
/// The pictures come in order, and so does the sound, but one can be up to 10 seconds ahead of the other. All the times are in milliseconds
/// and can have a fraction (those of WebCodecs are in microseconds). They can start anywhere: the file starts at zero with the first picture.
#[wasm_bindgen(js_name = FileWriter)]
pub struct JsFileWriter(write::FileWriter<BufWriter<Output>>);

#[wasm_bindgen(js_class = FileWriter)]
impl JsFileWriter {
    /// Without `output`, a file stays in memory until the end. A live file has none.
    #[wasm_bindgen(constructor)]
    pub fn new(options: &JsFileWriterOptions, output: Option<FileAccess>) -> Result<JsFileWriter, JsError> {
        let encryption = match &options.key {
            Some((bytes, id)) => Some(WriterKey {
                encryption: Encryption::new(id.clone()),
                cipher: key(bytes)?,
                first_iv: random_u64()?,
            }),
            None => None,
        };
        let file = match (options.is_live, output) {
            (true, Some(_)) => return Err(Error::InvalidArgument("a live file has no output").into()),
            (true, None) => None,
            (false, output) => Some(buffered(output)?),
        };
        let mut settings = options.options.clone();
        settings.date_utc_ns = date_utc_ns();
        // 32 bits leave room for the next ones, in the 56 bits that other programs expect.
        settings.first_uid = (random_u64()? >> 32).max(1);
        Ok(Self(write::FileWriter::new(settings, encryption, file)?))
    }

    /// Adds an encoded picture. The first one must be a key frame. H.264 must have start codes: in WebCodecs, this is `avc: { format:
    /// "annexb" }`. `alphaData` is the transparency, encoded like another picture, with its key frames at the same time.
    #[wasm_bindgen(js_name = addPicture)]
    pub fn add_picture(&mut self, data: Vec<u8>, timestamp: f64, alpha_data: Option<Vec<u8>>) -> Result<(), JsError> {
        Ok(self.0.add_picture(data, alpha_data, to_ns(timestamp)?)?)
    }

    /// Adds a packet of sound. What is before the first picture is left out.
    #[wasm_bindgen(js_name = addSound)]
    pub fn add_sound(&mut self, data: Vec<u8>, timestamp: f64) -> Result<(), JsError> {
        Ok(self.0.add_sound(data, to_ns(timestamp)?)?)
    }

    /// Adds an event, such as "window" with the title of the window.
    #[wasm_bindgen(js_name = addEvent)]
    pub fn add_event(&mut self, kind: &str, text: &str, timestamp: f64) -> Result<(), JsError> {
        Ok(self.0.add_event(kind, text, to_ns(timestamp)?)?)
    }

    /// Adds a chapter to a WebM file, at any moment before the end. It lasts until the next one.
    #[wasm_bindgen(js_name = addChapter)]
    pub fn add_chapter(&mut self, title: &str, timestamp: f64) -> Result<(), JsError> {
        Ok(self.0.add_chapter(title, to_ns(timestamp)?)?)
    }

    /// Takes the bytes of a live file since the last call.
    #[wasm_bindgen(js_name = takeOutput)]
    pub fn take_output(&mut self) -> Vec<u8> {
        self.0.take_output()
    }

    /// Completes the file, and releases the writer. The last picture stays until `end`. `takeData` of the result gives the file, or the end of
    /// a live one. It is `undefined` if the file is in the output.
    pub fn finish(self, end: Option<f64>) -> Result<RecordingCopy, JsError> {
        let end_ns = end.map(to_ns).transpose()?;
        let (file, live) = self.0.finish(end_ns).map_err(js_error)?;
        match file {
            Some(file) => RecordingCopy::from_buffered(file),
            None => Ok(RecordingCopy::from_bytes(Some(live))),
        }
    }
}
