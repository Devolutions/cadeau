//! Reading of recordings, and decoding of their frames.

use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::{Clamped, JsError};
use xmf_media::{AudioCodec, Colors};

use super::js::{to_ms, to_ns};
use super::key::key;
use super::storage::{Input, RecordingSource};
use crate::codec::video_codec;
use crate::pixels::PixelFormat;
use crate::recording::{TrackCodec, TrackInfo, TrackKind};
use crate::{decode, recording};

/// A track of a recording.
#[wasm_bindgen(js_name = TrackInfo)]
#[derive(Debug, Clone)]
pub struct JsTrack(TrackInfo);

#[wasm_bindgen(js_class = TrackInfo)]
impl JsTrack {
    /// "vp8", "vp9", "av1", "h264", "opus", "vorbis", "events", "text", or else the name of the codec in Matroska or its usual name, such as
    /// "AAC".
    #[wasm_bindgen(getter)]
    pub fn codec(&self) -> String {
        self.0.codec.name().to_owned()
    }

    /// "video", "audio", "text" or "other".
    #[wasm_bindgen(getter)]
    pub fn kind(&self) -> String {
        match self.0.kind {
            TrackKind::Video => "video",
            TrackKind::Audio => "audio",
            TrackKind::Text => "text",
            TrackKind::Other => "other",
        }
        .to_owned()
    }

    /// What the decoder needs before the first frame. It can be empty.
    #[wasm_bindgen(getter, js_name = codecPrivate)]
    pub fn codec_private(&self) -> Vec<u8> {
        self.0.codec_private.clone()
    }

    /// Width of the pictures in pixels, or 0.
    #[wasm_bindgen(getter)]
    pub fn width(&self) -> u32 {
        self.0.size.0
    }

    /// Height of the pictures in pixels, or 0.
    #[wasm_bindgen(getter)]
    pub fn height(&self) -> u32 {
        self.0.size.1
    }

    /// Whether the pictures can be transparent.
    #[wasm_bindgen(getter, js_name = hasAlpha)]
    pub fn has_alpha(&self) -> bool {
        self.0.has_alpha
    }

    /// Samples per second, or 0.
    #[wasm_bindgen(getter, js_name = sampleRate)]
    pub fn sample_rate(&self) -> f32 {
        self.0.sample_rate
    }

    /// Number of channels, or 0.
    #[wasm_bindgen(getter)]
    pub fn channels(&self) -> u32 {
        self.0.channels
    }

    /// Name for users.
    #[wasm_bindgen(getter)]
    pub fn name(&self) -> Option<String> {
        self.0.name.clone()
    }

    /// Language, such as "eng".
    #[wasm_bindgen(getter)]
    pub fn language(&self) -> Option<String> {
        self.0.language.clone()
    }

    /// ID of the key that the frames need.
    #[wasm_bindgen(getter, js_name = keyId)]
    pub fn key_id(&self) -> Option<Vec<u8>> {
        self.0.key_id.clone()
    }
}

/// An encoded frame, or an event.
#[wasm_bindgen(js_name = EncodedFrame)]
#[derive(Debug)]
pub struct JsFrame(recording::Frame);

#[wasm_bindgen(js_class = EncodedFrame)]
impl JsFrame {
    /// Number of the track, from 0.
    #[wasm_bindgen(getter)]
    #[allow(clippy::cast_possible_truncation)] // There are at most 126.
    pub fn track(&self) -> u32 {
        self.0.track as u32
    }

    /// Time in milliseconds.
    #[wasm_bindgen(getter)]
    pub fn timestamp(&self) -> f64 {
        to_ms(self.0.time_ns)
    }

    /// Duration in milliseconds, when the file tells it.
    #[wasm_bindgen(getter)]
    pub fn duration(&self) -> Option<f64> {
        self.0.duration_ns.map(to_ms)
    }

    /// Whether decoding can start here.
    #[wasm_bindgen(getter, js_name = isKeyFrame)]
    pub fn is_key_frame(&self) -> bool {
        self.0.is_key_frame
    }

    /// A copy of the data, for example for an `EncodedVideoChunk`. The decoders of this module take the frame itself.
    pub fn data(&self) -> Vec<u8> {
        self.0.data.clone()
    }

