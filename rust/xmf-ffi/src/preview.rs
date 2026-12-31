//! See `XmfPreview.h`.

use core::ffi::{c_char, c_int};
use core::ptr;
use std::path::Path;

use xmf_color::{scale_bgra, ConvertError, Plane, PlaneMut, Size};

use crate::clip::ClipSettings;
use crate::decode_error::{ERROR_NO_MEMORY, ERROR_TOO_LARGE};
use crate::video_decoder::{XmfVideoDecoder, XmfVideoFrame};
use crate::video_file::VideoFile;
use crate::webm_types::{checked_size, ERROR_ARGUMENT, ERROR_INTERNAL, ERROR_NO_VIDEO};
use crate::{guard, path};

pub(crate) const BYTES_PER_PIXEL: usize = 4;

/// Threads that decode, the one of the caller included.
const THREADS: u32 = 2;

/// Time between the places where `XmfPreview_GetFirstPicture` looks for a key frame, and their number: 2 minutes.
const SEARCH_STEP_NS: u64 = 6_000_000_000;
const SEARCH_STEPS: u64 = 20;

/// Number of pictures that it looks at when there is a single key frame.
const SEARCH_PICTURES: u32 = 50;

/// Longest side of the picture in which it looks for something.
const SEARCH_SIDE: u32 = 160;

/// Largest difference between two values of the same color.
const SAME_COLOR: u8 = 8;

/// Picture for the caller.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct XmfPreviewPicture {
    pub struct_size: u32,
    pub width: u32,
    pub height: u32,
    pub step: u32,
    pub time: u64,
    pub data: *const u8,
}

#[derive(Debug, Clone, Copy)]
enum Mode {
    KeyFrame,
    Exact,
}

impl Mode {
    fn from_c(mode: u32) -> Option<Self> {
        match mode {
            0 => Some(Self::KeyFrame),
            1 => Some(Self::Exact),
            _ => None,
        }
    }
}

/// Rows of BGRA pixels, without bytes between them.
#[derive(Debug, Default)]
pub(crate) struct Pixels {
    pub(crate) data: Vec<u8>,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

impl Pixels {
    /// Changes the size. The pixels are then of any color.
    pub(crate) fn resize(&mut self, width: u32, height: u32) -> Result<(), c_int> {
        let size = to_size(width, height)?;
        let row = size.width.checked_mul(BYTES_PER_PIXEL);
        let len = row
            .and_then(|row| row.checked_mul(size.height))
            .ok_or(ERROR_NO_MEMORY)?;
        // The old pixels are not copied to the new place.
        self.data.clear();
        self.data.try_reserve_exact(len).map_err(|_| ERROR_NO_MEMORY)?;
        self.data.resize(len, 0);
        (self.width, self.height) = (width, height);
        Ok(())
    }

    fn step(&self) -> Result<u32, c_int> {
        self.width.checked_mul(4).ok_or(ERROR_TOO_LARGE)
    }

    /// Scales these pixels to all of `target`.
    fn scale_to(&self, target: &mut Self) -> Result<(), c_int> {
        let (from, to) = (to_size(self.width, self.height)?, to_size(target.width, target.height)?);
        let source = Plane {
            data: &self.data,
            stride: from.width * BYTES_PER_PIXEL,
        };
        let mut plane = PlaneMut {
            data: &mut target.data,
            stride: to.width * BYTES_PER_PIXEL,
        };
        scale_bgra(source, from, &mut plane, to).map_err(|error| match error {
            ConvertError::SizeOverflow { .. } => ERROR_TOO_LARGE,
            _ => ERROR_INTERNAL,
        })
    }

    /// Puts other pixels, which are not larger, in the middle of a black picture.
    pub(crate) fn draw(&mut self, other: &Self) -> Result<(), c_int> {
        let (size, inner) = (to_size(self.width, self.height)?, to_size(other.width, other.height)?);
        let (Some(left), Some(top)) = (
            size.width.checked_sub(inner.width),
            size.height.checked_sub(inner.height),
        ) else {
            return Err(ERROR_INTERNAL);
        };
        self.data.fill(0);
        let rows = self.data.chunks_exact_mut(size.width * BYTES_PER_PIXEL).skip(top / 2);
        for (row, source) in rows.zip(other.data.chunks_exact(inner.width * BYTES_PER_PIXEL)) {
            row[left / 2 * BYTES_PER_PIXEL..][..source.len()].copy_from_slice(source);
        }
        Ok(())
    }

