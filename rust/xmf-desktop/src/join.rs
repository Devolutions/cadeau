//! Draws decoded pictures in an image.

use core::fmt;
use std::sync::Arc;

use xmf_color::{
    avc444_to_bgra, nv12_to_bgra_rects, yuv420_to_bgra_rects, Avc444, Avc444Layout, ChromaFilter, ConvertError, Nv12,
    Plane, PlaneMut, Rect, Size, Threads, Yuv420,
};
use xmf_h264::{Frame, View};
use xmf_threads::Workers;

use crate::picture::{Picture, PictureBuffer, PictureFormat, Planes};
use crate::views::{Fit, Views};
use crate::{Colors, MAX_THREADS};

const BYTES_PER_PIXEL: usize = 4;
const MACROBLOCK: usize = 16;

/// Side of the blocks for [`MAX_COVERAGE`].
const BLOCK: usize = 16;
/// How many times the areas can cover the blocks of the image. Encoders cover each one at most once. This bounds the time of a
/// call, since the areas can come from a damaged message.
const MAX_COVERAGE: usize = 4;

/// If more than one in this number of the samples would get an impossible value, the main picture does not have averages.
const MAX_IMPOSSIBLE: u32 = 50;
/// The number of samples to know it.
const MIN_CHANGED: u32 = 64;

/// The image to draw in: rows of BGRA pixels with 4 bytes, from top to bottom.
#[derive(Debug)]
pub struct Surface<'a> {
    /// The pixels. The last row may end before the stride does.
    pub data: &'a mut [u8],
    /// Distance between the starts of two rows, in bytes.
    pub stride: usize,
    /// Width, in pixels.
    pub width: usize,
    /// Height, in pixels.
    pub height: usize,
}

impl Surface<'_> {
    fn check(&self) -> Result<(), JoinError> {
        let row = self
            .width
            .checked_mul(BYTES_PER_PIXEL)
            .filter(|&row| row <= self.stride);
        let len = row.and_then(|row| {
            let rows_before = self.height.saturating_sub(1);
            rows_before.checked_mul(self.stride)?.checked_add(row)
        });
        match len {
            Some(len) if self.height == 0 || len <= self.data.len() => Ok(()),
            _ => Err(JoinError::InvalidSurface),
        }
    }
}

/// What the main picture of 4:4:4 has as U and V of 2x2 pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MainChroma {
    /// Finds it from the pictures. This starts with [`Average`](Self::Average).
    #[default]
    Detect,
    /// Their average. The color of the first pixel is computed from it. The [`Encoder`](crate::Encoder) does this.
    Average,
    /// The color of the first pixel. Some encoders do this, and colored text would be wrong with [`Average`](Self::Average).
    First,
}

/// The last picture of a view.
#[derive(Debug, Clone, Default)]
enum Stored {
    #[default]
    None,
    /// It shares the samples with the decoder.
    Frame(Frame),
    Buffer(PictureBuffer),
}

impl Stored {
    fn picture(&self) -> Option<Picture<'_>> {
        match self {
            Self::None => None,
            Self::Frame(frame) => {
                let [y, u, v] = frame.coded_planes();
                let size = |len: u32| len as usize;
                Some(Picture {
                    width: size(y.width()),
                    height: size(y.height()),
                    planes: Planes::I420([y, u, v].map(|plane| Plane {
                        data: plane.data(),
                        stride: plane.stride(),
                    })),
                })
            }
            Self::Buffer(buffer) => Some(buffer.picture()).filter(|picture| picture.width > 0),
        }
    }
}