    /// A copy of the data of the transparency.
    #[wasm_bindgen(js_name = alphaData)]
    pub fn alpha_data(&self) -> Option<Vec<u8>> {
        self.0.alpha.clone()
    }

    /// Kind of an event, or identifier of another text.
    #[wasm_bindgen(getter, js_name = eventKind)]
    pub fn event_kind(&self) -> Option<String> {
        self.0.event.as_ref().map(|(kind, _)| kind.clone())
    }

    /// Text of an event, or another one.
    #[wasm_bindgen(getter, js_name = eventText)]
    pub fn event_text(&self) -> Option<String> {
        self.0.event.as_ref().map(|(_, text)| text.clone())
    }
}

/// Reads the frames of a WebM, Matroska or MP4 file.
#[wasm_bindgen(js_name = RecordingReader)]
pub struct JsReader(recording::RecordingReader<Input>);

#[wasm_bindgen(js_class = RecordingReader)]
impl JsReader {
    /// Opens a recording.
    #[wasm_bindgen(constructor)]
    pub fn new(source: RecordingSource) -> Result<JsReader, JsError> {
        Ok(Self(recording::RecordingReader::new(Input::new(source)?)?))
    }

    /// "webm", "matroska" or "mp4".
    #[wasm_bindgen(getter)]
    pub fn container(&self) -> String {
        self.0.container().to_owned()
    }

    /// Duration in milliseconds, when the file tells it.
    #[wasm_bindgen(getter)]
    pub fn duration(&self) -> Option<f64> {
        self.0.duration_ns().map(to_ms)
    }

    /// The tracks. A frame tells the index of its track.
    #[wasm_bindgen(getter)]
    pub fn tracks(&self) -> Vec<JsTrack> {
        self.0.tracks().iter().cloned().map(JsTrack).collect()
    }

    /// Names and values of the tags, in turn.
    #[wasm_bindgen(getter)]
    pub fn tags(&self) -> Vec<String> {
        self.0
            .tags()
            .into_iter()
            .flat_map(|(name, value)| [name, value])
            .collect()
    }

    /// Times of the chapters in milliseconds.
    #[wasm_bindgen(getter, js_name = chapterTimes)]
    pub fn chapter_times(&self) -> Vec<f64> {
        self.0
            .chapters()
            .iter()
            .map(|chapter| to_ms(chapter.start_ns))
            .collect()
    }

    /// Titles of the chapters.
    #[wasm_bindgen(getter, js_name = chapterTitles)]
    pub fn chapter_titles(&self) -> Vec<String> {
        self.0.chapters().into_iter().map(|chapter| chapter.title).collect()
    }

    /// Names and media types of the files that are attached, in turn.
    #[wasm_bindgen(getter)]
    pub fn attachments(&self) -> Vec<String> {
        let attachments = self.0.attachments().into_iter();
        attachments.flat_map(|(name, media_type)| [name, media_type]).collect()
    }

    /// Reads a file that is attached.
    #[wasm_bindgen(js_name = readAttachment)]
    pub fn read_attachment(&mut self, index: u32) -> Result<Vec<u8>, JsError> {
        Ok(self.0.read_attachment(index as usize)?)
    }

    /// Gives a key, which has 16 bytes, for the tracks that have this ID.
    #[wasm_bindgen(js_name = addKey)]
    pub fn add_key(&mut self, key_id: &[u8], key_bytes: &[u8]) -> Result<(), JsError> {
        self.0.add_cipher(key_id, key(key_bytes)?);
        Ok(())
    }

    /// Reads or skips the frames of a track.
    #[wasm_bindgen(js_name = setTrackEnabled)]
    pub fn set_track_enabled(&mut self, track: u32, is_enabled: bool) {
        self.0.set_track_enabled(track as usize, is_enabled);
    }

    /// Moves to the last key frame at or before a time in milliseconds, or else to the first one. Returns its time, or `undefined`
    /// if there is none.
    pub fn seek(&mut self, time: f64) -> Result<Option<f64>, JsError> {
        Ok(self.0.seek(to_ns(time)?)?.map(to_ms))
    }

    /// Reads the next frame, or returns `undefined` at the end.
    #[wasm_bindgen(js_name = nextFrame)]
    pub fn next_frame(&mut self) -> Result<Option<JsFrame>, JsError> {
        Ok(self.0.next_frame()?.map(JsFrame))
    }
}

