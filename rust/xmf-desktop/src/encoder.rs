//! Encodes the changes of a screen.

use core::{fmt, mem};

use xmf_color::{Rect, Size, Threads};
use xmf_h264::{
    Area, ColorDescription, ConfigError, DesktopConfig, DesktopEncoder, EntropyCoding, FrameOptions, MovedArea, View,
};
use xmf_threads::Workers;

use crate::blocks::{Blocks, BLOCK};
use crate::join::cut;
use crate::picture::Picture;
use crate::split::Split;
use crate::units::first_picture;
use crate::{Colors, MAX_THREADS};

const BYTES_PER_PIXEL: usize = 4;
/// Largest width and height. It is above what H.264 accepts.
const MAX_SIZE: usize = 1 << 15;
/// The left and right halves of the auxiliary picture of [`Colors::Yuv444V2`] must have whole blocks.
const V2_WIDTH: usize = 2 * BLOCK;
/// Up to this part of the blocks can have their colors at once with [`AuxiliaryPicture::WhenStill`].
const SMALL_PART: usize = 32;
/// Otherwise, blocks that did not change for this time get them, in milliseconds.
const STILL_TIME: i64 = 100;
/// If the bitrate limits the main picture, blocks get their colors after this time, in milliseconds.
const LATEST_TIME: i64 = 2000;

/// The image to encode: rows of BGRA pixels with 4 bytes, from top to bottom. The alpha is ignored.
#[derive(Debug, Clone, Copy)]
pub struct Source<'a> {
    /// The pixels. The last row may end before the stride does.
    pub data: &'a [u8],
    /// Distance between the starts of two rows, in bytes.
    pub stride: usize,
    /// Width, in pixels.
    pub width: usize,
    /// Height, in pixels.
    pub height: usize,
}

/// When the encoder makes the auxiliary picture of 4:4:4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum AuxiliaryPicture {
    /// With each main picture that needs it. If the bitrate limits the quality, the main picture comes first: large changes have
    /// their colors when it has the best quality, or after two seconds.
    #[default]
    Together,
    /// After large changes, only for what did not change for a tenth of a second. Colored text that moves is blurred until
    /// then, as with 4:2:0, but it needs fewer bits and less time. What is next to a change can still need its colors again.
    WhenStill,
    /// Not at all: new parts of the image are as with 4:2:0, and need as few bits and nearly as little time. What does not
    /// change keeps its colors, except next to a change. This only matters for images in BGRA.
    Never,
}

/// Settings of an [`Encoder`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct EncoderConfig {
    /// Width of the images, in pixels.
    pub width: usize,
    /// Height of the images, in pixels.
    pub height: usize,
    /// Colors of the pictures.
    pub colors: Colors,
    /// Whether the stream says which columns and rows at the edges to hide. Otherwise the pictures have whole blocks of 16
    /// pixels, and repeat the last column and row. Only for [`Colors::Yuv420`], and images of at least 16x16 pixels.
    pub cropping: bool,
    /// Number of bits per second that the connection can carry. With `None`, everything has the quality of `min_quantizer`.
    pub bitrate: Option<u32>,
    /// Largest number of images per second, from 1 to 60. It only matters with a bitrate.
    pub frame_rate: f32,
    /// Quantizer of the best quality, from 12 to 51.
    pub min_quantizer: u8,
    /// Quantizer of the lowest quality, from `min_quantizer` to 51.
    pub max_quantizer: u8,
    /// Largest size of a packet in bytes, at least 1000. What does not fit is in the next ones. `None` chooses it from the
    /// bitrate.
    pub max_frame_size: Option<usize>,
    /// Largest size of a slice in bytes, at least 1000, or `None` for no limit.
    pub max_slice_size: Option<usize>,
    /// How the values are coded. [`EntropyCoding::Cabac`] makes smaller packets, but not every decoder supports it.
    pub entropy_coding: EntropyCoding,
    /// Largest number of threads that work on an image, up to 64.
    pub threads: u32,
    /// When the auxiliary picture of 4:4:4 is made.
    pub auxiliary_picture: AuxiliaryPicture,
    /// Largest number of areas of a packet, or `None` for no limit. Areas are then larger, or wait for the next packet.
    pub max_areas: Option<usize>,
}

