//! H.264 pictures of remote desktops.
//!
//! [`H264Encoder`] gets images of a screen, and gives packets with the areas that they change. A [`VideoDecoder`] with a
//! [low delay](crate::xmf::decoder::VideoDecoder::set_low_delay) decodes them, and [`H264Joiner`] draws the areas. How the packets travel is up to the
//! application: nothing here reads or writes messages.
//!
//! [`VideoDecoder`]: crate::xmf::decoder::VideoDecoder

use std::ffi::c_int;
use std::time::Duration;
use std::{ptr, slice};

use xmf_sys::{
    XmfH264Encoder, XmfH264EncoderConfig, XmfH264Encoder_EncodeBgra, XmfH264Encoder_EncodeYuv, XmfH264Encoder_Free,
    XmfH264Encoder_GetPictureSize, XmfH264Encoder_IsComplete, XmfH264Encoder_New, XmfH264Encoder_NextPacket,
    XmfH264Encoder_SetQuality, XmfH264Encoder_SetRate, XmfH264Encoder_SetSecondPicture, XmfH264FrameOptions,
    XmfH264Joiner, XmfH264Joiner_Free, XmfH264Joiner_New, XmfH264Joiner_SetPicture, XmfH264Joiner_SetThreads,
    XmfH264Joiner_TakePicture, XmfH264Joiner_ToBgra, XmfH264Packet, XMF_H264_420, XMF_H264_444, XMF_H264_444_V2,
    XMF_H264_KEY_FRAME, XMF_H264_MAIN_CHROMA_AVERAGE, XMF_H264_MAIN_CHROMA_DETECT, XMF_H264_MAIN_CHROMA_FIRST,
    XMF_H264_MAIN_PICTURE, XMF_H264_REFRESH, XMF_H264_SECOND_AT_ONCE, XMF_H264_SECOND_LATE, XMF_H264_SECOND_NEVER,
    XMF_H264_SECOND_PICTURE,
};

use crate::xmf::decoder::{check_rows, Area, DecodeError, VideoFrame, YuvPicture};
use crate::xmf::webm::nanoseconds;

/// Colors of the pictures. The encoder and the joiner must have the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum H264Colors {
    /// One picture, in which 2x2 pixels share a color. This blurs colored text.
    #[default]
    Yuv420,
    /// All the colors, for decoders that only support 4:2:0: a main picture as with [`Yuv420`](Self::Yuv420), and a second one with the
    /// colors that it leaves out. Both use the same encoder and the same decoder. The second one has the colors of the odd rows in blocks of
    /// 8 rows.
    Yuv444,
    /// Same as [`Yuv444`](Self::Yuv444), but the second picture has the colors of the odd columns side by side. It needs fewer bits.
    Yuv444V2,
}

impl H264Colors {
    fn to_raw(self) -> u32 {
        match self {
            Self::Yuv420 => XMF_H264_420,
            Self::Yuv444 => XMF_H264_444,
            Self::Yuv444V2 => XMF_H264_444_V2,
        }
    }
}

/// Kinds of pictures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum H264Picture {
    #[default]
    Main,
    /// Only with 4:4:4.
    Second,
}

impl H264Picture {
    fn to_raw(self) -> u32 {
        match self {
            Self::Main => XMF_H264_MAIN_PICTURE,
            Self::Second => XMF_H264_SECOND_PICTURE,
        }
    }
}

/// When the encoder makes the second picture of 4:4:4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum H264SecondPicture {
    /// With each main picture that needs it. With a bitrate, the main picture comes first.
    #[default]
    AtOnce,
    /// After large changes, only for what stays the same for a tenth of a second: see [`H264EncoderConfig::late_colors`].
    Late,
    /// Not at all: new parts of the image are as with [`H264Colors::Yuv420`], and need as few bits. What does not change keeps its
    /// colors, except next to a change.
    Never,
}

impl H264SecondPicture {
    fn to_raw(self) -> u32 {
        match self {
            Self::AtOnce => XMF_H264_SECOND_AT_ONCE,
            Self::Late => XMF_H264_SECOND_LATE,
            Self::Never => XMF_H264_SECOND_NEVER,
        }
    }
}