/// Decodes VP8, VP9, AV1 or H.264.
#[wasm_bindgen(js_name = PictureDecoder)]
pub struct JsPictureDecoder {
    decoder: decode::PictureDecoder,
    picture: Option<decode::PictureInfo>,
}

impl JsPictureDecoder {
    fn picture(&self) -> Result<&decode::PictureInfo, JsError> {
        self.picture.as_ref().ok_or_else(|| JsError::new("there is no picture"))
    }
}

#[wasm_bindgen(js_class = PictureDecoder)]
impl JsPictureDecoder {
    /// `codec` is "vp8", "vp9", "av1" or "h264". H.264 without start codes needs the `codecPrivate` of its track.
    #[wasm_bindgen(constructor)]
    pub fn new(codec: &str, codec_private: Option<Vec<u8>>) -> Result<JsPictureDecoder, JsError> {
        let decoder = decode::PictureDecoder::new(video_codec(codec)?, &codec_private.unwrap_or_default())?;
        Ok(Self { decoder, picture: None })
    }

    /// Tells how to understand the samples, for frames that do not tell it: the matrix as a code of H.273, such as 1 for BT.709, 6 for
    /// BT.601 and 0 for RGB. By default, they are as in the recordings of Cadeau, with 1 and the full range.
    #[wasm_bindgen(js_name = setColors)]
    pub fn set_colors(&mut self, matrix: u32, is_full_range: bool) {
        self.decoder.set_colors(Colors {
            matrix,
            range: Some(if is_full_range {
                xmf_color::Range::Full
            } else {
                xmf_color::Range::Studio
            }),
        });
    }

    /// Decodes a frame of a `RecordingReader`. Then, `next` goes to its pictures: usually one, but there can be none.
    #[wasm_bindgen(js_name = decodeFrame)]
    pub fn decode_frame(&mut self, frame: &JsFrame) -> Result<(), JsError> {
        self.picture = None;
        let frame = &frame.0;
        Ok(self
            .decoder
            .decode(&frame.data, frame.alpha.as_deref(), frame.time_ns)?)
    }

    /// Decodes data from elsewhere, with its time in milliseconds, and the data of its transparency for VP8 and VP9.
    pub fn decode(&mut self, data: &[u8], timestamp: f64, alpha_data: Option<Vec<u8>>) -> Result<(), JsError> {
        self.picture = None;
        Ok(self.decoder.decode(data, alpha_data.as_deref(), to_ns(timestamp)?)?)
    }

    /// Goes to the next picture. Returns false if a frame is needed. The properties are then those of this picture.
    pub fn next(&mut self) -> bool {
        self.picture = self.decoder.next_picture();
        self.picture.is_some()
    }

    /// Makes the last pictures of H.264 ready, after the last frame.
    pub fn flush(&mut self) {
        self.picture = None;
        self.decoder.flush();
    }

    /// Forgets all the pictures, before a frame from another place.
    pub fn reset(&mut self) -> Result<(), JsError> {
        self.picture = None;
        Ok(self.decoder.reset()?)
    }

    /// Width of the picture in pixels.
    #[wasm_bindgen(getter)]
    pub fn width(&self) -> Result<u32, JsError> {
        Ok(self.picture()?.width)
    }

    /// Height of the picture in pixels.
    #[wasm_bindgen(getter)]
    pub fn height(&self) -> Result<u32, JsError> {
        Ok(self.picture()?.height)
    }

    /// Time of the picture in milliseconds.
    #[wasm_bindgen(getter)]
    pub fn timestamp(&self) -> Result<f64, JsError> {
        Ok(to_ms(self.picture()?.time_ns))
    }

    /// Whether the picture has a transparency.
    #[wasm_bindgen(getter, js_name = hasAlpha)]
    pub fn has_alpha(&self) -> Result<bool, JsError> {
        Ok(self.picture()?.has_alpha)
    }

    /// Format of `planes` for a `VideoFrame`, such as "I420", or `undefined` if WebCodecs has no name for it.
    #[wasm_bindgen(getter)]
    pub fn format(&self) -> Result<Option<String>, JsError> {
        Ok(self.picture()?.format().map(str::to_owned))
    }

