//! H.264 for the Remote Desktop Protocol: the bitmap data of the graphics channel (MS-RDPEGFX), and the videos of the channels for videos
//! and cameras. The network and the other parts of these protocols are up to the caller.

use std::time::Duration;
use std::{ptr, slice};

use xmf_sys::{
    XmfRdpClient, XmfRdpClient_Decode, XmfRdpClient_Free, XmfRdpClient_GetRects, XmfRdpClient_New, XmfRdpClient_Reset,
    XmfRdpMessage, XmfRdpRect, XmfRdpServer, XmfRdpServerConfig, XmfRdpServer_CanRefine, XmfRdpServer_Encode,
    XmfRdpServer_Free, XmfRdpServer_New, XmfRdpServer_Refine, XmfRdpServer_RequestKeyFrame, XmfRdpVideoDecoder,
    XmfRdpVideoDecoder_Decode, XmfRdpVideoDecoder_Free, XmfRdpVideoDecoder_New, XmfRdpVideoDecoder_ToBgra,
    XmfRdp_GetParameterSets, XMF_RDP_CODEC_AVC420, XMF_RDP_CODEC_AVC444, XMF_RDP_CODEC_AVC444V2,
};

use crate::xmf::decoder::DecodeError;
use crate::xmf::webm::nanoseconds;

/// Codecs of the graphics channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RdpCodec {
    /// 4:2:0. The edges of colored text are blurred.
    Avc420,
    /// 4:4:4.
    Avc444,
    /// 4:4:4, with smaller messages than [`Avc444`](Self::Avc444).
    Avc444V2,
}

impl RdpCodec {
    /// Returns the codec with this `codecId` in an `RDPGFX_WIRE_TO_SURFACE_PDU_1`, or `None` if it is not H.264.
    pub fn from_id(id: u16) -> Option<Self> {
        let codecs = [Self::Avc420, Self::Avc444, Self::Avc444V2];
        codecs.into_iter().find(|codec| codec.code() == u32::from(id))
    }

    /// The `codecId` of an `RDPGFX_WIRE_TO_SURFACE_PDU_1`.
    pub fn id(self) -> u16 {
        #[allow(clippy::cast_possible_truncation)] // They have 16 bits in the protocol.
        let id = self.code() as u16;
        id
    }

    fn code(self) -> u32 {
        match self {
            Self::Avc420 => XMF_RDP_CODEC_AVC420,
            Self::Avc444 => XMF_RDP_CODEC_AVC444,
            Self::Avc444V2 => XMF_RDP_CODEC_AVC444V2,
        }
    }
}

/// Part of a surface, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct RdpRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl From<XmfRdpRect> for RdpRect {
    fn from(rect: XmfRdpRect) -> Self {
        let XmfRdpRect { x, y, width, height } = rect;
        Self { x, y, width, height }
    }
}

/// Checks that a buffer has rows of 4 bytes per pixel. The last row can end before the stride does.
fn check_pixels(len: usize, width: u32, height: u32, stride: u32) -> Result<(), DecodeError> {
    let row = u64::from(width) * 4;
    let rows = u64::from(height).checked_sub(1).ok_or(DecodeError::BadArgument)?;
    let needed = rows * u64::from(stride) + row;
    if u64::from(stride) >= row && usize::try_from(needed).is_ok_and(|needed| needed <= len) {
        Ok(())
    } else {
        Err(DecodeError::BadArgument)
    }
}

/// Draws the messages of a server in a surface. Each surface needs its own client.
///
/// # Examples
///
/// ```no_run
/// use cadeau::xmf::rdp::{RdpClient, RdpCodec};
///
/// # fn draw(codec_id: u16, bitmap_data: &[u8], surface: &mut [u8]) -> Result<(), Box<dyn std::error::Error>> {
/// let mut client = RdpClient::new(None)?;
/// // For each `RDPGFX_WIRE_TO_SURFACE_PDU_1`:
/// if let Some(codec) = RdpCodec::from_id(codec_id) {
///     client.decode(codec, bitmap_data, surface, 1920, 1080, 1920 * 4)?;
///     for rect in client.rects() {
///         println!("{rect:?} changed");
///     }
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct RdpClient {
    // INVARIANT: A valid pointer returned by `XmfRdpClient_New`, which is owned.
    ptr: *mut XmfRdpClient,
}

// SAFETY: A client can be used from any thread, by one at a time.
unsafe impl Send for RdpClient {}

impl RdpClient {
    /// Creates a client.
    ///
    /// `max_pixels` is the largest number of pixels of a picture, rounded up to blocks of 16x16. Larger ones are refused, so that a
    /// server cannot take all the memory. `None` gives the limit of H.264, 8192x4352.
    pub fn new(max_pixels: Option<u64>) -> Result<Self, DecodeError> {
        // SAFETY: FFI call with no outstanding precondition.
        let ptr = unsafe { XmfRdpClient_New(max_pixels.map_or(0, |pixels| pixels.max(1))) };
        if ptr.is_null() {
            return Err(DecodeError::NoMemory);
        }
        Ok(Self { ptr })
    }

