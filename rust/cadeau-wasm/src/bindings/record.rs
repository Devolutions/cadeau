//! Recorder of all the codecs.

use core::num::NonZeroU32;
use std::io::BufWriter;

use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::JsError;
use xmf_record::{Codec, FileKey, Signer};
use xmf_sign::SigningKey;
use xmf_webm::Encryption;

use super::copy::{buffered, RecordingCopy};
use super::js::{clock, js_error, to_ns, to_number};
use super::key::{key, random_u64};
use super::sink::Output;
use super::storage::FileAccess;
use crate::pixels::PixelFormat;
use crate::record::{self, Environment, RecorderOptions};
use crate::Error;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = Date, js_name = now)]
    fn date_now() -> f64;
}

/// Returns the date, in nanoseconds since the start of 2001.
fn date_utc_ns() -> Option<i64> {
    const START_OF_2001: i64 = 978_307_200;
    let seconds = i64::try_from(to_ns(date_now()).ok()? / 1_000_000_000).ok()?;
    (seconds - START_OF_2001).checked_mul(1_000_000_000)
}

/// Converts a time to whole milliseconds.
fn to_whole_ms(time: f64) -> Result<u64, JsError> {
    Ok((to_ns(time)? + 500_000) / 1_000_000)
}

/// Settings of a `Recorder`.
#[wasm_bindgen(js_name = RecorderOptions)]
#[derive(Debug)]
pub struct JsRecorderOptions {
    options: RecorderOptions,
    /// The key and its ID.
    encryption: Option<([u8; 16], Vec<u8>)>,
    signing_key: Option<SigningKey>,
    is_live: bool,
}

#[wasm_bindgen(js_class = RecorderOptions)]
impl JsRecorderOptions {
    /// `codec` is "vp8", "vp9", "av1" or "h264". The first three give a WebM, and the last one an MP4.
    #[wasm_bindgen(constructor)]
    pub fn new(codec: &str, width: u32, height: u32) -> Result<JsRecorderOptions, JsError> {
        let codec = match codec {
            "vp8" => Codec::Vp8,
            "vp9" => Codec::Vp9,
            "av1" => Codec::Av1,
            "h264" => Codec::H264,
            _ => return Err(JsError::new("the codec must be \"vp8\", \"vp9\", \"av1\" or \"h264\"")),
        };
        let options = RecorderOptions::new(codec, width, height);
        Ok(Self {
            options,
            encryption: None,
            signing_key: None,
            is_live: false,
        })
    }

    /// Whether `takeOutput` gives the recording as a stream. Players can start it at any time, but cannot seek in it.
    #[wasm_bindgen(setter)]
    pub fn set_live(&mut self, is_live: bool) {
        self.is_live = is_live;
    }

    /// From 1 to 10, and 5 by default.
    #[wasm_bindgen(setter)]
    pub fn set_quality(&mut self, quality: u32) {
        self.options.quality = quality;
    }

    /// Highest number of pictures per second, from 1 to 30. It is 24 by default.
    #[wasm_bindgen(setter, js_name = frameRate)]
    pub fn set_frame_rate(&mut self, frame_rate: u32) {
        self.options.frame_rate = frame_rate;
    }

    /// Longest time between two key frames, in milliseconds. A player seeks to them.
    #[wasm_bindgen(setter, js_name = keyFrameInterval)]
    pub fn set_key_frame_interval(&mut self, interval: Option<u32>) {
        self.options.key_frame_interval = interval.and_then(NonZeroU32::new);
    }

    /// How long a picture can stay before it is written again, in milliseconds. Players of live streams need this.
    #[wasm_bindgen(setter, js_name = maxFrameInterval)]
    pub fn set_max_frame_interval(&mut self, interval: Option<u32>) {
        self.options.max_frame_interval = interval.and_then(NonZeroU32::new);
    }

    /// Keeps the color of each pixel, with VP9 only. This is better for colored text.
    #[wasm_bindgen(setter, js_name = fullColor)]
    pub fn set_full_color(&mut self, has_full_color: bool) {
        self.options.has_full_color = has_full_color;
    }

    /// Whether the recording follows the size of the pictures. Otherwise, it keeps the first size and ignores larger pictures.
    #[wasm_bindgen(setter, js_name = followSize)]
    pub fn set_follow_size(&mut self, follows_size: bool) {
        self.options.follows_size = follows_size;
    }

    /// Whether the index is at the start of a WebM file, so that a page can seek in it before it has all of it.
    #[wasm_bindgen(setter, js_name = indexFirst)]
    pub fn set_index_first(&mut self, is_first: bool) {
        self.options.has_index_first = is_first;
    }

    /// Whether `addEvent` can be used.
    #[wasm_bindgen(setter)]
    pub fn set_events(&mut self, has_events: bool) {
        self.options.has_events = has_events;
    }

    /// Records sound with Opus. The rate is from 8000 to 192000 Hz, and there are one or two channels. The bitrate is in bits per second.
    #[wasm_bindgen(js_name = setSound)]
    pub fn set_sound(&mut self, rate: u32, channels: u32, bitrate: Option<u32>) -> Result<(), JsError> {
        Ok(self.options.set_sound(rate, channels, bitrate)?)
    }