    /// Matrix of the colors, as a code of H.273.
    #[wasm_bindgen(getter)]
    pub fn matrix(&self) -> Result<u32, JsError> {
        Ok(self.picture()?.colors.matrix)
    }

    /// Whether the samples have the full range.
    #[wasm_bindgen(getter, js_name = isFullRange)]
    pub fn is_full_range(&self) -> Result<bool, JsError> {
        Ok(self.picture()?.colors.range != Some(xmf_color::Range::Studio))
    }

    /// The pixels in red, green, blue, alpha, for an `ImageData`.
    pub fn pixels(&self) -> Result<Clamped<Vec<u8>>, JsError> {
        Ok(Clamped(self.decoder.pixels(PixelFormat::Rgba)?))
    }

    /// The samples: Y, U, V, then alpha if there is some, without anything between the rows. Making a `VideoFrame` of them is faster than
    /// `pixels`, since the browser converts it on the graphics processor.
    pub fn planes(&self) -> Result<Vec<u8>, JsError> {
        Ok(self.decoder.planes()?)
    }
}

/// Decodes Opus or Vorbis.
#[wasm_bindgen(js_name = SoundDecoder)]
pub struct JsSoundDecoder {
    decoder: decode::SoundDecoder,
    start_ns: u64,
}

#[wasm_bindgen(js_class = SoundDecoder)]
impl JsSoundDecoder {
    /// Creates a decoder for a track of a `RecordingReader`.
    #[wasm_bindgen(constructor)]
    pub fn new(track: &JsTrack) -> Result<JsSoundDecoder, JsError> {
        let TrackCodec::Audio(codec) = track.0.codec else {
            return Err(JsError::new("the track must have Opus or Vorbis"));
        };
        Self::with_codec(codec, &track.0.codec_private, track.0.codec_delay_ns)
    }

    /// Creates a decoder for Opus from elsewhere, with its header: "`OpusHead`" and what follows.
    #[wasm_bindgen(js_name = forOpus)]
    pub fn for_opus(header: &[u8]) -> Result<JsSoundDecoder, JsError> {
        Self::with_codec(AudioCodec::Opus, header, 0)
    }

    /// Samples per second.
    #[wasm_bindgen(getter, js_name = sampleRate)]
    pub fn sample_rate(&self) -> u32 {
        self.decoder.sample_rate()
    }

    /// Number of channels.
    #[wasm_bindgen(getter)]
    #[allow(clippy::cast_possible_truncation)] // There are at most 255.
    pub fn channels(&self) -> u32 {
        self.decoder.channels() as u32
    }

    /// Time in milliseconds of the first sample that the last call gave.
    #[wasm_bindgen(getter)]
    pub fn timestamp(&self) -> f64 {
        to_ms(self.start_ns)
    }

    /// Decodes a frame. Returns its samples, from -1 to 1, where the channels alternate. There can be none at the start.
    #[wasm_bindgen(js_name = decodeFrame)]
    pub fn decode_frame(&mut self, frame: &JsFrame) -> Result<Vec<f32>, JsError> {
        let frame = &frame.0;
        self.decode_at(&frame.data, frame.time_ns, frame.discard_padding_ns)
    }

    /// Decodes data from elsewhere, with its time in milliseconds.
    pub fn decode(&mut self, data: &[u8], timestamp: f64) -> Result<Vec<f32>, JsError> {
        self.decode_at(data, to_ns(timestamp)?, 0)
    }

    /// Forgets the previous frames, before one from another place.
    pub fn reset(&mut self) {
        self.decoder.reset();
    }
}

impl JsSoundDecoder {
    fn with_codec(codec: AudioCodec, codec_private: &[u8], codec_delay_ns: u64) -> Result<Self, JsError> {
        Ok(Self {
            decoder: decode::SoundDecoder::new(codec, codec_private, codec_delay_ns)?,
            start_ns: 0,
        })
    }

    fn decode_at(&mut self, data: &[u8], time_ns: u64, discard_padding_ns: i64) -> Result<Vec<f32>, JsError> {
        let sound = self.decoder.decode(data, time_ns, discard_padding_ns)?;
        self.start_ns = sound.start_ns;
        Ok(sound.samples)
    }
}