/// What the main picture of 4:4:4 has as U and V of 2x2 pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum H264MainChroma {
    /// The joiner finds it from the pictures.
    #[default]
    Detect,
    /// Their average. [`H264Encoder`] does this.
    Average,
    /// The color of the first pixel. Some other encoders do this.
    First,
}

/// Settings of an [`H264Encoder`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct H264EncoderConfig {
    /// Width of the images in pixels.
    pub width: u32,
    /// Height of the images in pixels.
    pub height: u32,
    pub colors: H264Colors,
    /// Whether the stream says which columns and rows at the edges to hide. Otherwise the pictures have whole blocks of 16 pixels, and repeat
    /// the last column and row. Only for [`H264Colors::Yuv420`], and images of at least 16x16 pixels.
    pub cropping: bool,
    /// Bits per second that the connection can carry, from 10000. By default there is no limit, and everything has the quality of
    /// `min_quantizer`.
    pub bitrate: Option<u32>,
    /// Largest number of images per second, from 1 to 60. It matters for the bitrate. 30 by default.
    pub frame_rate: u32,
    /// Quantizer of the best quality, from 12 to 51. 22 by default.
    pub min_quantizer: u32,
    /// Quantizer of the lowest quality, from `min_quantizer` to 51. 44 by default.
    pub max_quantizer: u32,
    /// Largest size of a packet in bytes, from 1000. What does not fit is in the next ones. By default, it depends on the bitrate.
    pub max_frame_size: Option<u32>,
    /// Largest size of a slice in bytes, from 1000.
    pub max_slice_size: Option<u32>,
    /// Whether the packets use CABAC. They are smaller, but not every decoder supports it.
    pub cabac: bool,
    /// Largest number of threads that work on an image, the one of the caller included. 1 by default.
    pub threads: u32,
    /// For 4:4:4, whether large changes have their colors only when they stay the same for a tenth of a second. Colored text that moves is
    /// blurred until then, as with 4:2:0, but it needs fewer bits and less time.
    pub late_colors: bool,
    /// Largest number of areas of a packet. They are then larger, or wait for the next packet.
    pub max_areas: Option<u32>,
}

impl H264EncoderConfig {
    /// Default settings for images of this size.
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            colors: H264Colors::default(),
            cropping: false,
            bitrate: None,
            frame_rate: 30,
            min_quantizer: 22,
            max_quantizer: 44,
            max_frame_size: None,
            max_slice_size: None,
            cabac: false,
            threads: 1,
            late_colors: false,
            max_areas: None,
        }
    }
}

/// For the library, 0 is the usual value. Here it is a mistake.
fn not_zero(value: u32) -> Result<u32, DecodeError> {
    if value == 0 {
        Err(DecodeError::BadArgument)
    } else {
        Ok(value)
    }
}

fn or_zero(value: Option<u32>) -> Result<u32, DecodeError> {
    value.map_or(Ok(0), not_zero)
}

/// An area of the image that was at another place in the previous one.
#[repr(C)] // Same as `XmfMovedArea`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct MovedArea {
    /// The column where it was.
    pub from_x: u32,
    /// The row where it was.
    pub from_y: u32,
    /// Where it is now.
    pub to: Area,
}

/// What the application knows about an image, and what it wants. All of it is optional.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct H264FrameOptions<'a> {
    /// Makes a keyframe, for a decoder that is new or that lost a packet.
    pub keyframe: bool,
    /// Replaces the whole picture in parts, one in each of the next packets, so that none of them is large. A decoder can start there, and has
    /// the right picture after them. Many decoders give no picture before that: the client must then draw the whole image. With 4:4:4, this is
    /// a keyframe.
    pub refresh: bool,
    /// The areas that can be different from the previous image, or `None` if this is not known. The encoder compares them, so they can be too
    /// large. It does not look at the others. They can overlap, and what is outside of the image is ignored.
    pub changed: Option<&'a [Area]>,
    /// Areas that moved since the previous image. The encoder checks them, so they can be wrong. They also count as changed.
    pub moved: &'a [MovedArea],
}

