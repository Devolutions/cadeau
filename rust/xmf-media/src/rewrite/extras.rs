//! What WebM and MP4 files can both have besides the video: a sound in Opus, the events of the recorder, and tags.
//!
//! The rest of the module only knows the tracks and the packets of WebM. Those of MP4 files are converted here.

use std::io;

use xmf_mp4::file::{MediaKind, Reader};
use xmf_mp4::{AudioTrack, MovieHeader, Recording, VideoTrack};
use xmf_webm::{
    CodecId, MuxError, SegmentHeader, Tag, TextCue, TextKind, Track, TrackKind, TrackNumber, TrackSettings,
};

use crate::source::InputFile;
use crate::FileSource;

/// How long an event of an MP4 file lasts in a WebM file, as in those of the recorder. It is only a moment, but programs can
/// ignore a text without a duration.
pub(crate) const EVENT_DURATION_NS: u64 = 1_000_000_000;

/// What a file of another program has, and that copies do not keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct ForeignTracks {
    pub(crate) sound: bool,
    pub(crate) text: bool,
    pub(crate) chapters: bool,
    pub(crate) video: bool,
    pub(crate) attachments: bool,
}

impl ForeignTracks {
    /// Finds what only a Matroska file can have. `reader` is not a [complete](xmf_webm::Reader::new_complete) one.
    pub(super) fn find_in_matroska(reader: &xmf_webm::Reader<InputFile>) -> Self {
        let mut foreign = Self {
            attachments: !reader.attachments().is_empty(),
            ..Self::default()
        };
        for track in reader.tracks_without(|_| true) {
            match track.kind {
                TrackKind::Video => foreign.video = true,
                TrackKind::Audio => foreign.sound = true,
                _ => foreign.text = true,
            }
        }
        foreign
    }

    /// Reads all the tracks of the file that `recording` comes from.
    pub(crate) fn find(source: &FileSource, recording: &Recording<InputFile>) -> Self {
        // A damaged file can have fewer tracks here. What can be read of them is not known then.
        let Some(reader) = source.open().ok().and_then(|file| Reader::new(file).ok()) else {
            return Self::default();
        };
        let tracks = reader.tracks();
        let chapters = tracks.iter().flat_map(|track| &track.references);
        let chapters: Vec<u32> = chapters
            .filter(|(kind, _)| kind == b"chap")
            .flat_map(|(_, ids)| ids.iter().copied())
            .collect();
        let count = |kind| {
            let tracks = tracks
                .iter()
                .filter(|track| track.kind == kind && track.packet_count() > 0);
            tracks.filter(|track| !chapters.contains(&track.id)).count()
        };
        Self {
            sound: count(MediaKind::Audio) > usize::from(recording.audio().is_some()),
            text: count(MediaKind::Text) > usize::from(recording.has_events()),
            chapters: tracks.iter().any(|track| chapters.contains(&track.id)),
            video: count(MediaKind::Video) > 1,
            attachments: !reader.covers().is_empty(),
        }
    }
}

/// Kind of an event that comes from a text without a name.
const UNKNOWN_KIND: &str = "text";

/// Longest event of an MP4 file, with its kind and a line break, in bytes.
const MAX_EVENT_LEN: usize = u16::MAX as usize;

/// The tracks of a WebM file that an MP4 file can have, or those that an MP4 file has once it is a WebM file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct ExtraTracks {
    pub(crate) sound: Option<TrackNumber>,
    pub(crate) events: Option<TrackNumber>,
}

/// What an MP4 file gets from a WebM file.
#[derive(Debug, Default)]
pub(crate) struct Mp4Extras {
    pub(crate) tracks: ExtraTracks,
    audio: Option<AudioTrack>,
    tags: Vec<(String, String)>,
    /// Whether the WebM file has other tags.
    pub(crate) loses_tags: bool,
}

impl Mp4Extras {
    /// Chooses the first sound in Opus, the first track of events, and the tags about the whole file.
    pub(crate) fn from_webm(header: &SegmentHeader) -> Self {
        let mut extras = Self::default();
        for (index, track) in header.tracks.iter().enumerate() {
            let Some(number) = header.track_number(index) else {
                continue;
            };
            match &track.settings {
                TrackSettings::Audio(_) if extras.audio.is_none() && track.codec_id == CodecId::Opus => {
                    let audio = AudioTrack::opus(track.codec_private.clone().unwrap_or_default());
                    if is_supported(Some(audio.clone()), Vec::new()) {
                        extras.audio = Some(audio);
                        extras.tracks.sound = Some(number);
                    }
                }
                TrackSettings::Text if is_event_track(track) => {
                    extras.tracks.events.get_or_insert(number);
                }
                _ => {}
            }
        }
        extras.take_tags(header);
        extras
    }

