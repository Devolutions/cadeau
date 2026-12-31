//! Decodes the messages of a surface.

use core::fmt;

use xmf_color::Rect;
use xmf_h264::{DecodeError, Decoder, DecoderConfig, Frame};

use crate::message::{Codec, Message, ParseError, View};
use crate::views::{draw, fit, Auxiliary, Fit, Layout, MainSample};

const BYTES_PER_PIXEL: usize = 4;
const MACROBLOCK: u32 = 16;

/// Side of the blocks for [`MAX_COVERAGE`]. Servers send regions made of these blocks.
const BLOCK: usize = 16;
/// How many times the regions of a view can cover the blocks of the surface. Servers cover each one at most once. This
/// bounds the time that a message takes.
const MAX_COVERAGE: usize = 4;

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
    fn check(&self) -> Result<(), ClientError> {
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
            _ => Err(ClientError::InvalidSurface),
        }
    }
}

/// If more than one in this number of the samples would get an impossible value, the main view does not have averages.
const MAX_IMPOSSIBLE: u32 = 50;
/// The number of samples to know it.
const MIN_CHANGED: u32 = 64;

/// What the main view of AVC444 has as U and V of 2x2 pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MainChroma {
    /// Finds it from the pictures. This starts with [`Average`](Self::Average).
    #[default]
    Detect,
    /// Their average, as the specification requires. The color of the first pixel is computed from it.
    Average,
    /// The color of the first pixel. Some servers do this, and would get wrong colors in text with
    /// [`Average`](Self::Average).
    First,
}

/// Options of a [`Client`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ClientConfig {
    /// Largest accepted picture, in pixels. This bounds the memory, since a damaged message can ask for a huge picture.
    pub max_pixels: u64,
    /// What the main view of AVC444 has as U and V.
    pub main_chroma: MainChroma,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            max_pixels: DecoderConfig::DEFAULT_MAX_FRAME_PIXELS,
            main_chroma: MainChroma::default(),
        }
    }
}

/// Decodes the messages of one surface, and draws them.
///
/// Each surface of the graphics channel needs its own client, since the pictures depend on the previous ones. All the
/// messages must be given, in their order.
///
/// # Examples
///
/// ```
/// use xmf_rdp::{Client, ClientConfig, ClientError, Codec, Surface};
///
/// struct Screen {
///     pixels: Vec<u8>,
///     width: usize,
///     height: usize,
///     client: Client,
/// }
///
/// impl Screen {
///     /// `codec_id` and `data` are those of an `RDPGFX_WIRE_TO_SURFACE_PDU_1`.
///     fn update(&mut self, codec_id: u16, data: &[u8]) -> Result<(), ClientError> {
///         let Some(codec) = Codec::from_id(codec_id) else {
///             return Ok(()); // This format has no H.264.
///         };
///         let surface = Surface {
///             data: &mut self.pixels,
///             stride: self.width * 4,
///             width: self.width,
///             height: self.height,
///         };
///         for rect in self.client.decode(codec, data, surface)? {
///             // Show this part of the surface.
/// #           let _ = rect;
///         }
///         Ok(())
///     }
/// }
/// # let client = Client::new(ClientConfig::default());
/// # let mut screen = Screen { pixels: vec![0; 64], width: 4, height: 4, client };
/// # assert!(screen.update(0x0B, &[]).is_err());
/// # screen.update(0x03, &[]).unwrap();
/// ```
pub struct Client {
    config: ClientConfig,
    decoder: Decoder,
    /// The last main view.
    main: Option<Frame>,
    /// Whether the recent views fit together.
    fit: Fit,
    /// The parts that were drawn by the last message.
    drawn: Vec<Rect>,
}

impl Client {
    /// Creates a client. It allocates memory for pictures only when it decodes.
    pub fn new(config: ClientConfig) -> Self {
        Self {
            decoder: decoder(&config),
            config,
            main: None,
            fit: Fit::default(),
            drawn: Vec::new(),
        }
    }

