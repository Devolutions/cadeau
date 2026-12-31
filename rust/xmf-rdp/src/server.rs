//! Encodes the changes of a surface.

use core::fmt;

use xmf_color::Rect;
use xmf_h264::{
    ColorDescription, ConfigError, Content, EncodeError, Encoder, EncoderConfig, EntropyCoding, FrameFlags, RateControl,
};

use crate::blocks::{Blocks, BLOCK};
use crate::message::{Codec, Message, Region, WriteError};
use crate::split::{write_block, Picture};
use crate::views::Layout;

const BYTES_PER_PIXEL: usize = 4;
/// Largest quantizer of H.264.
const MAX_QUANTIZER: u8 = 51;
/// Largest number of regions in a view. Some versions of FreeRDP refuse more than 1080.
const MAX_REGIONS: usize = 1024;
/// Servers of Microsoft make AVC444v2 views with a width that is a multiple of this. Clients rely on it.
const V2_WIDTH: usize = 32;
/// With [`AuxiliaryView::WhenStill`], a message with at most this part of the blocks still has both views.
const SMALL_PART: usize = 32;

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

/// How the server chooses the quality.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Quality {
    /// Every picture has this H.264 quantizer, from 0 (best) to 51.
    Quantizer(u8),
    /// The quality follows a number of bits per second. A picture can be left out: its changes are then in the next one.
    Bitrate(u32),
}

/// When the server sends the auxiliary view of 4:4:4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AuxiliaryView {
    /// Always with the main view.
    Together,
    /// Only with small changes. After large ones, it waits for [`Server::refine`]. Colored text is blurred until then, but a video or a window that moves needs fewer bits and less time.
    WhenStill,
}

/// Settings of a [`Server`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ServerConfig {
    /// Width of the surface, in pixels.
    pub width: usize,
    /// Height of the surface, in pixels.
    pub height: usize,
    /// Format of the messages, which the client must accept.
    pub codec: Codec,
    /// How the quality is chosen.
    pub quality: Quality,
    /// Expected number of pictures per second, for [`Quality::Bitrate`].
    pub frame_rate: f32,
    /// When the auxiliary view is sent.
    pub auxiliary_view: AuxiliaryView,
    /// Largest number of threads that encode a picture.
    pub threads: u32,
}

impl ServerConfig {
    /// Default settings for a surface of this size.
    pub fn new(width: usize, height: usize, codec: Codec) -> Self {
        Self {
            width,
            height,
            codec,
            quality: Quality::Quantizer(24),
            frame_rate: 30.0,
            auxiliary_view: AuxiliaryView::Together,
            threads: 1,
        }
    }
}

/// A message for the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct ServerMessage<'a> {
    /// The bitmap data of an `RDPGFX_WIRE_TO_SURFACE_PDU_1` with the codec of the server.
    pub data: &'a [u8],
    /// The part of the surface that has all the regions, for the destination of this PDU.
    pub bounds: Rect,
    /// Whether it does not need the previous messages. It then has the whole surface.
    pub is_key_frame: bool,
}

/// Encodes the changes of one surface.
///
/// Each surface of the graphics channel needs its own server. A client must get all its messages, in their order. When the
/// client is too slow, encode less often: a message has all the changes since the last one.
///
/// # Examples
///
/// ```
/// use xmf_rdp::{Client, Codec, Rect, Server, ServerConfig, Source, Surface};
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let (width, height) = (100, 50);
/// let mut server = Server::new(ServerConfig::new(width, height, Codec::Avc444V2))?;
///
/// let gray = vec![128; width * height * 4];
/// let source = Source { data: &gray, stride: width * 4, width, height };
/// // The first message always has the whole surface.
/// let message = server.encode(source, &[], 0)?.expect("there are changes");
/// // Send `message.data` with the number `Codec::Avc444V2.id()`.
///
/// let mut pixels = vec![0; width * height * 4];
/// let surface = Surface { data: &mut pixels, stride: width * 4, width, height };
/// Client::default().decode(Codec::Avc444V2, message.data, surface)?;
/// assert!(pixels[..3].iter().all(|byte| byte.abs_diff(128) < 5));
///
/// // Nothing changed in this part, so there is nothing to send.
/// let part = Rect { x: 10, y: 10, width: 20, height: 20 };
/// assert!(server.encode(source, &[part], 33)?.is_none());
/// # Ok(())
/// # }
/// ```
pub struct Server {
    config: ServerConfig,
    encoder: ViewEncoder,
    main: Picture,
    auxiliary: Option<(Picture, Layout)>,
    /// Whether the views have the whole surface.
    is_complete: bool,
    needs_key_frame: bool,
    /// Blocks with changes that the client does not have.
    main_blocks: Blocks,
    /// Blocks whose auxiliary view the client has to draw.
    auxiliary_blocks: Blocks,
    /// Blocks that the main view alone does not show with the right colors.
    detailed: Blocks,
    message: Vec<u8>,
}