    /// Decodes the field `bitmapData` of a message, and draws the parts that it changes. The other pixels stay as they are.
    ///
    /// `bgra` is the whole surface, with 4 bytes per pixel: blue, green, red, and alpha, which becomes 255. A row starts every `stride`
    /// bytes. What is outside of the surface is not drawn.
    ///
    /// After an error, nothing is drawn. After all of them except [`DecodeError::BadArgument`], the next messages fail too, until one
    /// with a keyframe.
    pub fn decode(
        &mut self,
        codec: RdpCodec,
        data: &[u8],
        bgra: &mut [u8],
        width: u32,
        height: u32,
        stride: u32,
    ) -> Result<(), DecodeError> {
        check_pixels(bgra.len(), width, height, stride)?;
        // SAFETY: The client is valid, the data has this size, and the rows are in the buffer.
        let result = unsafe {
            XmfRdpClient_Decode(
                self.ptr,
                codec.code(),
                data.as_ptr(),
                data.len(),
                bgra.as_mut_ptr(),
                width,
                height,
                stride,
            )
        };
        DecodeError::check(result).map(|_| ())
    }

    /// The parts that the last message changed. They can overlap. There are none after an error.
    pub fn rects(&self) -> impl ExactSizeIterator<Item = RdpRect> + '_ {
        let mut rects = ptr::null();
        // SAFETY: The client is valid.
        let count = unsafe { XmfRdpClient_GetRects(self.ptr, &mut rects) };
        let rects = if rects.is_null() {
            &[]
        } else {
            // SAFETY: There are as many, and they are valid until the next call that needs the client mutably.
            unsafe { slice::from_raw_parts(rects, count) }
        };
        rects.iter().copied().map(RdpRect::from)
    }

    /// Forgets all the pictures. The next message must have a keyframe. This is for a new connection.
    pub fn reset(&mut self) -> Result<(), DecodeError> {
        // SAFETY: The client is valid.
        DecodeError::check(unsafe { XmfRdpClient_Reset(self.ptr) })?;
        Ok(())
    }
}

impl Drop for RdpClient {
    fn drop(&mut self) {
        // SAFETY: The client is valid, and nothing uses it after this.
        unsafe { XmfRdpClient_Free(self.ptr) }
    }
}

/// How a server chooses the quality.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RdpQuality {
    /// Quality of all the pictures, from 1 (best) to 51.
    Quantizer(u32),
    /// Bits per second. Pictures are left out when they need too many.
    Bitrate(u32),
}

/// Settings of an [`RdpServer`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RdpServerConfig {
    /// The client must accept it.
    pub codec: RdpCodec,
    /// Width of the surface in pixels.
    pub width: u32,
    /// Height of the surface in pixels.
    pub height: u32,
    /// `Quantizer(24)` by default.
    pub quality: RdpQuality,
    /// Expected number of pictures per second, for the bitrate. 30 by default.
    pub frame_rate: u32,
    /// Largest number of threads that encode a picture, the one of the caller included. 1 by default.
    pub threads: u32,
    /// With 4:4:4, a message can have a second view for the details of the colors. If this is set, large changes are sent without
    /// it, and [`RdpServer::refine`] sends it later. Colored text is blurred until then, but what moves needs less time and fewer bits.
    pub late_auxiliary_view: bool,
}

impl RdpServerConfig {
    /// Default settings for a surface of this size.
    pub fn new(codec: RdpCodec, width: u32, height: u32) -> Self {
        Self {
            codec,
            width,
            height,
            quality: RdpQuality::Quantizer(24),
            frame_rate: 30,
            threads: 1,
            late_auxiliary_view: false,
        }
    }
}

/// Message for the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct RdpMessage<'server> {
    /// The field `bitmapData` of an `RDPGFX_WIRE_TO_SURFACE_PDU_1`.
    pub data: &'server [u8],
    /// The part of the surface that has all the changes, for its field `destRect`.
    pub bounds: RdpRect,
    /// Whether a client can decode it without the messages before. It then has the whole surface.
    pub is_keyframe: bool,
}