    /// Decodes a message and draws its regions. Returns the parts of the surface that it drew, which can overlap.
    ///
    /// `data` is the bitmap data of an `RDPGFX_WIRE_TO_SURFACE_PDU_1` with this codec. The pixels outside of the regions
    /// stay the same, and a region that ends outside of the surface is cut. The alpha of the pixels becomes 255.
    ///
    /// The surface can have another size than for the last message. The server then sends new parameter sets.
    ///
    /// # Errors
    ///
    /// The surface is not changed. After [`ClientError::InvalidSurface`], the same message can be given again. After the
    /// others, the pictures that follow cannot be decoded either, until a key frame: see
    /// [`ClientError::needs_key_frame`].
    pub fn decode(&mut self, codec: Codec, data: &[u8], mut surface: Surface<'_>) -> Result<&[Rect], ClientError> {
        surface.check()?;
        self.drawn.clear();
        if let Err(error) = self.decode_checked(codec, data, &mut surface) {
            self.reset();
            return Err(error);
        }
        Ok(&self.drawn)
    }

    /// Forgets the previous pictures. The next one must be a key frame.
    pub fn reset(&mut self) {
        self.decoder = decoder(&self.config);
        self.main = None;
        self.fit = Fit::default();
        self.drawn.clear();
    }

    fn decode_checked(&mut self, codec: Codec, data: &[u8], surface: &mut Surface<'_>) -> Result<(), ClientError> {
        let (main, auxiliary) = match Message::parse(codec, data)? {
            Message::Main(main) => (Some(main), None),
            Message::Auxiliary(auxiliary) => (None, Some(auxiliary)),
            Message::Both { main, auxiliary } => (Some(main), Some(auxiliary)),
        };
        let layout = if codec == Codec::Avc444V2 {
            Layout::V2
        } else {
            Layout::V1
        };

        // Nothing is drawn before everything is decoded and checked.
        let mut main_drawn = 0;
        if let Some(view) = main {
            check_coverage(&view, surface)?;
            if let Some(frame) = self.decode_view(&view)? {
                add_regions(&mut self.drawn, &view, &frame, surface)?;
                self.main = Some(frame);
            }
            main_drawn = self.drawn.len();
        }
        let mut auxiliary_frame = None;
        if let Some(view) = auxiliary {
            check_coverage(&view, surface)?;
            if let Some(frame) = self.decode_view(&view)? {
                let main = self.main.as_ref().ok_or(ClientError::MissingMainView)?;
                // The specification requires whole macroblocks, without a cropping.
                let is_whole = size(&frame).iter().all(|len| len % MACROBLOCK == 0);
                if size(main) != size(&frame) || !is_whole {
                    return Err(ClientError::InvalidAuxiliaryView);
                }
                add_regions(&mut self.drawn, &view, &frame, surface)?;
                auxiliary_frame = Some(frame);
            }
        }

        let Some(main) = &self.main else {
            return Ok(());
        };
        let (main_rects, auxiliary_rects) = self.drawn.split_at(main_drawn);
        // The auxiliary view often has the same regions, which are then drawn once.
        if main_rects != auxiliary_rects {
            for &rect in main_rects {
                draw(main, None, surface, rect);
            }
        }
        if let Some(frame) = &auxiliary_frame {
            let main_sample = match self.config.main_chroma {
                MainChroma::Average => MainSample::Average,
                MainChroma::First => MainSample::First,
                MainChroma::Detect => {
                    let new = fit(main, frame, layout, auxiliary_rects);
                    // The older views count less and less.
                    self.fit.changed = self.fit.changed / 2 + new.changed;
                    self.fit.impossible = self.fit.impossible / 2 + new.impossible;
                    if self.fit.changed >= MIN_CHANGED && self.fit.impossible > self.fit.changed / MAX_IMPOSSIBLE {
                        MainSample::First
                    } else {
                        MainSample::Average
                    }
                }
            };
            let auxiliary = Auxiliary {
                frame,
                layout,
                main_sample,
            };
            for &rect in auxiliary_rects {
                draw(main, Some(auxiliary), surface, rect);
            }
        }
        Ok(())
    }

    /// Returns `None` if the view has no picture and does not need one.
    fn decode_view(&mut self, view: &View<'_>) -> Result<Option<Frame>, ClientError> {
        if view.stream().is_empty() {
            return Ok(None);
        }
        self.decoder.decode(view.stream())?;
        let mut last = None;
        while let Some(frame) = self.decoder.next_frame() {
            last = Some(frame);
        }
        if last.is_none() && view.regions().len() > 0 {
            return Err(ClientError::MissingPicture);
        }
        Ok(last)
    }
}

