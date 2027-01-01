//! H.264 pictures of remote desktops. How they travel is up to the page: nothing here reads or writes messages.

pub use xmf_desktop::{
    AuxiliaryPicture, Colors as H264Colors, EncoderConfig as H264EncoderConfig, MainChroma, PacketInfo, PictureFormat,
    Rect,
};
use xmf_desktop::{EncodeOptions, Encoder, EntropyCoding, Joiner, MovedRect, Source, Surface, View};
use xmf_h264::{Decoder, DecoderConfig};

use crate::pixels::{swap_red_blue, PixelFormat, BYTES_PER_PIXEL};
use crate::Error;

/// With more areas than this, the whole image counts as changed.
const MAX_CHANGES: usize = 1000;
/// Largest width and height.
const MAX_LEN: usize = 1 << 15;
const WRONG_AREA: Error = Error::InvalidArgument("the area is not in the image");

/// An image in BGRA, without bytes between its rows.
#[derive(Debug)]
struct ScreenImage {
    pixels: Vec<u8>,
    width: usize,
    height: usize,
}

impl ScreenImage {
    /// Creates a black image.
    fn new(width: usize, height: usize) -> Result<Self, Error> {
        let is_valid = |len| (1..=MAX_LEN).contains(&len);
        if !is_valid(width) || !is_valid(height) {
            return Err(Error::InvalidArgument(
                "the width and the height must be from 1 to 32768",
            ));
        }
        let mut pixels = Vec::new();
        let len = (width * height).checked_mul(BYTES_PER_PIXEL);
        let len = len.ok_or(Error::InvalidArgument("the image is too large"))?;
        pixels
            .try_reserve_exact(len)
            .map_err(Error::failed("allocate the image"))?;
        pixels.resize(len, 0);
        Ok(Self { pixels, width, height })
    }

    fn stride(&self) -> usize {
        self.width * BYTES_PER_PIXEL
    }

    fn check(&self, area: Rect) -> Result<(), Error> {
        let is_inside = |start: usize, len: usize, end| start.checked_add(len).is_some_and(|area_end| area_end <= end);
        if is_inside(area.x, area.width, self.width) && is_inside(area.y, area.height, self.height) {
            Ok(())
        } else {
            Err(WRONG_AREA)
        }
    }

    /// Position of the first byte of a row of an area.
    fn position(&self, x: usize, y: usize) -> usize {
        y * self.stride() + x * BYTES_PER_PIXEL
    }

    fn put(&mut self, pixels: &[u8], format: PixelFormat, area: Rect) -> Result<(), Error> {
        self.check(area)?;
        let row_len = area.width * BYTES_PER_PIXEL;
        if pixels.len() != row_len * area.height {
            return Err(Error::InvalidArgument("the pixels do not have the size of the area"));
        }
        if pixels.is_empty() {
            return Ok(());
        }
        for (y, from) in (area.y..).zip(pixels.chunks_exact(row_len)) {
            let start = self.position(area.x, y);
            let to = &mut self.pixels[start..start + row_len];
            to.copy_from_slice(from);
            if format == PixelFormat::Rgba {
                swap_red_blue(to);
            }
        }
        Ok(())
    }

    fn get(&self, format: PixelFormat, area: Rect) -> Result<Vec<u8>, Error> {
        self.check(area)?;
        let row_len = area.width * BYTES_PER_PIXEL;
        let mut pixels = Vec::with_capacity(row_len * area.height);
        for y in area.y..area.y + area.height {
            let start = self.position(area.x, y);
            pixels.extend_from_slice(&self.pixels[start..start + row_len]);
        }
        if format == PixelFormat::Rgba {
            swap_red_blue(&mut pixels);
        }
        Ok(pixels)
    }

    /// Copies an area to another place, which it can overlap.
    fn copy(&mut self, from: [usize; 2], to: Rect) -> Result<(), Error> {
        let [from_x, from_y] = from;
        self.check(to)?;
        self.check(Rect {
            x: from_x,
            y: from_y,
            ..to
        })?;
        let row_len = to.width * BYTES_PER_PIXEL;
        let mut copy_row = |row: usize| {
            let start = self.position(from_x, from_y + row);
            let target = self.position(to.x, to.y + row);
            self.pixels.copy_within(start..start + row_len, target);
        };
        // No row is overwritten before it is copied.
        if to.y > from_y {
            (0..to.height).rev().for_each(&mut copy_row);
        } else {
            (0..to.height).for_each(&mut copy_row);
        }
        Ok(())
    }

    fn area(&self) -> Rect {
        Rect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        }
    }
}

