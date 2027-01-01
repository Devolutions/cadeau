//! Makes WebM files from Matroska files.

use std::io::{Read, Seek, Write};

use super::sorter::{Output, OwnedFrame};
use super::{copy_encrypted, enable_tracks, ignore_damage, keep_index_style, prepare_header, retarget};
use crate::header::{CodecId, SegmentHeader, Track, TrackNumber};
use crate::metadata::TagTarget;
use crate::reader::{AnyReader, Reader};
use crate::remux::{LeftOutTrack, RemuxError};
use crate::srt;
use crate::text::{TextCue, TextKind};

/// What to do with a video or audio track that a WebM file cannot have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UnsupportedTracks {
    /// Fail, and write nothing.
    #[default]
    Refuse,
    /// Copy the other tracks.
    LeaveOut,
}

/// Writes a recording again as a WebM file, without encoding it again. Returns the output, and the tracks that were left out.
///
/// This is for Matroska files that have the codecs of WebM. The reader should be [`Reader::new_matroska`], or else the texts in
/// SRT and in the WebVTT of Matroska are left out, and it can have a [`ZlibDecoder`](crate::ZlibDecoder).
///
/// - SRT subtitles become WebVTT ones. They keep their times, and the tags for bold, italic and underlined text. Other tags, such
///   as those for colors and positions, are removed.
/// - The WebVTT of Matroska is stored as in WebM files. Its styles are lost.
/// - Text tracks in other formats and attachments are always left out. Only the tracks are listed.
/// - Chapters and tags are kept, except the tags that count what is in the file.
/// - The frames of encrypted tracks are copied as they are.
///
/// This changes the position of the reader, and which of its tracks are enabled.
///
/// # Errors
///
/// - [`RemuxError::Unsupported`] when a video or audio track has another codec, or is stored in a way that this crate cannot
///   read, unless `unsupported` allows to leave it out.
/// - [`RemuxError::NothingToCopy`] when there is no video or audio left, or no frame.
/// - [`RemuxError::Parse`] when the input fails, and [`RemuxError::Mux`] when the output does.
pub fn convert_to_webm<R: Read + Seek, W: Write + Seek>(
    reader: &mut Reader<R>,
    output: W,
    unsupported: UnsupportedTracks,
) -> Result<(W, Vec<LeftOutTrack>), RemuxError> {
    Plan::new(reader, unsupported)?.write(reader, output)
}

/// Lists the tracks that [`convert_to_webm`] leaves out with [`UnsupportedTracks::LeaveOut`], without copying anything.
///
/// The list depends on how the reader was made, as the copy does. With [`Reader::new`], it has the subtitles that only
/// [`Reader::new_matroska`] reads, such as those in SRT. Tracks that the reader does not know at all are always in it. The track of the
/// signatures never is: a copy is not signed.
///
/// Attached files are left out too, see [`Reader::attachments`].
#[must_use]
pub fn left_out_of_webm<R: ?Sized>(reader: &Reader<R>) -> Vec<LeftOutTrack> {
    left_out(reader, &webm_tracks(reader))
}

/// Returns what each track of the header becomes, or `None` if it is left out.
fn webm_tracks<R: ?Sized>(reader: &Reader<R>) -> Vec<Option<Track>> {
    let header = reader.header();
    let signatures = header.signature_track();
    let convert = |(index, track): (usize, &Track)| {
        let number = header.track_number(index);
        // Encrypted frames are copied without the key.
        let is_readable =
            track.encryption.is_some() || number.is_some_and(|number| reader.track_encoding(number).is_none());
        let is_kept = is_readable && (number.is_none() || number != signatures);
        to_webm(track.clone()).filter(|_| is_kept)
    };
    header.tracks.iter().enumerate().map(convert).collect()
}

fn left_out<R: ?Sized>(reader: &Reader<R>, tracks: &[Option<Track>]) -> Vec<LeftOutTrack> {
    // The signatures are not lost: they are not right for a copy.
    let signatures = reader.header().signature_track();
    let is_copied = |track: TrackNumber| tracks.get(track.index()).is_some_and(Option::is_some);
    reader.tracks_without(|track| Some(track) == signatures || is_copied(track))
}

/// Track of the output.
#[derive(Debug, Clone, Copy)]
struct Target {
    track: TrackNumber,
    is_text: bool,
    is_srt: bool,
    default_duration_ns: u64,
}

#[derive(Debug)]
pub(super) struct Plan {
    header: SegmentHeader,
    /// What each track of the input becomes, or `None` if it is left out.
    targets: Vec<Option<Target>>,
    left_out: Vec<LeftOutTrack>,
}

