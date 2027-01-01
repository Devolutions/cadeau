use std::io::{Read, Seek, Write};

use super::sorter::{Output, OwnedFrame};
use super::{check_is_clear, check_tracks, keep_index_style, prepare_header};
use crate::header::SegmentHeader;
use crate::mux::MuxError;
use crate::reader::{Packet, Reader};
use crate::{Attachment, ParseError, RemuxError};

/// Returns the header for a [`CopyWriter`] that writes the frames of a recording again, with changes.
///
/// It has the same tracks, texts and tags, except the tags that count what is in the file. It does not have the
/// [signatures](crate::Track::signatures), which the reader then skips.
///
/// # Errors
///
/// Fails with [`ParseError::Encoded`] when a track is compressed or encrypted, even if the reader has the key, and when the
/// input fails.
pub fn copy_header<R: Read + Seek>(reader: &mut Reader<R>) -> Result<SegmentHeader, ParseError> {
    check_is_clear(reader)?;
    check_tracks(reader)?;
    if let Some(signatures) = reader.header().signature_track() {
        reader.set_track_enabled(signatures, false);
    }
    let mut header = reader.header().clone();
    prepare_header(&mut header);
    keep_index_style(&mut header, reader)?;
    Ok(header)
}

/// Writes a changed copy of a recording, for instance with other pictures.
///
/// Unlike with a [`Muxer`](crate::Muxer), the frames can be up to one second late compared with those of the other tracks, as in
/// many files. [`hold_from`](Self::hold_from) is for those that come later than that.
#[derive(Debug)]
pub struct CopyWriter<W> {
    output: Output<W>,
}

impl<W: Write + Seek> CopyWriter<W> {
    /// Writes the start of the file. The header usually comes from [`copy_header`].
    ///
    /// # Errors
    ///
    /// Fails when the header is invalid, or when the output fails.
    pub fn new(output: W, header: SegmentHeader) -> Result<Self, MuxError> {
        let output = Output::new(output, header)?;
        Ok(Self { output })
    }

    /// Writes the files that go inside this one, before the first frame: see [`Muxer::write_attachments`](crate::Muxer::write_attachments).
    ///
    /// # Errors
    ///
    /// Fails in the same cases as the function of the muxer.
    pub fn write_attachments(
        &mut self,
        attachments: &[Attachment],
        read: impl FnMut(usize, u64, &mut [u8]) -> Result<usize, ParseError>,
    ) -> Result<(), RemuxError> {
        self.output.muxer().write_attachments(attachments, read)
    }

    /// Adds a frame. It is written later, once it is known that no earlier one comes.
    ///
    /// # Errors
    ///
    /// Fails when a frame is invalid, which can be one from before, or when the output fails.
    pub fn write(&mut self, packet: Packet<'_>) -> Result<(), MuxError> {
        let frame = packet.frame;
        self.output.push(OwnedFrame {
            track: frame.track,
            timestamp_ns: frame.timestamp_ns,
            duration_ns: packet.duration_ns,
            // Only a simple block has this flag, and it cannot have padding.
            is_keyframe: frame.is_keyframe || frame.discard_padding_ns.is_some(),
            discard_padding_ns: frame.discard_padding_ns,
            data: frame.data.to_vec(),
            additions: packet.additions.to_vec(),
            is_invisible: packet.is_invisible,
        })
    }

    /// Keeps the frames from this time on in memory, since one of this time still has to come. `None` stops this.
    pub fn hold_from(&mut self, time_ns: Option<u64>) {
        self.output.hold_from(time_ns);
    }

    /// Writes the rest of the file, whose duration is `duration_ns`, and returns the output.
    ///
    /// # Errors
    ///
    /// Fails when a frame is invalid, or when the output fails.
    pub fn finish(self, duration_ns: u64) -> Result<W, MuxError> {
        self.output.finish(duration_ns)
    }
}
