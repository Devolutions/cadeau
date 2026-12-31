use core::ops::{ControlFlow, Range};
use std::fs::File;
use std::path::Path;

use xmf_webm::{check_event_list, EventListCheck, Frame};

use super::area::{is_during, regions, HiddenArea};
use super::sound::{is_silent, is_sound, SilentPacket, SoundFile};
use super::RedactError;
use crate::checker::checking_threads;
use crate::rewrite::{report, Input, InputPacket, Plan};
use crate::{
    Colors, Container, EncodeError, Error, Group, PictureBuffer, PictureEncoder, PictureFormat, Progress, RedactStyle,
    Rewrite, RewriteError, VideoDecoder,
};

/// Reads a copy and decodes the groups that the areas touch. Returns why it is not right.
///
/// This finds the groups and the times again, from the file alone.
pub(super) fn check(
    copy: &Path,
    areas: &[HiddenArea],
    silent_times: &[Range<u64>],
    progress: impl FnMut(Progress) -> ControlFlow<()>,
) -> Result<Option<RedactError>, RewriteError> {
    if !has_right_list(copy)? {
        return Ok(Some(RedactError::NotHidden));
    }
    let mut touched = Touched { areas, progress };
    let mut input = Input::open(copy)?;
    if input.is_transparent() && !areas.is_empty() {
        return Ok(Some(RedactError::NotHidden));
    }
    let plan = Plan::new(&mut input, &mut touched)?;
    let mut check = Check {
        areas,
        decoder: VideoDecoder::new(input.codec(), checking_threads()),
        file_colors: input.colors(),
        pending: None,
        is_decoding: false,
        was_applied: vec![false; areas.len()],
        is_hidden: true,
    };

    let tracks = input.tracks();
    let mut silence = SilentPacket::default();

    let mut started = 0usize;
    let mut done = 0;
    input.read(|packet| {
        let packet = match packet {
            InputPacket::Video(packet) => packet,
            InputPacket::Other(packet) => {
                let Frame { data, timestamp_ns, .. } = packet.frame;
                let sound = tracks.get(&packet.frame.track).filter(|track| is_sound(track));
                if sound.is_some_and(|track| is_silent(silent_times, SoundFile::Copy, track, timestamp_ns, data)) {
                    check.is_hidden &= silence.like(data) == Some(data);
                }
                return Ok(());
            }
            InputPacket::Damage { .. } | InputPacket::OtherDamage => return Ok(()),
        };
        if packet.is_key_frame {
            check.finish_group(packet.time_ns)?;
            started += 1;
        }
        let Some(group) = started.checked_sub(1).and_then(|index| plan.groups.get(index)) else {
            return Err(RewriteError::InputChanged);
        };
        if group.is_encoded {
            check.is_decoding = true;
            // This could show the shape of what is hidden.
            check.is_hidden &= packet.additions.is_empty();
            check.is_hidden &= check.decoder.decode(packet.data, packet.time_ns).is_ok();
            check.take_pictures();
        }
        done += group.packet_work();
        report(&mut touched, plan.progress(done))
    })?;
    check.finish_group(plan.end_ns)?;

    Ok(if !check.is_hidden {
        Some(RedactError::NotHidden)
    } else if check.was_applied.contains(&false) {
        // The end of the recording was not known before.
        Some(RedactError::InvalidTime)
    } else {
        None
    })
}

/// Tells whether the list at the end of a WebM file has no other event than the file. A text that was removed must not stay there.
fn has_right_list(copy: &Path) -> Result<bool, RewriteError> {
    let mut file = File::open(copy).map_err(Error::Open)?;
    if Container::detect(&mut file)? != Container::WebM {
        return Ok(true);
    }
    // This only reads the events, not the pictures.
    let list = check_event_list(file).map_err(Error::Webm)?;
    Ok(list != EventListCheck::Wrong)
}

struct Check<'a> {
    areas: &'a [HiddenArea],
    decoder: VideoDecoder,
    file_colors: Colors,
    /// The last picture, with its time. The next one tells how long it is shown.
    pending: Option<(PictureBuffer, u64)>,
    /// Whether the decoder got a packet of the group.
    is_decoding: bool,
    /// Whether there was a picture for each area.
    was_applied: Vec<bool>,
    is_hidden: bool,
}