/// A packet for the decoder, and what it changes.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct H264Packet {
    /// The H.264 data, with start codes. It always has one picture.
    pub data: Vec<u8>,
    /// Whether this is the second picture of 4:4:4, and not the main one.
    pub is_second: bool,
    /// Whether a new decoder can start with it.
    pub is_key_frame: bool,
    /// Average quantizer of what changed.
    pub quantizer: u8,
    /// The areas to draw, in pixels of the image. They do not overlap. There can be none.
    pub areas: Vec<Rect>,
}

/// Encodes the images of a screen. It has the image, and gets only what changes.
#[derive(Debug)]
pub struct H264Encoder {
    encoder: Encoder,
    image: ScreenImage,
    changed: Vec<Rect>,
    moved: Vec<MovedRect>,
}

impl H264Encoder {
    /// Creates an encoder for a black image. It uses one thread in a browser.
    ///
    /// # Errors
    ///
    /// Fails if a setting is out of its range.
    pub fn new(config: H264EncoderConfig) -> Result<Self, Error> {
        let image = ScreenImage::new(config.width, config.height)?;
        let encoder = Encoder::new(config).map_err(Error::failed("create the encoder"))?;
        Ok(Self {
            encoder,
            changed: vec![image.area()],
            image,
            moved: Vec::new(),
        })
    }

    /// Changes an area of the image. What is the same as before costs little, since the encoder compares it.
    ///
    /// # Errors
    ///
    /// Fails if the area is not in the image, or if `pixels` does not have its size.
    pub fn put_pixels(&mut self, pixels: &[u8], format: PixelFormat, area: Rect) -> Result<(), Error> {
        self.image.put(pixels, format, area)?;
        self.add_change(area);
        Ok(())
    }

    /// Copies an area of the image to another place, such as a text that scrolls. This makes smaller packets than
    /// [`put_pixels`](Self::put_pixels). The place where it was stays as it is.
    ///
    /// # Errors
    ///
    /// Fails if an area is not in the image.
    pub fn move_area(&mut self, from: [usize; 2], to: Rect) -> Result<(), Error> {
        self.image.copy(from, to)?;
        if self.moved.len() < MAX_CHANGES {
            self.moved.push(MovedRect { from, to });
        } else {
            self.add_change(to);
        }
        Ok(())
    }

    fn add_change(&mut self, area: Rect) {
        if self.changed.len() >= MAX_CHANGES {
            self.changed.clear();
            self.changed.push(self.image.area());
        }
        self.changed.push(area);
    }

    /// Encodes what changed since the last call, at a time in milliseconds, which must not go back.
    ///
    /// Take the packets with [`next_packet`](Self::next_packet) before the next call. The decoder must get all of them, in their order.
    /// `is_key_frame` is for a decoder that is new or that lost a packet. `is_refresh` replaces the whole picture in parts instead, so
    /// that no packet is large.
    ///
    /// # Errors
    ///
    /// Fails without enough memory. The next packet is then a key frame.
    pub fn encode(&mut self, time_ms: i64, is_key_frame: bool, is_refresh: bool) -> Result<(), Error> {
        let source = Source {
            data: &self.image.pixels,
            stride: self.image.stride(),
            width: self.image.width,
            height: self.image.height,
        };
        let options = EncodeOptions {
            key_frame: is_key_frame,
            refresh: is_refresh,
            changed: Some(&self.changed),
            moved: &self.moved,
        };
        let result = self.encoder.encode(source, time_ms, &options);
        result.map_err(Error::failed("encode the image"))?;
        self.changed.clear();
        self.moved.clear();
        Ok(())
    }

    /// Returns the next packet of the last call, or `None` if there is no other one.
    pub fn next_packet(&mut self) -> Option<H264Packet> {
        self.encoder.next_packet().map(|packet| H264Packet {
            data: packet.data.to_vec(),
            is_second: packet.view == View::Auxiliary,
            is_key_frame: packet.is_key_frame,
            quantizer: packet.quantizer,
            areas: packet.areas.to_vec(),
        })
    }

    /// Whether the decoder has the image with all its colors and the best quality. Otherwise, encoding again makes it better.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.changed.is_empty() && self.moved.is_empty() && self.encoder.is_complete()
    }

    /// Changes the bitrate in bits per second, or `None` for no limit, and the images per second.
    ///
    /// # Errors
    ///
    /// Fails if a value is out of its range. Nothing changes then.
    pub fn set_rate(&mut self, bitrate: Option<u32>, frame_rate: f32) -> Result<(), Error> {
        let max_frame_size = self.encoder.config().max_frame_size;
        let result = self.encoder.set_rate(bitrate, frame_rate, max_frame_size);
        result.map_err(Error::failed("change the bitrate"))
    }

    /// Changes the quantizers of the best and of the lowest quality.
    ///
    /// # Errors
    ///
    /// Fails if a value is out of its range. Nothing changes then.
    pub fn set_quality(&mut self, min_quantizer: u8, max_quantizer: u8) -> Result<(), Error> {
        let result = self.encoder.set_quality(min_quantizer, max_quantizer);
        result.map_err(Error::failed("change the quality"))
    }

    /// Changes when the second picture of 4:4:4 is made, such as never while the connection is slow. This makes no key frame.
    pub fn set_auxiliary_picture(&mut self, when: AuxiliaryPicture) {
        self.encoder.set_auxiliary_picture(when);
    }
}