/// Draws the areas of packets, from the pictures of any decoder.
///
/// For each packet, in their order:
///
/// 1. Decode it. One decoder gets the packets of both views, and must return each picture at once.
/// 2. Give the picture to the joiner, with [`take_frame`](Self::take_frame), [`set_picture`](Self::set_picture) or
///    [`start_picture`](Self::start_picture). The pictures of 4:4:4 must have their coded size, without the cropping that the
///    stream can ask for: see [`PacketInfo::coded_size`](crate::PacketInfo::coded_size).
/// 3. Call [`draw`](Self::draw) with the view and the areas of the packet.
///
/// The joiner keeps the last picture of each view, since a packet can have only one of them.
///
/// # Examples
///
/// ```
/// use xmf_desktop::{Colors, Encoder, EncoderConfig, Joiner, MainChroma, Source, Surface};
/// use xmf_h264::Decoder;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let (width, height) = (100, 50);
/// let mut config = EncoderConfig::new(width, height);
/// config.colors = Colors::Yuv444V2;
/// let mut encoder = Encoder::new(config)?;
/// // Blue and red stripes, which 4:2:0 would mix.
/// let image = [[255, 0, 0, 255], [0, 0, 255, 255]].concat().repeat(width * height / 2);
/// encoder.encode(Source { data: &image, stride: width * 4, width, height }, 0, &Default::default())?;
///
/// let mut decoder = Decoder::default();
/// let mut joiner = Joiner::new(Colors::Yuv444V2, MainChroma::Detect);
/// let mut pixels = vec![0; width * height * 4];
/// while let Some(packet) = encoder.next_packet() {
///     decoder.decode(packet.data)?;
///     let frame = decoder.next_frame().ok_or("each packet has a picture")?;
///     joiner.take_frame(packet.view, &frame);
///     let surface = Surface { data: &mut pixels, stride: width * 4, width, height };
///     joiner.draw(packet.view, surface, packet.areas)?;
/// }
/// assert!(pixels.iter().zip(&image).all(|(a, b)| a.abs_diff(*b) < 40));
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Default)]
pub struct Joiner {
    colors: Colors,
    main_chroma: MainChroma,
    main: Stored,
    auxiliary: Stored,
    /// Whether the recent pictures fit together.
    fit: Fit,
    /// The visible parts of the areas.
    visible: Vec<Rect>,
    /// Without them, the calling thread does everything. Copies of the joiner share them.
    workers: Option<Arc<Workers>>,
}

impl Joiner {
    /// Creates a joiner for these colors. `main_chroma` is ignored for [`Colors::Yuv420`].
    pub fn new(colors: Colors, main_chroma: MainChroma) -> Self {
        Self {
            colors,
            main_chroma,
            ..Self::default()
        }
    }

    /// Forgets the pictures, for a new stream.
    pub fn reset(&mut self) {
        let workers = self.workers.take();
        *self = Self {
            workers,
            ..Self::new(self.colors, self.main_chroma)
        };
    }

    /// Sets the largest number of threads that draw, with the one that calls [`draw`](Self::draw). It is 1 at first, and at most 64.
    ///
    /// The others start with the first large area, and stay until the joiner is dropped. The pixels are the same.
    pub fn set_threads(&mut self, threads: u32) {
        let threads = threads.min(MAX_THREADS);
        self.workers = (threads > 1).then(|| Arc::new(Workers::new(threads as usize)));
    }

    /// Keeps a picture of our decoder, without copying its samples.
    pub fn take_frame(&mut self, view: View, frame: &Frame) {
        *self.stored(view) = Stored::Frame(frame.clone());
    }