impl Default for Client {
    fn default() -> Self {
        Self::new(ClientConfig::default())
    }
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

fn decoder(config: &ClientConfig) -> Decoder {
    Decoder::new(DecoderConfig {
        max_frame_pixels: config.max_pixels,
        low_delay: true, // Each view is a whole picture, and they are never reordered.
    })
}

fn size(frame: &Frame) -> [u32; 2] {
    [frame.width(), frame.height()]
}

/// Cuts a region at the edges of the surface.
fn cut(rect: Rect, surface: &Surface<'_>) -> Rect {
    let (x, y) = (rect.x.min(surface.width), rect.y.min(surface.height));
    Rect {
        x,
        y,
        width: (rect.x + rect.width).min(surface.width) - x,
        height: (rect.y + rect.height).min(surface.height) - y,
    }
}

/// Refuses the views with regions that would take much more time than a whole surface.
fn check_coverage(view: &View<'_>, surface: &Surface<'_>) -> Result<(), ClientError> {
    let blocks = |start: usize, len: usize| match len {
        0 => 0,
        _ => (start + len - 1) / BLOCK - start / BLOCK + 1,
    };
    let limit = surface
        .width
        .div_ceil(BLOCK)
        .saturating_mul(surface.height.div_ceil(BLOCK))
        .saturating_mul(MAX_COVERAGE);
    let mut covered = 0usize;
    for region in view.regions() {
        let rect = cut(region.rect, surface);
        covered = covered.saturating_add(blocks(rect.x, rect.width) * blocks(rect.y, rect.height));
        if covered > limit {
            return Err(ClientError::TooManyRegions);
        }
    }
    Ok(())
}

/// Adds the visible parts of the regions of a view.
fn add_regions(
    drawn: &mut Vec<Rect>,
    view: &View<'_>,
    frame: &Frame,
    surface: &Surface<'_>,
) -> Result<(), ClientError> {
    for region in view.regions() {
        let rect = cut(region.rect, surface);
        if rect.width == 0 || rect.height == 0 {
            continue;
        }
        if rect.x + rect.width > frame.width() as usize || rect.y + rect.height > frame.height() as usize {
            return Err(ClientError::RegionOutsidePicture { rect });
        }
        drawn.push(rect);
    }
    Ok(())
}

/// Why a message was not drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ClientError {
    /// The buffer of the surface is too small, or its stride.
    InvalidSurface,
    /// The message is damaged.
    Parse(ParseError),
    /// The H.264 picture cannot be decoded.
    Decode(DecodeError),
    /// The H.264 data has no picture for the regions, for instance only parameter sets.
    MissingPicture,
    /// The regions cover the surface several times.
    TooManyRegions,
    /// A region is not in the picture.
    RegionOutsidePicture {
        /// The visible part of the region.
        rect: Rect,
    },
    /// There is an auxiliary view, but there was no main view before it.
    MissingMainView,
    /// The auxiliary view does not have the size of the main view, or this size is not a multiple of 16.
    InvalidAuxiliaryView,
}

impl ClientError {
    /// Whether the client cannot decode anything until a message with a key frame.
    ///
    /// RDP has no message to ask for one. A new surface, or a new connection, always starts with one.
    pub fn needs_key_frame(&self) -> bool {
        *self != Self::InvalidSurface
    }
}

impl From<ParseError> for ClientError {
    fn from(error: ParseError) -> Self {
        Self::Parse(error)
    }
}

impl From<DecodeError> for ClientError {
    fn from(error: DecodeError) -> Self {
        Self::Decode(error)
    }
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSurface => f.write_str("the buffer of the surface is too small"),
            Self::Parse(_) => f.write_str("the message is damaged"),
            Self::Decode(_) => f.write_str("the picture cannot be decoded"),
            Self::MissingPicture => f.write_str("there is no picture for the regions"),
            Self::TooManyRegions => f.write_str("the regions cover the surface too many times"),
            Self::RegionOutsidePicture { rect } => write!(
                f,
                "the region {}x{} at ({}, {}) is not in the picture",
                rect.width, rect.height, rect.x, rect.y
            ),
            Self::MissingMainView => f.write_str("there is no main view for the auxiliary view"),
            Self::InvalidAuxiliaryView => f.write_str("the auxiliary view does not have the right size"),
        }
    }
}

impl std::error::Error for ClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Parse(error) => Some(error),
            Self::Decode(error) => Some(error),
            _ => None,
        }
    }
}
