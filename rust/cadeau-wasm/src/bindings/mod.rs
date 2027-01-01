//! The JavaScript interface.
//!
//! Pictures are `Uint8Array` or `Uint8ClampedArray` with four bytes for each pixel, in the order of a canvas: red, green,
//! blue, alpha. Errors are thrown.

#[cfg(feature = "convert")]
mod convert;
#[cfg(any(
    feature = "convert",
    feature = "edit",
    feature = "mp4",
    feature = "record",
    feature = "write"
))]
#[allow(dead_code)] // Each feature needs only some of it.
mod copy;
#[cfg(feature = "desktop")]
mod desktop;
#[cfg(feature = "edit")]
mod edit;
#[cfg(feature = "encode")]
mod encode;
#[cfg(all(feature = "encode", feature = "opus"))]
mod encode_sound;
#[cfg(any(
    feature = "edit",
    feature = "mp4",
    feature = "encode",
    feature = "play",
    feature = "record",
    feature = "sign",
    feature = "webm",
    feature = "write"
))]
#[allow(dead_code)] // Each feature needs only some of it.
mod js;
#[cfg(any(
    feature = "edit",
    feature = "mp4",
    feature = "play",
    feature = "record",
    feature = "write"
))]
#[allow(dead_code)] // Each feature needs only some of it.
mod key;
#[cfg(feature = "mp4")]
mod mp4;
#[cfg(feature = "play")]
mod play;
#[cfg(feature = "record")]
mod record;
#[cfg(feature = "sign")]
mod sign;
#[cfg(any(
    feature = "convert",
    feature = "edit",
    feature = "mp4",
    feature = "record",
    feature = "write"
))]
#[allow(dead_code)] // Each feature needs only some of it.
mod sink;
#[cfg(any(
    feature = "edit",
    feature = "mp4",
    feature = "play",
    feature = "record",
    feature = "sign",
    feature = "write"
))]
#[allow(dead_code)] // Each feature needs only some of it.
mod storage;
#[cfg(feature = "write")]
mod write;

#[cfg(feature = "webm")]
use wasm_bindgen::prelude::wasm_bindgen;
#[cfg(feature = "webm")]
use wasm_bindgen::{Clamped, JsError};

#[cfg(feature = "webm")]
use self::js::clock;
#[cfg(feature = "webm")]
use crate::pixels::{self, PixelFormat};
#[cfg(feature = "webm")]
use crate::{Codec, EncoderOptions, Error, Transparency};

#[cfg(feature = "webm")]
fn codec_from_name(name: &str) -> Result<Codec, JsError> {
    match name {
        "vp8" => Ok(Codec::Vp8),
        "vp9" => Ok(Codec::Vp9),
        _ => Err(JsError::new("the codec must be \"vp8\" or \"vp9\"")),
    }
}