impl H264FrameOptions<'_> {
    fn to_raw(self) -> XmfH264FrameOptions {
        let flag = |is_set: bool, flag: u32| if is_set { flag } else { 0 };
        XmfH264FrameOptions {
            flags: flag(self.keyframe, XMF_H264_KEY_FRAME) | flag(self.refresh, XMF_H264_REFRESH),
            // The pointer of an empty slice is not null, so "nothing changed" is not the same as "not known".
            changed: self.changed.map_or(ptr::null(), Area::as_raw),
            changed_count: self.changed.map_or(0, <[Area]>::len),
            moved: self.moved.as_ptr().cast(),
            moved_count: self.moved.len(),
            ..XmfH264FrameOptions::default()
        }
    }
}

/// A packet for the decoder, and what it changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct H264Packet<'encoder> {
    /// The H.264 data, with start codes. It always has one picture.
    pub data: &'encoder [u8],
    pub picture: H264Picture,
    /// Whether a new decoder can start with it.
    pub is_keyframe: bool,
    /// Average quantizer of what changed.
    pub quantizer: u32,
    /// The areas to draw, in pixels of the image, for both kinds of pictures. They do not overlap. There can be none.
    pub areas: &'encoder [Area],
}

/// Encodes the images of a screen.
///
/// Only what changed is encoded. The decoder must get all the packets, in their order. When the connection is too slow, encode fewer images: a
/// packet has all the changes since the one before.
///
/// What does not fit in the bitrate comes later. While [`is_complete`](Self::is_complete) is `false`, encode the same image again from time to
/// time, with no changed area. An image of another size needs a new encoder.
///
/// # Examples
///
/// ```no_run
/// use cadeau::xmf::decoder::Area;
/// use cadeau::xmf::h264::{H264Colors, H264Encoder, H264EncoderConfig, H264FrameOptions};
/// use std::time::Duration;
///
/// # fn encode(screen: &[u8], changed: &[Area], time: Duration) -> Result<(), Box<dyn std::error::Error>> {
/// let mut config = H264EncoderConfig::new(1920, 1080);
/// config.colors = H264Colors::Yuv444V2;
/// let mut encoder = H264Encoder::new(&config)?;
/// // For each image:
/// let options = H264FrameOptions { changed: Some(changed), ..H264FrameOptions::default() };
/// encoder.encode_bgra(screen, 1920 * 4, time, options)?;
/// while let Some(packet) = encoder.next_packet()? {
///     println!("{} bytes for {:?}", packet.data.len(), packet.areas);
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct H264Encoder {
    // INVARIANT: A valid pointer returned by `XmfH264Encoder_New`, which is owned.
    ptr: *mut XmfH264Encoder,
    width: u32,
    height: u32,
}

// SAFETY: An encoder can be used from any thread, by one at a time.
unsafe impl Send for H264Encoder {}

impl H264Encoder {
    /// Creates an encoder. Fails with [`DecodeError::BadArgument`] if a setting is not valid.
    pub fn new(config: &H264EncoderConfig) -> Result<Self, DecodeError> {
        let raw = XmfH264EncoderConfig {
            width: config.width,
            height: config.height,
            colors: config.colors.to_raw(),
            cropping: config.cropping.into(),
            bitrate: or_zero(config.bitrate)?,
            frame_rate: not_zero(config.frame_rate)?,
            min_quantizer: not_zero(config.min_quantizer)?,
            max_quantizer: not_zero(config.max_quantizer)?,
            max_frame_size: or_zero(config.max_frame_size)?,
            max_slice_size: or_zero(config.max_slice_size)?,
            cabac: config.cabac.into(),
            threads: not_zero(config.threads)?,
            late_colors: config.late_colors.into(),
            max_areas: or_zero(config.max_areas)?,
            ..XmfH264EncoderConfig::default()
        };
        // SAFETY: The structure has its size.
        let ptr = unsafe { XmfH264Encoder_New(&raw) };
        if ptr.is_null() {
            return Err(DecodeError::BadArgument);
        }
        Ok(Self {
            ptr,
            width: config.width,
            height: config.height,
        })
    }