impl EncoderConfig {
    /// Default settings for images of this size.
    pub fn new(width: usize, height: usize) -> Self {
        let desktop = DesktopConfig::new(0, 0);
        Self {
            width,
            height,
            colors: Colors::default(),
            cropping: false,
            bitrate: Some(desktop.bitrate),
            frame_rate: desktop.frame_rate,
            min_quantizer: desktop.min_quantizer,
            max_quantizer: desktop.max_quantizer,
            max_frame_size: None,
            max_slice_size: None,
            entropy_coding: desktop.entropy_coding,
            threads: 1,
            auxiliary_picture: AuxiliaryPicture::default(),
            max_areas: None,
        }
    }

    /// The size of the pictures, in whole blocks.
    fn coded_size(&self) -> Size {
        let multiple = if self.colors == Colors::Yuv444V2 {
            V2_WIDTH
        } else {
            BLOCK
        };
        Size {
            width: self.width.next_multiple_of(multiple),
            height: self.height.next_multiple_of(BLOCK),
        }
    }

    fn check(&self) -> Result<(), ConfigError> {
        let is_valid = |len| (1..=MAX_SIZE).contains(&len);
        let has_right_size = is_valid(self.width) && is_valid(self.height);
        // The auxiliary picture has colors in the rows and columns that a cropping would hide.
        if !has_right_size || self.cropping && self.colors != Colors::Yuv420 {
            return Err(ConfigError::Size);
        }
        Ok(())
    }
}

/// A part of the image that was at another place in the previous one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MovedRect {
    /// The column and the row where it was.
    pub from: [usize; 2],
    /// Where it is now.
    pub to: Rect,
}

/// What the caller knows about an image, and what it wants. All of it is optional.
#[derive(Debug, Clone, Copy, Default)]
pub struct EncodeOptions<'a> {
    /// Makes a key frame, for a decoder that is new or that lost a packet.
    pub key_frame: bool,
    /// Replaces the whole picture in parts, one in each of the next packets. A decoder can start there, and has the right picture
    /// after them. Many decoders give no picture before that. The client must then draw the whole image. With 4:4:4, this is a
    /// key frame.
    pub refresh: bool,
    /// The areas that can be different from the previous image, or `None` if this is not known. The encoder compares them, so
    /// they can be too large. It does not look at the rest. They can overlap, and what is outside of the image is ignored.
    pub changed: Option<&'a [Rect]>,
    /// Areas that moved since the previous image. The encoder checks them, so they can be wrong. They also count as changed.
    pub moved: &'a [MovedRect],
}

/// An H.264 packet for the decoder, and what it changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Packet<'a> {
    /// The H.264 data, with start codes. It always has one picture.
    pub data: &'a [u8],
    /// The view of the picture.
    pub view: View,
    /// Whether a new decoder can start with it.
    pub is_key_frame: bool,
    /// Average quantizer of what changed.
    pub quantizer: u8,
    /// The areas to draw, in pixels of the image, for both views. They do not overlap. There can be none.
    pub areas: &'a [Rect],
}

/// A packet that the caller did not take yet. The buffers are used again.
#[derive(Debug, Default)]
struct StoredPacket {
    data: Vec<u8>,
    view: View,
    is_key_frame: bool,
    quantizer: u8,
    areas: Vec<Rect>,
}