/// Converts a number of milliseconds, which JavaScript has as a floating point number.
#[cfg(feature = "webm")]
fn milliseconds(time: f64) -> Result<u64, Error> {
    /// The largest integer that JavaScript represents exactly.
    const MAX: f64 = 9_007_199_254_740_991.0;
    if !(0.0..=MAX).contains(&time) {
        return Err(Error::InvalidArgument("the time is negative or too large"));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // It is in the range.
    let time = time.round() as u64;
    Ok(time)
}

/// Settings of a `WebmEncoder`.
#[cfg(feature = "webm")]
#[wasm_bindgen(js_name = WebmEncoderOptions)]
pub struct JsEncoderOptions(EncoderOptions);

#[cfg(feature = "webm")]
#[wasm_bindgen(js_class = WebmEncoderOptions)]
impl JsEncoderOptions {
    /// `codec` is "vp8" or "vp9".
    #[wasm_bindgen(constructor)]
    pub fn new(codec: &str, width: u32, height: u32) -> Result<JsEncoderOptions, JsError> {
        Ok(Self(EncoderOptions::new(codec_from_name(codec)?, width, height)))
    }

    /// In kbit/s. By default, it is proportional to the size.
    #[wasm_bindgen(setter)]
    pub fn set_bitrate(&mut self, bitrate: Option<u32>) {
        self.0.bitrate = bitrate;
    }

    /// From 4 to 16 for VP8, and 4, 6 or 9 for VP9. A higher speed gives a lower quality. By default, VP8 adapts to the
    /// speed of the computer, and VP9 has speed 4.
    #[wasm_bindgen(setter)]
    pub fn set_speed(&mut self, speed: Option<u8>) {
        self.0.speed = speed;
    }

    /// Whether `takeOutput` gives the output while recording. Players cannot seek in such a recording.
    #[wasm_bindgen(setter)]
    pub fn set_live(&mut self, is_live: bool) {
        self.0.is_live = is_live;
    }

    /// Records the alpha of the pictures, which is ignored by default. "keep" keeps the colors of the hidden pixels, and "flat"
    /// makes the areas where nothing is visible black, which can be smaller.
    #[wasm_bindgen(setter)]
    pub fn set_transparency(&mut self, transparency: Option<String>) -> Result<(), JsError> {
        self.0.transparency = match transparency.as_deref() {
            None => None,
            Some("keep") => Some(Transparency::KeepColors),
            Some("flat") => Some(Transparency::FlatColors),
            Some(_) => return Err(Error::InvalidArgument("the transparency must be \"keep\" or \"flat\"").into()),
        };
        Ok(())
    }

    /// Quality of the alpha, from 0, which is the best one, to 63. The default is 12. The bitrate does not include the alpha.
    #[wasm_bindgen(setter, js_name = alphaQuantizer)]
    pub fn set_alpha_quantizer(&mut self, quantizer: Option<u8>) {
        self.0.alpha_quantizer = quantizer;
    }
}

/// Records pictures to a WebM.
#[cfg(feature = "webm")]
#[wasm_bindgen(js_name = WebmEncoder)]
pub struct JsEncoder(crate::WebmEncoder);

#[cfg(feature = "webm")]
#[wasm_bindgen(js_class = WebmEncoder)]
impl JsEncoder {
    #[wasm_bindgen(constructor)]
    pub fn new(options: &JsEncoderOptions) -> Result<JsEncoder, JsError> {
        Ok(Self(crate::WebmEncoder::new(&options.0, clock)?))
    }

    /// Records a picture. Times are in milliseconds, and are rounded. Returns whether the picture was written: the encoder
    /// can drop it to respect the bitrate.
    #[wasm_bindgen(js_name = addPicture)]
    pub fn add_picture(&mut self, pixels: &[u8], timestamp: f64, duration: f64) -> Result<bool, JsError> {
        let (timestamp, duration) = (milliseconds(timestamp)?, milliseconds(duration)?);
        Ok(self.0.add_picture(pixels, PixelFormat::Rgba, timestamp, duration)?)
    }

    /// The bytes written since the last call. Always empty unless the `live` option is set.
    #[wasm_bindgen(js_name = takeOutput)]
    pub fn take_output(&mut self) -> Vec<u8> {
        self.0.take_output()
    }

    /// Completes the recording, and releases the encoder. Returns the file, or the end of the stream with the `live`
    /// option.
    pub fn finish(self) -> Result<Vec<u8>, JsError> {
        Ok(self.0.finish()?)
    }
}

/// Decodes the VP8 or VP9 pictures of a WebM.
#[cfg(feature = "webm")]
#[wasm_bindgen(js_name = WebmDecoder)]
pub struct JsDecoder {
    decoder: crate::WebmDecoder,
    picture: crate::Picture,
}

#[cfg(feature = "webm")]
#[wasm_bindgen(js_class = WebmDecoder)]
impl JsDecoder {
    /// Opens a file, which can be cut short.
    #[wasm_bindgen(constructor)]
    pub fn new(file: Vec<u8>) -> Result<JsDecoder, JsError> {
        Ok(Self {
            decoder: crate::WebmDecoder::new(file)?,
            picture: crate::Picture::default(),
        })
    }

    /// "vp8" or "vp9".
    #[wasm_bindgen(getter)]
    pub fn codec(&self) -> String {
        match self.decoder.codec() {
            Codec::Vp8 => "vp8",
            Codec::Vp9 => "vp9",
        }
        .to_owned()
    }

    /// Whether pictures can be transparent. The alpha is 255 otherwise.
    #[wasm_bindgen(getter, js_name = isTransparent)]
    pub fn is_transparent(&self) -> bool {
        self.decoder.is_transparent()
    }

    /// Decodes the next picture. Returns false at the end. The properties are then those of this picture.
    pub fn next(&mut self) -> Result<bool, JsError> {
        Ok(self.decoder.next_picture(PixelFormat::Rgba, &mut self.picture)?)
    }

    /// Width of the picture in pixels.
    #[wasm_bindgen(getter)]
    pub fn width(&self) -> u32 {
        self.picture.width
    }

    /// Height of the picture in pixels.
    #[wasm_bindgen(getter)]
    pub fn height(&self) -> u32 {
        self.picture.height
    }

    /// Time of the picture in milliseconds.
    #[wasm_bindgen(getter)]
    #[allow(clippy::cast_precision_loss)] // This is 285,000 years.
    pub fn timestamp(&self) -> f64 {
        self.picture.timestamp as f64
    }

    /// Whether the picture can be decoded without the previous ones.
    #[wasm_bindgen(getter, js_name = isKeyFrame)]
    pub fn is_key_frame(&self) -> bool {
        self.picture.is_key_frame
    }

    /// A copy of the pixels, for `new ImageData(decoder.pixels(), decoder.width, decoder.height)`.
    pub fn pixels(&self) -> Clamped<Vec<u8>> {
        Clamped(self.picture.pixels.clone())
    }
}

/// Part of a picture, in pixels.
#[cfg(feature = "webm")]
#[wasm_bindgen(js_name = Area)]
pub struct JsArea {
    #[wasm_bindgen(readonly)]
    pub x: usize,
    #[wasm_bindgen(readonly)]
    pub y: usize,
    #[wasm_bindgen(readonly)]
    pub width: usize,
    #[wasm_bindgen(readonly)]
    pub height: usize,
}

/// Returns the area that contains all differences between two pictures, or `undefined` if they are equal. It is made of
/// tiles of 16x16 pixels.
#[cfg(feature = "webm")]
#[wasm_bindgen(js_name = changedArea)]
pub fn changed_area(first: &[u8], second: &[u8], width: u32, height: u32) -> Result<Option<JsArea>, JsError> {
    let area = pixels::changed_area(first, second, width, height)?;
    Ok(area.map(|area| JsArea {
        x: area.x,
        y: area.y,
        width: area.width,
        height: area.height,
    }))
}

/// Multiplies the colors by alpha, in place.
#[cfg(feature = "webm")]
#[wasm_bindgen(js_name = premultiplyAlpha)]
pub fn premultiply_alpha(pixels: &mut [u8], width: u32, height: u32) -> Result<(), JsError> {
    Ok(pixels::premultiply_alpha(pixels, width, height)?)
}

/// Divides the colors by alpha, in place.
#[cfg(feature = "webm")]
#[wasm_bindgen(js_name = unpremultiplyAlpha)]
pub fn unpremultiply_alpha(pixels: &mut [u8], width: u32, height: u32) -> Result<(), JsError> {
    Ok(pixels::unpremultiply_alpha(pixels, width, height)?)
}

/// Swaps red and blue, in place.
#[cfg(feature = "webm")]
#[wasm_bindgen(js_name = swapRedBlue)]
pub fn swap_red_blue(pixels: &mut [u8]) {
    pixels::swap_red_blue(pixels);
}

#[cfg(feature = "image")]
mod image {
    use wasm_bindgen::prelude::wasm_bindgen;
    use wasm_bindgen::{Clamped, JsError};
    #[cfg(feature = "images")]
    use xmf_image::{AvifQuality, EncodeOptions, JpegQuality, LossyQuality, WebPCompression};
    use xmf_image::{Image, ImageFormat, ImageView};

    use crate::pixels;

    /// A decoded image.
    #[wasm_bindgen(js_name = DecodedImage)]
    pub struct JsImage {
        #[wasm_bindgen(readonly)]
        pub width: u32,
        #[wasm_bindgen(readonly)]
        pub height: u32,
        pixels: Vec<u8>,
    }

    #[wasm_bindgen(js_class = DecodedImage)]
    impl JsImage {
        /// The pixels, which can only be taken once.
        #[wasm_bindgen(js_name = takePixels)]
        pub fn take_pixels(&mut self) -> Clamped<Vec<u8>> {
            Clamped(core::mem::take(&mut self.pixels))
        }
    }

    /// Makes a PNG. Unlike a canvas, this keeps the exact colors of transparent pixels.
    #[wasm_bindgen(js_name = encodePng)]
    pub fn encode_png(mut pixels: Vec<u8>, width: u32, height: u32) -> Result<Vec<u8>, JsError> {
        pixels::swap_red_blue(&mut pixels);
        let step = width.saturating_mul(4);
        Ok(ImageView::new(&pixels, width, height, step)?.encode(ImageFormat::Png)?)
    }

    /// Finds the format of a file from its first bytes.
    fn detect(file: &[u8]) -> Result<ImageFormat, JsError> {
        let is_riff = |kind: &[u8]| file.starts_with(b"RIFF") && file.get(8..12) == Some(kind);
        Ok(if file.starts_with(b"BM") {
            ImageFormat::Bmp
        } else if file.starts_with(b"\x89PNG") {
            ImageFormat::Png
        } else if cfg!(feature = "images") && is_riff(b"WEBP") {
            ImageFormat::WebP
        } else if cfg!(feature = "images") && file.starts_with(&[0xFF, 0xD8]) {
            ImageFormat::Jpeg
        } else if cfg!(feature = "images") && file.get(4..8) == Some(b"ftyp") {
            ImageFormat::Avif
        } else {
            return Err(JsError::new("the format of the image is not supported"));
        })
    }

    /// Decodes a PNG or a BMP. With the module `images`, this can also be a WebP, a JPEG or an AVIF.
    #[wasm_bindgen(js_name = decodeImage)]
    pub fn decode_image(file: &[u8]) -> Result<JsImage, JsError> {
        let image = Image::decode(file, detect(file)?)?;
        let (width, height) = (image.width(), image.height());
        let mut pixels = image.into_data();
        pixels::swap_red_blue(&mut pixels);
        Ok(JsImage { width, height, pixels })
    }

    /// Makes a file in the format "webp", "webp-lossless", "jpeg", "avif", "png" or "bmp".
    ///
    /// `quality` is from 0 to 100 for "webp" and "avif", and from 1 to 100 for "jpeg", and is 90 by default. JPEG has no transparency.
    #[cfg(feature = "images")]
    #[wasm_bindgen(js_name = encodeImage)]
    pub fn encode_image(
        mut pixels: Vec<u8>,
        width: u32,
        height: u32,
        format: &str,
        quality: Option<u8>,
    ) -> Result<Vec<u8>, JsError> {
        const DEFAULT_QUALITY: u8 = 90;
        let wrong_quality = || JsError::new("the quality is out of its range");
        let quality = quality.unwrap_or(DEFAULT_QUALITY);
        let mut options = EncodeOptions::default();
        let format = match format {
            "webp" => {
                let quality = LossyQuality::new(quality).ok_or_else(wrong_quality)?;
                options.webp_compression = WebPCompression::Lossy(quality);
                ImageFormat::WebP
            }
            "webp-lossless" => ImageFormat::WebP,
            "jpeg" => {
                options.jpeg_quality = JpegQuality::new(quality).ok_or_else(wrong_quality)?;
                ImageFormat::Jpeg
            }
            "avif" => {
                options.avif_quality = AvifQuality::new(quality).ok_or_else(wrong_quality)?;
                ImageFormat::Avif
            }
            "png" => ImageFormat::Png,
            "bmp" => ImageFormat::Bmp,
            _ => {
                return Err(JsError::new(
                    "the format must be webp, webp-lossless, jpeg, avif, png or bmp",
                ))
            }
        };
        pixels::swap_red_blue(&mut pixels);
        let image = ImageView::new(&pixels, width, height, width.saturating_mul(4))?;
        Ok(image.encode_with(format, &options)?)
    }
}

#[cfg(feature = "measure")]
mod measure {
    use core::fmt::Write as _;

    use wasm_bindgen::prelude::wasm_bindgen;

    use super::clock;
    use crate::{checks, speed};

    #[wasm_bindgen(js_name = checkGroups)]
    pub fn check_groups() -> Vec<String> {
        checks::groups()
    }

    /// Returns a line for each check: name and checksum.
    #[wasm_bindgen(js_name = runChecks)]
    pub fn run_checks(group: &str) -> String {
        checks::run(group)
    }

    #[wasm_bindgen(js_name = speedGroups)]
    pub fn speed_groups() -> Vec<String> {
        speed::groups()
    }

    /// Returns a line for each measurement: name, best, median and first round, in milliseconds.
    #[wasm_bindgen(js_name = runSpeed)]
    pub fn run_speed(group: &str) -> String {
        let mut lines = String::new();
        for measure in speed::run(group, clock) {
            let speed::Measure {
                name,
                best,
                median,
                first,
            } = measure;
            writeln!(lines, "{name}\t{best:.6}\t{median:.6}\t{first:.6}").expect("a string has no errors");
        }
        lines
    }
}
