//! H.264 pictures of remote desktops.
//!
//! An area is four numbers: its column, its row, its width and its height, in pixels. Several ones follow each other in a `Uint32Array`.

use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::JsError;

use crate::desktop::{
    self, set_cabac, AuxiliaryPicture, H264Colors, H264EncoderConfig, MainChroma, PictureFormat, Rect,
};
use crate::pixels::PixelFormat;

fn colors(name: &str) -> Result<H264Colors, JsError> {
    match name {
        "yuv420" => Ok(H264Colors::Yuv420),
        "yuv444" => Ok(H264Colors::Yuv444),
        "yuv444v2" => Ok(H264Colors::Yuv444V2),
        _ => Err(JsError::new(
            "the colors must be \"yuv420\", \"yuv444\" or \"yuv444v2\"",
        )),
    }
}

fn area(x: u32, y: u32, width: u32, height: u32) -> Rect {
    Rect {
        x: x as usize,
        y: y as usize,
        width: width as usize,
        height: height as usize,
    }
}

fn areas(numbers: &[u32]) -> Result<Vec<Rect>, JsError> {
    if numbers.len() % 4 != 0 {
        return Err(JsError::new("an area has four numbers: x, y, width and height"));
    }
    let areas = numbers.chunks_exact(4);
    Ok(areas.map(|a| area(a[0], a[1], a[2], a[3])).collect())
}

fn size(size: Option<u32>) -> Option<usize> {
    size.map(|size| size as usize)
}

/// Settings of an `H264Encoder`.
#[wasm_bindgen]
#[derive(Debug)]
pub struct H264EncoderOptions(H264EncoderConfig);

#[wasm_bindgen]
impl H264EncoderOptions {
    #[wasm_bindgen(constructor)]
    pub fn new(width: u32, height: u32) -> H264EncoderOptions {
        let mut config = H264EncoderConfig::new(width as usize, height as usize);
        config.bitrate = None;
        Self(config)
    }

    /// "yuv420", the default, has one picture, in which 2x2 pixels share a color. This blurs colored text. "yuv444" and "yuv444v2" have all
    /// the colors, in a second picture that the same decoder gets. "yuv444v2" needs fewer bits.
    #[wasm_bindgen(setter)]
    pub fn set_colors(&mut self, name: &str) -> Result<(), JsError> {
        self.0.colors = colors(name)?;
        Ok(())
    }

    /// In kbit/s, what the connection can carry. By default there is no limit, and everything has the best quality.
    #[wasm_bindgen(setter)]
    pub fn set_bitrate(&mut self, bitrate: Option<u32>) {
        self.0.bitrate = bitrate.map(|bitrate| bitrate.saturating_mul(1000));
    }

    /// Largest number of images per second, from 1 to 60. It matters for the bitrate. 30 by default.
    #[wasm_bindgen(setter, js_name = frameRate)]
    pub fn set_frame_rate(&mut self, frame_rate: f32) {
        self.0.frame_rate = frame_rate;
    }

    /// Quantizers of the best and of the lowest quality, from 12 to 51. A lower number is a better quality.
    #[wasm_bindgen(js_name = setQuality)]
    pub fn set_quality(&mut self, min_quantizer: u8, max_quantizer: u8) {
        self.0.min_quantizer = min_quantizer;
        self.0.max_quantizer = max_quantizer;
    }

    /// Whether the stream says which columns and rows at the edges to hide. Only for "yuv420". Otherwise the pictures have whole blocks of 16
    /// pixels.
    #[wasm_bindgen(setter)]
    pub fn set_cropping(&mut self, has_cropping: bool) {
        self.0.cropping = has_cropping;
    }

    /// Largest size of a packet in bytes, from 1000. What does not fit is in the next ones.
    #[wasm_bindgen(setter, js_name = maxPacketSize)]
    pub fn set_max_packet_size(&mut self, max_size: Option<u32>) {
        self.0.max_frame_size = size(max_size);
    }