/// Encodes the images of a screen.
///
/// Each image gives up to two packets: one for each view that changed. Take them with [`next_packet`](Self::next_packet)
/// before the next image: a packet that is not taken is lost, and a key frame follows. The decoder must get all of them, in their
/// order.
///
/// What does not fit in the bitrate comes later. While [`is_complete`](Self::is_complete) is `false`, encode the same image again
/// from time to time, with no changed area. An image of another size needs a new encoder.
///
/// # Examples
///
/// ```
/// use xmf_desktop::{EncodeOptions, Encoder, EncoderConfig, Rect, Source};
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let (width, height) = (100, 50);
/// let mut encoder = Encoder::new(EncoderConfig::new(width, height))?;
/// let gray = vec![128; width * height * 4];
/// let source = Source { data: &gray, stride: width * 4, width, height };
/// encoder.encode(source, 0, &EncodeOptions::default())?;
/// while let Some(packet) = encoder.next_packet() {
///     // Send `packet.data` and `packet.areas`.
///     assert_eq!(packet.areas, [Rect { x: 0, y: 0, width, height }]);
/// }
///
/// // Nothing changed in this area, so there is nothing to send.
/// let changed = [Rect { x: 10, y: 10, width: 20, height: 20 }];
/// let options = EncodeOptions { changed: Some(&changed), ..EncodeOptions::default() };
/// encoder.encode(source, 33, &options)?;
/// assert!(encoder.next_packet().is_none());
/// # Ok(())
/// # }
/// ```
pub struct Encoder {
    config: EncoderConfig,
    encoder: DesktopEncoder,
    workers: Workers,
    split: Split,
    /// Whether `split` has the last image, and `detailed` is about it.
    has_image: bool,
    needs_key_frame: bool,
    /// Whether the decoder has an auxiliary picture since the last key frame.
    has_auxiliary: bool,
    /// Blocks of the image that the main picture alone does not show with the right colors.
    detailed: Blocks,
    /// Blocks that the client has to draw again with both pictures.
    waiting: Blocks,
    /// Blocks that the client last drew with both pictures.
    joined: Blocks,
    /// Blocks that changed since `split` got their auxiliary picture, or may have.
    stale: Blocks,
    /// Blocks where the main picture has other content than the one that the auxiliary picture was last made for.
    new_content: Blocks,
    /// When each block changed.
    changed_at: Vec<i64>,
    packets: Vec<StoredPacket>,
    /// The packets of the last image, and how many the caller took.
    count: usize,
    taken: usize,
}

/// Returns 0 for a fixed quality, as the codec wants it.
fn bitrate_or_zero(bitrate: Option<u32>) -> Result<u32, ConfigError> {
    match bitrate {
        Some(0) => Err(ConfigError::Bitrate),
        bitrate => Ok(bitrate.unwrap_or(0)),
    }
}

impl Encoder {
    /// Creates an encoder.
    ///
    /// # Errors
    ///
    /// Fails if a setting is out of its range. [`ConfigError::Size`] also means a cropping with 4:4:4.
    pub fn new(config: EncoderConfig) -> Result<Self, ConfigError> {
        config.check()?;
        let size = config.coded_size();
        let encoded = if config.cropping {
            // Two columns or rows share their colors, so an odd size cannot be cropped exactly.
            Size {
                width: config.width.next_multiple_of(2),
                height: config.height.next_multiple_of(2),
            }
        } else {
            size
        };
        let len = |len| u32::try_from(len).map_err(|_| ConfigError::Size);
        let mut desktop = DesktopConfig::new(len(encoded.width)?, len(encoded.height)?);
        desktop.frame_rate = config.frame_rate;
        desktop.bitrate = bitrate_or_zero(config.bitrate)?;
        desktop.max_frame_size = config.max_frame_size;
        desktop.max_slice_size = config.max_slice_size;
        desktop.min_quantizer = config.min_quantizer;
        desktop.max_quantizer = config.max_quantizer;
        desktop.entropy_coding = config.entropy_coding;
        desktop.threads = config.threads.max(1);
        desktop.two_views = config.colors != Colors::Yuv420;
        // BT.709 with the full range, which is what the conversion makes.
        desktop.color = Some(ColorDescription {
            full_range: true,
            primaries: 1,
            transfer: 1,
            matrix: 1,
        });
        let codec = DesktopEncoder::new(desktop)?;
        let blocks = Blocks::new(config.width.div_ceil(BLOCK), config.height.div_ceil(BLOCK));
        Ok(Self {
            encoder: codec,
            workers: Workers::new(config.threads.clamp(1, MAX_THREADS) as usize),
            split: Split::new(config.colors, size, encoded),
            has_image: false,
            needs_key_frame: true,
            has_auxiliary: false,
            detailed: blocks.clone(),
            joined: blocks.clone(),
            stale: blocks.clone(),
            new_content: blocks.clone(),
            changed_at: vec![0; blocks.area()],
            waiting: blocks,
            packets: (0..2).map(|_| StoredPacket::default()).collect(),
            count: 0,
            taken: 0,
            config,
        })
    }

    /// The current settings.
    pub fn config(&self) -> &EncoderConfig {
        &self.config
    }

    /// The width and height that the pictures for [`encode_picture`](Self::encode_picture) must have. For 4:2:0, they can also
    /// have those of the image.
    pub fn picture_size(&self) -> (usize, usize) {
        let size = self.config.coded_size();
        (size.width, size.height)
    }

