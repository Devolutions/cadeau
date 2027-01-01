use xmf_color::{scale_bgra, Plane, PlaneMut};

use crate::picture::to_size;
use xmf_webm::FrameCipher;

use crate::{DecodeError, Error, FileSource, Picture, VideoDecoder, VideoFile};

const BYTES_PER_PIXEL: usize = Picture::BYTES_PER_PIXEL;

/// Threads that decode, the one of the caller included.
const THREADS: usize = 2;

/// Time between the places where [`Preview::first_picture`] looks for a key frame, and their number: 2 minutes.
const SEARCH_STEP_NS: u64 = 6_000_000_000;
const SEARCH_STEPS: u64 = 20;

/// Number of pictures that it looks at when there is a single key frame.
const SEARCH_PICTURES: u32 = 50;

/// Longest side of the picture in which it looks for something.
const SEARCH_SIDE: u32 = 160;

/// Largest difference between two values of the same color.
const SAME_COLOR: u8 = 8;

/// Which picture [`Preview::picture`] gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PreviewMode {
    /// The key frame at or before the time. This is fast.
    KeyFrame,
    /// What is shown at this time. This decodes all the pictures since the key frame.
    Exact,
}

/// Largest size of a picture. Without limits, it has its own size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct MaxSize {
    /// Largest width in pixels.
    pub width: Option<u32>,
    /// Largest height in pixels.
    pub height: Option<u32>,
}

/// Picture of a recording, in BGRA with an alpha of 255.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct PreviewPicture<'a> {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Bytes from the start of a row to the start of the next one.
    pub step: u32,
    /// Time of the picture in nanoseconds. It can be earlier than the one asked for.
    pub time_ns: u64,
    /// The rows, from top to bottom.
    pub data: &'a [u8],
}

/// Rows of BGRA pixels, without bytes between them.
#[derive(Debug, Default)]
struct Pixels {
    data: Vec<u8>,
    width: u32,
    height: u32,
}

impl Pixels {
    /// Changes the size. The pixels are then of any color.
    fn resize(&mut self, width: u32, height: u32) -> Result<(), Error> {
        let size = to_size(width, height)?;
        let row = size.width.checked_mul(BYTES_PER_PIXEL);
        let len = row
            .and_then(|row| row.checked_mul(size.height))
            .ok_or(Error::OutOfMemory)?;
        // The old pixels are not copied to the new place.
        self.data.clear();
        self.data.try_reserve_exact(len).map_err(|_| Error::OutOfMemory)?;
        self.data.resize(len, 0);
        (self.width, self.height) = (width, height);
        Ok(())
    }

    fn step(&self) -> Result<u32, Error> {
        let (width, height) = (self.width, self.height);
        let step = width.checked_mul(4).ok_or(DecodeError::TooLarge { width, height })?;
        Ok(step)
    }

    /// Scales these pixels to all of `target`.
    fn scale_to(&self, target: &mut Self) -> Result<(), Error> {
        let (from, to) = (to_size(self.width, self.height)?, to_size(target.width, target.height)?);
        let source = Plane {
            data: &self.data,
            stride: from.width * BYTES_PER_PIXEL,
        };
        let mut plane = PlaneMut {
            data: &mut target.data,
            stride: to.width * BYTES_PER_PIXEL,
        };
        scale_bgra(source, from, &mut plane, to)?;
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
    /// Time of the key frame where it started, and its position, since damaged files can have two with the same time.
    key_ns: u64,
    key_position: u64,
    /// Number of packets that were read from there, and time of the last one.
    packets: u64,
    time_ns: u64,
}

/// The picture of the decoder.
#[derive(Debug, Clone, Copy)]
struct Shown {
    width: u32,
    height: u32,
    time_ns: u64,
}

/// Makes pictures of a recording.
///
/// The last picture is kept, so that several times after the same key frame are only decoded once.
#[derive(Debug)]
pub struct Preview {
    file: VideoFile,
    decoder: VideoDecoder,
    /// `None` after an error.
    position: Option<Position>,
    /// The picture of the decoder, once it was converted.
    full: Pixels,
    is_converted: bool,
    small: Pixels,
}

impl Preview {
    /// Opens a WebM or MP4 file, from its path or a [`FileSource`].
    ///
    /// # Errors
    ///
    /// Fails in the same cases as [`VideoFile::open`], and when the codec [is not supported](crate::VideoCodec::is_supported).
    pub fn open(source: impl Into<FileSource>) -> Result<Self, Error> {
        Self::from_file(VideoFile::open(source)?)
    }