    /// Largest size of a slice in bytes, from 1000.
    #[wasm_bindgen(setter, js_name = maxSliceSize)]
    pub fn set_max_slice_size(&mut self, max_size: Option<u32>) {
        self.0.max_slice_size = size(max_size);
    }

    /// Largest number of areas of a packet. They are then larger, or wait for the next packet.
    #[wasm_bindgen(setter, js_name = maxAreas)]
    pub fn set_max_areas(&mut self, max_areas: Option<u32>) {
        self.0.max_areas = size(max_areas);
    }

    /// Whether the packets use CABAC. They are smaller, but not every decoder supports it.
    #[wasm_bindgen(setter)]
    pub fn set_cabac(&mut self, has_cabac: bool) {
        set_cabac(&mut self.0, has_cabac);
    }

    /// For 4:4:4, whether large changes have their colors only when they stay the same for a tenth of a second. This needs fewer bits and less
    /// time.
    #[wasm_bindgen(setter, js_name = lateColors)]
    pub fn set_late_colors(&mut self, are_late: bool) {
        self.0.auxiliary_picture = if are_late {
            AuxiliaryPicture::WhenStill
        } else {
            AuxiliaryPicture::Together
        };
    }
}

/// A packet for the decoder, and what it changes.
#[wasm_bindgen]
#[derive(Debug)]
pub struct H264Packet(desktop::H264Packet);

#[wasm_bindgen]
impl H264Packet {
    /// The H.264 data, with start codes. It always has one picture.
    #[wasm_bindgen(js_name = takeData)]
    pub fn take_data(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.0.data)
    }

    /// Whether this is the second picture of 4:4:4, and not the main one.
    #[wasm_bindgen(getter, js_name = isSecond)]
    pub fn is_second(&self) -> bool {
        self.0.is_second
    }

    /// Whether a new decoder can start with it.
    #[wasm_bindgen(getter, js_name = isKeyFrame)]
    pub fn is_key_frame(&self) -> bool {
        self.0.is_key_frame
    }

    /// Average quantizer of what changed.
    #[wasm_bindgen(getter)]
    pub fn quantizer(&self) -> u8 {
        self.0.quantizer
    }

    /// The areas to draw, which do not overlap. There can be none.
    #[wasm_bindgen(getter)]
    pub fn areas(&self) -> Vec<u32> {
        let areas = self.0.areas.iter();
        #[allow(clippy::cast_possible_truncation)] // They are in the image.
        areas
            .flat_map(|area| [area.x, area.y, area.width, area.height].map(|number| number as u32))
            .collect()
    }
}

/// Encodes the images of a screen. It has the image, and gets only what changes.
#[wasm_bindgen]
#[derive(Debug)]
pub struct H264Encoder(desktop::H264Encoder);

#[wasm_bindgen]
impl H264Encoder {
    /// Creates an encoder for a black image.
    #[wasm_bindgen(constructor)]
    pub fn new(options: &H264EncoderOptions) -> Result<H264Encoder, JsError> {
        Ok(Self(desktop::H264Encoder::new(options.0.clone())?))
    }

    /// Changes an area of the image, with pixels in red, green, blue, alpha. The alpha is ignored. What is the same as before costs little.
    #[wasm_bindgen(js_name = putPixels)]
    pub fn put_pixels(&mut self, pixels: &[u8], x: u32, y: u32, width: u32, height: u32) -> Result<(), JsError> {
        Ok(self
            .0
            .put_pixels(pixels, PixelFormat::Rgba, area(x, y, width, height))?)
    }

    /// Copies an area of the image to another place, such as a text that scrolls. This makes smaller packets than `putPixels`.
    #[wasm_bindgen(js_name = moveArea)]
    pub fn move_area(
        &mut self,
        from_x: u32,
        from_y: u32,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    ) -> Result<(), JsError> {
        let from = [from_x as usize, from_y as usize];
        Ok(self.0.move_area(from, area(x, y, width, height))?)
    }

