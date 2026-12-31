//! Decoding of a single key frame, such as a WebP picture.

use crate::common::context::EdgeContext;
use crate::common::frame::FrameBuffer;
use crate::common::memory::filled;
use crate::common::modes::ModeGrid;
use crate::common::predict::{self, MbPosition};
use crate::decoder::bool_decoder::BoolDecoder;
use crate::decoder::header::{self, FrameHeader, FrameTag, Persistent};
use crate::decoder::modes::ModeReader;
use crate::decoder::tokens::{self, Residual};
use crate::decoder::{reconstruct, shortest_key_frame, DecoderConfig};
use crate::error::{DecodeError, Result};
use crate::frame::Plane;

/// Rows of a picture, given by [`decode_key_frame`].
#[derive(Debug, Clone, Copy)]
pub struct PictureRows<'a> {
    /// The first row, in luma samples. Always even.
    pub first: u32,
    /// The Y, U and V planes, which only have these rows. The chroma planes have half of them, rounded up.
    pub planes: [Plane<'a>; 3],
}

/// Rows of macroblocks in memory. The first ones are the last ones of the previous window.
const WINDOW: usize = 4;

/// Decodes a packet that has one key frame, without a [`Decoder`], and gives its rows from top to bottom to `on_rows`.
///
/// Only a few rows are in memory, so that this uses less memory than a [`Decoder`], and is faster when `on_rows` converts
/// the rows. The samples are the same.
///
/// This is stricter than a [`Decoder`], as libwebp is: the profile must be known, and the modes must not go past the end
/// of the first partition.
///
/// # Errors
///
/// Returns an error if the packet is not a valid key frame, is not complete, or has a frame that is not shown. `on_rows`
/// may already have taken rows.
///
/// [`Decoder`]: crate::Decoder
pub fn decode_key_frame(packet: &[u8], config: &DecoderConfig, mut on_rows: impl FnMut(PictureRows<'_>)) -> Result<()> {
    let tag = FrameTag::parse(packet).ok_or(DecodeError::Corrupt("truncated frame header"))?;
    if !tag.is_key_frame {
        return Err(DecodeError::KeyFrameRequired);
    }
    let (width, height) = header::key_frame_size(packet)?.ok_or(DecodeError::Corrupt("truncated key frame header"))?;
    if tag.version > 3 {
        return Err(DecodeError::Unsupported("unknown profile"));
    }
    if !tag.is_shown {
        return Err(DecodeError::Unsupported("frame that is not shown"));
    }
    if width == 0 || height == 0 {
        return Err(DecodeError::Corrupt("empty frame"));
    }
    if u64::from(width) * u64::from(height) > config.max_frame_pixels {
        return Err(DecodeError::FrameTooLarge { width, height });
    }
    if packet.len() < shortest_key_frame(width, height) {
        return Err(DecodeError::Corrupt("incomplete key frame"));
    }

    let data = &packet[FrameTag::KEY_FRAME_LEN..];
    if tag.first_partition_len > data.len() {
        return Err(DecodeError::Corrupt("invalid size of the first partition"));
    }
    let (first_partition, token_data) = data.split_at(tag.first_partition_len);
    let mut reader = BoolDecoder::new(first_partition);
    reader.make_strict();
    let mut persistent = Persistent::default();
    let (header, mut partitions) = FrameHeader::parse(&mut reader, Some(token_data), true, &mut persistent)?;
    for reader in &mut partitions.readers {
        reader.make_strict();
    }
    if partitions.readers[partitions.count - 1].is_starved() {
        return Err(DecodeError::Corrupt("empty last partition"));
    }
    let mut mode_reader = ModeReader::new(&mut reader, true, &mut persistent);

    let (mb_cols, mb_rows) = (width.div_ceil(16) as usize, height.div_ceil(16) as usize);
    let window = WINDOW.min(mb_rows);
    let mut frame = FrameBuffer::with_border(mb_cols, window, 8).ok_or(DecodeError::OutOfMemory)?;
    let mut modes = ModeGrid::new(mb_cols, window).ok_or(DecodeError::OutOfMemory)?;
    let mut above_contexts = filled(EdgeContext::default(), mb_cols).ok_or(DecodeError::OutOfMemory)?;
    // Always empty between two macroblocks. Its size makes it slow to move.
    let mut residual = Residual::default();
    // The macroblock row at the start of the window.
    let mut window_start = 0;
    // Rows of macroblocks that are complete, after the loop filter.
    let mut complete = 0;
    // Luma rows already given.
    let mut given = 0;

    predict::fill_above_frame(&mut frame);
    for mb_row in 0..mb_rows {
        if mb_row - window_start == WINDOW {
            // The loop filter changes the end of the row above, and intra prediction uses it. Its second half was not given.
            let distance = complete - 1 - window_start;
            let kept = WINDOW - distance;
            frame.move_up(distance, kept);
            modes.move_up(distance, kept);
            window_start += distance;
        }
        let row = mb_row - window_start;
        mode_reader.read_row(&mut modes, row, window, mb_cols);
        if mode_reader.is_starved() {
            return Err(DecodeError::Corrupt("incomplete modes"));
        }

        let reader = &mut partitions.readers[mb_row % partitions.count];
        let mut left_context = EdgeContext::default();
        predict::fill_left_of_row(&mut frame, row);
        for (col, above_context) in above_contexts.iter_mut().enumerate() {
            let info = modes.get_mut(modes.index(row, col));
            let has_y2 = !info.mode.is_4x4();
            let mut has_residual = false;
            if info.skip_coeff {
                above_context.reset(has_y2);
                left_context.reset(has_y2);
            } else {
                has_residual = tokens::read_residual(
                    reader,
                    mode_reader.coef_probs(),
                    &header.dequantizers[usize::from(info.segment_id)],
                    has_y2,
                    above_context,
                    &mut left_context,
                    &mut residual,
                );
                info.skip_coeff = !has_residual;
            }
            let position = MbPosition { row, col };
            reconstruct::predict_intra(&mut frame, position, info, has_residual.then_some(&mut residual));
            if has_residual {
                reconstruct::add_residual(&mut frame, position, info.mode, &mut residual);
            }
        }
        if reader.is_starved() {
            return Err(DecodeError::Corrupt("incomplete coefficients"));
        }
        predict::extend_right_of_row(&mut frame, row);

        let is_last = mb_row + 1 == mb_rows;
        if let Some(filter) = &header.loop_filter {
            // The filter is one row late, because intra prediction uses samples that are not filtered.
            let ready = if is_last { mb_rows } else { mb_row };
            for row in complete - window_start..ready - window_start {
                filter.filter_rows(&mut frame, row, [modes.row(row)]);
            }
            complete = ready;
        } else {
            complete = mb_row + 1;
        }

        let end = if is_last {
            height as usize
        } else if header.loop_filter.is_some() {
            // The next filter changes up to 3 samples above the macroblocks, in luma and in chroma.
            (complete * 16).saturating_sub(8)
        } else {
            complete * 16
        };
        if end > given {
            on_rows(picture_rows(&frame, window_start * 16, given, end, width));
            given = end;
        }
    }
    Ok(())
}

/// The luma rows from `start` to `end`, with their chroma. The first row of `frame` is `window_start`.
fn picture_rows(frame: &FrameBuffer, window_start: usize, start: usize, end: usize, width: u32) -> PictureRows<'_> {
    let plane = |p: usize, scale: usize| {
        let buffer = &frame.planes[p];
        let rows = end.div_ceil(scale) - start / scale;
        let width = width.div_ceil(scale as u32);
        let first = buffer.at(0, (start - window_start) / scale);
        let len = (rows - 1) * buffer.stride + width as usize;
        Plane::new(&buffer.data[first..][..len], buffer.stride, width, rows as u32)
    };
    PictureRows {
        first: start as u32,
        planes: [plane(0, 1), plane(1, 2), plane(2, 2)],
    }
}