    /// Changes the settings with these names, for the next images. This makes no keyframe. After an error, nothing changed.
    pub fn set_rate(
        &mut self,
        bitrate: Option<u32>,
        frame_rate: u32,
        max_frame_size: Option<u32>,
    ) -> Result<(), DecodeError> {
        let (bitrate, frame_rate) = (or_zero(bitrate)?, not_zero(frame_rate)?);
        // SAFETY: The encoder is valid.
        let result = unsafe { XmfH264Encoder_SetRate(self.ptr, bitrate, frame_rate, or_zero(max_frame_size)?) };
        check(result)
    }

    /// Same as [`set_rate`](Self::set_rate), for the quality.
    pub fn set_quality(&mut self, min_quantizer: u32, max_quantizer: u32) -> Result<(), DecodeError> {
        let (min, max) = (not_zero(min_quantizer)?, not_zero(max_quantizer)?);
        // SAFETY: The encoder is valid.
        check(unsafe { XmfH264Encoder_SetQuality(self.ptr, min, max) })
    }

    /// Changes when the second picture of 4:4:4 is made, for the next images of [`encode_bgra`](Self::encode_bgra). This makes no
    /// keyframe, and the client does not need to know it. [`H264EncoderConfig::late_colors`] chooses the first value. With
    /// [`H264Colors::Yuv420`], it has no effect.
    ///
    /// With [`H264SecondPicture::Never`], a stream goes on without the second picture while the connection is slow.
    /// [`is_complete`](Self::is_complete) is then only about the main picture. After another value, what changed in the meantime gets its
    /// colors. Encode the last image again for that, as for what did not fit in the bitrate.
    pub fn set_second_picture(&mut self, second_picture: H264SecondPicture) -> Result<(), DecodeError> {
        // SAFETY: The encoder is valid.
        check(unsafe { XmfH264Encoder_SetSecondPicture(self.ptr, second_picture.to_raw()) })
    }

    /// Encodes the changes of an image. Then call [`next_packet`](Self::next_packet) until it returns `None`: there can be no packet, or up to
    /// two with 4:4:4. If one was not taken before the next image, it is lost, and a keyframe follows.
    ///
    /// `bgra` is the whole image, with 4 bytes per pixel: blue, green, red, and one that is ignored. A row starts every `stride` bytes.
    /// `time` must not decrease.
    ///
    /// After [`DecodeError::BadArgument`], nothing changed. After another error, the next packet is a keyframe.
    pub fn encode_bgra(
        &mut self,
        bgra: &[u8],
        stride: usize,
        time: Duration,
        options: H264FrameOptions<'_>,
    ) -> Result<(), DecodeError> {
        check_rows(bgra.len(), u64::from(self.width) * 4, self.height, stride)?;
        let options = options.to_raw();
        // SAFETY: The encoder is valid, the rows are in the buffer, and the areas of the options are valid.
        let result = unsafe { XmfH264Encoder_EncodeBgra(self.ptr, bgra.as_ptr(), stride, nanoseconds(time), &options) };
        check(result)
    }

    /// Encodes a picture that the application made, in the same way. Its colors must be BT.709 with the full range.
    ///
    /// Its size must be the [`picture_size`](Self::picture_size). With [`H264Colors::Yuv420`], it can also be the one of the images.
    ///
    /// With 4:4:4, the application makes both pictures. Each main picture must be followed by the second one, unless it shows the right colors
    /// alone. The areas of the options are in pixels of this picture. Those of the packets are in pixels of the image, as always.
    pub fn encode_yuv(
        &mut self,
        picture: H264Picture,
        planes: &YuvPicture<'_>,
        time: Duration,
        options: H264FrameOptions<'_>,
    ) -> Result<(), DecodeError> {
        let (planes, options) = (planes.to_raw()?, options.to_raw());
        // SAFETY: The encoder is valid, the planes have all their rows, and the areas of the options are valid.
        let result =
            unsafe { XmfH264Encoder_EncodeYuv(self.ptr, picture.to_raw(), &planes, nanoseconds(time), &options) };
        check(result)
    }