    fn take_tags(&mut self, header: &SegmentHeader) {
        for tag in &header.tags {
            let is_about_file = tag.targets.is_empty() && matches!(tag.level, None | Some(50));
            for simple in tag.simple_tags.iter().filter(|simple| !is_statistic(&simple.name)) {
                let text = |bytes: &[u8]| std::str::from_utf8(bytes).ok().map(str::to_owned);
                let names = text(&simple.name).zip(text(&simple.value)).filter(|(name, _)| {
                    is_about_file
                        && simple.binary.is_none()
                        && !name.is_empty()
                        && self.tags.iter().all(|(other, _)| other != name)
                });
                self.loses_tags |= names.is_none() || !simple.simple_tags.is_empty();
                self.tags.extend(names);
            }
        }
        // MP4 has no other place for it.
        let title = header.title.as_deref().map(String::from_utf8_lossy);
        if let Some(title) =
            title.filter(|title| !title.is_empty() && self.tags.iter().all(|(name, _)| name != "TITLE"))
        {
            self.tags.push(("TITLE".to_owned(), title.into_owned()));
        }
        if !is_supported(None, self.tags.clone()) {
            self.tags.clear();
            self.loses_tags = true;
        }
    }

    /// Adds them to the header of an MP4 file.
    pub(crate) fn add_to(self, header: &mut MovieHeader) {
        header.audio = self.audio;
        header.events = self.tracks.events.is_some();
        header.tags = self.tags;
    }
}

/// Tells whether an MP4 file can have a sound and tags.
fn is_supported(audio: Option<AudioTrack>, tags: Vec<(String, String)>) -> bool {
    let mut header = MovieHeader::new(VideoTrack::new(xmf_mp4::Codec::H264));
    header.audio = audio;
    header.tags = tags;
    // It writes nothing before the first frame.
    xmf_mp4::Muxer::new_live(io::sink(), header).is_ok()
}

fn is_event_track(track: &Track) -> bool {
    track.codec_id == CodecId::WebVtt(TextKind::Metadata) && !track.is_signatures()
}

/// Tells whether a tag of FFmpeg or mkvmerge counts what is in the file. No copy has them.
fn is_statistic(name: &[u8]) -> bool {
    name.starts_with(b"_STATISTICS_")
        || [&b"BPS"[..], b"DURATION", b"NUMBER_OF_FRAMES", b"NUMBER_OF_BYTES"].contains(&name)
}

/// Adds what an MP4 file has besides its video to the header of a WebM file, which must already have the video. The numbers of the
/// tracks are always the same.
pub(crate) fn add_to_webm(movie: &MovieHeader, header: &mut SegmentHeader) -> Result<ExtraTracks, MuxError> {
    let mut tracks = ExtraTracks::default();
    if let Some(audio) = &movie.audio {
        tracks.sound = Some(header.add_track(sound_track(audio))?);
    }
    if movie.events {
        let mut track = Track::text(TextKind::Metadata);
        track.name = Some(b"Events".to_vec());
        tracks.events = Some(header.add_track(track)?);
    }
    let tags = movie.tags.iter().map(|(name, value)| Tag::new(name, value));
    header.tags.extend(tags);
    Ok(tracks)
}

fn sound_track(audio: &AudioTrack) -> Track {
    /// Sound to decode before it is right after a seek, for Opus.
    const SEEK_PRE_ROLL_NS: u64 = 80_000_000;

    let mut track = Track::audio(CodecId::Opus, 48_000.0, audio.channels().unwrap_or(1).into());
    track.codec_delay_ns = audio.codec_delay_ns();
    track.seek_pre_roll_ns = SEEK_PRE_ROLL_NS;
    track.codec_private = Some(audio.codec_private.clone());
    track
}

/// Returns the packet of a WebM file for an event.
pub(crate) fn event_to_cue(kind: &str, text: &str) -> Vec<u8> {
    [kind, "\n\n", text].concat().into_bytes()
}

/// Returns the kind and the text of an event of a WebM file. The end of a very long text is cut.
pub(crate) fn cue_to_event(data: &[u8]) -> Option<(&str, &str)> {
    let cue = TextCue::parse(data)?;
    let kind = match cue.identifier {
        "" => UNKNOWN_KIND,
        kind => kind,
    };
    let mut len = cue.text.len().min(MAX_EVENT_LEN.checked_sub(kind.len() + 1)?);
    while !cue.text.is_char_boundary(len) {
        len -= 1;
    }
    Some((kind, &cue.text[..len]))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn events_are_the_same_in_both_containers() {
        for (kind, text) in [("window", "Notepad"), ("a", ""), ("a", "\n\nb\r\nc\n"), ("é", "\r")] {
            assert_eq!(cue_to_event(&event_to_cue(kind, text)), Some((kind, text)));
        }
        assert_eq!(cue_to_event(b"\nline:0\ntext"), Some(("text", "text")));
        assert_eq!(cue_to_event(b"text"), None);
    }

    #[test]
    fn long_events_are_cut() {
        let text = "é".repeat(40_000);
        let cue = event_to_cue("kind", &text);
        let (kind, short) = cue_to_event(&cue).unwrap();
        assert_eq!(kind, "kind");
        assert_eq!(short.len(), 65_530);
        assert!(text.starts_with(short));
        assert_eq!(cue_to_event(&event_to_cue(&"k".repeat(70_000), "text")), None);
    }
}