impl Server {
    /// Creates a server.
    ///
    /// # Errors
    ///
    /// Fails if a setting is out of its range, or if there is not enough memory.
    pub fn new(config: ServerConfig) -> Result<Self, ServerError> {
        let multiple = if config.codec == Codec::Avc444V2 {
            V2_WIDTH
        } else {
            BLOCK
        };
        // The regions have 16 bits, and larger surfaces are above the limits of H.264 anyway.
        let is_valid = |len| (1..=usize::from(u16::MAX) - V2_WIDTH).contains(&len);
        if !is_valid(config.width) || !is_valid(config.height) {
            return Err(ServerError::Config(ConfigError::Size));
        }
        let width = config.width.next_multiple_of(multiple);
        let height = config.height.next_multiple_of(BLOCK);
        let encoder = ViewEncoder::new(&config, width, height)?;
        let layout = match config.codec {
            Codec::Avc420 => None,
            Codec::Avc444 => Some(Layout::V1),
            Codec::Avc444V2 => Some(Layout::V2),
        };
        let blocks = Blocks::new(config.width.div_ceil(BLOCK), config.height.div_ceil(BLOCK));
        Ok(Self {
            encoder,
            main: Picture::new(width, height),
            auxiliary: layout.map(|layout| (Picture::new(width, height), layout)),
            is_complete: false,
            needs_key_frame: false,
            main_blocks: blocks.clone(),
            auxiliary_blocks: blocks.clone(),
            detailed: blocks,
            message: Vec::new(),
            config,
        })
    }

    /// The settings of the server.
    pub fn config(&self) -> &ServerConfig {
        &self.config
    }