    /// Tells whether 99 % of the pixels have the same color, or one that is very close.
    fn is_plain(&self) -> bool {
        // If there is such a color, the middle value of each channel is close to it.
        let middle = [0, 1, 2].map(|channel| {
            let mut counts = [0; 256];
            for pixel in self.data.chunks_exact(BYTES_PER_PIXEL) {
                counts[usize::from(pixel[channel])] += 1;
            }
            let half = self.data.len() / BYTES_PER_PIXEL / 2;
            let mut sum = 0;
            (0..=u8::MAX)
                .zip(counts)
                .find(|(_, count)| {
                    sum += count;
                    sum > half
                })
                .map_or(0, |(value, _)| value)
        });
        let others = self.data.chunks_exact(BYTES_PER_PIXEL).filter(|pixel| {
            let mut channels = pixel.iter().zip(middle);
            channels.any(|(value, middle)| value.abs_diff(middle) > SAME_COLOR)
        });
        others.count() * 100 * BYTES_PER_PIXEL <= self.data.len()
    }
}

pub(crate) fn to_size(width: u32, height: u32) -> Result<Size, c_int> {
    let size = |size: u32| usize::try_from(size).map_err(|_| ERROR_TOO_LARGE);
    Ok(Size {
        width: size(width)?,
        height: size(height)?,
    })
}

/// Reduces a size to the limits, with the same shape. It has at least one pixel.
fn fit((width, height): (u32, u32), (max_width, max_height): (u32, u32)) -> (u32, u32) {
    if width <= max_width && height <= max_height {
        return (width.max(1), height.max(1));
    }
    let [w, h, max_w, max_h] = [width, height, max_width, max_height].map(u64::from);
    let scale = |side: u64, max: u64, other: u64| (side * max + other / 2) / other;
    let (w, h) = if max_w * h <= max_h * w {
        (max_w, scale(h, max_w, w))
    } else {
        (scale(w, max_h, h), max_h)
    };
    let limit = |side: u64, max: u32| u32::try_from(side).unwrap_or(max).clamp(1, max);
    (limit(w, max_width), limit(h, max_height))
}

/// Where the decoder is.
#[derive(Debug, Clone, Copy)]
struct Position {
    /// Time of the key frame where it started.
    key_ns: u64,
    /// Number of packets that were read from there, and time of the last one.
    packets: u64,
    time_ns: u64,
    /// The picture that the decoder has.
    frame: Option<XmfVideoFrame>,
}

/// Makes pictures of a recording.
#[derive(Debug)]
pub struct XmfPreview {
    pub(crate) file: VideoFile,
    decoder: XmfVideoDecoder,
    /// `None` after an error.
    position: Option<Position>,
    /// The picture of the decoder, once it was converted.
    full: Pixels,
    is_converted: bool,
    small: Pixels,
}

impl XmfPreview {
    fn open(path: &Path) -> Result<Self, c_int> {
        let file = VideoFile::open(path)?;
        let track = file.track();
        let mut decoder = XmfVideoDecoder::from_codec(track.codec, THREADS)?;
        decoder.set_colors(track.colors.0, track.colors.1)?;
        Ok(Self {
            file,
            decoder,
            position: None,
            full: Pixels::default(),
            is_converted: false,
            small: Pixels::default(),
        })
    }

    /// Moves to the packet after those that the decoder had from this key frame, or to the key frame itself if the decoder
    /// must start again because it is elsewhere, or after `last_ns`.
    fn locate(&mut self, key_ns: u64, last_ns: u64) -> Result<(), c_int> {
        let position = self.position.take();
        let position = position.filter(|position| position.key_ns == key_ns && position.time_ns <= last_ns);
        let position = if let Some(position) = position {
            for _ in 0..position.packets {
                self.file.next_packet()?;
            }
            position
        } else {
            self.decoder.reset()?;
            self.is_converted = false;
            Position {
                key_ns,
                packets: 0,
                time_ns: key_ns,
                frame: None,
            }
        };
        self.position = Some(position);
        Ok(())
    }

