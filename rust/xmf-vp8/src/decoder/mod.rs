//! The decoder.

pub(crate) mod bool_decoder;
mod header;
mod key_frame;
mod modes;
mod reconstruct;
mod threads;
mod tokens;

use core::fmt;
use core::ops::Range;

use crate::common::context::EdgeContext;
use crate::common::frame::FrameBuffer;
use crate::common::memory::filled;
use crate::common::modes::{ModeGrid, RefFrame};
use crate::common::predict::{self, MbPosition, MotionConfig};
use crate::common::workers::MAX_THREADS;
use crate::common::HAS_THREADS;
use crate::decoder::bool_decoder::BoolDecoder;
use crate::decoder::header::{FrameHeader, FrameTag, Persistent, RefUpdate, TokenPartitions};
use crate::decoder::modes::ModeReader;
use crate::decoder::threads::{DecoderThreads, FrameInput};
use crate::decoder::tokens::{Residual, RowReader};
use crate::error::{DecodeError, Result};
use crate::frame::Frame;

pub use key_frame::{decode_key_frame, PictureRows};

/// Settings of a [`Decoder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecoderConfig {
    /// Largest number of pixels of a frame. Larger frames give [`DecodeError::FrameTooLarge`].
    ///
    /// This limits the memory that a small malicious packet can make the decoder use: about 7 bytes per pixel. The
    /// default is 35 651 584, enough for 8192x4352. Whatever the limit is, larger frames than this default are refused
    /// without using memory if their packet is too short to be complete.
    pub max_frame_pixels: u64,
    /// Largest number of threads. More than 8 count as 8, and 0 as 1. Small frames use fewer. The default is 1.
    ///
    /// The frames do not depend on it.
    pub threads: u32,
}

impl DecoderConfig {
    /// Default value of [`max_frame_pixels`](Self::max_frame_pixels).
    pub const DEFAULT_MAX_FRAME_PIXELS: u64 = 35_651_584;
}

impl Default for DecoderConfig {
    fn default() -> Self {
        Self {
            max_frame_pixels: Self::DEFAULT_MAX_FRAME_PIXELS,
            threads: 1,
        }
    }
}

/// Decodes a VP8 stream.
///
/// ```
/// use xmf_vp8::{DecodeError, Decoder, DecoderConfig};
///
/// let mut decoder = Decoder::new(DecoderConfig::default());
/// // An inter frame cannot be the first one.
/// assert_eq!(decoder.decode(&[0x11, 0, 0]), Err(DecodeError::KeyFrameRequired));
/// assert!(decoder.next_frame().is_none());
/// ```
#[derive(Default)]
pub struct Decoder {
    config: DecoderConfig,
    /// Size in the last complete start of a key frame, even if it is not valid.
    announced_size: (u32, u32),
    /// `None` until the first valid start of a key frame.
    stream: Option<Stream>,
}

impl Decoder {
    /// Creates a decoder that waits for a key frame.
    pub fn new(config: DecoderConfig) -> Self {
        Self {
            config,
            ..Self::default()
        }
    }

    /// Decodes a packet, which has one frame. Then [`next_frame`](Self::next_frame) gives the frame if it is shown.
    ///
    /// # Errors
    ///
    /// Returns an error if the packet is not a valid frame. The next packets can still be decoded, as with libvpx:
    ///
    /// - Until a key frame is decoded, the other frames give [`DecodeError::KeyFrameRequired`].
    /// - Later, the next frames use what was decoded before the error, so that they can have wrong pictures until the
    ///   next key frame.
    ///
    /// Damaged data does not always give an error. The format has no checksum, and data that ends too early is read as
    /// if zeros followed.
    pub fn decode(&mut self, packet: &[u8]) -> Result<()> {
        if let Some(stream) = &mut self.stream {
            stream.is_taken = false;
        }
        if packet.is_empty() {
            return Err(DecodeError::EmptyPacket);
        }
        if let Some((width, height)) = header::key_frame_size(packet)? {
            let has_new_size = self.announced_size != (width, height);
            self.announced_size = (width, height);
            if width == 0 || height == 0 {
                return Err(DecodeError::Corrupt("empty frame"));
            }
            if has_new_size {
                if let Err(error) = self.resize(width, height, packet.len()) {
                    // Nothing can be decoded with the buffers of the previous size.
                    self.announced_size = (0, 0);
                    self.stream = None;
                    return Err(error);
                }
            }
        }
        let stream = self.stream.as_mut().ok_or(DecodeError::KeyFrameRequired)?;
        stream.decode(packet)
    }

