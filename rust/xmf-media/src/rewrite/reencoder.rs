use core::ops::Range;

use super::{Group, PictureBuffer, PictureEncoder, PictureFormat, RewriteError, Summary};
use crate::{Colors, DecodeError, EncodeError, Error, VideoCodec, VideoDecoder};

/// Longest time of an encoded picture, in nanoseconds: 5 hours. A longer one is encoded several times, since MP4 players do not
/// support more than 6 hours between two pictures.
const MAX_SHOWN_NS: u64 = 5 * 3600 * 1_000_000_000;

/// Longest time that is divided, in nanoseconds: 100 days. Above, it comes from damage, and would take too long.
const MAX_DIVIDED_NS: u64 = 100 * 24 * 3600 * 1_000_000_000;

/// What a [`Reencoder`] needs, and where its packets go.
pub(super) trait Stage {
    fn create_encoder(&mut self, group: &Group, format: &PictureFormat)
        -> Result<Box<dyn PictureEncoder>, EncodeError>;

    /// Changes a picture before it is encoded.
    fn change(&mut self, _picture: &mut PictureBuffer, _shown: Range<u64>) {}

    /// Tells whether to leave out a picture. The last one then stays.
    fn is_left_out(&mut self, _picture: (&PictureBuffer, Range<u64>), _last: (&PictureBuffer, Range<u64>)) -> bool {
        false
    }

    /// Takes an encoded picture.
    fn write(&mut self, time_ns: u64, is_key_frame: bool, data: &[u8]) -> Result<(), RewriteError>;

    /// Tells that a picture of this time still has to come, so that the other tracks wait for it.
    fn hold_from(&mut self, time_ns: Option<u64>);
}

/// Until when the last picture of a group is shown.
#[derive(Debug, Clone, Copy)]
pub(super) enum GroupEnd {
    /// The next group starts.
    Next(u64),
    /// The recording ends.
    Last(u64),
}

/// Decodes the packets of the groups that follow each other, and encodes their pictures.
pub(super) struct Reencoder {
    codec: VideoCodec,
    file_colors: Colors,
    /// Without the colors of the file, since the format must have those of the stream.
    decoder: VideoDecoder,
    /// Whether something is missing since the last key frame, so that the next packets would give wrong pictures.
    needs_key_frame: bool,
    encoder: Option<CurrentEncoder>,
    /// The last picture, with its time. The next one tells how long it is shown.
    pending: Option<(PictureBuffer, u64)>,
    /// The picture before it, which is changed, with the time when it is shown. It stays longer if the next ones are left out.
    changed: Option<(PictureBuffer, Range<u64>)>,
    summary: Summary,
}

struct CurrentEncoder {
    encoder: Box<dyn PictureEncoder>,
    format: PictureFormat,
    /// Time of its first picture.
    start_ns: u64,
}

impl Reencoder {
    /// `file_colors` are the colors that the file tells.
    pub(super) fn new(codec: VideoCodec, file_colors: Colors, decoder_threads: usize) -> Self {
        Self {
            codec,
            file_colors,
            decoder: VideoDecoder::new(codec, decoder_threads),
            needs_key_frame: false,
            encoder: None,
            pending: None,
            changed: None,
            summary: Summary::default(),
        }
    }

    /// Returns what was done so far.
    pub(super) fn summary(&self) -> Summary {
        self.summary
    }

    /// Tells that packets of the current group are missing.
    pub(super) fn lose_packets(&mut self) {
        self.needs_key_frame = true;
    }

    /// Tells that the next packet needs none of those that are missing.
    pub(super) fn find_packets(&mut self) {
        self.needs_key_frame = false;
    }

    /// Makes the next picture start with a new encoder.
    pub(super) fn end_encoder(&mut self) {
        self.encoder = None;
    }

    /// Decodes a packet, unless it needs one that is missing, and encodes the pictures that are complete.
    pub(super) fn take(
        &mut self,
        stage: &mut impl Stage,
        group: &Group,
        data: &[u8],
        time_ns: u64,
    ) -> Result<(), RewriteError> {
        if self.needs_key_frame {
            // The file may not mark all the key frames.
            if !self.codec.is_key_frame(data) {
                self.summary.lost_pictures += 1;
                return Ok(());
            }
            self.restart_decoder(stage, group)?;
        }
        if let Err(error) = self.decoder.decode(data, time_ns) {
            self.summary.lost_pictures += 1;
            // An empty packet is how some encoders leave out a picture. The next ones do not need it.
            self.needs_key_frame = error != DecodeError::EmptyPacket;
        }
        self.take_pictures(stage, group)
    }

