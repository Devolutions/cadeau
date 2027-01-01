//! What the caller chooses, for the whole stream and for each frame.

use crate::encoder::config::{ColorDescription, Complexity, EntropyCoding};

/// Settings of a [`DesktopEncoder`].
///
/// [`DesktopEncoder`]: crate::DesktopEncoder
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct DesktopConfig {
    /// Width of the frames, in pixels. An odd width loses its last column.
    pub width: u32,
    /// Height of the frames, in pixels. An odd height loses its last row.
    pub height: u32,
    /// Largest number of frames per second, from 1 to 60. A frame of average size has the bits of this part of a second.
    pub frame_rate: f32,
    /// Number of bits per second that the connection can carry, or 0 for a fixed quality: everything that changes then has
    /// the quantizer `min_quantizer` at once, unless `max_frame_size` limits the frame. The level of the stream depends on
    /// the bitrate that the encoder starts with. With 0, it only depends on the size and the frame rate.
    pub bitrate: u32,
    /// Largest size of a frame, in bytes, or `None` for an eighth of a second of the bitrate, and for no limit without a
    /// bitrate.
    ///
    /// What does not fit is in the next frames. The limit is lower while the connection still has to carry the previous
    /// frames, so that `bitrate` is never exceeded for long. A key frame can be larger if the limit is below about 12 bits for each
    /// macroblock of 16x16 pixels.
    pub max_frame_size: Option<usize>,
    /// Largest size of a slice in bytes, with its start code, or `None` for no limit. It is at least 1000.
    pub max_slice_size: Option<usize>,
    /// Quantizer of the best quality, from 12 to 51. What does not change gets this quality after a few frames.
    pub min_quantizer: u8,
    /// Quantizer of the lowest quality, up to 51. A frame that is still too large is divided.
    pub max_quantizer: u8,
    /// Speed against size.
    pub complexity: Complexity,
    /// Entropy coding. The stream has the Constrained Baseline profile, or the Main profile with
    /// [`EntropyCoding::Cabac`], which makes the frames smaller.
    pub entropy_coding: EntropyCoding,
    /// Largest number of threads, which work on the same frame. The packets depend on this number, but not on the speed
    /// of the threads.
    pub threads: u32,
    /// Whether the stream has two views in turn, see [`View`].
    pub two_views: bool,
    /// Number of frames of a refresh, see [`FrameOptions::refresh`].
    pub refresh_frames: u32,
    /// Colors of the samples, or `None` to not write them.
    pub color: Option<ColorDescription>,
}

impl DesktopConfig {
    /// Default settings for frames of this size.
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            frame_rate: 30.0,
            bitrate: 10_000_000,
            max_frame_size: None,
            max_slice_size: None,
            min_quantizer: 22,
            max_quantizer: 44,
            complexity: Complexity::Low,
            entropy_coding: EntropyCoding::Cavlc,
            threads: 1,
            two_views: false,
            refresh_frames: 30,
            color: None,
        }
    }
}

/// A part of the picture, in pixels. What is outside the picture is ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Area {
    /// First column.
    pub left: u32,
    /// First row.
    pub top: u32,
    /// Number of columns.
    pub width: u32,
    /// Number of rows.
    pub height: u32,
}

/// A part of the picture that is a copy of another part of the previous one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MovedArea {
    /// The column and the row where it was.
    pub from: [u32; 2],
    /// Where it is now.
    pub to: Area,
}

/// A part of the picture with another quality.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AreaQuality {
    /// The part of the picture. Each macroblock that it touches has this quality.
    pub area: Area,
    /// What is added to the quantizer: a negative number for a better quality.
    pub quantizer_offset: i8,
}

/// One of the two pictures of a stream with 4:4:4 colors in two pictures of 4:2:0, as remote desktops do.
///
/// Each view only refers to the pictures of the same view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum View {
    /// The luma, with a part of the colors.
    #[default]
    Main,
    /// The rest of the colors.
    Auxiliary,
}

/// What the caller knows about a frame, and what it wants. All of it is optional.
#[derive(Debug, Clone, Copy, Default)]
#[non_exhaustive]
pub struct FrameOptions<'a> {
    /// Encodes a key frame. It is not larger than the other frames: its quality is lower, and the next frames improve it.
    pub key_frame: bool,
    /// Starts to encode the whole picture again without any reference to the past, a part in each frame. A decoder can
    /// start at such a frame, and has the right picture at the end. A stream with two views gets key frames instead.
    pub refresh: bool,
    /// The areas that are not the same as in the previous image of this view, or `None` if this is not known. The encoder
    /// does not look at the rest: if it changed too, the decoder gets it later.
    pub changed: Option<&'a [Area]>,
    /// Areas that moved since the previous image. The encoder checks them, so they may be wrong.
    pub moved: &'a [MovedArea],
    /// Areas where nothing is like in the previous image, such as a window that opens. The encoder then searches less, so a
    /// wrong area makes the packet larger. What did not change is ignored. For the auxiliary view, this comes from
    /// [`DesktopPacket::new_content`] of the main one, which shows it better.
    ///
    /// [`DesktopPacket::new_content`]: crate::DesktopPacket::new_content
    pub new_content: &'a [Area],
    /// Areas with another quality.
    pub quality: &'a [AreaQuality],
    /// The view of the image, for a stream with two of them.
    pub view: View,
    /// Gives a packet even if there is nothing to send. It is then very small, and the picture stays the same.
    pub always: bool,
}