    /// The frame of the last packet, or `None` if it is not shown or if it was already returned.
    ///
    /// If the last packet gave an error, this can still return the frame of an earlier packet.
    pub fn next_frame(&mut self) -> Option<&Frame> {
        self.stream.as_mut()?.next_frame()
    }

    /// The frame that [`next_frame`](Self::next_frame) returned after the last packet, or `None` if it returned none.
    pub fn last_frame(&self) -> Option<&Frame> {
        self.stream.as_ref()?.last_frame()
    }

    /// Allocates the buffers for a key frame with a new size, in a packet of `packet_len` bytes.
    fn resize(&mut self, width: u32, height: u32, packet_len: usize) -> Result<()> {
        let pixels = u64::from(width) * u64::from(height);
        if pixels > self.config.max_frame_pixels {
            return Err(DecodeError::FrameTooLarge { width, height });
        }
        if pixels > DecoderConfig::DEFAULT_MAX_FRAME_PIXELS && packet_len < shortest_key_frame(width, height) {
            return Err(DecodeError::Corrupt("incomplete large key frame"));
        }
        let buffers = Buffers::new(width, height, self.config.threads).ok_or(DecodeError::OutOfMemory)?;
        match &mut self.stream {
            Some(stream) => stream.buffers = buffers,
            None => self.stream = Some(Stream::new(buffers)),
        }
        Ok(())
    }
}

/// A number of bytes that no complete key frame of this size is below.
///
/// The probabilities of the modes are fixed in key frames. The most probable modes of a macroblock need 1.67 bits: 0.82
/// for the luma, without the modes of its blocks, and 0.85 for the chroma. This counts 1.5 bits.
fn shortest_key_frame(width: u32, height: u32) -> usize {
    let mbs = width.div_ceil(16) as usize * height.div_ceil(16) as usize;
    mbs * 3 / 16
}

impl fmt::Debug for Decoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Decoder")
            .field("config", &self.config)
            .field("announced_size", &self.announced_size)
            .finish_non_exhaustive()
    }
}

/// What depends on the size of the frames.
struct Buffers {
    mb_cols: usize,
    mb_rows: usize,
    /// The three reference frames, which can be the same one, and a free one for the next frame.
    frames: [Frame; 4],
    last: usize,
    golden: usize,
    alt_ref: usize,
    /// The frame that [`Stream::next_frame`] returns.
    shown: usize,
    modes: ModeGrid,
    /// Above the current macroblock, by column.
    above_contexts: Vec<EdgeContext>,
    /// `None` if there is only one thread.
    threads: Option<DecoderThreads>,
}

/// Number of threads for a frame. With fewer macroblocks for each one, starting the threads takes longer than they save.
fn threads(max_threads: u32, macroblocks: usize) -> usize {
    const MBS_PER_THREAD: usize = 300;

    if !HAS_THREADS {
        return 1;
    }
    (max_threads as usize)
        .min(macroblocks / MBS_PER_THREAD)
        .clamp(1, MAX_THREADS)
}

impl Buffers {
    /// Returns `None` if there is not enough memory.
    fn new(width: u32, height: u32, max_threads: u32) -> Option<Self> {
        let (mb_cols, mb_rows) = (width.div_ceil(16) as usize, height.div_ceil(16) as usize);
        let frame = || Frame::new(width, height);
        let threads = threads(max_threads, mb_cols * mb_rows);
        Some(Self {
            mb_cols,
            mb_rows,
            frames: [frame()?, frame()?, frame()?, frame()?],
            last: 1,
            golden: 2,
            alt_ref: 3,
            shown: 0,
            modes: ModeGrid::new(mb_cols, mb_rows)?,
            above_contexts: filled(EdgeContext::default(), mb_cols)?,
            threads: if threads > 1 {
                Some(DecoderThreads::new(mb_cols, threads)?)
            } else {
                None
            },
        })
    }