impl Plan {
    pub(super) fn new(reader: &mut AnyReader<'_>, unsupported: UnsupportedTracks) -> Result<Self, RemuxError> {
        let tracks = webm_tracks(reader);
        let left_out = left_out(reader, &tracks);
        let input = reader.header().clone();
        let mut header = SegmentHeader {
            tracks: Vec::new(),
            cues_track: None,
            tags: Vec::new(),
            is_matroska: false,
            ..input.clone()
        };
        let mut targets = Vec::with_capacity(input.tracks.len());
        let mut is_refused = false;
        for (track, new) in input.tracks.into_iter().zip(tracks) {
            let is_text = track.is_extra();
            let is_srt = track.codec_id == CodecId::Srt;
            let default_duration_ns = track.default_duration_ns.unwrap_or(0);
            let target = match new {
                Some(track) => Some(Target {
                    track: header.add_track(track).map_err(RemuxError::Mux)?,
                    is_text,
                    is_srt,
                    default_duration_ns,
                }),
                None => {
                    is_refused |= !is_text;
                    None
                }
            };
            targets.push(target);
        }
        if is_refused && unsupported == UnsupportedTracks::Refuse {
            return Err(RemuxError::Unsupported { left_out });
        }

        let target = |track: TrackNumber| {
            let target: Option<Target> = targets.get(track.index()).copied().flatten();
            target.map(|target| target.track)
        };
        header.cues_track = input.cues_track.and_then(target);
        header.tags = retarget(input.tags, |tag| match tag {
            TagTarget::Track(track) => target(track).map(TagTarget::Track),
            TagTarget::Chapter(uid) => Some(TagTarget::Chapter(uid)),
            TagTarget::Edition(_) | TagTarget::Attachment(_) => None,
        });
        prepare_header(&mut header);
        keep_index_style(&mut header, reader)?;
        let plan = Self {
            header,
            targets,
            left_out,
        };
        if !plan.has_frame(reader)? {
            return Err(RemuxError::NothingToCopy);
        }
        Ok(plan)
    }

    /// Whether there is a picture or a sound to copy.
    fn has_frame(&self, reader: &mut AnyReader<'_>) -> Result<bool, RemuxError> {
        enable_tracks(reader, |_, index| {
            self.targets[index].is_some_and(|target| !target.is_text)
        });
        reader.rewind();
        loop {
            match reader.next_block() {
                Ok(block) => return Ok(block.is_some()),
                Err(error) => ignore_damage(error)?,
            }
        }
    }

    pub(super) fn write<W: Write + Seek>(
        self,
        reader: &mut AnyReader<'_>,
        output: W,
    ) -> Result<(W, Vec<LeftOutTrack>), RemuxError> {
        let left_out = self.left_out;
        let mut output = Output::new(output, self.header)?;
        enable_tracks(reader, |_, index| self.targets[index].is_some());
        reader.rewind();
        // Unless the recording was interrupted.
        let duration_ns = reader.duration_ns();
        let mut end_ns = 0;
        copy_encrypted(reader, |reader| -> Result<(), RemuxError> {
            loop {
                let packet = match reader.next_frame() {
                    Ok(Some(packet)) => packet,
                    Ok(None) => return Ok(()),
                    Err(error) => {
                        ignore_damage(error)?;
                        continue;
                    }
                };
                let frame = packet.frame;
                let Some(target) = self.targets.get(frame.track.index()).copied().flatten() else {
                    continue;
                };
                let data = if target.is_srt {
                    let text = srt::to_webvtt(&String::from_utf8_lossy(frame.data));
                    if text.is_empty() {
                        continue;
                    }
                    TextCue::new(&text).encode().map_err(RemuxError::Mux)?
                } else {
                    frame.data.to_vec()
                };
                if !target.is_text {
                    let frame_ns = packet.duration_ns.unwrap_or(target.default_duration_ns);
                    end_ns = end_ns.max(frame.timestamp_ns.saturating_add(frame_ns));
                }
                output.push(OwnedFrame {
                    track: target.track,
                    timestamp_ns: frame.timestamp_ns,
                    duration_ns: packet.duration_ns.filter(|_| target.is_text),
                    // Only a simple block has this flag, and it cannot have padding.
                    is_keyframe: frame.is_keyframe || frame.discard_padding_ns.is_some(),
                    discard_padding_ns: frame.discard_padding_ns,
                    data,
                    additions: packet.additions.to_vec(),
                    is_invisible: false,
                })?;
            }
        })?;
        Ok((output.finish(duration_ns.unwrap_or(end_ns))?, left_out))
    }
}

/// Returns the track to write, or `None` if a WebM file cannot have it.
fn to_webm(mut track: Track) -> Option<Track> {
    match track.codec_id {
        CodecId::Other(_) => None,
        // The text cannot be converted without the key.
        CodecId::Srt if track.encryption.is_some() => None,
        // Only Matroska files tell the styles there.
        CodecId::WebVtt(_) => {
            track.codec_private = None;
            Some(track)
        }
        CodecId::Srt => {
            track.codec_id = CodecId::WebVtt(TextKind::Subtitles);
            track.codec_private = None;
            Some(track)
        }
        _ => Some(track),
    }
}
