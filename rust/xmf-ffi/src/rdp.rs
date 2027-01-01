//! See `XmfRdp.h`.

use core::ffi::c_int;
use core::mem::size_of;
use core::{ptr, slice};

use xmf_rdp::{
    AuxiliaryView, Client, ClientConfig, ClientError, Codec, ConfigError, DecodeError, EncodeError, Quality, Rect,
    Server, ServerConfig, ServerError, ServerMessage, Source, Surface, VideoDecoder, VideoFrame,
};

use crate::decode_error::{
    ERROR_ARGUMENT, ERROR_DAMAGED, ERROR_INTERNAL, ERROR_KEY_FRAME_NEEDED, ERROR_NO_MEMORY, ERROR_TOO_LARGE,
    ERROR_UNSUPPORTED,
};
use crate::guard;
use crate::video_decoder::bytes_from_c;
use crate::webm_types::checked_size;

const NANOSECONDS_PER_MILLISECOND: u64 = 1_000_000;
const DEFAULT_QUANTIZER: u8 = 24;
const DEFAULT_FRAME_RATE: u32 = 30;

/// Part of a surface, in pixels.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XmfRdpRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl From<Rect> for XmfRdpRect {
    fn from(rect: Rect) -> Self {
        // Surfaces are smaller than this.
        let to_u32 = |value: usize| u32::try_from(value).unwrap_or(u32::MAX);
        Self {
            x: to_u32(rect.x),
            y: to_u32(rect.y),
            width: to_u32(rect.width),
            height: to_u32(rect.height),
        }
    }
}

impl From<XmfRdpRect> for Rect {
    fn from(rect: XmfRdpRect) -> Self {
        Self {
            x: to_usize(rect.x),
            y: to_usize(rect.y),
            width: to_usize(rect.width),
            height: to_usize(rect.height),
        }
    }
}

/// Settings of a server.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfRdpServerConfig {
    pub struct_size: u32,
    pub codec: u32,
    pub width: u32,
    pub height: u32,
    pub quantizer: u32,
    pub bitrate: u32,
    pub frame_rate: u32,
    pub threads: u32,
    pub late_auxiliary_view: u32,
}

/// Message for the client.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfRdpMessage {
    pub struct_size: u32,
    pub is_key_frame: u32,
    pub data: *const u8,
    pub size: usize,
    pub bounds: XmfRdpRect,
}

fn to_usize(value: u32) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}

fn codec_from_c(codec: u32) -> Option<Codec> {
    Codec::from_id(u16::try_from(codec).ok()?)
}

fn max_pixels_from_c(max_pixels: u64) -> u64 {
    if max_pixels == 0 {
        ClientConfig::default().max_pixels
    } else {
        max_pixels
    }
}

fn decode_code(error: DecodeError) -> c_int {
    match error {
        DecodeError::EmptyPacket | DecodeError::Corrupt(_) => ERROR_DAMAGED,
        DecodeError::Unsupported(_) => ERROR_UNSUPPORTED,
        DecodeError::KeyFrameRequired => ERROR_KEY_FRAME_NEEDED,
        DecodeError::FrameTooLarge { .. } => ERROR_TOO_LARGE,
        _ => ERROR_NO_MEMORY,
    }
}

fn client_code(error: ClientError) -> c_int {
    match error {
        ClientError::InvalidSurface => ERROR_ARGUMENT,
        ClientError::Decode(error) => decode_code(error),
        // The view that came before is not there any more.
        ClientError::MissingMainView => ERROR_KEY_FRAME_NEEDED,
        _ => ERROR_DAMAGED,
    }
}

fn server_code(error: ServerError) -> c_int {
    match error {
        ServerError::InvalidSource | ServerError::Config(_) => ERROR_ARGUMENT,
        ServerError::Encode(EncodeError::OutOfMemory) => ERROR_NO_MEMORY,
        ServerError::Encode(EncodeError::TooLarge) => ERROR_TOO_LARGE,
        _ => ERROR_INTERNAL,
    }
}

/// Number of bytes of rows of 4 bytes per pixel. The last row can end before the stride does.
fn pixels_len(width: u32, height: u32, stride: u32) -> Option<usize> {
    let row = u64::from(width) * 4;
    if u64::from(stride) < row {
        return None;
    }
    let len = u64::from(height.checked_sub(1)?) * u64::from(stride) + row;
    usize::try_from(len).ok().filter(|len| isize::try_from(*len).is_ok())
}