    /// Encodes the changes of the surface. `time` is in milliseconds, and should increase.
    ///
    /// `source` is the whole surface, and `changed` the parts that can be different from the last call. They can overlap,
    /// and what is outside of the surface is ignored. The server compares them with the last picture, so they can be
    /// larger than the changes.
    ///
    /// Returns `None` if there is nothing to send, or if the picture was left out to respect the bitrate.
    ///
    /// # Errors
    ///
    /// Fails if the source does not have the size of the surface. It can also fail without enough memory: the next message
    /// then has all the changes.
    pub fn encode(
        &mut self,
        source: Source<'_>,
        changed: &[Rect],
        time: i64,
    ) -> Result<Option<ServerMessage<'_>>, ServerError> {
        self.check(&source)?;
        let mut blocks = Blocks::new(self.config.width.div_ceil(BLOCK), self.config.height.div_ceil(BLOCK));
        if self.is_complete {
            changed.iter().for_each(|&rect| blocks.add_rect(rect));
        } else {
            blocks.fill();
        }
        self.update(&source, &blocks);
        self.is_complete = true;
        let small = self.config.width.div_ceil(BLOCK) * self.config.height.div_ceil(BLOCK) / SMALL_PART;
        let has_auxiliary = match self.config.auxiliary_view {
            AuxiliaryView::Together => true,
            // What waits from earlier messages would make a letter that the user types late.
            AuxiliaryView::WhenStill => self.main_blocks.len() + self.auxiliary_blocks.len() <= small.max(1),
        };
        self.send_or_restart(has_auxiliary, time)
    }

    /// Sends what earlier messages left out. Call it when the surface did not change for a short time, and from time to time if
    /// it never stops.
    ///
    /// Returns `None` if there is nothing to send, or if the picture was left out to respect the bitrate.
    ///
    /// # Errors
    ///
    /// Fails without enough memory.
    pub fn refine(&mut self, time: i64) -> Result<Option<ServerMessage<'_>>, ServerError> {
        if !self.is_complete {
            return Ok(None);
        }
        self.send_or_restart(true, time)
    }

    /// Whether [`refine`](Self::refine) has something to send.
    pub fn can_refine(&self) -> bool {
        self.is_complete && !(self.main_blocks.is_empty() && self.auxiliary_blocks.is_empty())
    }

    /// Makes the next message a key frame with the whole surface, for a client that lost messages or that is new.
    pub fn request_key_frame(&mut self) {
        self.needs_key_frame = true;
        self.main_blocks.fill();
    }

    fn check(&self, source: &Source<'_>) -> Result<(), ServerError> {
        let row = source.width.saturating_mul(BYTES_PER_PIXEL);
        let len = (source.height.saturating_sub(1))
            .checked_mul(source.stride)
            .and_then(|len| len.checked_add(row));
        let is_valid = (source.width, source.height) == (self.config.width, self.config.height)
            && row <= source.stride
            && len.is_some_and(|len| len <= source.data.len());
        if is_valid {
            Ok(())
        } else {
            Err(ServerError::InvalidSource)
        }
    }

    /// Writes the blocks in the views, and finds what the client needs.
    fn update(&mut self, source: &Source<'_>, blocks: &Blocks) {
        for [column, row] in blocks.iter() {
            let auxiliary = self.auxiliary.as_mut().map(|(picture, layout)| (picture, *layout));
            let written = write_block(source, &mut self.main, auxiliary, column * BLOCK, row * BLOCK);
            self.detailed.set(column, row, written.needs_auxiliary);
            // If only the auxiliary view changed and has no details any more, the main view has the right colors.
            if written.main || written.auxiliary || !self.is_complete {
                self.main_blocks.set(column, row, true);
            }
        }
    }

    fn send_or_restart(&mut self, has_auxiliary: bool, time: i64) -> Result<Option<ServerMessage<'_>>, ServerError> {
        self.message.clear();
        match self.send(has_auxiliary, time) {
            Ok(sent) => Ok(sent.map(|(bounds, is_key_frame)| ServerMessage {
                data: &self.message,
                bounds,
                is_key_frame,
            })),
            Err(error) => {
                // A view can be encoded already, but the client does not get it.
                self.request_key_frame();
                Err(error)
            }
        }
    }

    /// Writes the message. Returns its bounds, and whether it is a key frame.
    fn send(&mut self, has_auxiliary: bool, time: i64) -> Result<Option<(Rect, bool)>, ServerError> {
        let mut is_key_frame = false;
        let mut bounds = None;
        let mut main = None;
        if !self.main_blocks.is_empty() {
            self.main_blocks.simplify(MAX_REGIONS);
            let Some(packet) = self
                .encoder
                .encode(View::Main, &self.main, time, self.needs_key_frame)?
            else {
                return Ok(None);
            };
            self.needs_key_frame = false;
            is_key_frame = packet.is_key_frame;
            if is_key_frame {
                self.main_blocks.fill();
            }
            main = Some((self.regions(&self.main_blocks), packet.data));
            // The client draws these blocks only with the main view.
            for [column, row] in self.main_blocks.iter() {
                let is_detailed = self.detailed.contains(column, row);
                self.auxiliary_blocks.set(column, row, is_detailed);
            }
            self.main_blocks.clear();
        }
        let mut auxiliary = None;
        if let Some((picture, _)) = &self.auxiliary {
            if has_auxiliary && !self.auxiliary_blocks.is_empty() {
                self.auxiliary_blocks.simplify(MAX_REGIONS);
                // Without the auxiliary view, the message still has the main one. The next one has the rest.
                // The times of the pictures of a stream must increase.
                let time = time.saturating_add(1);
                if let Some(packet) = self.encoder.encode(View::Auxiliary, picture, time, false)? {
                    auxiliary = Some((self.regions(&self.auxiliary_blocks), packet.data));
                    self.auxiliary_blocks.clear();
                }
            }
        }

        let codec = self.config.codec;
        let message = &mut self.message;
        for (regions, _) in main.iter().chain(&auxiliary) {
            for region in regions {
                bounds = Some(bounds.map_or(region.rect, |bounds| union(bounds, region.rect)));
            }
        }
        match (&main, &auxiliary) {
            (None, None) => return Ok(None),
            (Some((regions, stream)), None) => Message::write_main(codec, regions, stream, message),
            (None, Some((regions, stream))) => Message::write_auxiliary(codec, regions, stream, message),
            (Some(main), Some(auxiliary)) => {
                Message::write_both(codec, (&main.0, &main.1), (&auxiliary.0, &auxiliary.1), message)
            }
        }?;
        Ok(Some((bounds.unwrap_or_default(), is_key_frame)))
    }

    /// The parts of the surface with these blocks.
    fn regions(&self, blocks: &Blocks) -> Vec<Region> {
        let (quantizer, quality) = match self.config.quality {
            Quality::Quantizer(quantizer) => (quantizer, 100 - quantizer),
            Quality::Bitrate(_) => (0, 0), // Servers of Microsoft write this too.
        };
        let rects = blocks.rects().into_iter();
        rects
            .map(|rect| {
                let (x, y) = (rect.x * BLOCK, rect.y * BLOCK);
                Region {
                    rect: Rect {
                        x,
                        y,
                        width: (rect.width * BLOCK).min(self.config.width - x),
                        height: (rect.height * BLOCK).min(self.config.height - y),
                    },
                    quantizer,
                    is_progressive: false,
                    quality,
                }
            })
            .collect()
    }
}