    /// Opens a file whose video is encrypted, with its key. The pictures are not encrypted.
    ///
    /// # Errors
    ///
    /// Fails in the same cases as [`VideoFile::open_with_cipher`]. A wrong key gives an error with the first picture.
    pub fn open_with_cipher(
        source: impl Into<FileSource>,
        cipher: impl FrameCipher + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        Self::from_file(VideoFile::open_with_cipher(source, cipher)?)
    }

    fn from_file(file: VideoFile) -> Result<Self, Error> {
        let track = file.track();
        if !track.codec.is_supported() {
            return Err(Error::UnsupportedCodec);
        }
        let mut decoder = VideoDecoder::new(track.codec, THREADS);
        decoder.set_colors(track.colors);
        Ok(Self {
            file,
            decoder,
            position: None,
            full: Pixels::default(),
            is_converted: false,
            small: Pixels::default(),
        })
    }

    /// Returns the duration, or `None` if the file does not tell it.
    #[must_use]
    pub fn duration_ns(&self) -> Option<u64> {
        self.file.duration_ns()
    }

    /// Makes a picture of what is shown at a time.
    ///
    /// After the end, this is the last picture. Before the first one, this is the first one.
    ///
    /// # Errors
    ///
    /// Fails when the file is damaged there, or cannot be read. Other times can still work.
    pub fn picture(&mut self, time_ns: u64, mode: PreviewMode, max: MaxSize) -> Result<PreviewPicture<'_>, Error> {
        self.show(time_ns, mode)?;
        self.render(max)
    }