impl Check<'_> {
    fn finish_group(&mut self, next_ns: u64) -> Result<(), RewriteError> {
        if !self.is_decoding {
            return Ok(());
        }
        self.is_decoding = false;
        self.decoder.flush();
        self.take_pictures();
        self.check_pending(next_ns);
        self.decoder.reset().map_err(Error::Decode)?;
        Ok(())
    }

    fn take_pictures(&mut self) {
        while let Some(picture) = self.decoder.next_picture() {
            let time_ns = picture.time_ns;
            let picture = PictureBuffer::new(&picture, self.file_colors);
            self.check_pending(time_ns);
            self.pending = Some((picture, time_ns));
        }
    }

    fn check_pending(&mut self, end_ns: u64) {
        let Some((picture, time_ns)) = self.pending.take() else {
            return;
        };
        let shown = time_ns..end_ns;
        let format = *picture.format();
        for (region, style) in regions(self.areas, &shown, (format.width, format.height)) {
            // The other styles are not safe, and cannot be recognized.
            self.is_hidden &= style != RedactStyle::Black || region.is_black(&format, picture.planes());
        }
        for (area, was_applied) in self.areas.iter().zip(&mut self.was_applied) {
            *was_applied |= is_during(&shown, &area.time);
        }
    }
}

/// Finds the groups that the areas touch.
struct Touched<'a, P> {
    areas: &'a [HiddenArea],
    progress: P,
}

impl<P: FnMut(Progress) -> ControlFlow<()>> Rewrite for Touched<'_, P> {
    fn needs_encoding(&mut self, group: &Group) -> bool {
        let shown: Range<u64> = group.start_ns..group.end_ns;
        self.areas.iter().any(|area| is_during(&shown, &area.time))
    }

    fn create_encoder(&mut self, _: &Group, _: &PictureFormat) -> Result<Box<dyn PictureEncoder>, EncodeError> {
        // Nothing is encoded here.
        Err(EncodeError::Failed)
    }

    fn progress(&mut self, progress: Progress) -> ControlFlow<()> {
        (self.progress)(progress)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // A panic is how a test fails.
mod tests {
    use std::io::Cursor;
    use std::{env, fs, process};

    use xmf_webm::{CodecId, Dimensions, Muxer, SegmentHeader, TextCue, TextKind, Track};

    use super::*;

    /// The copies that are made here never have such a list.
    #[test]
    fn a_list_with_something_else_is_refused() {
        const TEXT: &[u8] = b"an event";
        let mut header = SegmentHeader::new("test");
        header.has_event_list = true;
        let video = Track::video(CodecId::Vp8, Dimensions::new(640, 480));
        let video = header.add_track(video).unwrap();
        let events = header.add_track(Track::text(TextKind::Metadata)).unwrap();
        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
        let frame = Frame {
            track: video,
            timestamp_ns: 0,
            is_keyframe: true,
            discard_padding_ns: None,
            data: b"\x10\0\0\x9D\x01\x2A\x80\x02\xE0\x01",
        };
        muxer.write_frame(frame).unwrap();
        muxer.write_text(events, 0, None, &TextCue::new("an event")).unwrap();
        let mut file = muxer.finalize().unwrap().into_inner();

        let path = env::temp_dir().join(format!("xmf-media-{}-list", process::id()));
        let check_file = |file: &[u8]| {
            fs::write(&path, file).unwrap();
            let result = check(&path, &[], &[], |_| ControlFlow::Continue(()));
            fs::remove_file(&path).unwrap();
            result.unwrap()
        };
        assert!(check_file(&file).is_none());
        // The first one is in the block of the event, and the last one in the list.
        let position = file.windows(TEXT.len()).rposition(|bytes| bytes == TEXT).unwrap();
        file[position] = b'A';
        assert!(matches!(check_file(&file), Some(RedactError::NotHidden)));
    }
}