    /// Adds a text about the whole recording, such as "TITLE".
    #[wasm_bindgen(js_name = setTag)]
    pub fn set_tag(&mut self, name: &str, value: &str) -> Result<(), JsError> {
        Ok(self.options.set_tag(name, value)?)
    }

    /// Encrypts the pictures, the sound and the events of a WebM with a key of 16 bytes. Its ID, from 1 to 64 bytes, is in the file, where
    /// anyone can read it.
    #[wasm_bindgen(js_name = setKey)]
    pub fn set_key(&mut self, key: &[u8], id: Vec<u8>) -> Result<(), JsError> {
        let key = key.try_into().map_err(|_| JsError::new("a key has 16 bytes"))?;
        if !(1..=64).contains(&id.len()) {
            return Err(JsError::new("the ID of a key has 1 to 64 bytes"));
        }
        self.encryption = Some((key, id));
        Ok(())
    }

    /// Signs a WebM with a private key of 32 bytes, so that `checkSignatures` proves that nobody changed it.
    #[wasm_bindgen(js_name = setSigningKey)]
    pub fn set_signing_key(&mut self, private_key: &[u8]) -> Result<(), JsError> {
        let bytes = private_key.try_into().map_err(|_| JsError::new("a key has 32 bytes"))?;
        self.signing_key = Some(SigningKey::new(bytes).ok_or_else(|| JsError::new("the key is not valid"))?);
        Ok(())
    }
}

/// Records pictures, sound and events, like the native library.
///
/// All the times are in milliseconds and on the same clock, such as `performance.now()`. They are rounded. Each picture is encoded when the
/// next one comes, or when `flush` is called.
#[wasm_bindgen(js_name = Recorder)]
pub struct JsRecorder(record::Recorder<BufWriter<Output>>);

#[wasm_bindgen(js_class = Recorder)]
impl JsRecorder {
    /// Without `output`, a file stays in memory until the end. A live recording has none.
    #[wasm_bindgen(constructor)]
    pub fn new(options: &JsRecorderOptions, output: Option<FileAccess>) -> Result<JsRecorder, JsError> {
        let encryption = match &options.encryption {
            Some((bytes, id)) => {
                let encryption = Encryption::new(id.clone());
                Some(FileKey::new(encryption, key(bytes)?, random_u64()?))
            }
            None => None,
        };
        let file = match (options.is_live, output) {
            (true, Some(_)) => return Err(Error::InvalidArgument("a live recording has no output").into()),
            (true, None) => None,
            (false, output) => Some(buffered(output)?),
        };
        #[allow(clippy::cast_possible_truncation)] // All the bits are random.
        let environment = Environment {
            date_utc_ns: date_utc_ns(),
            random: NonZeroU32::new(random_u64()? as u32),
            clock: Some(clock),
        };
        let signer = options.signing_key.clone().map(Signer::new);
        Ok(Self(record::Recorder::new(
            &options.options,
            encryption,
            signer,
            environment,
            file,
        )?))
    }

    /// Records a picture in red, green, blue, alpha, such as `ImageData.data`. The alpha is ignored.
    #[wasm_bindgen(js_name = addPicture)]
    pub fn add_picture(&mut self, pixels: Vec<u8>, width: u32, height: u32, time: f64) -> Result<(), JsError> {
        let time = to_whole_ms(time)?;
        Ok(self.0.add_picture(pixels, PixelFormat::Rgba, width, height, time)?)
    }

    /// Records samples from -1 to 1, where the channels alternate. `time` is the one of the first sample, and `now` is the current one. What
    /// is before the first picture is ignored.
    #[wasm_bindgen(js_name = addSound)]
    pub fn add_sound(&mut self, samples: &[f32], time: f64, now: f64) -> Result<(), JsError> {
        Ok(self.0.add_sound(samples, to_whole_ms(time)?, to_whole_ms(now)?)?)
    }

    /// Records an event, such as "window" with the title of the window.
    #[wasm_bindgen(js_name = addEvent)]
    pub fn add_event(&mut self, kind: &str, text: &str, time: f64, now: f64) -> Result<(), JsError> {
        Ok(self.0.add_event(kind, text, to_whole_ms(time)?, to_whole_ms(now)?)?)
    }

    /// Writes what is still waiting, such as the last picture. Call this when nothing came for `timeout`.
    pub fn flush(&mut self, now: f64) -> Result<(), JsError> {
        Ok(self.0.flush(to_whole_ms(now)?)?)
    }

    /// How long the page can wait before it calls `flush`, in milliseconds. `undefined` if nothing waits.
    pub fn timeout(&self, now: f64) -> Result<Option<f64>, JsError> {
        Ok(self.0.timeout(to_whole_ms(now)?).map(to_number))
    }

    /// Takes the bytes of a live recording since the last call.
    #[wasm_bindgen(js_name = takeOutput)]
    pub fn take_output(&mut self) -> Vec<u8> {
        self.0.take_output()
    }

    /// Completes the recording, and releases the recorder. `takeData` of the result gives the file, or the end of a live recording. It is
    /// `undefined` if there was no picture, or if the file is in the output.
    pub fn finish(self, now: f64) -> Result<RecordingCopy, JsError> {
        let (file, live) = self.0.finish(to_whole_ms(now)?).map_err(js_error)?;
        match file {
            Some(file) => RecordingCopy::from_buffered(file),
            None => Ok(RecordingCopy::from_bytes(live)),
        }
    }
}