/// Sets whether the packets use CABAC. They are smaller, but not every decoder supports it.
pub fn set_cabac(config: &mut H264EncoderConfig, has_cabac: bool) {
    config.entropy_coding = if has_cabac {
        EntropyCoding::Cabac
    } else {
        EntropyCoding::Cavlc
    };
}

/// Draws the packets of a screen in an image, which it has. It decodes them, or takes the pictures of another decoder.
pub struct H264Joiner {
    joiner: Joiner,
    decoder: Decoder,
    image: ScreenImage,
}

impl H264Joiner {
    /// Creates a joiner for a black image. `main_chroma` is not used with 4:2:0.
    ///
    /// # Errors
    ///
    /// Fails if the image is empty or too large.
    pub fn new(width: usize, height: usize, colors: H264Colors, main_chroma: MainChroma) -> Result<Self, Error> {
        Ok(Self {
            joiner: Joiner::new(colors, main_chroma),
            decoder: new_decoder(),
            image: ScreenImage::new(width, height)?,
        })
    }

    /// Decodes a packet, and draws its areas. Returns whether it had a picture.
    ///
    /// # Errors
    ///
    /// Fails if the packet is damaged, or as [`draw`](Self::draw). Another packet may also fail until a key frame.
    pub fn decode(&mut self, packet: &[u8], is_second: bool, areas: &[Rect]) -> Result<bool, Error> {
        let result = self.decoder.decode(packet);
        result.map_err(Error::failed("decode the picture"))?;
        let mut last = None;
        while let Some(frame) = self.decoder.next_frame() {
            last = Some(frame);
        }
        let Some(frame) = last else {
            return Ok(false);
        };
        self.joiner.take_frame(view(is_second), &frame);
        self.draw(is_second, areas)?;
        Ok(true)
    }

    /// Takes a picture of another decoder, such as WebCodecs: the planes, without bytes between them or between their rows.
    ///
    /// With 4:4:4, this must be the whole coded picture, without the cropping that the stream can ask for.
    ///
    /// # Errors
    ///
    /// Fails if `samples` does not have this size. The last picture then stays.
    pub fn set_picture(
        &mut self,
        is_second: bool,
        format: PictureFormat,
        width: usize,
        height: usize,
        samples: &[u8],
    ) -> Result<(), Error> {
        const WRONG_SIZE: Error = Error::InvalidArgument("the picture does not have its size");
        let is_valid = |len| (1..=MAX_LEN).contains(&len);
        if !is_valid(width) || !is_valid(height) {
            return Err(WRONG_SIZE);
        }
        // 2^30 samples and half as many fit in 32 bits.
        if samples.len() != width * height + 2 * width.div_ceil(2) * height.div_ceil(2) {
            return Err(WRONG_SIZE);
        }
        let picture = self
            .joiner
            .start_picture(view(is_second), format, width, height, width * height);
        picture.ok_or(WRONG_SIZE)?.copy_from_slice(samples);
        Ok(())
    }

    /// Draws the areas of a packet, after its picture was given to [`set_picture`](Self::set_picture).
    ///
    /// # Errors
    ///
    /// Fails if a picture is missing, if both pictures do not fit together, or if the areas cover the image many times. The image does not
    /// change then.
    pub fn draw(&mut self, is_second: bool, areas: &[Rect]) -> Result<(), Error> {
        let surface = Surface {
            stride: self.image.stride(),
            width: self.image.width,
            height: self.image.height,
            data: &mut self.image.pixels,
        };
        let result = self.joiner.draw(view(is_second), surface, areas);
        result.map_err(Error::failed("draw the picture"))
    }

    /// Returns the pixels of an area of the image.
    ///
    /// # Errors
    ///
    /// Fails if the area is not in the image.
    pub fn pixels(&self, format: PixelFormat, area: Rect) -> Result<Vec<u8>, Error> {
        self.image.get(format, area)
    }

    /// Forgets the pictures, for a new stream. The image stays.
    pub fn reset(&mut self) {
        self.joiner.reset();
        self.decoder = new_decoder();
    }
}

impl core::fmt::Debug for H264Joiner {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("H264Joiner")
            .field("width", &self.image.width)
            .field("height", &self.image.height)
            .finish_non_exhaustive()
    }
}

fn new_decoder() -> Decoder {
    Decoder::new(DecoderConfig {
        low_delay: true,
        ..DecoderConfig::default()
    })
}

fn view(is_second: bool) -> View {
    if is_second {
        View::Auxiliary
    } else {
        View::Main
    }
}