    /// Changes the bitrate, the images per second and the largest packet, for the next images. This makes no key frame.
    ///
    /// # Errors
    ///
    /// Fails if a value is out of its range. Nothing changes then.
    pub fn set_rate(
        &mut self,
        bitrate: Option<u32>,
        frame_rate: f32,
        max_frame_size: Option<usize>,
    ) -> Result<(), ConfigError> {
        self.encoder
            .set_rate(bitrate_or_zero(bitrate)?, frame_rate, max_frame_size)?;
        self.config.bitrate = bitrate;
        self.config.frame_rate = frame_rate;
        self.config.max_frame_size = max_frame_size;
        Ok(())
    }

    /// Changes the quantizers of the best and of the lowest quality, for the next images. This makes no key frame.
    ///
    /// # Errors
    ///
    /// Fails if a value is out of its range. Nothing changes then.
    pub fn set_quality(&mut self, min_quantizer: u8, max_quantizer: u8) -> Result<(), ConfigError> {
        self.encoder.set_quality(min_quantizer, max_quantizer)?;
        self.config.min_quantizer = min_quantizer;
        self.config.max_quantizer = max_quantizer;
        Ok(())
    }

    /// Changes when the auxiliary picture is made, for the next images. This makes no key frame, and the client does not need to
    /// know it. With 4:2:0, it has no effect.
    ///
    /// With [`AuxiliaryPicture::Never`], a stream with 4:4:4 goes on as with 4:2:0, for example while the connection is slow. After
    /// another value, what changed in the meantime gets its colors.
    pub fn set_auxiliary_picture(&mut self, auxiliary_picture: AuxiliaryPicture) {
        self.config.auxiliary_picture = auxiliary_picture;
    }

    /// Whether the decoder has the last image with all its colors and the best quality. Otherwise, encoding the same image again
    /// makes it better. With [`AuxiliaryPicture::Never`], this is only about the main picture.
    pub fn is_complete(&self) -> bool {
        let has_colors = if self.is_paused() {
            self.old_colors().is_empty()
        } else {
            let is_best = !self.has_auxiliary || self.encoder.is_complete(View::Auxiliary);
            self.waiting.is_empty() && self.stale.is_empty() && is_best
        };
        !self.needs_key_frame && self.encoder.is_complete(View::Main) && has_colors
    }

    /// Whether the client gets no auxiliary pictures for now.
    fn is_paused(&self) -> bool {
        self.config.colors != Colors::Yuv420 && self.config.auxiliary_picture == AuxiliaryPicture::Never
    }

    /// Blocks that the client shows with colors that are not right any more. During a pause, the main picture replaces them.
    fn old_colors(&self) -> Blocks {
        let mut blocks = self.joined.empty();
        for [column, row] in self.joined.iter() {
            blocks.set(column, row, self.waiting.contains(column, row));
        }
        blocks
    }