/// Makes a surface from the arguments of a function.
///
/// # Safety
///
/// `bgra` must be null or writable for `height` rows with a row every `stride` bytes, during `'a`.
unsafe fn surface_from_c<'a>(bgra: *mut u8, width: u32, height: u32, stride: u32) -> Option<Surface<'a>> {
    let len = pixels_len(width, height, stride)?;
    if bgra.is_null() {
        return None;
    }
    Some(Surface {
        // SAFETY: The caller guarantees this, as the pointer is not null.
        data: unsafe { slice::from_raw_parts_mut(bgra, len) },
        stride: to_usize(stride),
        width: to_usize(width),
        height: to_usize(height),
    })
}

/// Runs `body` with an object. Returns what it returns, or an error.
///
/// # Safety
///
/// `object` must be null, or valid and not used elsewhere during the call.
unsafe fn with<T>(object: *mut T, body: impl FnOnce(&mut T) -> Result<c_int, c_int>) -> c_int {
    // SAFETY: Same contract.
    let Some(object) = (unsafe { object.as_mut() }) else {
        return ERROR_ARGUMENT;
    };
    guard(Err(ERROR_INTERNAL), || body(object)).unwrap_or_else(|error| error)
}

/// Creates an object, or returns null.
fn create<T>(new: impl FnOnce() -> Option<T>) -> *mut T {
    guard(ptr::null_mut(), || {
        new().map_or(ptr::null_mut(), |object| Box::into_raw(Box::new(object)))
    })
}

/// Frees an object.
///
/// # Safety
///
/// `object` must be null or come from [`create`]. It cannot be used any more.
unsafe fn free<T>(object: *mut T) {
    if !object.is_null() {
        guard((), || {
            // SAFETY: The caller gives back the box that `create` returned.
            drop(unsafe { Box::from_raw(object) });
        });
    }
}

/// Draws the messages of a server.
#[derive(Debug)]
pub struct XmfRdpClient {
    client: Client,
    /// What the last message changed.
    rects: Vec<XmfRdpRect>,
}

/// Creates a client.
#[no_mangle]
pub extern "C" fn XmfRdpClient_New(max_pixels: u64) -> *mut XmfRdpClient {
    create(|| {
        let mut config = ClientConfig::default();
        config.max_pixels = max_pixels_from_c(max_pixels);
        Some(XmfRdpClient {
            client: Client::new(config),
            rects: Vec::new(),
        })
    })
}

/// Frees a client.
///
/// # Safety
///
/// `client` must be null or come from [`XmfRdpClient_New`]. It cannot be used any more.
#[no_mangle]
pub unsafe extern "C" fn XmfRdpClient_Free(client: *mut XmfRdpClient) {
    // SAFETY: Same contract.
    unsafe { free(client) }
}

/// Decodes a message and draws it. Returns 0 or an error.
///
/// # Safety
///
/// `client` must be null or valid, and not be in use elsewhere. `data` must be null or readable for `size` bytes, and `bgra` must
/// be null or writable for `height` rows, with a row every `stride` bytes.
#[no_mangle]
pub unsafe extern "C" fn XmfRdpClient_Decode(
    client: *mut XmfRdpClient,
    codec: u32,
    data: *const u8,
    size: usize,
    bgra: *mut u8,
    width: u32,
    height: u32,
    stride: u32,
) -> c_int {
    let body = |client: &mut XmfRdpClient| {
        client.rects.clear();
        let codec = codec_from_c(codec).ok_or(ERROR_ARGUMENT)?;
        // SAFETY: Same contract.
        let data = unsafe { bytes_from_c(data, size) }.ok_or(ERROR_ARGUMENT)?;
        // SAFETY: Same contract.
        let surface = unsafe { surface_from_c(bgra, width, height, stride) }.ok_or(ERROR_ARGUMENT)?;
        let rects = client.client.decode(codec, data, surface).map_err(client_code)?;
        client.rects.extend(rects.iter().copied().map(XmfRdpRect::from));
        Ok(0)
    };
    // SAFETY: Same contract.
    unsafe { with(client, body) }
}