/// Encodes the changes of a surface. Each surface needs its own server.
///
/// The client must get all the messages, in their order. When it is too slow, call [`encode`](Self::encode) less often: a message has all
/// the changes since the one before.
///
/// # Examples
///
/// ```no_run
/// use cadeau::xmf::rdp::{RdpCodec, RdpRect, RdpServer, RdpServerConfig};
/// use std::time::Duration;
///
/// # fn encode(surface: &[u8], changed: &[RdpRect], time: Duration) -> Result<(), Box<dyn std::error::Error>> {
/// let mut server = RdpServer::new(&RdpServerConfig::new(RdpCodec::Avc444V2, 1920, 1080))?;
/// // When the surface changed:
/// if let Some(message) = server.encode(surface, 1920 * 4, changed, time)? {
///     println!("{} bytes for {:?}", message.data.len(), message.bounds);
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct RdpServer {
    // INVARIANT: A valid pointer returned by `XmfRdpServer_New`, which is owned.
    ptr: *mut XmfRdpServer,
    width: u32,
    height: u32,
    /// The areas of the last call, to use their memory again.
    changed: Vec<XmfRdpRect>,
}

// SAFETY: A server can be used from any thread, by one at a time.
unsafe impl Send for RdpServer {}

impl RdpServer {
    /// Creates a server. Fails with [`DecodeError::BadArgument`] if a setting is not valid, or without enough memory.
    pub fn new(config: &RdpServerConfig) -> Result<Self, DecodeError> {
        let (quantizer, bitrate) = match config.quality {
            RdpQuality::Quantizer(quantizer) => (quantizer, 0),
            RdpQuality::Bitrate(bitrate) => (0, bitrate),
        };
        // For the library, 0 is the usual value.
        if quantizer == 0 && bitrate == 0 {
            return Err(DecodeError::BadArgument);
        }
        let raw = XmfRdpServerConfig {
            codec: config.codec.code(),
            width: config.width,
            height: config.height,
            quantizer,
            bitrate,
            frame_rate: config.frame_rate,
            threads: config.threads,
            late_auxiliary_view: config.late_auxiliary_view.into(),
            ..XmfRdpServerConfig::default()
        };
        // SAFETY: The structure has its size.
        let ptr = unsafe { XmfRdpServer_New(&raw) };
        if ptr.is_null() {
            return Err(DecodeError::BadArgument);
        }
        Ok(Self {
            ptr,
            width: config.width,
            height: config.height,
            changed: Vec::new(),
        })
    }

    /// Encodes the changes of the surface.
    ///
    /// `bgra` is the whole surface, with 4 bytes per pixel: blue, green, red, and one that is ignored. A row starts every `stride` bytes.
    /// `changed` has the parts that can be different from the last call. They can overlap, or be larger than the changes, since they
    /// are compared with the last picture. The first call ignores them, and encodes the whole surface. `time` must increase.
    ///
    /// Returns `None` if there is nothing to send: nothing changed, or the picture was left out for the bitrate. Its changes are then in
    /// the next message.
    pub fn encode(
        &mut self,
        bgra: &[u8],
        stride: u32,
        changed: &[RdpRect],
        time: Duration,
    ) -> Result<Option<RdpMessage<'_>>, DecodeError> {
        check_pixels(bgra.len(), self.width, self.height, stride)?;
        self.changed.clear();
        self.changed.extend(changed.iter().map(|&rect| {
            let RdpRect { x, y, width, height } = rect;
            XmfRdpRect { x, y, width, height }
        }));
        let mut message = XmfRdpMessage::default();
        // SAFETY: The server is valid, the rows are in the buffer, and there are as many areas. The message has its size.
        let result = unsafe {
            XmfRdpServer_Encode(
                self.ptr,
                bgra.as_ptr(),
                stride,
                self.changed.as_ptr(),
                self.changed.len(),
                nanoseconds(time),
                &mut message,
            )
        };
        // SAFETY: This is the result of the last call.
        unsafe { self.message(result, &message) }
    }

    /// Encodes what the messages before left out. Call it when the surface did not change for a short time, and from time to time if
    /// it never stops. Returns `None` if there is nothing to send.
    pub fn refine(&mut self, time: Duration) -> Result<Option<RdpMessage<'_>>, DecodeError> {
        let mut message = XmfRdpMessage::default();
        // SAFETY: The server is valid, and the message has its size.
        let result = unsafe { XmfRdpServer_Refine(self.ptr, nanoseconds(time), &mut message) };
        // SAFETY: This is the result of the last call.
        unsafe { self.message(result, &message) }
    }

    /// # Safety
    ///
    /// `result` and `message` must come from the last call with this server.
    #[allow(clippy::unused_self)] // The message borrows it.
    unsafe fn message(&mut self, result: i32, message: &XmfRdpMessage) -> Result<Option<RdpMessage<'_>>, DecodeError> {
        if DecodeError::check(result)? == 0 {
            return Ok(None);
        }
        Ok(Some(RdpMessage {
            // SAFETY: The data has this size, and is valid until the next call with this server, which is borrowed until then.
            data: unsafe { slice::from_raw_parts(message.data, message.size) },
            bounds: message.bounds.into(),
            is_keyframe: message.is_key_frame != 0,
        }))
    }

    /// Whether [`refine`](Self::refine) has something to send.
    pub fn can_refine(&self) -> bool {
        // SAFETY: The server is valid.
        unsafe { XmfRdpServer_CanRefine(self.ptr) != 0 }
    }

    /// Makes the next message a keyframe with the whole surface, for a client that is new or that lost messages.
    pub fn request_keyframe(&mut self) -> Result<(), DecodeError> {
        // SAFETY: The server is valid.
        DecodeError::check(unsafe { XmfRdpServer_RequestKeyFrame(self.ptr) })?;
        Ok(())
    }
}