    /// Decodes the next packet. Returns `false` at the end of the file, or if there is a picture and the packet is after
    /// `last_ns`.
    ///
    /// The position must be known. It is not any more after an error. After `false`, [`locate`](Self::locate) must be called before
    /// this function.
    fn step(&mut self, last_ns: u64) -> Result<bool, c_int> {
        let mut position = self.position.take().ok_or(ERROR_INTERNAL)?;
        let packet = self.file.next_packet()?;
        let packet = packet.filter(|packet| position.frame.is_none() || packet.time_ns <= last_ns);
        let is_found = packet.is_some();
        if let Some(packet) = packet {
            position.packets += 1;
            position.time_ns = packet.time_ns;
            // Without data, the picture stays the same.
            if !packet.data.is_empty() {
                // VP8 can have packets without a picture. The one before is then lost, so the next one is used.
                position.frame = None;
                self.is_converted = false;
                self.decoder.decode(packet.data, packet.time_ns)?;
                while let Some(frame) = self.decoder.next_frame(0) {
                    position.frame = Some(frame);
                }
            }
        }
        self.position = Some(position);
        Ok(is_found)
    }

    /// Decodes what is shown at a time, or what is first shown after it.
    fn show(&mut self, time_ns: u64, mode: Mode) -> Result<(), c_int> {
        let key_ns = self.file.seek(time_ns)?.ok_or(ERROR_NO_VIDEO)?;
        let last_ns = match mode {
            Mode::KeyFrame => key_ns,
            Mode::Exact => time_ns.max(key_ns),
        };
        self.locate(key_ns, last_ns)?;
        while self.step(last_ns)? {}
        Ok(())
    }

    /// Converts the picture of the decoder.
    pub(crate) fn convert(&mut self) -> Result<XmfVideoFrame, c_int> {
        let frame = self
            .position
            .and_then(|position| position.frame)
            .ok_or(ERROR_NO_VIDEO)?;
        if !self.is_converted {
            self.full.resize(frame.width, frame.height)?;
            let stride = to_size(frame.width, frame.height)?.width * BYTES_PER_PIXEL;
            self.decoder.to_bgra(&mut self.full.data, stride)?;
            self.is_converted = true;
        }
        Ok(frame)
    }

    /// Decodes a picture that is close to a time, and after the last one if there is any.
    pub(crate) fn show_next(&mut self, time_ns: u64) -> Result<(), c_int> {
        let last = self.position.and_then(|position| position.frame);
        let key_ns = self.file.seek(time_ns)?;
        let is_new = last.is_none() || key_ns > last.map(|frame| frame.time);
        self.show(time_ns, if is_new { Mode::KeyFrame } else { Mode::Exact })
    }

    /// Makes the picture for the caller, which is valid until the next change.
    fn render(&mut self, limits: (u32, u32), struct_size: u32) -> Result<XmfPreviewPicture, c_int> {
        let time = self.convert()?.time;
        let pixels = self.scaled(limits)?;
        Ok(XmfPreviewPicture {
            struct_size,
            width: pixels.width,
            height: pixels.height,
            step: pixels.step()?,
            time,
            data: pixels.data.as_ptr(),
        })
    }

    /// Returns the picture of the decoder, with a size that fits in the limits. 0 is no limit.
    pub(crate) fn scaled(&mut self, (max_width, max_height): (u32, u32)) -> Result<&Pixels, c_int> {
        let frame = self.convert()?;
        let limit = |max: u32, side: u32| if max == 0 { side } else { max.min(side) };
        let limits = (limit(max_width, frame.width), limit(max_height, frame.height));
        let shape = self.file.track().display_size;
        let shape = shape.filter(|(width, height)| *width > 0 && *height > 0);
        let (width, height) = fit(shape.unwrap_or((frame.width, frame.height)), limits);
        if (width, height) == (frame.width, frame.height) {
            return Ok(&self.full);
        }
        self.small.resize(width, height)?;
        self.full.scale_to(&mut self.small)?;
        Ok(&self.small)
    }