    /// The width and height of the pictures for [`encode_yuv`](Self::encode_yuv): those of the images in whole blocks.
    pub fn picture_size(&self) -> (u32, u32) {
        let (mut width, mut height) = (0, 0);
        // SAFETY: The encoder is valid. This cannot fail then.
        unsafe { XmfH264Encoder_GetPictureSize(self.ptr, &mut width, &mut height) };
        (width, height)
    }

    /// Returns the next packet of the last image, or `None` if there is no other one.
    pub fn next_packet(&mut self) -> Result<Option<H264Packet<'_>>, DecodeError> {
        let mut raw = XmfH264Packet::default();
        // SAFETY: The encoder is valid, and the structure has its size.
        let count = DecodeError::check(unsafe { XmfH264Encoder_NextPacket(self.ptr, &mut raw) })?;
        if count == 0 {
            return Ok(None);
        }
        Ok(Some(H264Packet {
            // SAFETY: The packet has these bytes, and is valid until the encoder changes, which needs this borrow to end.
            data: unsafe { slice::from_raw_parts(raw.data, raw.size) },
            picture: if raw.picture == XMF_H264_MAIN_PICTURE {
                H264Picture::Main
            } else {
                H264Picture::Second
            },
            is_keyframe: raw.is_key_frame != 0,
            quantizer: raw.quantizer,
            areas: if raw.areas.is_null() {
                &[]
            } else {
                // SAFETY: There are as many, `Area` has the same fields, and they are valid as long as the packet.
                unsafe { slice::from_raw_parts(raw.areas.cast(), raw.area_count) }
            },
        }))
    }

    /// Whether the decoder has the last image with all its colors and the best quality. Otherwise, encoding the same image again makes it
    /// better.
    pub fn is_complete(&self) -> bool {
        // SAFETY: The encoder is valid.
        unsafe { XmfH264Encoder_IsComplete(self.ptr) == 1 }
    }
}

impl Drop for H264Encoder {
    fn drop(&mut self) {
        // SAFETY: The encoder is owned, and not used again.
        unsafe { XmfH264Encoder_Free(self.ptr) };
    }
}

/// Draws the areas of packets, from the pictures of any decoder.
///
/// It keeps the last picture of each kind, since a packet has only one of them. A new stream needs a new joiner.
///
/// # Examples
///
/// ```no_run
/// use cadeau::xmf::decoder::{Area, VideoCodec, VideoDecoder};
/// use cadeau::xmf::h264::{H264Colors, H264Joiner, H264MainChroma, H264Picture};
/// use std::time::Duration;
///
/// # fn draw(data: &[u8], picture: H264Picture, areas: &[Area], screen: &mut [u8]) -> Result<(), Box<dyn std::error::Error>> {
/// let mut decoder = VideoDecoder::new(VideoCodec::H264, 1)?;
/// decoder.set_low_delay(true)?;
/// let mut joiner = H264Joiner::new(H264Colors::Yuv444V2, H264MainChroma::Detect)?;
/// // For each packet, in their order:
/// decoder.decode(data, Duration::ZERO)?;
/// if let Some(frame) = decoder.next_frame()? {
///     joiner.take_picture(picture, &frame)?;
///     joiner.write_bgra(picture, screen, 1920, 1080, 1920 * 4, areas)?;
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct H264Joiner {
    // INVARIANT: A valid pointer returned by `XmfH264Joiner_New`, which is owned.
    ptr: *mut XmfH264Joiner,
}

// SAFETY: A joiner can be used from any thread, by one at a time.
unsafe impl Send for H264Joiner {}