impl Drop for RdpServer {
    fn drop(&mut self) {
        // SAFETY: The server is valid, and nothing uses it after this.
        unsafe { XmfRdpServer_Free(self.ptr) }
    }
}

/// Decodes the H.264 samples of MS-RDPEVOR (videos) and MS-RDPECAM (cameras). Each sample gives its picture at once.
#[derive(Debug)]
pub struct RdpVideoDecoder {
    // INVARIANT: A valid pointer returned by `XmfRdpVideoDecoder_New`, which is owned.
    ptr: *mut XmfRdpVideoDecoder,
}

// SAFETY: A decoder can be used from any thread, by one at a time.
unsafe impl Send for RdpVideoDecoder {}

impl RdpVideoDecoder {
    /// Creates a decoder. `max_pixels` is the same as for [`RdpClient::new`]. The videos of MS-RDPEVOR have at most 1920x1088.
    pub fn new(max_pixels: Option<u64>) -> Result<Self, DecodeError> {
        // SAFETY: FFI call with no outstanding precondition.
        let ptr = unsafe { XmfRdpVideoDecoder_New(max_pixels.map_or(0, |pixels| pixels.max(1))) };
        if ptr.is_null() {
            return Err(DecodeError::NoMemory);
        }
        Ok(Self { ptr })
    }

    /// Decodes a sample with start codes. For MS-RDPEVOR, first give it the field `pExtraData`, which has no picture.
    ///
    /// Returns `None` if the sample has no picture. After [`DecodeError::KeyFrameNeeded`] and [`DecodeError::Damaged`], ask the server for
    /// a keyframe.
    pub fn decode(&mut self, data: &[u8]) -> Result<Option<RdpVideoFrame<'_>>, DecodeError> {
        let (mut width, mut height) = (0, 0);
        // SAFETY: The decoder is valid, and the data has this size.
        let result = unsafe { XmfRdpVideoDecoder_Decode(self.ptr, data.as_ptr(), data.len(), &mut width, &mut height) };
        let has_picture = DecodeError::check(result)? > 0;
        Ok(has_picture.then_some(RdpVideoFrame {
            decoder: self,
            width,
            height,
        }))
    }
}

impl Drop for RdpVideoDecoder {
    fn drop(&mut self) {
        // SAFETY: The decoder is valid, and nothing uses it after this.
        unsafe { XmfRdpVideoDecoder_Free(self.ptr) }
    }
}

/// Picture of a video.
#[derive(Debug)]
pub struct RdpVideoFrame<'decoder> {
    decoder: &'decoder mut RdpVideoDecoder,
    width: u32,
    height: u32,
}

impl RdpVideoFrame<'_> {
    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// Converts the picture to 4 bytes per pixel: blue, green, red, and 255. A row starts every `stride` bytes.
    ///
    /// If the stream does not tell its colors, they are those of BT.601, as MS-RDPEVOR requires.
    pub fn write_bgra(&mut self, bgra: &mut [u8], stride: u32) -> Result<(), DecodeError> {
        check_pixels(bgra.len(), self.width, self.height, stride)?;
        // SAFETY: The decoder is valid, and the rows are in the buffer.
        let result =
            unsafe { XmfRdpVideoDecoder_ToBgra(self.decoder.ptr, bgra.as_mut_ptr(), self.width, self.height, stride) };
        DecodeError::check(result).map(|_| ())
    }
}

/// Copies the parameter sets of an H.264 keyframe with start codes, which a server gives in the field `pExtraData` of MS-RDPEVOR.
///
/// The result is empty if there are none.
pub fn parameter_sets(keyframe: &[u8]) -> Vec<u8> {
    // SAFETY: The data has this size, and nothing is written without a buffer.
    let size = unsafe { XmfRdp_GetParameterSets(keyframe.as_ptr(), keyframe.len(), ptr::null_mut(), 0) };
    let mut sets = vec![0; size];
    // SAFETY: Both buffers have these sizes.
    let written = unsafe { XmfRdp_GetParameterSets(keyframe.as_ptr(), keyframe.len(), sets.as_mut_ptr(), sets.len()) };
    sets.truncate(written);
    sets
}