    /// Encodes what remains of a group.
    pub(super) fn finish_group(
        &mut self,
        stage: &mut impl Stage,
        group: &Group,
        end: GroupEnd,
    ) -> Result<(), RewriteError> {
        self.restart_decoder(stage, group)?;
        match end {
            GroupEnd::Next(next_ns) => self.replace_pending(stage, group, next_ns)?,
            GroupEnd::Last(end_ns) => self.change_pending(stage, group, end_ns)?,
        }
        self.encode_changed(stage, group)?;
        stage.hold_from(None);
        Ok(())
    }

    /// Takes the last pictures of the decoder, which then forgets everything.
    fn restart_decoder(&mut self, stage: &mut impl Stage, group: &Group) -> Result<(), RewriteError> {
        self.decoder.flush();
        self.take_pictures(stage, group)?;
        self.decoder.reset().map_err(Error::Decode)?;
        self.needs_key_frame = false;
        Ok(())
    }

    /// Takes the pictures that the decoder has. The last one waits.
    fn take_pictures(&mut self, stage: &mut impl Stage, group: &Group) -> Result<(), RewriteError> {
        while let Some(picture) = self.decoder.next_picture() {
            let time_ns = picture.time_ns;
            let picture = PictureBuffer::new(&picture, self.file_colors);
            self.replace_pending(stage, group, time_ns)?;
            self.pending = Some((picture, time_ns));
            let changed_ns = self.changed.as_ref().map(|(_, shown)| shown.start);
            stage.hold_from(Some(changed_ns.unwrap_or(time_ns)));
        }
        Ok(())
    }

    /// Changes the picture that waits, unless another one has the same time: it is then never shown, and MP4 cannot have both.
    fn replace_pending(&mut self, stage: &mut impl Stage, group: &Group, next_ns: u64) -> Result<(), RewriteError> {
        self.pending = self.pending.take().filter(|(_, time_ns)| *time_ns != next_ns);
        self.change_pending(stage, group, next_ns)
    }

    /// Changes the picture that waits, and encodes the one before it, unless it is left out. It is shown until `end_ns`.
    fn change_pending(&mut self, stage: &mut impl Stage, group: &Group, end_ns: u64) -> Result<(), RewriteError> {
        let Some((mut picture, time_ns)) = self.pending.take() else {
            return Ok(());
        };
        // Times can go back in a damaged file.
        let shown = time_ns..end_ns.max(time_ns.saturating_add(1));
        stage.change(&mut picture, shown.clone());

        if let Some((last, last_shown)) = &mut self.changed {
            if stage.is_left_out((&picture, shown.clone()), (last, last_shown.clone())) {
                // Times can go back in a damaged file.
                last_shown.end = last_shown.end.max(shown.end);
                self.summary.left_out_pictures += 1;
                return Ok(());
            }
        }
        self.encode_changed(stage, group)?;
        self.changed = Some((picture, shown));
        Ok(())
    }

    /// Encodes the picture that is changed.
    fn encode_changed(&mut self, stage: &mut impl Stage, group: &Group) -> Result<(), RewriteError> {
        let Some((picture, shown)) = self.changed.take() else {
            return Ok(());
        };
        let time_ns = shown.start;
        let format = *picture.format();
        let current = self.encoder.take().filter(|current| current.format == format);
        let is_first = current.is_none();
        let current = self.encoder.insert(match current {
            Some(current) => current,
            None => CurrentEncoder {
                encoder: stage.create_encoder(group, &format)?,
                format,
                start_ns: time_ns,
            },
        });
        let start_ns = shown.start.saturating_sub(current.start_ns);
        let end_ns = start_ns.saturating_add(shown.end - shown.start);
        let max_shown_ns = if end_ns - start_ns > MAX_DIVIDED_NS {
            u64::MAX
        } else {
            MAX_SHOWN_NS
        };
        let mut part = 0;
        while part < end_ns - start_ns {
            let part_start = start_ns + part;
            let part_end = end_ns.min(part_start.saturating_add(max_shown_ns));
            let packet = current.encoder.encode(&picture, part_start..part_end)?;
            if is_first && part == 0 && !packet.is_key_frame {
                // Players would need pictures from before.
                return Err(EncodeError::Failed.into());
            }
            stage.write(time_ns + part, packet.is_key_frame, packet.data)?;
            part = part_end - start_ns;
        }
        self.summary.encoded_pictures += 1;
        Ok(())
    }
}