    /// Copies a picture of another decoder.
    ///
    /// # Errors
    ///
    /// Fails if the picture is empty, or if its planes do not have all the samples. The joiner then keeps the last picture.
    pub fn set_picture(&mut self, view: View, picture: &Picture<'_>) -> Result<(), JoinError> {
        if !picture.is_complete() {
            return Err(JoinError::InvalidPicture);
        }
        let (width, height) = (picture.width, picture.height);
        let (chroma_width, chroma_height) = (width.div_ceil(2), height.div_ceil(2));
        let copy = |samples: &mut [u8], plane: &Plane<'_>, width: usize| {
            for (to, from) in samples.chunks_exact_mut(width).zip(plane.data.chunks(plane.stride)) {
                to.copy_from_slice(&from[..width]);
            }
        };
        let format = match picture.planes {
            Planes::I420(_) => PictureFormat::I420,
            Planes::Nv12(_) => PictureFormat::Nv12,
        };
        let samples = self
            .start_picture(view, format, width, height, usize::MAX)
            .ok_or(JoinError::InvalidPicture)?;
        let (luma, chroma) = samples.split_at_mut(width * height);
        match &picture.planes {
            Planes::I420([y, u, v]) => {
                let (to_u, to_v) = chroma.split_at_mut(chroma_width * chroma_height);
                copy(luma, y, width);
                copy(to_u, u, chroma_width);
                copy(to_v, v, chroma_width);
            }
            Planes::Nv12([y, uv]) => {
                copy(luma, y, width);
                copy(chroma, uv, 2 * chroma_width);
            }
        }
        Ok(())
    }

    /// Makes room for a picture of another decoder, and returns the bytes to write: the planes, without bytes between them or
    /// between their rows. In a browser, `VideoFrame.copyTo` can write there. They still have old samples.
    ///
    /// Returns `None` if the picture is empty or has more than `max_pixels`. The joiner then keeps the last picture.
    pub fn start_picture(
        &mut self,
        view: View,
        format: PictureFormat,
        width: usize,
        height: usize,
        max_pixels: usize,
    ) -> Option<&mut [u8]> {
        let pixels = width.checked_mul(height)?;
        if pixels == 0 || pixels > max_pixels {
            return None;
        }
        let stored = self.stored(view);
        if !matches!(stored, Stored::Buffer(_)) {
            *stored = Stored::Buffer(PictureBuffer::default());
        }
        match stored {
            Stored::Buffer(buffer) => buffer.start(format, width, height, max_pixels),
            _ => None,
        }
    }

    fn stored(&mut self, view: View) -> &mut Stored {
        match view {
            View::Main => &mut self.main,
            View::Auxiliary => &mut self.auxiliary,
        }
    }

    /// Draws the areas of a packet. `view` is the one of the packet: [`View::Main`] draws the main picture alone, and
    /// [`View::Auxiliary`] the last picture of both views, with all the colors.
    ///
    /// The pixels outside of the areas stay the same. The parts of an area that are outside of the surface or of the picture are
    /// ignored. The alpha of the pixels becomes 255.
    ///
    /// # Errors
    ///
    /// Fails if a picture is missing, if the pictures do not fit together, if the surface is too small for its size, or if the
    /// areas cover it many times. The surface is not changed then.
    pub fn draw(&mut self, view: View, surface: Surface<'_>, areas: &[Rect]) -> Result<(), JoinError> {
        surface.check()?;
        let main = self.main.picture().ok_or(JoinError::MissingPicture)?;
        let size = Size {
            width: main.width.min(surface.width),
            height: main.height.min(surface.height),
        };
        // Nothing is drawn before everything is checked.
        let views = match view {
            View::Main => None,
            View::Auxiliary => Some(views(self.colors, main, &self.auxiliary)?),
        };
        find_visible(&mut self.visible, areas, size)?;

        let mut target = PlaneMut {
            data: surface.data,
            stride: surface.stride,
        };
        let workers = self.workers.as_deref();
        let run = |work: &(dyn Fn() + Sync)| match workers {
            Some(workers) => workers.run(workers.threads(), work),
            None => work(),
        };
        let threads = workers.map_or(Threads::NONE, |_| Threads::new(&run));
        let Some(views) = views else {
            return draw_main(&main, &mut target, size, &self.visible, threads).map_err(|_| JoinError::InvalidPicture);
        };
        let filter = match self.main_chroma {
            MainChroma::Average => ChromaFilter::Threshold,
            MainChroma::First => ChromaFilter::Off,
            MainChroma::Detect => {
                let new = views.fit(&self.visible);
                // The older pictures count less and less.
                self.fit.changed = self.fit.changed / 2 + new.changed;
                self.fit.impossible = self.fit.impossible / 2 + new.impossible;
                if self.fit.changed >= MIN_CHANGED && self.fit.impossible > self.fit.changed / MAX_IMPOSSIBLE {
                    ChromaFilter::Off
                } else {
                    ChromaFilter::Threshold
                }
            }
        };
        draw_both(&views, filter, &mut target, size, &self.visible, threads).map_err(|_| JoinError::InvalidPicture)
    }
}

/// Both pictures, if they fit together.
fn views<'a>(colors: Colors, main: Picture<'a>, auxiliary: &'a Stored) -> Result<Views<'a>, JoinError> {
    let layout = colors.layout().ok_or(JoinError::DifferentPictures)?;
    let auxiliary = auxiliary.picture().ok_or(JoinError::MissingPicture)?;
    let rows = match layout {
        Avc444Layout::V1 => MACROBLOCK,
        Avc444Layout::V2 => 2,
    };
    let is_whole = main.width % MACROBLOCK == 0 && main.height % rows == 0;
    let is_same = (main.width, main.height) == (auxiliary.width, auxiliary.height)
        && matches!(
            (&main.planes, &auxiliary.planes),
            (Planes::I420(_), Planes::I420(_)) | (Planes::Nv12(_), Planes::Nv12(_))
        );
    if !is_whole || !is_same {
        return Err(JoinError::DifferentPictures);
    }
    Ok(Views {
        main,
        auxiliary,
        layout,
    })
}