    /// Encodes what changed since the last call. The time is in milliseconds, and must not go back. Take all the packets with `nextPacket`
    /// before the next call.
    ///
    /// `isKeyFrame` is for a decoder that is new or that lost a packet. `isRefresh` replaces the whole picture in parts instead, so that no
    /// packet is large.
    pub fn encode(&mut self, time: f64, is_key_frame: Option<bool>, is_refresh: Option<bool>) -> Result<(), JsError> {
        if !time.is_finite() {
            return Err(JsError::new("the time is not a number"));
        }
        #[allow(clippy::cast_possible_truncation)] // This gives the nearest number.
        let time = time as i64;
        let (is_key_frame, is_refresh) = (is_key_frame.unwrap_or(false), is_refresh.unwrap_or(false));
        Ok(self.0.encode(time, is_key_frame, is_refresh)?)
    }

    /// Returns the next packet of the last image, or `undefined` if there is no other one.
    #[wasm_bindgen(js_name = nextPacket)]
    pub fn next_packet(&mut self) -> Option<H264Packet> {
        self.0.next_packet().map(H264Packet)
    }

    /// Whether the decoder has the image with all its colors and the best quality. Otherwise, call `encode` again from time to time.
    #[wasm_bindgen(getter, js_name = isComplete)]
    pub fn is_complete(&self) -> bool {
        self.0.is_complete()
    }

    /// Changes the bitrate in kbit/s, or `undefined` for no limit, and the images per second.
    #[wasm_bindgen(js_name = setRate)]
    pub fn set_rate(&mut self, bitrate: Option<u32>, frame_rate: f32) -> Result<(), JsError> {
        let bitrate = bitrate.map(|bitrate| bitrate.saturating_mul(1000));
        Ok(self.0.set_rate(bitrate, frame_rate)?)
    }

    /// Changes the quantizers of the best and of the lowest quality.
    #[wasm_bindgen(js_name = setQuality)]
    pub fn set_quality(&mut self, min_quantizer: u8, max_quantizer: u8) -> Result<(), JsError> {
        Ok(self.0.set_quality(min_quantizer, max_quantizer)?)
    }

    /// Changes when the second picture of 4:4:4 is made: "together" with the main one, "whenStill" as with `lateColors`, or "never", such as
    /// while the connection is slow. The joiner needs no change.
    #[wasm_bindgen(js_name = setSecondPicture)]
    pub fn set_second_picture(&mut self, when: &str) -> Result<(), JsError> {
        self.0.set_auxiliary_picture(match when {
            "together" => AuxiliaryPicture::Together,
            "whenStill" => AuxiliaryPicture::WhenStill,
            "never" => AuxiliaryPicture::Never,
            _ => {
                return Err(JsError::new(
                    "the time must be \"together\", \"whenStill\" or \"never\"",
                ))
            }
        });
        Ok(())
    }
}

/// Draws the packets of a screen in an image, which it has. It decodes them, or takes the pictures of WebCodecs.
#[wasm_bindgen]
#[derive(Debug)]
pub struct H264Joiner(desktop::H264Joiner);

#[wasm_bindgen]
impl H264Joiner {
    /// Creates a joiner for a black image. The colors are those of the encoder.
    ///
    /// `mainChroma` is what the main picture of 4:4:4 has as the color of 2x2 pixels: "average", as from `H264Encoder`, "first", as from some
    /// other encoders, or "detect", the default.
    #[wasm_bindgen(constructor)]
    pub fn new(
        width: u32,
        height: u32,
        colors_name: Option<String>,
        main_chroma: Option<String>,
    ) -> Result<H264Joiner, JsError> {
        let colors = colors_name.as_deref().map_or(Ok(H264Colors::default()), colors)?;
        let main_chroma = match main_chroma.as_deref() {
            None | Some("detect") => MainChroma::Detect,
            Some("average") => MainChroma::Average,
            Some("first") => MainChroma::First,
            Some(_) => return Err(JsError::new("the color must be \"detect\", \"average\" or \"first\"")),
        };
        let joiner = desktop::H264Joiner::new(width as usize, height as usize, colors, main_chroma)?;
        Ok(Self(joiner))
    }

