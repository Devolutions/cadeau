//! Encoder of pictures.

use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::JsError;

use super::js::{clock, to_ns};
use crate::codec::video_codec;
use crate::encode::{self, PictureEncoderOptions};
use crate::pixels::PixelFormat;

/// Settings of a `PictureEncoder`.
#[wasm_bindgen(js_name = PictureEncoderOptions)]
#[derive(Debug)]
pub struct JsPictureEncoderOptions(PictureEncoderOptions);

#[wasm_bindgen(js_class = PictureEncoderOptions)]
impl JsPictureEncoderOptions {
    /// `codec` is "vp8", "vp9", "av1" or "h264".
    #[wasm_bindgen(constructor)]
    pub fn new(codec: &str, width: u32, height: u32) -> Result<JsPictureEncoderOptions, JsError> {
        Ok(Self(PictureEncoderOptions::new(video_codec(codec)?, width, height)))
    }

    /// In kbit/s. By default, it comes from the size, the quality and the frame rate.
    #[wasm_bindgen(setter)]
    pub fn set_bitrate(&mut self, bitrate: Option<u32>) {
        self.0.bitrate = bitrate;
    }

    /// From 1 to 10, and 5 by default.
    #[wasm_bindgen(setter)]
    pub fn set_quality(&mut self, quality: u32) {
        self.0.quality = quality;
    }

    /// Highest number of pictures per second. It is 24 by default.
    #[wasm_bindgen(setter, js_name = frameRate)]
    pub fn set_frame_rate(&mut self, frame_rate: u32) {
        self.0.frame_rate = frame_rate;
    }

    /// Keeps the color of each pixel, with VP9 only. This is better for colored text.
    #[wasm_bindgen(setter, js_name = fullColor)]
    pub fn set_full_color(&mut self, has_full_color: bool) {
        self.0.has_full_color = has_full_color;
    }

    /// For pictures that must be encoded as fast as they come. VP8 is then faster when the computer is slow, so the result is not always the
    /// same. The other codecs do not change.
    #[wasm_bindgen(setter, js_name = live)]
    pub fn set_live(&mut self, is_live: bool) {
        self.0.is_live = is_live;
    }
}

/// Encoded picture.
#[wasm_bindgen]
#[derive(Debug)]
pub struct EncodedPicture(encode::EncodedPicture);

#[wasm_bindgen]
impl EncodedPicture {
    /// Data for a decoder.
    #[wasm_bindgen(js_name = takeData)]
    pub fn take_data(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.0.data)
    }

    /// Whether a decoder can start here.
    #[wasm_bindgen(getter, js_name = isKeyFrame)]
    pub fn is_key_frame(&self) -> bool {
        self.0.is_key_frame
    }
}

/// Encodes pictures. The result is the same as from the native libraries, unless `live` is set.
#[wasm_bindgen(js_name = PictureEncoder)]
#[derive(Debug)]
pub struct JsPictureEncoder(encode::PictureEncoder);

#[wasm_bindgen(js_class = PictureEncoder)]
impl JsPictureEncoder {
    #[wasm_bindgen(constructor)]
    pub fn new(options: &JsPictureEncoderOptions) -> Result<JsPictureEncoder, JsError> {
        Ok(Self(encode::PictureEncoder::with_clock(&options.0, Some(clock))?))
    }

    /// Encodes a picture in red, green, blue, alpha, with its time and its duration in milliseconds. Returns `undefined` if the encoder
    /// leaves it out, to keep the bitrate.
    pub fn encode(
        &mut self,
        pixels: Vec<u8>,
        timestamp: f64,
        duration: f64,
        is_key_frame: Option<bool>,
    ) -> Result<Option<EncodedPicture>, JsError> {
        let milliseconds = |time| to_ns(time).map(|time| (time + 500_000) / 1_000_000);
        let timestamp = i64::try_from(milliseconds(timestamp)?)?;
        let duration = milliseconds(duration)?.max(1);
        let is_key_frame = is_key_frame.unwrap_or(false);
        let picture = self
            .0
            .encode(pixels, PixelFormat::Rgba, timestamp, duration, is_key_frame)?;
        Ok(picture.map(EncodedPicture))
    }
}
