use core::ops::Range;
use std::borrow::Cow;
use std::collections::BTreeMap;

use xmf_webm::{Track, TrackNumber};

use super::input::{Input, InputPacket, VideoPacket};
use super::plan::{Plan, PlannedGroup};
use super::writer::Output;
use super::{is_layer, report, PictureBuffer, PictureEncoder, PictureFormat, Rewrite, RewriteError, Summary};
use crate::checker::checking_threads;
use crate::{Colors, DecodeError, EncodeError, Error, VideoCodec, VideoDecoder};

/// Longest time of an encoded picture, in nanoseconds: 5 hours. A longer one is encoded several times, since MP4 players do not
/// support more than 6 hours between two pictures.
const MAX_SHOWN_NS: u64 = 5 * 3600 * 1_000_000_000;

/// Longest time that is divided, in nanoseconds: 100 days. Above, it comes from damage, and would take too long.
const MAX_DIVIDED_NS: u64 = 100 * 24 * 3600 * 1_000_000_000;

/// Second reading of the recording, which writes the copy.
pub(super) struct Run<'a, R> {
    rewrite: &'a mut R,
    plan: Plan,
    tracks: BTreeMap<TrackNumber, Track>,
    output: Output,
    /// Number of groups that were started.
    started: usize,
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
    done_work: u64,
    summary: Summary,
}

struct CurrentEncoder {
    encoder: Box<dyn PictureEncoder>,
    format: PictureFormat,
    /// Time of its first picture.
    start_ns: u64,
}

impl<'a, R: Rewrite> Run<'a, R> {
    pub(super) fn new(rewrite: &'a mut R, plan: Plan, input: &Input, output: Output) -> Self {
        Self {
            rewrite,
            plan,
            tracks: input.tracks(),
            output,
            started: 0,
            codec: input.codec(),
            file_colors: input.colors(),
            decoder: VideoDecoder::new(input.codec(), checking_threads()),
            needs_key_frame: false,
            encoder: None,
            pending: None,
            changed: None,
            done_work: 0,
            summary: Summary::default(),
        }
    }

    pub(super) fn run(mut self, input: &mut Input) -> Result<Summary, RewriteError> {
        input.read(|packet| match packet {
            InputPacket::Video(packet) => self.take_video(&packet),
            InputPacket::Other(packet) => {
                let track = self.tracks.get(&packet.frame.track);
                match track.and_then(|track| self.rewrite.other_packet(track, packet)) {
                    Some(packet) => self.output.write_other(packet),
                    None => Ok(()),
                }
            }
            InputPacket::Damage { lost_pictures } => {
                self.summary.lost_pictures += lost_pictures;
                self.needs_key_frame = true;
                Ok(())
            }
        })?;
        if self.started != self.plan.groups.len() {
            return Err(RewriteError::InputChanged);
        }
        self.finish_group(None)?;
        self.output.finish(self.plan.end_ns)?;
        Ok(self.summary)
    }

    /// Returns the group of the last packet, or `None` before the first key frame.
    fn group(&self) -> Option<PlannedGroup> {
        self.plan.groups.get(self.started.checked_sub(1)?).copied()
    }

    fn take_video(&mut self, packet: &VideoPacket<'_>) -> Result<(), RewriteError> {
        if packet.is_key_frame {
            self.finish_group(Some(packet.time_ns))?;
            let next = self.plan.groups.get(self.started);
            let next = next.filter(|group| group.key_frame_ns == packet.time_ns);
            let is_encoded = next.ok_or(RewriteError::InputChanged)?.is_encoded;
            self.started += 1;
            if !is_encoded {
                // After a copied group, only a key frame can follow.
                self.encoder = None;
            }
        }
        let Some(group) = self.group() else {
            self.summary.lost_pictures += 1;
            return Ok(());
        };
        if group.is_encoded {
            self.decode(packet)?;
        } else {
            let additions = if self.rewrite.drops_transparency() {
                Cow::Owned(
                    packet
                        .additions
                        .iter()
                        .filter(|data| !is_layer(data))
                        .cloned()
                        .collect(),
                )
            } else {
                Cow::Borrowed(packet.additions)
            };
            self.output.write_video(
                self.rewrite,
                packet.time_ns,
                packet.is_key_frame,
                packet.data,
                &additions,
            )?;
        }

        self.done_work += group.packet_work();
        report(self.rewrite, self.plan.progress(self.done_work))
    }