    /// Decodes a packet, and draws its areas. Returns whether it had a picture.
    pub fn decode(&mut self, packet: &[u8], is_second: bool, packet_areas: &[u32]) -> Result<bool, JsError> {
        Ok(self.0.decode(packet, is_second, &areas(packet_areas)?)?)
    }

    /// Takes a picture of another decoder. `format` is "I420" or "NV12", and `samples` what `VideoFrame.copyTo` writes.
    ///
    /// With 4:4:4, the width and the height are those of `h264PacketInfo`: give them to `copyTo` as `rect`, since the browser would leave out
    /// what the stream hides. Then call `draw`.
    #[wasm_bindgen(js_name = setPicture)]
    pub fn set_picture(
        &mut self,
        is_second: bool,
        format: &str,
        width: u32,
        height: u32,
        samples: &[u8],
    ) -> Result<(), JsError> {
        let format = match format {
            "I420" => PictureFormat::I420,
            "NV12" => PictureFormat::Nv12,
            _ => return Err(JsError::new("the format must be \"I420\" or \"NV12\"")),
        };
        let (width, height) = (width as usize, height as usize);
        Ok(self.0.set_picture(is_second, format, width, height, samples)?)
    }

    /// Draws the areas of a packet, after its picture was given to `setPicture`.
    pub fn draw(&mut self, is_second: bool, packet_areas: &[u32]) -> Result<(), JsError> {
        Ok(self.0.draw(is_second, &areas(packet_areas)?)?)
    }

    /// Returns an area of the image, in red, green, blue, alpha, for the `ImageData` of a canvas.
    pub fn pixels(&self, x: u32, y: u32, width: u32, height: u32) -> Result<Vec<u8>, JsError> {
        Ok(self.0.pixels(PixelFormat::Rgba, area(x, y, width, height))?)
    }

    /// Forgets the pictures, for a new stream. The image stays.
    pub fn reset(&mut self) {
        self.0.reset();
    }
}

/// What a `VideoDecoder` must know about a packet.
#[wasm_bindgen]
#[derive(Debug)]
pub struct H264PacketInfo(desktop::PacketInfo);

#[wasm_bindgen]
impl H264PacketInfo {
    /// Whether the packet has a picture. Otherwise, the decoder gives none for it.
    #[wasm_bindgen(getter, js_name = hasPicture)]
    pub fn has_picture(&self) -> bool {
        self.0.has_picture
    }

    /// Whether a new decoder can start with it.
    #[wasm_bindgen(getter, js_name = isKeyFrame)]
    pub fn is_key_frame(&self) -> bool {
        self.0.is_key_frame
    }

    /// The codec, such as "avc1.64002a", if the packet has parameters. Key frames do.
    #[wasm_bindgen(getter)]
    pub fn codec(&self) -> Option<String> {
        self.0.codec.clone()
    }

    /// Width of the whole picture, with what the stream hides, if the packet has parameters. Do not give it to a `VideoDecoder`.
    #[wasm_bindgen(getter)]
    pub fn width(&self) -> Option<u32> {
        self.0.coded_size.and_then(|(width, _)| u32::try_from(width).ok())
    }

    /// Height of the whole picture, like `width`.
    #[wasm_bindgen(getter)]
    pub fn height(&self) -> Option<u32> {
        self.0.coded_size.and_then(|(_, height)| u32::try_from(height).ok())
    }
}

/// Reads what a `VideoDecoder` must know about an H.264 packet with start codes.
#[wasm_bindgen(js_name = h264PacketInfo)]
pub fn h264_packet_info(packet: &[u8]) -> H264PacketInfo {
    H264PacketInfo(desktop::PacketInfo::new(packet))
}