    /// The next packet of the last image, or `None` if there is no other one.
    pub fn next_packet(&mut self) -> Option<Packet<'_>> {
        let packet = self.packets[..self.count].get(self.taken)?;
        self.taken += 1;
        Some(Packet {
            data: &packet.data,
            view: packet.view,
            is_key_frame: packet.is_key_frame,
            quantizer: packet.quantizer,
            areas: &packet.areas,
        })
    }

    /// Encodes the changes of an image. `time` is in milliseconds, and must not decrease.
    ///
    /// # Errors
    ///
    /// Fails if the source does not have the size of the images or its buffer is too small. Nothing changes then. It can also fail
    /// without enough memory: the next packet is a key frame then.
    pub fn encode(&mut self, source: Source<'_>, time: i64, options: &EncodeOptions<'_>) -> Result<(), EncodeError> {
        self.check_source(&source)?;
        self.start_packets();
        let result = self.encode_source(&source, time, options);
        self.restart_after_error(result)
    }

    /// Encodes a picture that the caller made. `time` is in milliseconds, and must not decrease.
    ///
    /// The picture of [`View::Main`] must be the first one. With 4:4:4, each one must be followed by that of
    /// [`View::Auxiliary`], unless the main picture alone shows the right colors. The areas of `options` are in pixels of the
    /// picture. Those of the packets are in pixels of the image, as always. The colors must be BT.709 with the full range.
    ///
    /// # Errors
    ///
    /// Fails if the picture does not have the [size](Self::picture_size) or all the samples, and for an auxiliary one that has no
    /// main one before it. Nothing changes then. It can also fail without enough memory: the next packet is a key frame then.
    pub fn encode_picture(
        &mut self,
        view: View,
        picture: &Picture<'_>,
        time: i64,
        options: &EncodeOptions<'_>,
    ) -> Result<(), EncodeError> {
        let size = (picture.width, picture.height);
        let is_image = self.config.colors == Colors::Yuv420 && size == (self.config.width, self.config.height);
        if !(is_image || size == self.picture_size()) || !picture.is_complete() {
            return Err(EncodeError::InvalidSource);
        }
        if view == View::Auxiliary {
            if self.config.colors == Colors::Yuv420 || self.needs_key_frame {
                return Err(EncodeError::MissingMainPicture);
            }
            // The main packet of the same image can still wait.
            if self.packets[..self.count].iter().any(|packet| packet.view == view) {
                self.start_packets();
            }
        } else {
            self.start_packets();
        }
        let result = self.encode_planes(view, picture, time, options);
        self.restart_after_error(result)
    }

    /// Forgets the packets of the last image.
    fn start_packets(&mut self) {
        self.needs_key_frame |= self.taken < self.count;
        (self.count, self.taken) = (0, 0);
    }

    fn restart_after_error(&mut self, result: Result<(), EncodeError>) -> Result<(), EncodeError> {
        if result.is_err() {
            (self.count, self.taken) = (0, 0);
            self.needs_key_frame = true;
        }
        result
    }

    fn check_source(&self, source: &Source<'_>) -> Result<(), EncodeError> {
        let row = source.width.saturating_mul(BYTES_PER_PIXEL);
        let len = (source.height.saturating_sub(1))
            .checked_mul(source.stride)
            .and_then(|len| len.checked_add(row));
        let is_valid = (source.width, source.height) == (self.config.width, self.config.height)
            && row <= source.stride
            && len.is_some_and(|len| len <= source.data.len());
        is_valid.then_some(()).ok_or(EncodeError::InvalidSource)
    }

    fn encode_source(
        &mut self,
        source: &Source<'_>,
        time: i64,
        options: &EncodeOptions<'_>,
    ) -> Result<(), EncodeError> {
        let mut blocks = self.detailed.empty();
        match options.changed {
            Some(changed) if self.has_image && !options.key_frame && !options.refresh => {
                let moved = options.moved.iter().map(|moved| moved.to);
                changed
                    .iter()
                    .copied()
                    .chain(moved)
                    .for_each(|rect| blocks.add_rect(rect));
            }
            _ => blocks.fill(),
        }
        if !self.is_paused() {
            // What changed during a pause gets its colors now.
            self.stale
                .iter()
                .for_each(|[column, row]| blocks.set(column, row, true));
        }
        let main_changes = self.update(source, &blocks, time)?;
        self.encode_main(time, options, Some(&main_changes), None)?;
        if self.config.colors != Colors::Yuv420 && !self.is_paused() {
            self.encode_waiting(time, options.moved)?;
        }
        Ok(())
    }

    /// Converts the blocks, and finds what the client needs. Returns the blocks that the main picture has to change.
    fn update(&mut self, source: &Source<'_>, blocks: &Blocks, time: i64) -> Result<Blocks, EncodeError> {
        let workers = &self.workers;
        let run = |work: &(dyn Fn() + Sync)| workers.run(workers.threads(), work);
        let threads = if workers.threads() > 1 {
            Threads::new(&run)
        } else {
            Threads::NONE
        };
        let mut main_changes = blocks.empty();

        // During a pause, only the blocks that the client shows with both pictures need the auxiliary one: they can have other
        // colors without a change of the main picture.
        let (mut with_both, mut main_only) = (blocks.clone(), blocks.empty());
        if self.is_paused() {
            for [column, row] in blocks.iter() {
                let is_joined = self.joined.contains(column, row);
                with_both.set(column, row, is_joined);
                main_only.set(column, row, !is_joined);
            }
        }
        if !main_only.is_empty() {
            let converted = self.split.write(source, &main_only, false, threads);
            let converted = converted.map_err(|_| EncodeError::InvalidSource)?;
            for [column, row] in main_only.iter() {
                let index = blocks.index(column, row);
                self.stale.set(column, row, true);
                if converted[index].main || !self.has_image {
                    main_changes.set(column, row, true);
                    self.changed_at[index] = time;
                }
            }
        }

        let converted = self.split.write(source, &with_both, true, threads);
        let converted = converted.map_err(|_| EncodeError::InvalidSource)?;
        for [column, row] in with_both.iter() {
            let index = blocks.index(column, row);
            let block = converted[index];
            main_changes.set(column, row, block.main || !self.has_image);
            if self.stale.contains(column, row) {
                // The client shows the main picture alone. What `detailed` says is from before the pause.
                self.stale.set(column, row, false);
                self.detailed.set(column, row, block.has_details);
                self.waiting.set(column, row, block.has_details);
                if block.main {
                    self.changed_at[index] = time;
                }
                continue;
            }
            if !(block.main || block.auxiliary) && self.has_image {
                continue;
            }
            let was_detailed = self.detailed.contains(column, row);
            self.detailed.set(column, row, block.has_details);
            if was_detailed || block.has_details {
                self.waiting.set(column, row, true);
            }
            self.changed_at[index] = time;
        }
        self.has_image = true;
        Ok(main_changes)
    }

    /// The pixels of a rectangle of blocks, without those outside of the image.
    fn pixels(&self, blocks: Rect) -> Rect {
        let rect = Rect {
            x: blocks.x * BLOCK,
            y: blocks.y * BLOCK,
            width: blocks.width * BLOCK,
            height: blocks.height * BLOCK,
        };
        let size = Size {
            width: self.config.width,
            height: self.config.height,
        };
        cut(rect, size)
    }

    fn encode_planes(
        &mut self,
        view: View,
        picture: &Picture<'_>,
        time: i64,
        options: &EncodeOptions<'_>,
    ) -> Result<(), EncodeError> {
        // What the encoder knows about images in BGRA is not about this one. Any block can need both pictures.
        self.has_image = false;
        if self.config.colors != Colors::Yuv420 {
            self.detailed.fill();
        }
        self.stale = self.stale.empty();
        self.split.copy(view, picture);
        if view == View::Main {
            return self.encode_main(time, options, None, options.changed);
        }
        let changed = options.changed.map(|changed| {
            let moved = options.moved.iter().map(|moved| moved.to);
            changed.iter().copied().chain(moved).map(to_area).collect::<Vec<_>>()
        });
        let moved: Vec<_> = options.moved.iter().map(to_moved_area).collect();
        let selected = self.waiting.clone();
        self.encode_auxiliary(time, changed.as_deref(), &moved, selected)
    }

    /// Encodes the main picture. What changed is in `blocks` or in `rects`, if this is known.
    fn encode_main(
        &mut self,
        time: i64,
        options: &EncodeOptions<'_>,
        blocks: Option<&Blocks>,
        rects: Option<&[Rect]>,
    ) -> Result<(), EncodeError> {
        let is_420 = self.config.colors == Colors::Yuv420;
        let changed: Option<Vec<_>> = match (blocks, rects) {
            (Some(blocks), _) => Some(
                blocks
                    .rects()
                    .into_iter()
                    .map(|rect| to_area(self.pixels(rect)))
                    .collect(),
            ),
            (None, Some(rects)) => {
                let moved = options.moved.iter().map(|moved| moved.to);
                Some(rects.iter().copied().chain(moved).map(to_area).collect())
            }
            (None, None) => None,
        };
        let moved: Vec<_> = options.moved.iter().map(to_moved_area).collect();
        let mut frame = FrameOptions::default();
        frame.key_frame = options.key_frame || self.needs_key_frame || options.refresh && !is_420;
        frame.refresh = options.refresh && is_420;
        frame.changed = changed.as_deref();
        frame.moved = &moved;
        let old_colors = if self.is_paused() {
            let mut blocks = self.old_colors();
            for area in self.encoder.missing(View::Main) {
                blocks.remove_rect(to_rect(area));
            }
            blocks
        } else {
            self.joined.empty()
        };
        // The client draws them again, also if the picture does not change.
        frame.always = !old_colors.is_empty();
        let image = self.split.image(View::Main)?;
        let Some(packet) = self.encoder.encode(&image, time, &frame)? else {
            return Ok(());
        };
        let stored = &mut self.packets[self.count];
        stored.data.clear();
        stored.data.extend_from_slice(packet.data);
        stored.view = View::Main;
        stored.is_key_frame = first_picture(packet.data) == Some(true);
        stored.quantizer = packet.quantizer;
        let mut areas = old_colors;
        packet.changed.iter().for_each(|&area| areas.add_rect(to_rect(area)));
        if stored.is_key_frame {
            self.has_auxiliary = false;
        }
        if !is_420 {
            // During a pause, this goes on until the next auxiliary picture.
            let new_content = packet.new_content.iter();
            new_content.for_each(|&area| self.new_content.add_rect(to_rect(area)));
        }
        self.needs_key_frame = false;
        // The client keeps the old image where the decoder does not have the new one yet.
        for area in self.encoder.missing(View::Main) {
            areas.remove_rect(to_rect(area));
        }
        if let Some(limit) = self.config.max_areas {
            areas.simplify(limit.max(1));
        }
        for [column, row] in areas.iter() {
            // The main picture alone replaces the colors of the block.
            self.joined.set(column, row, false);
            self.waiting
                .set(column, row, !is_420 && self.detailed.contains(column, row));
        }
        self.store_areas(&areas.rects());
        Ok(())
    }

    /// Ends a packet with the areas of these blocks.
    fn store_areas(&mut self, blocks: &[Rect]) {
        let mut areas = mem::take(&mut self.packets[self.count].areas);
        areas.clear();
        areas.extend(blocks.iter().map(|&rect| self.pixels(rect)));
        self.packets[self.count].areas = areas;
        self.count += 1;
    }

    /// Encodes the auxiliary picture of the image in `split`, if it is time to.
    fn encode_waiting(&mut self, time: i64, moved: &[MovedRect]) -> Result<(), EncodeError> {
        let mut selected = self.waiting.clone();
        let is_small = self.waiting.len() <= (self.waiting.area() / SMALL_PART).max(1);
        let min_age = if is_small {
            0
        } else if !self.encoder.is_complete(View::Main) {
            // The bitrate is too low for both pictures, and the main one matters more.
            LATEST_TIME
        } else if self.config.auxiliary_picture == AuxiliaryPicture::WhenStill {
            STILL_TIME
        } else {
            0
        };
        if min_age > 0 {
            for [column, row] in self.waiting.iter() {
                let age = time.saturating_sub(self.changed_at[selected.index(column, row)]);
                selected.set(column, row, age >= min_age);
            }
        }
        for area in self.encoder.missing(View::Main) {
            selected.remove_rect(to_rect(area));
        }
        if let (Some(limit), false) = (self.config.max_areas, selected.is_empty()) {
            selected.simplify(limit.max(1));
        }
        let can_improve =
            self.has_auxiliary && self.encoder.is_complete(View::Main) && !self.encoder.is_complete(View::Auxiliary);
        if selected.is_empty() && !can_improve {
            return Ok(());
        }
        let changed = self.auxiliary_areas(selected.iter());
        let moved = moved.iter().flat_map(|moved| self.split.moved_in_auxiliary(moved));
        let moved: Vec<_> = moved.map(|moved| to_moved_area(&moved)).collect();
        self.encode_auxiliary(time, Some(&changed), &moved, selected)
    }

    /// The areas of the auxiliary picture that have the colors of these blocks of the image.
    fn auxiliary_areas(&self, blocks: impl Iterator<Item = [usize; 2]>) -> Vec<Area> {
        let size = self.config.coded_size();
        let mut areas = Blocks::new(size.width / BLOCK, size.height / BLOCK);
        blocks.for_each(|block| self.split.add_to_auxiliary(block, &mut areas));
        let to_area = |rect: Rect| {
            to_area(Rect {
                x: rect.x * BLOCK,
                y: rect.y * BLOCK,
                width: rect.width * BLOCK,
                height: rect.height * BLOCK,
            })
        };
        areas.rects().into_iter().map(to_area).collect()
    }

    /// Encodes the auxiliary picture. The client has to draw the `selected` blocks with it, also if it does not change.
    fn encode_auxiliary(
        &mut self,
        time: i64,
        changed: Option<&[Area]>,
        moved: &[MovedArea],
        mut selected: Blocks,
    ) -> Result<(), EncodeError> {
        let mut frame = FrameOptions::default();
        frame.view = View::Auxiliary;
        frame.changed = changed;
        frame.moved = moved;
        frame.always = !selected.is_empty();
        let is_new = |&[column, row]: &[usize; 2]| self.new_content.contains(column, row);
        let new_content = self.auxiliary_areas(selected.iter().filter(is_new));
        frame.new_content = &new_content;
        let image = self.split.image(View::Auxiliary)?;
        let Some(packet) = self.encoder.encode(&image, time, &frame)? else {
            return Ok(());
        };
        let stored = &mut self.packets[self.count];
        stored.data.clear();
        stored.data.extend_from_slice(packet.data);
        stored.view = View::Auxiliary;
        stored.is_key_frame = false;
        stored.quantizer = packet.quantizer;
        // The first one has the whole image.
        let is_first = !self.has_auxiliary;
        self.has_auxiliary = true;

        let size = self.config.coded_size();
        let new_blocks = || Blocks::new(size.width / BLOCK, size.height / BLOCK);
        let (mut improved, mut missing) = (new_blocks(), new_blocks());
        packet.changed.iter().for_each(|&area| improved.add_rect(to_rect(area)));
        let missing_areas = self.encoder.missing(View::Auxiliary);
        missing_areas.iter().for_each(|&area| missing.add_rect(to_rect(area)));
        for block in self.new_content.clone().iter() {
            let [column, row] = block;
            let is_in_picture = is_first || selected.contains(column, row);
            if is_in_picture && !self.split.is_in_auxiliary(block, &missing) {
                self.new_content.set(column, row, false);
            }
        }
        for block in self.joined.iter() {
            let [column, row] = block;
            // The others that wait do not have their new colors in this picture.
            if !self.waiting.contains(column, row) && self.split.is_in_auxiliary(block, &improved) {
                selected.set(column, row, true);
            }
        }
        // What one of the pictures does not have yet would get wrong colors.
        for area in self.encoder.missing(View::Main) {
            selected.remove_rect(to_rect(area));
        }
        if !missing_areas.is_empty() {
            for block in selected.clone().iter() {
                if self.split.is_in_auxiliary(block, &missing) {
                    selected.set(block[0], block[1], false);
                }
            }
        }
        let mut areas = selected.rects();
        if let Some(limit) = self.config.max_areas {
            // The rest comes with the next packet.
            areas.truncate(limit.max(1));
        }
        for block in selected.iter() {
            self.waiting.set(block[0], block[1], true);
        }
        for area in &areas {
            for row in area.y..area.y + area.height {
                for column in area.x..area.x + area.width {
                    self.waiting.set(column, row, false);
                    self.joined.set(column, row, true);
                }
            }
        }
        self.store_areas(&areas);
        Ok(())
    }
}