    /// Index of a frame that is not a reference.
    fn free_frame(&self) -> usize {
        (0..self.frames.len())
            .find(|index| ![self.last, self.golden, self.alt_ref].contains(index))
            .unwrap_or_default() // Never happens: there are more frames than references.
    }

    /// Updates the references after the frame at `new` was decoded. Returns whether the header asked something valid.
    fn update_references(&mut self, new: usize, header: &FrameHeader) -> bool {
        // The order matters: golden can take the new alt-ref.
        self.alt_ref = match header.alt_ref_update {
            RefUpdate::Keep | RefUpdate::Refresh => self.alt_ref,
            RefUpdate::CopyLast => self.last,
            RefUpdate::CopyOther => self.golden,
            // This is what libvpx does too.
            RefUpdate::Invalid => 0,
        };
        self.golden = match header.golden_update {
            RefUpdate::Keep => self.golden,
            RefUpdate::Refresh => new,
            RefUpdate::CopyLast => self.last,
            RefUpdate::CopyOther => self.alt_ref,
            RefUpdate::Invalid => 0,
        };
        if header.alt_ref_update == RefUpdate::Refresh {
            self.alt_ref = new;
        }
        if header.must_refresh_last {
            self.last = new;
        }
        self.shown = new;
        ![header.golden_update, header.alt_ref_update].contains(&RefUpdate::Invalid)
    }

    /// Decodes all macroblocks to `frame`.
    fn decode_macroblocks<'data>(
        &mut self,
        frame: &mut FrameBuffer,
        tag: FrameTag,
        header: &FrameHeader,
        mut mode_reader: ModeReader<'_, 'data>,
        partitions: &mut TokenPartitions<'data>,
    ) {
        let (mb_rows, mb_cols) = (self.mb_rows, self.mb_cols);
        let motion_config = MotionConfig {
            interpolation: tag.interpolation(),
            has_full_pixel_chroma: tag.has_full_pixel_chroma(),
        };
        // In the order of `RefFrame`. Intra macroblocks do not use the first one.
        let references = [self.last, self.last, self.golden, self.alt_ref].map(|index| &self.frames[index].buffer);
        self.above_contexts.fill(EdgeContext::default());
        if let Some(threads) = self.threads.as_mut().filter(|_| HAS_THREADS) {
            let input = FrameInput {
                header,
                motion_config,
                references,
                mode_reader,
                partitions,
                above_contexts: &mut self.above_contexts,
            };
            threads.decode(input, &mut self.modes, frame);
            frame.extend();
            return;
        }

        let coef_probs = mode_reader.coef_probs();
        for row in 0..mb_rows {
            mode_reader.read_row(&mut self.modes, row, mb_rows, mb_cols);
        }
        // Always empty between two macroblocks. Its size makes it slow to move.
        let mut residual = Residual::default();
        predict::fill_above_frame(frame);
        for row in 0..mb_rows {
            let mut reader = RowReader::new(partitions.of_row(row), coef_probs, &header.dequantizers);
            predict::fill_left_of_row(frame, row);
            // Macroblocks to copy from a reference frame, together because this is faster.
            let mut copies = (RefFrame::Last, 0..0);
            let copy = |frame: &mut FrameBuffer, (ref_frame, cols): &(RefFrame, Range<usize>)| {
                predict::copy_macroblocks(frame, references[*ref_frame as usize], row, cols);
            };
            let infos = self.modes.row_mut(row).iter_mut();
            for (col, (info, above_context)) in infos.zip(&mut self.above_contexts).enumerate() {
                let has_residual = reader.read(info, above_context, &mut residual);
                if info.is_copy() && !has_residual {
                    if copies.0 != info.ref_frame || copies.1.end != col {
                        copy(frame, &copies);
                        copies = (info.ref_frame, col..col);
                    }
                    copies.1.end = col + 1;
                    continue;
                }
                if info.ref_frame == RefFrame::Intra {
                    // The prediction uses the macroblock on the left.
                    copy(frame, &copies);
                    copies.1 = 0..0;
                }
                reconstruct::reconstruct(
                    frame,
                    references[info.ref_frame as usize],
                    MbPosition { row, col },
                    info,
                    motion_config,
                    (mb_rows, mb_cols),
                    has_residual.then_some(&mut residual),
                );
            }
            copy(frame, &copies);
            predict::extend_right_of_row(frame, row);

            // The filter is one row late, because intra prediction uses samples that are not filtered.
            if let Some(filter) = &header.loop_filter {
                if row > 0 {
                    filter.filter_rows(frame, row - 1, [self.modes.row(row - 1)]);
                }
                if row + 1 == mb_rows {
                    filter.filter_rows(frame, row, [self.modes.row(row)]);
                }
            }
        }
        frame.extend();
    }
}