impl fmt::Debug for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Server")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

fn union(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    Rect {
        x,
        y,
        width: (a.x + a.width).max(b.x + b.width) - x,
        height: (a.y + a.height).max(b.y + b.height) - y,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    Main,
    Auxiliary,
}

struct Packet {
    data: Vec<u8>,
    is_key_frame: bool,
}

/// Encodes both views as one stream.
struct ViewEncoder {
    encoder: Encoder,
}

impl ViewEncoder {
    fn new(config: &ServerConfig, width: usize, height: usize) -> Result<Self, ServerError> {
        let size = |len| u32::try_from(len).map_err(|_| ConfigError::Size);
        let mut encoder = EncoderConfig::new(size(width)?, size(height)?);
        encoder.content = Content::Screen;
        encoder.entropy_coding = EntropyCoding::Cavlc;
        encoder.frame_rate = config.frame_rate;
        encoder.threads = config.threads.max(1);
        encoder.slices = config.threads.max(1);
        // The references of each view can stay. And a new screen, which has the same letters as the last one, is not a key frame.
        encoder.long_term_references = true;
        match config.quality {
            Quality::Quantizer(quantizer) => {
                if quantizer > MAX_QUANTIZER {
                    return Err(ServerError::Config(ConfigError::Quantizer));
                }
                encoder.rate_control = RateControl::Constant;
                encoder.quantizer = quantizer;
            }
            Quality::Bitrate(bitrate) => {
                encoder.rate_control = RateControl::Bitrate;
                encoder.bitrate = bitrate;
                encoder.skip_frames = true;
            }
        }
        // MS-RDPEGFX, 3.3.8.3.1: BT.709 with the full range.
        encoder.color = Some(ColorDescription {
            full_range: true,
            primaries: 1,
            transfer: 1,
            matrix: 1,
        });
        Ok(Self {
            encoder: Encoder::new(encoder)?,
        })
    }

    /// Returns `None` if the encoder left the picture out.
    fn encode(
        &mut self,
        _view: View,
        picture: &Picture,
        time: i64,
        force_key_frame: bool,
    ) -> Result<Option<Packet>, ServerError> {
        let mut flags = FrameFlags::default();
        flags.force_key_frame = force_key_frame;
        let packet = self.encoder.encode(&picture.image()?, time, flags)?;
        Ok(packet.map(|packet| Packet {
            data: packet.data.to_vec(),
            is_key_frame: packet.is_key_frame,
        }))
    }
}

/// Why a server cannot be created, or cannot encode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ServerError {
    /// A setting is out of its range.
    Config(ConfigError),
    /// The source does not have the size of the surface, or its buffer is too small.
    InvalidSource,
    /// The picture cannot be encoded.
    Encode(EncodeError),
    /// The message cannot be written.
    Write(WriteError),
}

impl From<ConfigError> for ServerError {
    fn from(error: ConfigError) -> Self {
        Self::Config(error)
    }
}

impl From<EncodeError> for ServerError {
    fn from(error: EncodeError) -> Self {
        Self::Encode(error)
    }
}

impl From<WriteError> for ServerError {
    fn from(error: WriteError) -> Self {
        Self::Write(error)
    }
}

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Config(_) => "a setting is out of its range",
            Self::InvalidSource => "the source does not have the size of the surface",
            Self::Encode(_) => "the picture cannot be encoded",
            Self::Write(_) => "the message cannot be written",
        })
    }
}

impl std::error::Error for ServerError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Config(error) => Some(error),
            Self::InvalidSource => None,
            Self::Encode(error) => Some(error),
            Self::Write(error) => Some(error),
        }
    }
}