/// Gets what the last message changed. Returns the number of areas.
///
/// # Safety
///
/// `client` must be null or valid, and not be in use elsewhere. `rects` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfRdpClient_GetRects(client: *const XmfRdpClient, rects: *mut *const XmfRdpRect) -> usize {
    // SAFETY: Same contract.
    let changed = unsafe { client.as_ref() }.map_or(&[][..], |client| &client.rects);
    if !rects.is_null() {
        let first = if changed.is_empty() {
            ptr::null()
        } else {
            changed.as_ptr()
        };
        // SAFETY: It is not null, and the caller guarantees the rest.
        unsafe { rects.write(first) };
    }
    changed.len()
}

/// Forgets all the pictures. Returns 0 or an error.
///
/// # Safety
///
/// `client` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfRdpClient_Reset(client: *mut XmfRdpClient) -> c_int {
    let body = |client: &mut XmfRdpClient| {
        client.rects.clear();
        client.client.reset();
        Ok(0)
    };
    // SAFETY: Same contract.
    unsafe { with(client, body) }
}

/// Encodes the changes of a surface.
#[derive(Debug)]
pub struct XmfRdpServer(Server);

fn config_from_c(config: &XmfRdpServerConfig) -> Result<ServerConfig, ConfigError> {
    let codec = codec_from_c(config.codec).ok_or(ConfigError::Size)?;
    let mut result = ServerConfig::new(to_usize(config.width), to_usize(config.height), codec);
    result.quality = match (config.bitrate, config.quantizer) {
        (0, 0) => Quality::Quantizer(DEFAULT_QUANTIZER),
        (0, quantizer) => Quality::Quantizer(u8::try_from(quantizer).map_err(|_| ConfigError::Quantizer)?),
        (bitrate, _) => Quality::Bitrate(bitrate),
    };
    let frame_rate = match config.frame_rate {
        0 => DEFAULT_FRAME_RATE,
        frame_rate => frame_rate,
    };
    // The limit of the encoder is far below what a `u16` holds.
    result.frame_rate = u16::try_from(frame_rate).unwrap_or(u16::MAX).into();
    result.threads = config.threads;
    if config.late_auxiliary_view != 0 {
        result.auxiliary_view = AuxiliaryView::WhenStill;
    }
    Ok(result)
}

/// Creates a server, or returns null.
///
/// # Safety
///
/// `config` must be null or readable for the size at its start.
#[no_mangle]
pub unsafe extern "C" fn XmfRdpServer_New(config: *const XmfRdpServerConfig) -> *mut XmfRdpServer {
    // SAFETY: Same contract.
    if unsafe { checked_size(config) }.is_none() {
        return ptr::null_mut();
    }
    // SAFETY: It has the size of the structure.
    let config = unsafe { config.read() };
    create(|| Server::new(config_from_c(&config).ok()?).ok().map(XmfRdpServer))
}

/// Frees a server.
///
/// # Safety
///
/// `server` must be null or come from [`XmfRdpServer_New`]. It cannot be used any more.
#[no_mangle]
pub unsafe extern "C" fn XmfRdpServer_Free(server: *mut XmfRdpServer) {
    // SAFETY: Same contract.
    unsafe { free(server) }
}

/// A message without the lifetime of its server.
struct Sent {
    data: *const u8,
    size: usize,
    bounds: XmfRdpRect,
    is_key_frame: bool,
}

impl Sent {
    fn new(message: ServerMessage<'_>) -> Self {
        Self {
            data: message.data.as_ptr(),
            size: message.data.len(),
            bounds: message.bounds.into(),
            is_key_frame: message.is_key_frame,
        }
    }
}

/// Encodes with `body`, and writes the message. Returns 1, 0 if there is none, or an error.
///
/// # Safety
///
/// `server` must be null or valid, and not be in use elsewhere. `message` must be null or writable for the size at its start.
unsafe fn send(
    server: *mut XmfRdpServer,
    message: *mut XmfRdpMessage,
    body: impl FnOnce(&mut Server) -> Result<Option<Sent>, c_int>,
) -> c_int {
    // SAFETY: Same contract.
    let Some(struct_size) = (unsafe { checked_size(message) }) else {
        return ERROR_ARGUMENT;
    };
    let body = |server: &mut XmfRdpServer| {
        let Some(sent) = body(&mut server.0)? else {
            return Ok(0);
        };
        let sent = XmfRdpMessage {
            struct_size,
            is_key_frame: sent.is_key_frame.into(),
            data: sent.data,
            size: sent.size,
            bounds: sent.bounds,
        };
        // SAFETY: It has room for the structure.
        unsafe { message.write(sent) };
        Ok(1)
    };
    // SAFETY: Same contract.
    unsafe { with(server, body) }
}