impl H264Joiner {
    /// Creates a joiner. `main_chroma` is not used with [`H264Colors::Yuv420`].
    pub fn new(colors: H264Colors, main_chroma: H264MainChroma) -> Result<Self, DecodeError> {
        let main_chroma = match main_chroma {
            H264MainChroma::Detect => XMF_H264_MAIN_CHROMA_DETECT,
            H264MainChroma::Average => XMF_H264_MAIN_CHROMA_AVERAGE,
            H264MainChroma::First => XMF_H264_MAIN_CHROMA_FIRST,
        };
        // SAFETY: FFI call with no outstanding precondition.
        let ptr = unsafe { XmfH264Joiner_New(colors.to_raw(), main_chroma) };
        if ptr.is_null() {
            return Err(DecodeError::Unexpected);
        }
        Ok(Self { ptr })
    }

    /// Sets the largest number of threads that draw an image, with the one that calls. The pixels are the same.
    ///
    /// With 1, which is the value of a new joiner, or 0, there are no other threads. Otherwise, they start with the first large area.
    pub fn set_threads(&mut self, threads: u32) -> Result<(), DecodeError> {
        // SAFETY: The joiner is valid.
        check(unsafe { XmfH264Joiner_SetThreads(self.ptr, threads) })
    }

    /// Keeps a decoded picture, without copying it. It stays valid in the joiner whatever happens to the decoder.
    ///
    /// This fails if the frame is not H.264. The joiner then keeps the picture that it had.
    pub fn take_picture(&mut self, picture: H264Picture, frame: &VideoFrame<'_>) -> Result<(), DecodeError> {
        // SAFETY: Both are valid, and the frame is the last picture of its decoder.
        check(unsafe { XmfH264Joiner_TakePicture(self.ptr, picture.to_raw(), frame.decoder()) })
    }

    /// Copies a picture of another decoder, such as one of a graphics card.
    ///
    /// With 4:4:4, the picture must have all its blocks, without the cropping that the stream can ask for, and both kinds must have the same
    /// format. After an error, the joiner keeps the picture that it had.
    pub fn set_picture(&mut self, picture: H264Picture, planes: &YuvPicture<'_>) -> Result<(), DecodeError> {
        let planes = planes.to_raw()?;
        // SAFETY: The joiner is valid, and the planes have all their rows.
        check(unsafe { XmfH264Joiner_SetPicture(self.ptr, picture.to_raw(), &planes) })
    }

    /// Draws the areas of a packet, after its picture was given. The other pixels stay as they are, and nothing is drawn after an error.
    ///
    /// `picture` is the one of the packet: [`H264Picture::Main`] draws the last main picture alone, and [`H264Picture::Second`] the last ones
    /// of both kinds, with all the colors.
    ///
    /// `bgra` is the whole image, with 4 bytes per pixel: blue, green, red, and alpha, which becomes 255. A row starts every `stride` bytes.
    /// Parts of the areas that are outside of the image or of the picture are ignored.
    ///
    /// [`DecodeError::KeyFrameNeeded`] means that there is no such picture yet, and [`DecodeError::Damaged`] that the two pictures do not fit
    /// together, or that the areas cover the image more than 4 times.
    pub fn write_bgra(
        &mut self,
        picture: H264Picture,
        bgra: &mut [u8],
        width: u32,
        height: u32,
        stride: usize,
        areas: &[Area],
    ) -> Result<(), DecodeError> {
        check_rows(bgra.len(), u64::from(width) * 4, height, stride)?;
        let (picture, bgra, count) = (picture.to_raw(), bgra.as_mut_ptr(), areas.len());
        let areas = Area::as_raw(areas);
        // SAFETY: The joiner is valid, there is room for all the rows, and there are as many areas.
        check(unsafe { XmfH264Joiner_ToBgra(self.ptr, picture, bgra, width, height, stride, areas, count) })
    }
}

impl Drop for H264Joiner {
    fn drop(&mut self) {
        // SAFETY: The joiner is owned, and not used again.
        unsafe { XmfH264Joiner_Free(self.ptr) };
    }
}

fn check(result: c_int) -> Result<(), DecodeError> {
    DecodeError::check(result).map(|_| ())
}