    /// Tells whether the picture of the decoder shows something.
    fn has_content(&mut self) -> Result<bool, c_int> {
        let frame = self.convert()?;
        // The same size for all callers, so that they all get the same picture.
        let (width, height) = fit((frame.width, frame.height), (SEARCH_SIDE, SEARCH_SIDE));
        self.small.resize(width, height)?;
        self.full.scale_to(&mut self.small)?;
        Ok(!self.small.is_plain())
    }

    /// Decodes the first picture that shows something, or the first one if there is none in the part where this looks.
    pub(crate) fn show_first(&mut self) -> Result<(), c_int> {
        let mut first = None;
        let mut error = None;
        let mut last_key = None;
        let mut keys = 0;
        for index in 0..=SEARCH_STEPS {
            let key_ns = self.file.seek(index * SEARCH_STEP_NS)?.ok_or(ERROR_NO_VIDEO)?;
            if last_key.replace(key_ns) == Some(key_ns) {
                continue;
            }
            keys += 1;
            match self.show(key_ns, Mode::KeyFrame).and_then(|()| self.has_content()) {
                Ok(true) => return Ok(()),
                Ok(false) => first = first.or(last_key),
                // The others can still be good.
                Err(code) => error = error.or(Some(code)),
            }
        }
        let Some(first) = first else {
            return Err(error.unwrap_or(ERROR_NO_VIDEO));
        };
        self.show(first, Mode::KeyFrame)?;
        if keys == 1 {
            // The packet after the picture was already read, to know that it is later.
            self.file.seek(first)?;
            self.locate(first, u64::MAX)?;
            for _ in 0..SEARCH_PICTURES {
                // After damage, there is still the first picture.
                if !matches!(self.step(u64::MAX), Ok(true)) {
                    break;
                }
                let has_picture = self.position.is_some_and(|position| position.frame.is_some());
                if has_picture && self.has_content()? {
                    return Ok(());
                }
            }
            self.show(first, Mode::KeyFrame)?;
        }
        Ok(())
    }
}

/// Runs `body` with the preview, and writes its picture. Returns 0 or an error.
///
/// # Safety
///
/// `preview` must be null or a preview that nothing else uses during the call. `picture` must be null or writable for the size
/// at its start.
unsafe fn with(
    preview: *mut XmfPreview,
    picture: *mut XmfPreviewPicture,
    body: impl FnOnce(&mut XmfPreview, u32) -> Result<XmfPreviewPicture, c_int>,
) -> c_int {
    // SAFETY: Same contract.
    let preview = unsafe { preview.as_mut() };
    // SAFETY: Same contract.
    let struct_size = unsafe { checked_size(picture) };
    let (Some(preview), Some(struct_size)) = (preview, struct_size) else {
        return ERROR_ARGUMENT;
    };
    let result = guard(None, || Some(body(preview, struct_size))).unwrap_or_else(|| {
        // The decoder stopped in the middle of something, so it must start again.
        preview.position = None;
        Err(ERROR_INTERNAL)
    });
    match result {
        Ok(made) => {
            // SAFETY: It has room for the structure.
            unsafe { picture.write(made) };
            0
        }
        Err(error) => error,
    }
}

/// Opens a file. Returns null after an error.
///
/// # Safety
///
/// `path` must be null or a null-terminated string. `error` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn XmfPreview_Open(path: *const c_char, error: *mut c_int) -> *mut XmfPreview {
    let result = guard(Err(ERROR_INTERNAL), || {
        // SAFETY: Same contract.
        let path = unsafe { path::from_c(path) }.ok_or(ERROR_ARGUMENT)?;
        let preview = XmfPreview::open(path.as_ref())?;
        Ok(Box::into_raw(Box::new(preview)))
    });
    let (preview, code) = match result {
        Ok(preview) => (preview, 0),
        Err(code) => (ptr::null_mut(), code),
    };
    if !error.is_null() {
        // SAFETY: The caller guarantees that it is writable.
        unsafe { error.write(code) };
    }
    preview
}