/// Copies areas, whose pointer can be null if there are none.
///
/// # Safety
///
/// `rects` must be null or readable for `count` areas.
unsafe fn rects_from_c(rects: *const XmfRdpRect, count: usize) -> Option<Vec<Rect>> {
    if count == 0 {
        return Some(Vec::new());
    }
    let is_possible = count <= isize::MAX.unsigned_abs() / size_of::<XmfRdpRect>();
    if rects.is_null() || !is_possible {
        return None;
    }
    // SAFETY: The caller guarantees this, as the pointer is not null.
    let rects = unsafe { slice::from_raw_parts(rects, count) };
    Some(rects.iter().copied().map(Rect::from).collect())
}

fn milliseconds(time: u64) -> i64 {
    i64::try_from(time / NANOSECONDS_PER_MILLISECOND).unwrap_or(i64::MAX)
}

/// Encodes the changes. Returns 1, 0 if there is nothing to send, or an error.
///
/// # Safety
///
/// `server` must be null or valid, and not be in use elsewhere. `bgra` must be null or readable for the rows of the surface, with
/// a row every `stride` bytes, and `changed` must be null or readable for `changed_count` areas. `message` must be null or
/// writable for the size at its start.
#[no_mangle]
pub unsafe extern "C" fn XmfRdpServer_Encode(
    server: *mut XmfRdpServer,
    bgra: *const u8,
    stride: u32,
    changed: *const XmfRdpRect,
    changed_count: usize,
    time: u64,
    message: *mut XmfRdpMessage,
) -> c_int {
    // SAFETY: Same contract.
    let changed = unsafe { rects_from_c(changed, changed_count) };
    let body = |server: &mut Server| {
        let (width, height) = (server.config().width, server.config().height);
        let to_u32 = |len| u32::try_from(len).ok();
        let len = to_u32(width).zip(to_u32(height));
        let len = len.and_then(|(width, height)| pixels_len(width, height, stride));
        // SAFETY: Same contract. The length is that of the rows.
        let data = len.and_then(|len| unsafe { bytes_from_c(bgra, len) });
        let source = Source {
            data: data.ok_or(ERROR_ARGUMENT)?,
            stride: to_usize(stride),
            width,
            height,
        };
        let changed = changed.ok_or(ERROR_ARGUMENT)?;
        let sent = server.encode(source, &changed, milliseconds(time));
        sent.map(|sent| sent.map(Sent::new)).map_err(server_code)
    };
    // SAFETY: Same contract.
    unsafe { send(server, message, body) }
}

/// Sends what earlier messages left out. Returns 1, 0 if there is nothing to send, or an error.
///
/// # Safety
///
/// `server` must be null or valid, and not be in use elsewhere. `message` must be null or writable for the size at its start.
#[no_mangle]
pub unsafe extern "C" fn XmfRdpServer_Refine(
    server: *mut XmfRdpServer,
    time: u64,
    message: *mut XmfRdpMessage,
) -> c_int {
    // SAFETY: Same contract.
    unsafe {
        send(server, message, |server| {
            let sent = server.refine(milliseconds(time));
            sent.map(|sent| sent.map(Sent::new)).map_err(server_code)
        })
    }
}

/// Returns 1 if [`XmfRdpServer_Refine`] has something to send, or 0.
///
/// # Safety
///
/// `server` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfRdpServer_CanRefine(server: *const XmfRdpServer) -> c_int {
    // SAFETY: Same contract.
    unsafe { server.as_ref() }.map_or(0, |server| c_int::from(server.0.can_refine()))
}

/// Makes the next message a key frame. Returns 0 or an error.
///
/// # Safety
///
/// `server` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfRdpServer_RequestKeyFrame(server: *mut XmfRdpServer) -> c_int {
    let body = |server: &mut XmfRdpServer| {
        server.0.request_key_frame();
        Ok(0)
    };
    // SAFETY: Same contract.
    unsafe { with(server, body) }
}