fn draw_main(
    picture: &Picture<'_>,
    target: &mut PlaneMut<'_>,
    size: Size,
    rects: &[Rect],
    threads: Threads<'_>,
) -> Result<(), ConvertError> {
    match picture.planes {
        Planes::I420([y, u, v]) => yuv420_to_bgra_rects(Yuv420 { y, u, v }, target, size, rects, threads),
        Planes::Nv12([y, uv]) => nv12_to_bgra_rects(Nv12 { y, uv }, target, size, rects, threads),
    }
}

fn draw_both(
    views: &Views<'_>,
    filter: ChromaFilter,
    target: &mut PlaneMut<'_>,
    size: Size,
    rects: &[Rect],
    threads: Threads<'_>,
) -> Result<(), ConvertError> {
    let layout = views.layout;
    let view_size = Size {
        width: views.main.width,
        height: views.main.height,
    };
    match (views.main.planes, views.auxiliary.planes) {
        (Planes::I420(main), Planes::I420(auxiliary)) => {
            let [main, auxiliary] = [main, auxiliary].map(|[y, u, v]| Yuv420 { y, u, v });
            let views = Avc444 {
                main,
                auxiliary,
                size: view_size,
                layout,
            };
            avc444_to_bgra(&views, filter, target, size, rects, threads)
        }
        (Planes::Nv12(main), Planes::Nv12(auxiliary)) => {
            let [main, auxiliary] = [main, auxiliary].map(|[y, uv]| Nv12 { y, uv });
            let views = Avc444 {
                main,
                auxiliary,
                size: view_size,
                layout,
            };
            avc444_to_bgra(&views, filter, target, size, rects, threads)
        }
        // The formats were compared before.
        _ => Ok(()),
    }
}

/// The visible parts of the areas. Refuses those that would take much more time than a whole image.
fn find_visible(visible: &mut Vec<Rect>, areas: &[Rect], size: Size) -> Result<(), JoinError> {
    visible.clear();
    let blocks = |start: usize, len: usize| (start + len - 1) / BLOCK - start / BLOCK + 1;
    let limit = size
        .width
        .div_ceil(BLOCK)
        .saturating_mul(size.height.div_ceil(BLOCK))
        .saturating_mul(MAX_COVERAGE);
    let mut covered = 0usize;
    for &area in areas {
        let rect = cut(area, size);
        if rect.width == 0 || rect.height == 0 {
            continue;
        }
        covered = covered.saturating_add(blocks(rect.x, rect.width) * blocks(rect.y, rect.height));
        if covered > limit {
            return Err(JoinError::TooManyAreas);
        }
        visible.push(rect);
    }
    Ok(())
}

/// Cuts an area at the edges of an image of this size.
pub(crate) fn cut(rect: Rect, size: Size) -> Rect {
    let (x, y) = (rect.x.min(size.width), rect.y.min(size.height));
    Rect {
        x,
        y,
        width: rect.x.saturating_add(rect.width).min(size.width) - x,
        height: rect.y.saturating_add(rect.height).min(size.height) - y,
    }
}

/// Why a [`Joiner`] cannot draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum JoinError {
    /// The joiner did not get a picture of this view.
    MissingPicture,
    /// The picture is empty, or its planes do not have all the samples.
    InvalidPicture,
    /// The pictures of both views do not have the same size and format, they are cropped, or the colors are 4:2:0.
    DifferentPictures,
    /// The buffer or the stride of the surface is too small for its size.
    InvalidSurface,
    /// The areas cover the surface many times.
    TooManyAreas,
}

impl fmt::Display for JoinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::MissingPicture => "there is no picture of this view",
            Self::InvalidPicture => "the picture does not have all its samples",
            Self::DifferentPictures => "the pictures do not fit together",
            Self::InvalidSurface => "the buffer is too small for the size of the surface",
            Self::TooManyAreas => "the areas cover the surface many times",
        })
    }
}

impl std::error::Error for JoinError {}