/// Closes the file and frees the preview.
///
/// # Safety
///
/// `preview` must be null or come from [`XmfPreview_Open`]. It cannot be used any more, nor its last picture.
#[no_mangle]
pub unsafe extern "C" fn XmfPreview_Close(preview: *mut XmfPreview) {
    if !preview.is_null() {
        guard((), || {
            // SAFETY: The caller gives back the box that `XmfPreview_Open` returned.
            drop(unsafe { Box::from_raw(preview) });
        });
    }
}

/// Returns the duration in nanoseconds, or 0 if it is unknown.
///
/// # Safety
///
/// `preview` must be null or valid, and not be in use elsewhere.
#[no_mangle]
pub unsafe extern "C" fn XmfPreview_GetDuration(preview: *const XmfPreview) -> u64 {
    // SAFETY: Same contract.
    let preview = unsafe { preview.as_ref() };
    preview.and_then(|preview| preview.file.duration_ns()).unwrap_or(0)
}

/// Makes a picture of what is shown at a time. Returns 0 or an error.
///
/// # Safety
///
/// `preview` must be null or valid, and not be in use elsewhere. `picture` must be null or writable for the size at its start.
#[no_mangle]
pub unsafe extern "C" fn XmfPreview_GetPicture(
    preview: *mut XmfPreview,
    time: u64,
    mode: u32,
    max_width: u32,
    max_height: u32,
    picture: *mut XmfPreviewPicture,
) -> c_int {
    let body = |preview: &mut XmfPreview, struct_size| {
        preview.show(time, Mode::from_c(mode).ok_or(ERROR_ARGUMENT)?)?;
        preview.render((max_width, max_height), struct_size)
    };
    // SAFETY: Same contract.
    unsafe { with(preview, picture, body) }
}

/// Makes a picture of the first one that shows something. Returns 0 or an error.
///
/// # Safety
///
/// `preview` must be null or valid, and not be in use elsewhere. `picture` must be null or writable for the size at its start.
#[no_mangle]
pub unsafe extern "C" fn XmfPreview_GetFirstPicture(
    preview: *mut XmfPreview,
    max_width: u32,
    max_height: u32,
    picture: *mut XmfPreviewPicture,
) -> c_int {
    let body = |preview: &mut XmfPreview, struct_size| {
        preview.show_first()?;
        preview.render((max_width, max_height), struct_size)
    };
    // SAFETY: Same contract.
    unsafe { with(preview, picture, body) }
}

/// Makes a short video of pictures that are spread over the recording. Returns 0 or an error.
///
/// # Safety
///
/// `preview` must be null or valid, and not be in use elsewhere. `path` must be null or a null-terminated string.
#[no_mangle]
pub unsafe extern "C" fn XmfPreview_SaveClip(
    preview: *mut XmfPreview,
    path: *const c_char,
    pictures: u32,
    picture_duration: u64,
    max_width: u32,
    max_height: u32,
) -> c_int {
    // SAFETY: Same contract.
    let preview = unsafe { preview.as_mut() };
    // SAFETY: Same contract.
    let path = guard(None, || unsafe { path::from_c(path) });
    let (Some(preview), Some(path)) = (preview, path) else {
        return ERROR_ARGUMENT;
    };
    let settings = ClipSettings {
        pictures,
        duration_ns: picture_duration,
        limits: (max_width, max_height),
    };
    let result = guard(None, || Some(preview.save_clip(&path, settings))).unwrap_or_else(|| {
        preview.position = None;
        Err(ERROR_INTERNAL)
    });
    result.map_or_else(|error| error, |()| 0)
}

#[cfg(test)]
mod tests {
    use super::fit;

    #[test]
    fn sizes_keep_their_shape() {
        for (size, max, expected) in [
            ((1920, 1200), (320, 320), (320, 200)),
            ((1920, 1200), (1000, 100), (160, 100)),
            ((100, 50), (320, 320), (100, 50)),
            ((100, 50), (100, 50), (100, 50)),
            ((3, 1000), (3, 10), (1, 10)),
            ((10_000, 1), (100, 100), (100, 1)),
            ((u32::MAX, u32::MAX), (u32::MAX, 7), (7, 7)),
            ((u32::MAX, 1), (1, u32::MAX), (1, 1)),
            ((1366, 768), (320, 180), (320, 180)),
        ] {
            assert_eq!(fit(size, max), expected, "{size:?} in {max:?}");
        }
    }
}