/// Decodes the videos of other channels.
#[derive(Debug)]
pub struct XmfRdpVideoDecoder {
    decoder: VideoDecoder,
    frame: Option<VideoFrame>,
}

/// Creates a decoder for a video or a camera.
#[no_mangle]
pub extern "C" fn XmfRdpVideoDecoder_New(max_pixels: u64) -> *mut XmfRdpVideoDecoder {
    create(|| {
        Some(XmfRdpVideoDecoder {
            decoder: VideoDecoder::new(&[], max_pixels_from_c(max_pixels)).ok()?,
            frame: None,
        })
    })
}

/// Frees a decoder.
///
/// # Safety
///
/// `decoder` must be null or come from [`XmfRdpVideoDecoder_New`]. It cannot be used any more.
#[no_mangle]
pub unsafe extern "C" fn XmfRdpVideoDecoder_Free(decoder: *mut XmfRdpVideoDecoder) {
    // SAFETY: Same contract.
    unsafe { free(decoder) }
}

/// Decodes a sample. Returns 1, 0 if it has no picture, or an error.
///
/// # Safety
///
/// `decoder` must be null or valid, and not be in use elsewhere. `data` must be null or readable for `size` bytes. `width` and
/// `height` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfRdpVideoDecoder_Decode(
    decoder: *mut XmfRdpVideoDecoder,
    data: *const u8,
    size: usize,
    width: *mut u32,
    height: *mut u32,
) -> c_int {
    let body = |decoder: &mut XmfRdpVideoDecoder| {
        decoder.frame = None;
        // SAFETY: Same contract.
        let data = unsafe { bytes_from_c(data, size) }.filter(|data| !data.is_empty());
        decoder.frame = decoder
            .decoder
            .decode(data.ok_or(ERROR_ARGUMENT)?)
            .map_err(decode_code)?;
        let Some(frame) = &decoder.frame else {
            return Ok(0);
        };
        for (target, len) in [(width, frame.width()), (height, frame.height())] {
            if !target.is_null() {
                // SAFETY: It is not null, and the caller guarantees the rest.
                unsafe { target.write(u32::try_from(len).unwrap_or(u32::MAX)) };
            }
        }
        Ok(1)
    };
    // SAFETY: Same contract.
    unsafe { with(decoder, body) }
}

/// Converts the last picture. Returns 0 or an error.
///
/// # Safety
///
/// `decoder` must be null or valid, and not be in use elsewhere. `bgra` must be null or writable for `height` rows, with a
/// row every `stride` bytes.
#[no_mangle]
pub unsafe extern "C" fn XmfRdpVideoDecoder_ToBgra(
    decoder: *mut XmfRdpVideoDecoder,
    bgra: *mut u8,
    width: u32,
    height: u32,
    stride: u32,
) -> c_int {
    let body = |decoder: &mut XmfRdpVideoDecoder| {
        let frame = decoder.frame.as_ref().ok_or(ERROR_ARGUMENT)?;
        if (frame.width(), frame.height()) != (to_usize(width), to_usize(height)) {
            return Err(ERROR_ARGUMENT);
        }
        // SAFETY: Same contract.
        let surface = unsafe { surface_from_c(bgra, width, height, stride) }.ok_or(ERROR_ARGUMENT)?;
        frame.draw(surface).map(|()| 0).map_err(|_| ERROR_ARGUMENT)
    };
    // SAFETY: Same contract.
    unsafe { with(decoder, body) }
}

/// Copies the parameter sets of a key frame. Returns their size.
///
/// # Safety
///
/// `data` must be null or readable for `size` bytes, and `sets` must be null or writable for `capacity` bytes. They must not overlap.
#[no_mangle]
pub unsafe extern "C" fn XmfRdp_GetParameterSets(
    data: *const u8,
    size: usize,
    sets: *mut u8,
    capacity: usize,
) -> usize {
    guard(0, || {
        // SAFETY: Same contract.
        let found = unsafe { bytes_from_c(data, size) }.map_or_else(Vec::new, xmf_rdp::parameter_sets);
        if !sets.is_null() && found.len() <= capacity {
            // SAFETY: There is room for them, and they are in another allocation.
            unsafe { ptr::copy_nonoverlapping(found.as_ptr(), sets, found.len()) };
        }
        found.len()
    })
}