    /// Decodes a packet, unless it needs one that is missing.
    fn decode(&mut self, packet: &VideoPacket<'_>) -> Result<(), RewriteError> {
        if self.needs_key_frame {
            // The file may not mark all the key frames.
            if !self.codec.is_key_frame(packet.data) {
                self.summary.lost_pictures += 1;
                return Ok(());
            }
            self.restart_decoder()?;
        }
        if let Err(error) = self.decoder.decode(packet.data, packet.time_ns) {
            self.summary.lost_pictures += 1;
            // An empty packet is how some encoders leave out a picture. The next ones do not need it.
            self.needs_key_frame = error != DecodeError::EmptyPacket;
        }
        self.take_pictures()
    }

    /// Takes the last pictures of the decoder, which then forgets everything.
    fn restart_decoder(&mut self) -> Result<(), RewriteError> {
        self.decoder.flush();
        self.take_pictures()?;
        self.decoder.reset().map_err(Error::Decode)?;
        self.needs_key_frame = false;
        Ok(())
    }

    /// Encodes what remains of the current group. `next_ns` is the time of the next one, if there is one.
    fn finish_group(&mut self, next_ns: Option<u64>) -> Result<(), RewriteError> {
        if self.group().is_some_and(|group| group.is_encoded) {
            self.restart_decoder()?;
            match next_ns {
                Some(next_ns) => self.replace_pending(next_ns)?,
                None => self.change_pending(self.plan.end_ns)?,
            }
            self.encode_changed()?;
            self.output.hold_from(None);
            if !self.rewrite.keeps_encoder() {
                self.encoder = None;
            }
        }
        self.needs_key_frame = false;
        Ok(())
    }

    /// Takes the pictures that the decoder has. The last one waits.
    fn take_pictures(&mut self) -> Result<(), RewriteError> {
        while let Some(picture) = self.decoder.next_picture() {
            let time_ns = picture.time_ns;
            let picture = PictureBuffer::new(&picture, self.file_colors);
            self.replace_pending(time_ns)?;
            self.pending = Some((picture, time_ns));
            let changed_ns = self.changed.as_ref().map(|(_, shown)| shown.start);
            self.output.hold_from(Some(changed_ns.unwrap_or(time_ns)));
        }
        Ok(())
    }

    /// Changes the picture that waits, unless another one has the same time: it is then never shown, and MP4 cannot have both.
    fn replace_pending(&mut self, next_ns: u64) -> Result<(), RewriteError> {
        self.pending = self.pending.take().filter(|(_, time_ns)| *time_ns != next_ns);
        self.change_pending(next_ns)
    }

    /// Changes the picture that waits, and encodes the one before it, unless it is left out. It is shown until `end_ns`.
    fn change_pending(&mut self, end_ns: u64) -> Result<(), RewriteError> {
        let Some((mut picture, time_ns)) = self.pending.take() else {
            return Ok(());
        };
        // Times can go back in a damaged file.
        let shown = time_ns..end_ns.max(time_ns.saturating_add(1));
        self.rewrite.change(&mut picture, shown.clone());

        if let Some((last, last_shown)) = &mut self.changed {
            if self
                .rewrite
                .is_left_out((&picture, shown.clone()), (last, last_shown.clone()))
            {
                // Times can go back in a damaged file.
                last_shown.end = last_shown.end.max(shown.end);
                self.summary.left_out_pictures += 1;
                return Ok(());
            }
        }
        self.encode_changed()?;
        self.changed = Some((picture, shown));
        Ok(())
    }

    /// Encodes the picture that is changed.
    fn encode_changed(&mut self) -> Result<(), RewriteError> {
        let Some((picture, shown)) = self.changed.take() else {
            return Ok(());
        };
        let Some(PlannedGroup { group, .. }) = self.group() else {
            return Ok(());
        };
        let time_ns = shown.start;
        let format = *picture.format();
        let current = self.encoder.take().filter(|current| current.format == format);
        let is_first = current.is_none();
        let current = self.encoder.insert(match current {
            Some(current) => current,
            None => CurrentEncoder {
                encoder: self.rewrite.create_encoder(&group, &format)?,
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
            self.output
                .write_video(self.rewrite, time_ns + part, packet.is_key_frame, packet.data, &[])?;
            part = part_end - start_ns;
        }
        self.summary.encoded_pictures += 1;
        Ok(())
    }
}