/// State of a stream.
struct Stream {
    buffers: Buffers,
    persistent: Persistent,
    has_key_frame: bool,
    /// Whether the last frame asks to be shown.
    is_shown: bool,
    /// Whether there is a frame that was not returned yet.
    is_ready: bool,
    /// Whether the frame of the last packet was returned.
    is_taken: bool,
}

impl Stream {
    fn new(buffers: Buffers) -> Self {
        Self {
            buffers,
            persistent: Persistent::default(),
            has_key_frame: false,
            is_shown: false,
            is_ready: false,
            is_taken: false,
        }
    }

    fn next_frame(&mut self) -> Option<&Frame> {
        if !self.is_ready || !self.is_shown {
            return None;
        }
        self.is_ready = false;
        self.is_taken = true;
        Some(&self.buffers.frames[self.buffers.shown])
    }

    fn last_frame(&self) -> Option<&Frame> {
        self.is_taken.then(|| &self.buffers.frames[self.buffers.shown])
    }

    fn decode(&mut self, packet: &[u8]) -> Result<()> {
        let tag = FrameTag::parse(packet).ok_or(DecodeError::Corrupt("truncated frame header"))?;
        self.is_shown = tag.is_shown;
        if tag.first_partition_len > packet.len() {
            return Err(DecodeError::Corrupt("invalid size of the first partition"));
        }
        let header_len = if tag.is_key_frame {
            if packet.len() < FrameTag::KEY_FRAME_LEN {
                if packet.len() > FrameTag::LEN + 3 {
                    header::check_start_code(&packet[FrameTag::LEN..])?;
                }
                return Err(DecodeError::Corrupt("truncated key frame header"));
            }
            FrameTag::KEY_FRAME_LEN
        } else {
            FrameTag::LEN
        };
        if !self.has_key_frame && !tag.is_key_frame {
            return Err(DecodeError::KeyFrameRequired);
        }

        let data = &packet[header_len..];
        // libvpx does not stop at the end of the first partition either.
        let mut reader = BoolDecoder::new(data);
        let token_data = data.get(tag.first_partition_len..);
        let (header, mut partitions) =
            FrameHeader::parse(&mut reader, token_data, tag.is_key_frame, &mut self.persistent)?;

        let modes = ModeReader::new(&mut reader, tag.is_key_frame, &mut self.persistent);

        let new = self.buffers.free_frame();
        let mut frame = core::mem::take(&mut self.buffers.frames[new]);
        self.buffers
            .decode_macroblocks(&mut frame.buffer, tag, &header, modes, &mut partitions);
        self.buffers.frames[new] = frame;

        if !self.has_key_frame {
            if partitions.is_past_end(self.buffers.mb_rows) || reader.is_past_end() {
                return Err(DecodeError::Corrupt("incomplete first key frame"));
            }
            self.has_key_frame = true;
        }
        if self.buffers.update_references(new, &header) {
            self.is_ready = true;
        }
        if let Some(probs) = header.saved_probs {
            self.persistent.probs = *probs;
        }
        Ok(())
    }
}
