use core::ops::Range;
use std::borrow::Cow;
use std::collections::BTreeMap;

use xmf_webm::{Track, TrackNumber};

use super::input::{Input, InputPacket, VideoPacket};
use super::plan::{Plan, PlannedGroup};
use super::reencoder::{GroupEnd, Reencoder, Stage};
use super::writer::Output;
use super::{is_layer, report, Group, PictureBuffer, PictureEncoder, PictureFormat, Rewrite, RewriteError, Summary};
use crate::checker::checking_threads;
use crate::EncodeError;

/// Second reading of the recording, which writes the copy.
pub(super) struct Run<'a, R> {
    direct: Direct<'a, R>,
    plan: Plan,
    tracks: BTreeMap<TrackNumber, Track>,
    /// Number of groups that were started.
    started: usize,
    reencoder: Reencoder,
    done_work: u64,
    /// Pictures that the decoder never sees.
    lost_pictures: u64,
}

/// Writes each picture as soon as it is encoded.
struct Direct<'a, R> {
    rewrite: &'a mut R,
    output: Output,
}

impl<R: Rewrite> Stage for Direct<'_, R> {
    fn create_encoder(
        &mut self,
        group: &Group,
        format: &PictureFormat,
    ) -> Result<Box<dyn PictureEncoder>, EncodeError> {
        self.rewrite.create_encoder(group, format)
    }

    fn change(&mut self, picture: &mut PictureBuffer, shown: Range<u64>) {
        self.rewrite.change(picture, shown);
    }

    fn is_left_out(&mut self, picture: (&PictureBuffer, Range<u64>), last: (&PictureBuffer, Range<u64>)) -> bool {
        self.rewrite.is_left_out(picture, last)
    }

    fn write(&mut self, time_ns: u64, is_key_frame: bool, data: &[u8]) -> Result<(), RewriteError> {
        self.output.write_video(self.rewrite, time_ns, is_key_frame, data, &[])
    }

    fn hold_from(&mut self, time_ns: Option<u64>) {
        self.output.hold_from(time_ns);
    }
}

impl<'a, R: Rewrite> Run<'a, R> {
    pub(super) fn new(rewrite: &'a mut R, plan: Plan, input: &Input, output: Output) -> Self {
        Self {
            direct: Direct { rewrite, output },
            plan,
            tracks: input.tracks(),
            started: 0,
            reencoder: Reencoder::new(input.codec(), input.colors(), checking_threads()),
            done_work: 0,
            lost_pictures: 0,
        }
    }

    pub(super) fn run(mut self, input: &mut Input) -> Result<Summary, RewriteError> {
        input.read(|packet| match packet {
            InputPacket::Video(packet) => self.take_video(&packet),
            InputPacket::Other(packet) => {
                let track = self.tracks.get(&packet.frame.track);
                match track.and_then(|track| self.direct.rewrite.other_packet(track, packet)) {
                    Some(packet) => self.direct.output.write_other(packet),
                    None => Ok(()),
                }
            }
            InputPacket::Damage { lost_pictures } => {
                self.lost_pictures += lost_pictures;
                self.reencoder.lose_packets();
                Ok(())
            }
            InputPacket::OtherDamage => Ok(()),
        })?;
        if self.started != self.plan.groups.len() {
            return Err(RewriteError::InputChanged);
        }
        self.finish_group(GroupEnd::Last(self.plan.end_ns))?;
        self.direct.output.finish(self.plan.end_ns)?;
        let mut summary = self.reencoder.summary();
        summary.lost_pictures += self.lost_pictures;
        Ok(summary)
    }

    /// Returns the group of the last packet, or `None` before the first key frame.
    fn group(&self) -> Option<PlannedGroup> {
        self.plan.groups.get(self.started.checked_sub(1)?).copied()
    }

    fn take_video(&mut self, packet: &VideoPacket<'_>) -> Result<(), RewriteError> {
        if packet.is_key_frame {
            self.finish_group(GroupEnd::Next(packet.time_ns))?;
            let next = self.plan.next_group(self.started, packet.time_ns)?;
            self.started += 1;
            if !next.is_encoded {
                // After a copied group, only a key frame can follow.
                self.reencoder.end_encoder();
            }
        }
        let Some(planned) = self.group() else {
            self.lost_pictures += 1;
            return Ok(());
        };
        let Direct { rewrite, output } = &mut self.direct;
        if planned.is_encoded {
            self.reencoder
                .take(&mut self.direct, &planned.group, packet.data, packet.time_ns)?;
        } else {
            let additions = if rewrite.drops_transparency() {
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
            output.write_video(*rewrite, packet.time_ns, packet.is_key_frame, packet.data, &additions)?;
        }

        self.done_work += planned.packet_work();
        report(self.direct.rewrite, self.plan.progress(self.done_work))
    }

    /// Encodes what remains of the current group.
    fn finish_group(&mut self, end: GroupEnd) -> Result<(), RewriteError> {
        match self.group() {
            Some(planned) if planned.is_encoded => {
                self.reencoder.finish_group(&mut self.direct, &planned.group, end)?;
                if !self.direct.rewrite.keeps_encoder() {
                    self.reencoder.end_encoder();
                }
            }
            _ => self.reencoder.find_packets(),
        }
        Ok(())
    }
}