impl fmt::Debug for Encoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Encoder")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

/// What is too large for an area is outside of the picture anyway.
fn to_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn to_area(rect: Rect) -> Area {
    Area {
        left: to_u32(rect.x),
        top: to_u32(rect.y),
        width: to_u32(rect.width),
        height: to_u32(rect.height),
    }
}

fn to_rect(area: Area) -> Rect {
    Rect {
        x: area.left as usize,
        y: area.top as usize,
        width: area.width as usize,
        height: area.height as usize,
    }
}

fn to_moved_area(moved: &MovedRect) -> MovedArea {
    MovedArea {
        from: moved.from.map(to_u32),
        to: to_area(moved.to),
    }
}

/// Why an image cannot be encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum EncodeError {
    /// The image or the picture does not have the right size, or its buffer is too small.
    InvalidSource,
    /// The auxiliary picture needs a main one before it, and colors that are not 4:2:0.
    MissingMainPicture,
    /// The codec cannot encode the picture.
    Codec(xmf_h264::EncodeError),
}

impl From<xmf_h264::EncodeError> for EncodeError {
    fn from(error: xmf_h264::EncodeError) -> Self {
        Self::Codec(error)
    }
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidSource => "the image does not have the right size",
            Self::MissingMainPicture => "there is no main picture before the auxiliary one",
            Self::Codec(_) => "the picture cannot be encoded",
        })
    }
}

impl std::error::Error for EncodeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Codec(error) => Some(error),
            _ => None,
        }
    }
}