    /// Makes a picture of the first one that shows something, and not only one color.
    ///
    /// This looks at the first 2 minutes. If there is none, this is the first picture.
    ///
    /// # Errors
    ///
    /// Fails when no picture can be decoded.
    pub fn first_picture(&mut self, max: MaxSize) -> Result<PreviewPicture<'_>, Error> {
        self.show_first()?;
        self.render(max)
    }

    /// Makes a picture that is close to a time, and after the last one if there is any.
    ///
    /// This is the key frame at or before the time, or what is shown then if that key frame is not after the last picture. It
    /// is faster than [`PreviewMode::Exact`] for many pictures of a recording.
    ///
    /// # Errors
    ///
    /// Fails when the file is damaged there, or cannot be read. Other times can still work.
    pub fn next_picture(&mut self, time_ns: u64, max: MaxSize) -> Result<PreviewPicture<'_>, Error> {
        self.show_next(time_ns)?;
        self.render(max)
    }

    /// Makes the last picture again, with another size.
    ///
    /// # Errors
    ///
    /// Fails with [`Error::NoVideo`] if there is none, which is also the case after an error.
    pub fn last_picture(&mut self, max: MaxSize) -> Result<PreviewPicture<'_>, Error> {
        self.render(max)
    }

    /// Returns the file.
    #[must_use]
    pub fn file(&self) -> &VideoFile {
        &self.file
    }

    /// Returns the duration, or else the time of the last key frame, which is close to the end.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be read, or when it has no key frame.
    pub fn end_ns(&mut self) -> Result<u64, Error> {
        match self.file.duration_ns() {
            Some(end_ns) => Ok(end_ns),
            None => self.file.seek(u64::MAX)?.ok_or(Error::NoVideo),
        }
    }

    /// Forgets the last picture, so that the next one is decoded from a key frame.
    ///
    /// This is only needed after a panic, which can leave the decoder in the middle of something.
    pub fn reset(&mut self) {
        self.position = None;
    }

    /// Moves to the packet after those that the decoder had from this key frame, or to the key frame itself if the decoder
    /// must start again because it is elsewhere, or after `last_ns`. The file must be at this key frame.
    fn locate(&mut self, key_ns: u64, last_ns: u64) -> Result<(), Error> {
        let key_position = self.file.key_frame_position();
        let is_same = |position: &Position| (position.key_ns, position.key_position) == (key_ns, key_position);
        let position = self.position.take();
        let position = position.filter(|position| is_same(position) && position.time_ns <= last_ns);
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
                key_position,
                packets: 0,
                time_ns: key_ns,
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
    fn step(&mut self, last_ns: u64) -> Result<bool, Error> {
        let mut position = self.position.take().expect("`locate` was called before");
        let packet = self.file.next_packet()?;
        let packet = packet.filter(|packet| self.decoder.picture().is_none() || packet.time_ns <= last_ns);
        let is_found = packet.is_some();
        if let Some(packet) = packet {
            position.packets += 1;
            position.time_ns = packet.time_ns;
            // Without data, the picture stays the same.
            if !packet.data.is_empty() {
                // VP8 can have packets without a picture. The one before is then lost, so the next one is used.
                self.is_converted = false;
                self.decoder.decode(packet.data, packet.time_ns)?;
                // The last one stays in the decoder.
                while self.decoder.next_picture().is_some() {}
            }
        }
        self.position = Some(position);
        Ok(is_found)
    }

    /// Decodes what is shown at a time, or what is first shown after it.
    fn show(&mut self, time_ns: u64, mode: PreviewMode) -> Result<(), Error> {
        let key_ns = self.file.seek(time_ns)?.ok_or(Error::NoVideo)?;
        let last_ns = match mode {
            PreviewMode::KeyFrame => key_ns,
            PreviewMode::Exact => time_ns.max(key_ns),
        };
        self.locate(key_ns, last_ns)?;
        while self.step(last_ns)? {}
        Ok(())
    }

    /// Converts the picture of the decoder.
    fn convert(&mut self) -> Result<Shown, Error> {
        // After an error, the decoder can still have a picture that is not the one of the position.
        let picture = self.position.and_then(|_| self.decoder.picture());
        let picture = picture.ok_or(Error::NoVideo)?;
        if !self.is_converted {
            self.full.resize(picture.width, picture.height)?;
            let stride = to_size(picture.width, picture.height)?.width * BYTES_PER_PIXEL;
            picture.to_bgra(&mut self.full.data, stride)?;
            self.is_converted = true;
        }
        Ok(Shown {
            width: picture.width,
            height: picture.height,
            time_ns: picture.time_ns,
        })
    }

    fn show_next(&mut self, time_ns: u64) -> Result<(), Error> {
        let last = self.position.and_then(|_| self.decoder.picture());
        let last_ns = last.map(|picture| picture.time_ns);
        let key_ns = self.file.seek(time_ns)?;
        let is_new = last_ns.is_none() || key_ns > last_ns;
        self.show(
            time_ns,
            if is_new {
                PreviewMode::KeyFrame
            } else {
                PreviewMode::Exact
            },
        )
    }

    /// Makes the picture for the caller.
    fn render(&mut self, max: MaxSize) -> Result<PreviewPicture<'_>, Error> {
        let shown = self.convert()?;
        let limit = |max: Option<u32>, side: u32| max.map_or(side, |max| max.clamp(1, side.max(1)));
        let limits = (limit(max.width, shown.width), limit(max.height, shown.height));
        let shape = self.file.track().display_size;
        let shape = shape.filter(|(width, height)| *width > 0 && *height > 0);
        let (width, height) = fit(shape.unwrap_or((shown.width, shown.height)), limits);
        let pixels = if (width, height) == (shown.width, shown.height) {
            &self.full
        } else {
            self.small.resize(width, height)?;
            self.full.scale_to(&mut self.small)?;
            &self.small
        };
        Ok(PreviewPicture {
            width,
            height,
            step: pixels.step()?,
            time_ns: shown.time_ns,
            data: &pixels.data,
        })
    }

    /// Tells whether the picture of the decoder shows something.
    fn has_content(&mut self) -> Result<bool, Error> {
        let shown = self.convert()?;
        // The same size for all callers, so that they all get the same picture.
        let (width, height) = fit((shown.width, shown.height), (SEARCH_SIDE, SEARCH_SIDE));
        self.small.resize(width, height)?;
        self.full.scale_to(&mut self.small)?;
        Ok(!self.small.is_plain())
    }

    /// Decodes the first picture that shows something, or the first one if there is none in the part where this looks.
    fn show_first(&mut self) -> Result<(), Error> {
        let mut first = None;
        let mut error = None;
        let mut last_key = None;
        let mut keys = 0;
        for index in 0..=SEARCH_STEPS {
            let key_ns = self.file.seek(index * SEARCH_STEP_NS)?.ok_or(Error::NoVideo)?;
            if last_key.replace(key_ns) == Some(key_ns) {
                continue;
            }
            keys += 1;
            match self
                .show(key_ns, PreviewMode::KeyFrame)
                .and_then(|()| self.has_content())
            {
                Ok(true) => return Ok(()),
                Ok(false) => first = first.or(last_key),
                // The others can still be good.
                Err(other) => error = error.or(Some(other)),
            }
        }
        let Some(first) = first else {
            return Err(error.unwrap_or(Error::NoVideo));
        };
        self.show(first, PreviewMode::KeyFrame)?;
        if keys == 1 {
            // The packet after the picture was already read, to know that it is later.
            self.file.seek(first)?;
            self.locate(first, u64::MAX)?;
            for _ in 0..SEARCH_PICTURES {
                // After damage, there is still the first picture.
                if !matches!(self.step(u64::MAX), Ok(true)) {
                    break;
                }
                let has_picture = self.decoder.picture().is_some();
                if has_picture && self.has_content()? {
                    return Ok(());
                }
            }
            self.show(first, PreviewMode::KeyFrame)?;
        }
        Ok(())
    }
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
