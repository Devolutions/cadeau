//! Everything written before the first cluster: segment information, tracks and tags.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::ops::Range;

use crate::av1::Av1Config;
use crate::chapters::{self, ChapterList, Edition, FileIds};
use crate::ebml::{
    encode_in_room, id, matroska_id, put_bytes, put_date, put_float, put_id, put_master, put_uint, put_void,
    UNKNOWN_SIZE,
};
use crate::encryption::Encryption;
use crate::metadata::{put_tags, Chapter, Tag};
use crate::mux::MAX_TIME_NS;
use crate::text::TextKind;
use crate::vp9::Vp9Config;
use crate::MuxError;

/// Number of the last track that can be encoded on one byte in a block header.
const MAX_TRACK_NUMBER: u8 = 126;

/// Room kept at the start of a seekable segment for a seek head of five entries of the largest size.
///
/// Files below 2^48 bytes have shorter positions, which leaves enough room for two more entries.
const SEEK_HEAD_SIZE: usize = 110;

/// Limit on [`SegmentHeader::cues_room`], which is written from memory.
pub(crate) const MAX_CUES_ROOM: usize = 16 * 1024 * 1024;

pub(crate) const TRACK_TYPE_VIDEO: u64 = 1;
pub(crate) const TRACK_TYPE_AUDIO: u64 = 2;

const DEFAULT_TIMECODE_SCALE_NS: u64 = 1_000_000;

/// Description of a segment: general information, tracks and tags.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct SegmentHeader {
    /// Nanoseconds per timecode unit. Defaults to one millisecond.
    pub timecode_scale_ns: u64,
    /// Name of the muxing library, as UTF-8. Defaults to `xmf`.
    pub muxing_app: Vec<u8>,
    /// Name of the application, as UTF-8.
    pub writing_app: Vec<u8>,
    /// Title of the file, as UTF-8.
    pub title: Option<Vec<u8>>,
    /// Creation date, in nanoseconds since 2001-01-01T00:00:00 UTC.
    pub date_utc_ns: Option<i64>,
    /// Tracks, in order: the first one is track number 1.
    pub tracks: Vec<Track>,
    /// Track whose blocks are indexed by the cues. Defaults to the first video track, or else to the first audio track.
    pub cues_track: Option<TrackNumber>,
    /// Whether the cues leave out the clusters where the indexed track does not start with a keyframe.
    ///
    /// Such clusters exist when keyframes are more than 30 seconds apart. By default the cues have them, like with libwebm.
    /// The cues always leave out a cluster that the keyframe of another video started, when the indexed video has no keyframe there.
    pub has_only_keyframe_cues: bool,
    /// Whether held audio that is later than a video frame goes after it in the file.
    ///
    /// All the blocks are then in the order of their timestamps, even when a video frame comes after later audio. Media Source
    /// in Chromium refuses other files. By default the held audio goes first, like with libwebm.
    pub has_sorted_blocks: bool,
    /// Bytes to keep for the cues before the first cluster of a seekable file, up to 16 MiB.
    ///
    /// Players can then seek as soon as they have the start of the file, for instance over HTTP. A cue point takes about 20
    /// bytes, and there is one per keyframe of the indexed track. When there are too many of them, some are left out:
    /// players then start to decode earlier, from another keyframe. The cues are at the end of the file when this is
    /// absent, or too small for a single cue point. Live outputs ignore it.
    pub cues_room: Option<usize>,
    /// Whether the cues also tell where each block is in its cluster, and how long it lasts when this is known.
    ///
    /// Players then reach the block faster when it is not at the start of its cluster. A cue point takes about 4 more bytes.
    pub has_detailed_cues: bool,
    /// Whether each cluster has the size of the previous one, which lets players read the file backward.
    pub has_previous_sizes: bool,
    /// Whether a seekable file has a list of its events at the end, so that a player finds them without reading all the file.
    ///
    /// The events are the texts of the only track of [metadata](crate::TextKind::Metadata), without the one of the
    /// [signatures](crate::Track::signatures). The list has their blocks again, as they are stored, thus encrypted if they are.
    /// [`Reader::event_list`](crate::Reader::event_list) reads it, and other programs ignore it.
    ///
    /// The text of each event is then twice in the file: a program that removes one without copying the file must also remove the
    /// list. Copies made with this crate have their own list, with what they have.
    ///
    /// There is no list when there are no events, when there are several such tracks, when one has more than a text and its duration,
    /// or when the list would take more than 32 MiB. The list stays in memory until the end. A [`Reader`](crate::Reader) does not set this.
    pub has_event_list: bool,
    /// Whether to write a Matroska file even when all the tracks can be in a WebM one.
    ///
    /// Such a file can have what WebM does not allow, like [`Track::purpose`]. Files with other codecs than those of WebM are always
    /// Matroska.
    pub is_matroska: bool,
    /// Tags, written before the first cluster. [`Muxer::add_tag`](crate::Muxer::add_tag) can add other ones later.
    pub tags: Vec<Tag>,
    /// Chapters, in order, written before the first cluster.
    ///
    /// [`Muxer::add_chapter`](crate::Muxer::add_chapter) is for those that are not known yet.
    pub chapters: Vec<Chapter>,
    /// Settings of the list of [`chapters`](Self::chapters). As for the next ones, only Matroska files have this.
    pub edition: Edition,
    /// Other lists of chapters, for instance in another order.
    pub other_chapters: Vec<ChapterList>,
    /// IDs of this file, and of the ones before and after it.
    pub ids: FileIds,
    /// General information that this crate does not know.
    pub other_elements: Vec<OtherElement>,
}

impl SegmentHeader {
    /// Creates a header without tracks, with timecodes in milliseconds.
    #[must_use]
    pub fn new(writing_app: &str) -> Self {
        Self {
            timecode_scale_ns: DEFAULT_TIMECODE_SCALE_NS,
            muxing_app: b"xmf".to_vec(),
            writing_app: writing_app.as_bytes().to_vec(),
            title: None,
            date_utc_ns: None,
            tracks: Vec::new(),
            cues_track: None,
            has_only_keyframe_cues: false,
            has_sorted_blocks: false,
            cues_room: None,
            has_detailed_cues: false,
            has_previous_sizes: false,
            has_event_list: false,
            is_matroska: false,
            tags: Vec::new(),
            chapters: Vec::new(),
            edition: Edition::default(),
            other_chapters: Vec::new(),
            ids: FileIds::default(),
            other_elements: Vec::new(),
        }
    }

    /// Adds a track and returns its number.
    ///
    /// # Errors
    ///
    /// Fails when the segment already has 126 tracks.
    pub fn add_track(&mut self, track: Track) -> Result<TrackNumber, MuxError> {
        let number = u8::try_from(self.tracks.len() + 1)
            .ok()
            .filter(|number| *number <= MAX_TRACK_NUMBER)
            .ok_or(MuxError::InvalidHeader("too many tracks"))?;
        self.tracks.push(track);
        Ok(TrackNumber(number))
    }

    /// Returns the track that has a number, if there is one.
    #[must_use]
    pub fn track(&self, number: TrackNumber) -> Option<&Track> {
        self.tracks.get(number.index())
    }

    /// Returns the number of the track at a position in [`tracks`](Self::tracks), if there is one.
    #[must_use]
    pub fn track_number(&self, index: usize) -> Option<TrackNumber> {
        self.tracks.get(index)?;
        u8::try_from(index + 1).ok().map(TrackNumber)
    }

    pub(crate) fn track_with_uid(&self, uid: u64) -> Option<TrackNumber> {
        let index = self.tracks.iter().position(|track| track.uid == Some(uid))?;
        u8::try_from(index + 1).ok().map(TrackNumber)
    }

    /// Chooses the IDs of the tracks and chapters that have none.
    pub(crate) fn fill_uids(&mut self) {
        for track in &mut self.tracks {
            track.uid.get_or_insert_with(random_uid);
        }
        chapters::fill_uids(self);
    }

    pub(crate) fn has_video(&self) -> bool {
        self.tracks.iter().any(Track::is_video)
    }

    /// The track to index, once defaults are applied.
    pub(crate) fn effective_cues_track(&self) -> TrackNumber {
        self.cues_track.unwrap_or_else(|| {
            let position = |is_kind: fn(&Track) -> bool| self.tracks.iter().position(is_kind);
            let index = position(Track::is_video).or_else(|| position(|track| !track.is_text()));
            let index = index.unwrap_or(0);
            TrackNumber(u8::try_from(index + 1).unwrap_or(MAX_TRACK_NUMBER))
        })
    }

    pub(crate) fn validate(&self) -> Result<(), MuxError> {
        if self.timecode_scale_ns == 0 {
            return Err(MuxError::InvalidHeader("the timecode scale is zero"));
        }
        // Parsers, this one included, reject larger integers.
        if i64::try_from(self.timecode_scale_ns).is_err() {
            return Err(MuxError::InvalidHeader("the timecode scale is too large"));
        }
        if self.tracks.is_empty() {
            return Err(MuxError::InvalidHeader("there are no tracks"));
        }
        if self.tracks.len() > usize::from(MAX_TRACK_NUMBER) {
            return Err(MuxError::InvalidHeader("too many tracks"));
        }
        if self.cues_room > Some(MAX_CUES_ROOM) {
            return Err(MuxError::InvalidHeader("the room for the cues is too large"));
        }
        if let Some(number) = self.cues_track {
            self.track(number).ok_or(MuxError::UnknownTrack(number))?;
        }
        self.tags.iter().try_for_each(|tag| tag.validate(self))?;
        let others = self.other_chapters.iter().flat_map(|list| &list.chapters);
        self.chapters.iter().chain(others).try_for_each(Chapter::validate)?;
        let is_webm = self.is_webm();
        self.tracks.iter().try_for_each(|track| track.validate(is_webm))
    }

    pub(crate) fn is_webm(&self) -> bool {
        let is_matroska = |track: &Track| {
            matches!(track.codec_id, CodecId::Srt | CodecId::Other(_))
                || matches!(track.settings, TrackSettings::Other(_))
        };
        !self.is_matroska && !self.tracks.iter().any(is_matroska)
    }
}

/// Number of a track in its segment, starting at 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TrackNumber(u8);

impl TrackNumber {
    /// Returns the number as stored in the file.
    #[must_use]
    pub fn get(self) -> u8 {
        self.0
    }

    pub(crate) fn index(self) -> usize {
        usize::from(self.0) - 1
    }
}

/// Codec of a track.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CodecId {
    /// `V_VP8`
    Vp8,
    /// `V_VP9`
    Vp9,
    /// `V_AV1`, which requires codec private data. [`Track::av1`] sets it.
    Av1,
    /// `A_OPUS`
    Opus,
    /// `A_VORBIS`
    Vorbis,
    /// `D_WEBVTT/SUBTITLES` and so on. [`Track::text`] makes such a track.
    WebVtt(TextKind),
    /// `S_TEXT/UTF8`, the subtitles of SRT files. [`Track::srt`] makes such a track. The file is then marked as Matroska
    /// rather than WebM.
    Srt,
    /// Any other codec ID. The file is then marked as Matroska rather than WebM.
    Other(Vec<u8>),
}

impl CodecId {
    /// Returns the text stored in the file.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Vp8 => b"V_VP8",
            Self::Vp9 => b"V_VP9",
            Self::Av1 => b"V_AV1",
            Self::Opus => b"A_OPUS",
            Self::Vorbis => b"A_VORBIS",
            Self::WebVtt(kind) => kind.codec_id(),
            Self::Srt => b"S_TEXT/UTF8",
            Self::Other(id) => id,
        }
    }
}

impl From<Vec<u8>> for CodecId {
    fn from(id: Vec<u8>) -> Self {
        match id.as_slice() {
            b"V_VP8" => Self::Vp8,
            b"V_VP9" => Self::Vp9,
            b"V_AV1" => Self::Av1,
            b"A_OPUS" => Self::Opus,
            b"A_VORBIS" => Self::Vorbis,
            b"S_TEXT/UTF8" => Self::Srt,
            _ => TextKind::from_codec_id(&id).map_or(Self::Other(id), Self::WebVtt),
        }
    }
}

/// Description of a track.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Track {
    /// Codec of the track.
    pub codec_id: CodecId,
    /// Unique ID of the track. A random one is used when it is absent.
    pub uid: Option<u64>,
    /// Name shown to users, as UTF-8.
    pub name: Option<Vec<u8>>,
    /// Language, as three letters of ISO 639-2 such as `fre`. Readers assume English when it is absent.
    pub language: Option<Vec<u8>>,
    /// Language, as a BCP 47 tag such as `fr-CA`. Recent readers prefer it to [`language`](Self::language).
    pub language_bcp47: Option<Vec<u8>>,
    /// Whether the track can be used. This is the default. Players must ignore the other ones.
    pub is_enabled: bool,
    /// Whether players can choose the track by themselves. This is the default.
    pub is_default: bool,
    /// Whether players must show the track, for instance subtitles for the parts in another language.
    pub is_forced: bool,
    /// Whether a block may have several frames. This is the default, although this crate only writes one.
    pub may_have_lacing: bool,
    /// Duration of each frame, in nanoseconds, when they all have the same.
    pub default_duration_ns: Option<u64>,
    /// Initialization data of the codec.
    pub codec_private: Option<Vec<u8>>,
    /// Name of the codec to show to users, as UTF-8.
    pub codec_name: Option<Vec<u8>>,
    /// Delay added by the codec, in nanoseconds.
    pub codec_delay_ns: u64,
    /// Duration to decode before the position of a seek, in nanoseconds.
    pub seek_pre_roll_ns: u64,
    /// Highest [ID](BlockAddition::id) of the data that goes with the frames, or 0 if there is none.
    pub max_block_addition_id: u64,
    /// What the data that goes with the frames is.
    pub block_addition_mappings: Vec<BlockAdditionMapping>,
    /// How the frames are encrypted, if they are. [`Muxer::set_cipher`](crate::Muxer::set_cipher) is then needed to write them.
    pub encryption: Option<Encryption>,
    /// For whom the track is. Only Matroska files have this.
    pub purpose: TrackPurpose,
    /// Settings that this crate does not know, which are only written in Matroska files.
    pub other_elements: Vec<OtherElement>,
    /// What is specific to video, audio or text.
    pub settings: TrackSettings,
}

impl Track {
    /// Creates a video track for frames of `size` pixels.
    #[must_use]
    pub fn video(codec_id: CodecId, size: Dimensions) -> Self {
        Self::new(
            codec_id,
            TrackSettings::Video(VideoSettings {
                size,
                cropping: Cropping::default(),
                display_size: None,
                display_unit: DisplayUnit::Pixels,
                aspect_ratio_type: AspectRatioType::Free,
                interlacing: Interlacing::Unknown,
                stereo_mode: StereoMode::Mono,
                has_alpha: false,
                frame_rate: None,
                colour: None,
                projection: None,
                field_order: None,
                other_elements: Vec::new(),
            }),
        )
    }

    /// Creates a video track for an AV1 stream.
    #[must_use]
    pub fn av1(config: &Av1Config) -> Self {
        let mut track = Self::video(CodecId::Av1, config.size());
        track.codec_private = Some(config.codec_private().to_vec());
        track
    }

    /// Creates a video track for a VP9 stream, with its codec private data.
    ///
    /// The data is optional: [`Track::video`] works too.
    #[must_use]
    pub fn vp9(config: &Vp9Config) -> Self {
        let mut track = Self::video(CodecId::Vp9, config.size());
        track.codec_private = Some(config.codec_private());
        track
    }

    /// Creates an audio track.
    #[must_use]
    pub fn audio(codec_id: CodecId, sampling_frequency: f32, channels: u32) -> Self {
        Self::new(
            codec_id,
            TrackSettings::Audio(AudioSettings {
                sampling_frequency,
                output_sampling_frequency: None,
                channels,
                bit_depth: None,
                other_elements: Vec::new(),
            }),
        )
    }

    /// Creates a text track, whose frames are written with [`Muxer::write_text`](crate::Muxer::write_text).
    ///
    /// Tracks of descriptions and metadata are not marked as default, so that no player shows them by itself.
    #[must_use]
    pub fn text(kind: TextKind) -> Self {
        let mut track = Self::new(CodecId::WebVtt(kind), TrackSettings::Text);
        track.is_default = kind.is_shown();
        track
    }

    /// Creates a track of subtitles in the format of SRT files, which WebM does not allow.
    ///
    /// Its frames only have the text, with tags such as `<i>`. Write them with
    /// [`Muxer::write_packet`](crate::Muxer::write_packet) and their duration.
    #[must_use]
    pub fn srt() -> Self {
        Self::new(CodecId::Srt, TrackSettings::Text)
    }

    /// Creates a track of subtitles in any format, which WebM does not allow, such as `S_TEXT/ASS`, `S_HDMV/PGS` or `S_VOBSUB`.
    ///
    /// Many formats need [`codec_private`](Self::codec_private). Write the frames with
    /// [`Muxer::write_packet`](crate::Muxer::write_packet) and their duration.
    #[must_use]
    pub fn subtitles(codec_id: impl Into<Vec<u8>>) -> Self {
        Self::new(CodecId::from(codec_id.into()), TrackSettings::Text)
    }

    pub(crate) fn new(codec_id: CodecId, settings: TrackSettings) -> Self {
        Self {
            codec_id,
            uid: None,
            name: None,
            language: None,
            language_bcp47: None,
            is_enabled: true,
            is_default: true,
            is_forced: false,
            may_have_lacing: true,
            default_duration_ns: None,
            codec_private: None,
            codec_name: None,
            codec_delay_ns: 0,
            seek_pre_roll_ns: 0,
            max_block_addition_id: 0,
            block_addition_mappings: Vec::new(),
            encryption: None,
            purpose: TrackPurpose::default(),
            other_elements: Vec::new(),
            settings,
        }
    }

    /// Returns whether this is a video track.
    #[must_use]
    pub fn is_video(&self) -> bool {
        matches!(self.settings, TrackSettings::Video(_))
    }

    /// Returns whether this has neither pictures nor sound: the packets then have a duration, like texts.
    pub(crate) fn is_extra(&self) -> bool {
        matches!(self.settings, TrackSettings::Text | TrackSettings::Other(_))
    }

    /// Returns whether the frames are compressed in a way that only the file tells, which a copy keeps.
    pub(crate) fn has_encodings(&self) -> bool {
        self.other_elements
            .iter()
            .any(|element| element.id == id::CONTENT_ENCODINGS)
    }

    /// Returns whether the frames are as the codec makes them, neither compressed nor encrypted.
    pub(crate) fn has_plain_frames(&self) -> bool {
        self.encryption.is_none() && !self.has_encodings()
    }

    /// Returns whether a packet without a duration lasts until the next one, like the subtitles of Blu-ray.
    pub(crate) fn lasts_until_next(&self) -> bool {
        self.is_extra() && matches!(self.codec_id, CodecId::Other(_))
    }

    /// Returns whether this is a text track. The subtitles of some formats are pictures.
    #[must_use]
    pub fn is_text(&self) -> bool {
        matches!(self.settings, TrackSettings::Text)
    }

    /// Returns the video settings, when this is a video track.
    pub fn video_settings_mut(&mut self) -> Option<&mut VideoSettings> {
        match &mut self.settings {
            TrackSettings::Video(video) => Some(video),
            TrackSettings::Audio(_) | TrackSettings::Text | TrackSettings::Other(_) => None,
        }
    }

    fn validate(&self, is_webm: bool) -> Result<(), MuxError> {
        let has_private_data = self.codec_private.as_ref().is_some_and(|data| !data.is_empty());
        if self.codec_id == CodecId::Av1 && !has_private_data {
            return Err(MuxError::InvalidHeader("an AV1 track needs codec private data"));
        }
        let default_duration_ns = self.default_duration_ns.unwrap_or(0);
        let times = [self.codec_delay_ns, self.seek_pre_roll_ns, default_duration_ns];
        if times.iter().any(|time| *time > MAX_TIME_NS) {
            return Err(MuxError::InvalidHeader("a time of a track is too large"));
        }
        self.encryption.as_ref().map_or(Ok(()), Encryption::validate)?;
        match &self.settings {
            TrackSettings::Video(VideoSettings {
                colour: Some(colour), ..
            }) if is_webm && !colour.is_valid() => Err(MuxError::InvalidHeader("the colour description is invalid")),
            // Those of WebM are for pictures and sound.
            TrackSettings::Text if !matches!(self.codec_id, CodecId::WebVtt(_) | CodecId::Srt | CodecId::Other(_)) => {
                Err(MuxError::InvalidHeader("the codec of a text track is not one for text"))
            }
            TrackSettings::Other(kind) if !(1..=254).contains(kind) => {
                Err(MuxError::InvalidHeader("the type of a track is not valid"))
            }
            _ => Ok(()),
        }
    }

    fn track_type(&self) -> u64 {
        match (&self.settings, &self.codec_id) {
            (TrackSettings::Video(_), _) => TRACK_TYPE_VIDEO,
            (TrackSettings::Audio(_), _) => TRACK_TYPE_AUDIO,
            (TrackSettings::Text, CodecId::WebVtt(kind)) => kind.track_type(),
            (TrackSettings::Text, _) => TextKind::SUBTITLE_TYPE,
            (TrackSettings::Other(kind), _) => *kind,
        }
    }

    fn write(&self, out: &mut Vec<u8>, number: u64, is_webm: bool) {
        put_master(out, id::TRACK_ENTRY, |out| {
            put_uint(out, id::TRACK_NUMBER, number);
            put_uint(out, id::TRACK_UID, self.uid.unwrap_or_else(random_uid));
            put_uint(out, id::TRACK_TYPE, self.track_type());
            if !self.is_enabled {
                put_uint(out, id::FLAG_ENABLED, 0);
            }
            if !self.is_default {
                put_uint(out, id::FLAG_DEFAULT, 0);
            }
            if self.is_forced {
                put_uint(out, id::FLAG_FORCED, 1);
            }
            if !self.may_have_lacing {
                put_uint(out, id::FLAG_LACING, 0);
            }
            if let Some(duration) = self.default_duration_ns.filter(|duration| *duration > 0) {
                put_uint(out, id::DEFAULT_DURATION, duration);
            }
            if self.codec_delay_ns > 0 {
                put_uint(out, id::CODEC_DELAY, self.codec_delay_ns);
            }
            if self.seek_pre_roll_ns > 0 {
                put_uint(out, id::SEEK_PRE_ROLL, self.seek_pre_roll_ns);
            }
            if self.max_block_addition_id > 0 {
                put_uint(out, id::MAX_BLOCK_ADDITION_ID, self.max_block_addition_id);
            }
            for mapping in &self.block_addition_mappings {
                mapping.write(out);
            }
            put_bytes(out, id::CODEC_ID, self.codec_id.as_bytes());
            if let Some(data) = self.codec_private.as_ref().filter(|data| !data.is_empty()) {
                put_bytes(out, id::CODEC_PRIVATE, data);
            }
            if let Some(name) = &self.codec_name {
                put_bytes(out, id::CODEC_NAME, name);
            }
            if let Some(name) = &self.name {
                put_bytes(out, id::NAME, name);
            }
            if let Some(language) = &self.language {
                put_bytes(out, id::LANGUAGE, language);
            }
            if let Some(language) = &self.language_bcp47 {
                put_bytes(out, id::LANGUAGE_BCP47, language);
            }
            match &self.settings {
                TrackSettings::Video(video) => put_master(out, id::VIDEO, |out| video.write(out, is_webm)),
                TrackSettings::Audio(audio) => put_master(out, id::AUDIO, |out| audio.write(out, is_webm)),
                TrackSettings::Text | TrackSettings::Other(_) => {}
            }
            if !is_webm {
                self.purpose.write(out);
                put_others(out, &self.other_elements);
            }
            if let Some(encryption) = &self.encryption {
                encryption.write(out);
            }
        });
    }
}

/// Element of a Matroska file that this crate does not know, or that few programs use. Copies keep it as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtherElement {
    /// ID, with its length marker, such as `0x7446` for `AttachmentLink`.
    pub id: u32,
    /// The content, as it is in the file.
    pub data: Vec<u8>,
}

pub(crate) fn put_others(out: &mut Vec<u8>, elements: &[OtherElement]) {
    for element in elements {
        put_bytes(out, element.id, &element.data);
    }
}

/// For whom a track is, so that players can choose the right one. `None` when the file does not tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct TrackPurpose {
    /// Whether it is for people who hear badly.
    pub hearing_impaired: Option<bool>,
    /// Whether it is for people who see badly.
    pub visual_impaired: Option<bool>,
    /// Whether its texts describe the pictures.
    pub text_descriptions: Option<bool>,
    /// Whether it is in the original language.
    pub original: Option<bool>,
    /// Whether it is a commentary.
    pub commentary: Option<bool>,
}

impl TrackPurpose {
    /// Returns where the value of an element goes, if it is one of these.
    pub(crate) fn field_mut(&mut self, id: u32) -> Option<&mut Option<bool>> {
        Some(match id {
            matroska_id::FLAG_HEARING_IMPAIRED => &mut self.hearing_impaired,
            matroska_id::FLAG_VISUAL_IMPAIRED => &mut self.visual_impaired,
            matroska_id::FLAG_TEXT_DESCRIPTIONS => &mut self.text_descriptions,
            matroska_id::FLAG_ORIGINAL => &mut self.original,
            matroska_id::FLAG_COMMENTARY => &mut self.commentary,
            _ => return None,
        })
    }

    fn write(self, out: &mut Vec<u8>) {
        for (id, value) in [
            (matroska_id::FLAG_HEARING_IMPAIRED, self.hearing_impaired),
            (matroska_id::FLAG_VISUAL_IMPAIRED, self.visual_impaired),
            (matroska_id::FLAG_TEXT_DESCRIPTIONS, self.text_descriptions),
            (matroska_id::FLAG_ORIGINAL, self.original),
            (matroska_id::FLAG_COMMENTARY, self.commentary),
        ] {
            if let Some(value) = value {
                put_uint(out, id, value.into());
            }
        }
    }
}

/// Data that goes with a frame, for players that know it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockAddition {
    /// What the data is. 1 depends on the codec: it is the transparency of a video track that [has some](VideoSettings::has_alpha).
    /// The [mappings](Track::block_addition_mappings) describe the other values.
    pub id: u64,
    /// The data.
    pub data: Vec<u8>,
}

/// Description of the data that goes with the frames of a track.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BlockAdditionMapping {
    /// [ID](BlockAddition::id) of the data that this describes. When it is absent, this is about the whole track.
    pub id: Option<u64>,
    /// Name to show to users, as UTF-8.
    pub name: Option<Vec<u8>>,
    /// Registered type of the data, such as 4 for what ITU-T T.35 defines, like HDR10+. With 0, it depends on the codec.
    pub kind: u64,
    /// Settings that the type of data needs.
    pub extra_data: Option<Vec<u8>>,
}

impl BlockAdditionMapping {
    fn write(&self, out: &mut Vec<u8>) {
        put_master(out, id::BLOCK_ADDITION_MAPPING, |out| {
            if let Some(id) = self.id {
                put_uint(out, id::BLOCK_ADD_ID_VALUE, id);
            }
            if let Some(name) = &self.name {
                put_bytes(out, id::BLOCK_ADD_ID_NAME, name);
            }
            // This element is mandatory.
            put_uint(out, id::BLOCK_ADD_ID_TYPE, self.kind);
            if let Some(data) = &self.extra_data {
                put_bytes(out, id::BLOCK_ADD_ID_EXTRA_DATA, data);
            }
        });
    }
}

/// Settings that depend on the type of a track.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
#[allow(clippy::large_enum_variant)] // There is one value per track.
pub enum TrackSettings {
    /// The track is video.
    Video(VideoSettings),
    /// The track is audio.
    Audio(AudioSettings),
    /// The track is text. The codec tells of which kind.
    Text,
    /// The track is something else, such as the buttons of a menu, with its type as in the file. Only Matroska files can have it.
    Other(u64),
}

/// Width and height of a picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Dimensions {
    /// Horizontal size.
    pub width: u32,
    /// Vertical size.
    pub height: u32,
}

impl Dimensions {
    /// Groups a width and a height.
    #[must_use]
    pub const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }
}

/// Pixels to hide on each side of a picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Cropping {
    /// Rows at the top.
    pub top: u32,
    /// Rows at the bottom.
    pub bottom: u32,
    /// Columns on the left.
    pub left: u32,
    /// Columns on the right.
    pub right: u32,
}

/// Unit of a display size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum DisplayUnit {
    /// Pixels.
    #[default]
    Pixels,
    /// Centimeters.
    Centimeters,
    /// Inches.
    Inches,
    /// The width and the height only give the aspect ratio.
    AspectRatio,
    /// The unit is not known.
    Unknown,
}

impl DisplayUnit {
    fn code(self) -> u64 {
        match self {
            Self::Pixels => 0,
            Self::Centimeters => 1,
            Self::Inches => 2,
            Self::AspectRatio => 3,
            Self::Unknown => 4,
        }
    }

    pub(crate) fn from_code(code: u64) -> Option<Self> {
        [
            Self::Pixels,
            Self::Centimeters,
            Self::Inches,
            Self::AspectRatio,
            Self::Unknown,
        ]
        .into_iter()
        .find(|unit| unit.code() == code)
    }
}

/// How the shape of a picture may change when it is resized.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum AspectRatioType {
    /// The picture can have any shape.
    #[default]
    Free,
    /// The width and the height keep their ratio.
    Keep,
    /// The size does not change.
    Fixed,
}

impl AspectRatioType {
    fn code(self) -> u64 {
        match self {
            Self::Free => 0,
            Self::Keep => 1,
            Self::Fixed => 2,
        }
    }

    pub(crate) fn from_code(code: u64) -> Option<Self> {
        [Self::Free, Self::Keep, Self::Fixed]
            .into_iter()
            .find(|kind| kind.code() == code)
    }
}

/// Whether the frames of a video have two fields, taken at different times.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum Interlacing {
    /// The file does not tell.
    #[default]
    Unknown,
    /// There are two fields.
    Interlaced,
    /// Each frame is a whole picture.
    Progressive,
}

impl Interlacing {
    fn code(self) -> u64 {
        match self {
            Self::Unknown => 0,
            Self::Interlaced => 1,
            Self::Progressive => 2,
        }
    }

    pub(crate) fn from_code(code: u64) -> Option<Self> {
        [Self::Unknown, Self::Interlaced, Self::Progressive]
            .into_iter()
            .find(|interlacing| interlacing.code() == code)
    }
}

/// Settings of a video track.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct VideoSettings {
    /// Size of the encoded frames, in pixels.
    pub size: Dimensions,
    /// Parts of the frames to hide.
    pub cropping: Cropping,
    /// Size at which to show the frames, when their pixels are not square.
    pub display_size: Option<Dimensions>,
    /// Unit of the display size.
    pub display_unit: DisplayUnit,
    /// How the shape of the picture may change when it is resized.
    pub aspect_ratio_type: AspectRatioType,
    /// Whether the frames have two fields.
    pub interlacing: Interlacing,
    /// Layout of the two views of a stereoscopic video.
    pub stereo_mode: StereoMode,
    /// Whether the frames come with their transparency, as the [data](BlockAddition) that has the ID 1.
    ///
    /// [`Track::max_block_addition_id`] must then be at least 1.
    pub has_alpha: bool,
    /// Informational frame rate, in frames per second.
    pub frame_rate: Option<f32>,
    /// Colour description. Players guess when it is absent.
    pub colour: Option<Colour>,
    /// Projection of a spherical video.
    pub projection: Option<Projection>,
    /// Which of the two fields of an interlaced video comes first, as Matroska files store it: 1 for the top one, 6 for the bottom
    /// one, 9 and 14 when their lines are in another order.
    pub field_order: Option<u64>,
    /// Settings that this crate does not know, which are only written in Matroska files.
    pub other_elements: Vec<OtherElement>,
}

impl VideoSettings {
    fn write(&self, out: &mut Vec<u8>, is_webm: bool) {
        put_uint(out, id::PIXEL_WIDTH, self.size.width.into());
        put_uint(out, id::PIXEL_HEIGHT, self.size.height.into());
        for (id, value) in [
            (id::PIXEL_CROP_BOTTOM, self.cropping.bottom),
            (id::PIXEL_CROP_TOP, self.cropping.top),
            (id::PIXEL_CROP_LEFT, self.cropping.left),
            (id::PIXEL_CROP_RIGHT, self.cropping.right),
        ] {
            if value > 0 {
                put_uint(out, id, value.into());
            }
        }
        if let Some(display) = self.display_size {
            put_uint(out, id::DISPLAY_WIDTH, display.width.into());
            put_uint(out, id::DISPLAY_HEIGHT, display.height.into());
        }
        if self.display_unit != DisplayUnit::Pixels {
            put_uint(out, id::DISPLAY_UNIT, self.display_unit.code());
        }
        if self.aspect_ratio_type != AspectRatioType::Free {
            put_uint(out, id::ASPECT_RATIO_TYPE, self.aspect_ratio_type.code());
        }
        if self.interlacing != Interlacing::Unknown {
            put_uint(out, id::FLAG_INTERLACED, self.interlacing.code());
        }
        if self.stereo_mode != StereoMode::Mono && !(is_webm && matches!(self.stereo_mode, StereoMode::Other(_))) {
            put_uint(out, id::STEREO_MODE, self.stereo_mode.code());
        }
        if self.has_alpha {
            put_uint(out, id::ALPHA_MODE, 1);
        }
        if let Some(frame_rate) = self.frame_rate.filter(|rate| *rate > 0.0) {
            put_float(out, id::FRAME_RATE, frame_rate);
        }
        if let Some(colour) = &self.colour {
            colour.write(out, is_webm);
        }
        if let Some(projection) = &self.projection {
            projection.write(out);
        }
        if !is_webm {
            if let Some(order) = self.field_order {
                put_uint(out, matroska_id::FIELD_ORDER, order);
            }
            put_others(out, &self.other_elements);
        }
    }
}

/// Settings of an audio track.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct AudioSettings {
    /// Samples per second.
    pub sampling_frequency: f32,
    /// Samples per second once decoded, when the codec changes it.
    pub output_sampling_frequency: Option<f32>,
    /// Number of channels.
    pub channels: u32,
    /// Bits per sample.
    pub bit_depth: Option<u32>,
    /// Settings that this crate does not know, which are only written in Matroska files.
    pub other_elements: Vec<OtherElement>,
}

impl AudioSettings {
    fn write(&self, out: &mut Vec<u8>, is_webm: bool) {
        put_float(out, id::SAMPLING_FREQUENCY, self.sampling_frequency);
        if let Some(frequency) = self.output_sampling_frequency {
            put_float(out, id::OUTPUT_SAMPLING_FREQUENCY, frequency);
        }
        put_uint(out, id::CHANNELS, self.channels.into());
        if let Some(bit_depth) = self.bit_depth {
            put_uint(out, id::BIT_DEPTH, bit_depth.into());
        }
        if !is_webm {
            put_others(out, &self.other_elements);
        }
    }
}

/// Layout of the views of a stereoscopic video.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum StereoMode {
    /// A single view.
    #[default]
    Mono,
    /// Side by side, with the left eye first.
    SideBySideLeftFirst,
    /// Top and bottom, with the right eye first.
    TopBottomRightFirst,
    /// Top and bottom, with the left eye first.
    TopBottomLeftFirst,
    /// Side by side, with the right eye first.
    SideBySideRightFirst,
    /// Another value of Matroska, such as 13 for two pictures in each frame. WebM does not allow it, so it is not written there.
    Other(u64),
}

impl StereoMode {
    fn code(self) -> u64 {
        match self {
            Self::Mono => 0,
            Self::SideBySideLeftFirst => 1,
            Self::TopBottomRightFirst => 2,
            Self::TopBottomLeftFirst => 3,
            Self::SideBySideRightFirst => 11,
            Self::Other(code) => code,
        }
    }

    pub(crate) fn from_code(code: u64) -> Option<Self> {
        [
            Self::Mono,
            Self::SideBySideLeftFirst,
            Self::TopBottomRightFirst,
            Self::TopBottomLeftFirst,
            Self::SideBySideRightFirst,
        ]
        .into_iter()
        .find(|mode| mode.code() == code)
    }
}

/// Colour description of a video track.
///
/// Matrix coefficients, transfer characteristics and primaries are the code points of ITU-T H.273.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Colour {
    /// Matrix used to derive luma and chroma.
    pub matrix_coefficients: Option<u64>,
    /// Bits per colour channel.
    pub bits_per_channel: Option<u64>,
    /// Horizontal chroma subsampling.
    pub chroma_subsampling_horz: Option<u64>,
    /// Vertical chroma subsampling.
    pub chroma_subsampling_vert: Option<u64>,
    /// Additional horizontal subsampling of the Cb channel.
    pub cb_subsampling_horz: Option<u64>,
    /// Additional vertical subsampling of the Cb channel.
    pub cb_subsampling_vert: Option<u64>,
    /// Horizontal position of chroma samples.
    pub chroma_siting_horz: Option<u64>,
    /// Vertical position of chroma samples.
    pub chroma_siting_vert: Option<u64>,
    /// 1 for limited (broadcast) range, 2 for full range.
    pub range: Option<u64>,
    /// Transfer characteristics.
    pub transfer_characteristics: Option<u64>,
    /// Colour primaries.
    pub primaries: Option<u64>,
    /// Maximum brightness of a pixel, in cd/m².
    pub max_cll: Option<u64>,
    /// Maximum average brightness of a frame, in cd/m².
    pub max_fall: Option<u64>,
    /// Properties of the display used for mastering.
    pub mastering_metadata: Option<MasteringMetadata>,
}

impl Colour {
    /// Full range BT.709 with the sRGB transfer function, which is what XMF encodes.
    ///
    /// Players assume limited range when a recording is not tagged, and show washed out or crushed colours.
    #[must_use]
    pub fn full_range_bt709() -> Self {
        const BT709: u64 = 1;
        const FULL_RANGE: u64 = 2;
        const SRGB: u64 = 13;

        Self {
            matrix_coefficients: Some(BT709),
            range: Some(FULL_RANGE),
            transfer_characteristics: Some(SRGB),
            primaries: Some(BT709),
            ..Self::default()
        }
    }

    /// Applies the same checks as libwebm, which rejects some values registered more recently.
    fn is_valid(&self) -> bool {
        fn absent_or(value: Option<u64>, is_valid: impl FnOnce(u64) -> bool) -> bool {
            value.map_or(true, is_valid)
        }

        absent_or(self.matrix_coefficients, |value| value <= 10)
            && absent_or(self.chroma_siting_horz, |value| value <= 2)
            && absent_or(self.chroma_siting_vert, |value| value <= 2)
            && absent_or(self.range, |value| value <= 3)
            && absent_or(self.transfer_characteristics, |value| (1..=18).contains(&value))
            && absent_or(self.primaries, |value| value <= 10 || value == 22)
            && self
                .mastering_metadata
                .as_ref()
                .map_or(true, MasteringMetadata::is_valid)
    }

    fn write(&self, out: &mut Vec<u8>, is_webm: bool) {
        let mut payload = Vec::new();
        for (id, value) in [
            (id::MATRIX_COEFFICIENTS, self.matrix_coefficients),
            (id::BITS_PER_CHANNEL, self.bits_per_channel),
            (id::CHROMA_SUBSAMPLING_HORZ, self.chroma_subsampling_horz),
            (id::CHROMA_SUBSAMPLING_VERT, self.chroma_subsampling_vert),
            (id::CB_SUBSAMPLING_HORZ, self.cb_subsampling_horz),
            (id::CB_SUBSAMPLING_VERT, self.cb_subsampling_vert),
            (id::CHROMA_SITING_HORZ, self.chroma_siting_horz),
            (id::CHROMA_SITING_VERT, self.chroma_siting_vert),
            (id::RANGE, self.range),
            (id::TRANSFER_CHARACTERISTICS, self.transfer_characteristics),
            (id::PRIMARIES, self.primaries),
            (id::MAX_CLL, self.max_cll),
            (id::MAX_FALL, self.max_fall),
        ] {
            if let Some(value) = value {
                put_uint(&mut payload, id, value);
            }
        }
        if let Some(metadata) = &self.mastering_metadata {
            metadata.write(&mut payload, is_webm);
        }
        if !payload.is_empty() {
            put_bytes(out, id::COLOUR, &payload);
        }
    }
}

/// Position of a colour on the CIE 1931 diagram.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Chromaticity {
    /// Horizontal coordinate, from 0 to 1.
    pub x: f32,
    /// Vertical coordinate, from 0 to 1.
    pub y: f32,
}

impl Chromaticity {
    pub(crate) fn is_valid(&self) -> bool {
        (0.0..=1.0).contains(&self.x) && (0.0..=1.0).contains(&self.y)
    }
}

/// The highest brightness that HDR pictures can have, in cd/m².
pub(crate) const MAX_LUMINANCE: f32 = 10_000.0;

/// The highest brightness of black that makes sense, in cd/m².
pub(crate) const MAX_BLACK_LUMINANCE: f32 = 1000.0;

/// The highest values that libwebm reads, which are just below those.
const MAX_WEBM_LUMINANCE: f32 = 9999.989;
const MAX_WEBM_BLACK_LUMINANCE: f32 = 999.989;

/// Properties of the display used to master a video.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MasteringMetadata {
    /// Red primary.
    pub red: Option<Chromaticity>,
    /// Green primary.
    pub green: Option<Chromaticity>,
    /// Blue primary.
    pub blue: Option<Chromaticity>,
    /// White point.
    pub white_point: Option<Chromaticity>,
    /// Maximum luminance, in cd/m². Must come with a minimum.
    ///
    /// This is at most 10,000. WebM files then have 9999.989, since libwebm refuses a file with more than 9999.99.
    pub luminance_max: Option<f32>,
    /// Minimum luminance, in cd/m².
    pub luminance_min: Option<f32>,
}

impl MasteringMetadata {
    fn is_valid(&self) -> bool {
        // libwebm compares an absent minimum as the largest float, hence rejects a maximum on its own.
        let luminance_max = self.luminance_max.unwrap_or(f32::MAX);
        let luminance_min = self.luminance_min.unwrap_or(f32::MAX);
        let is_luminance_valid = self.luminance_min.map_or(true, |min| {
            (0.0..=MAX_BLACK_LUMINANCE).contains(&min) && min <= luminance_max
        }) && self
            .luminance_max
            .map_or(true, |max| (0.0..=MAX_LUMINANCE).contains(&max) && max >= luminance_min);

        is_luminance_valid
            && [&self.red, &self.green, &self.blue, &self.white_point]
                .into_iter()
                .flatten()
                .all(Chromaticity::is_valid)
    }

    fn write(&self, out: &mut Vec<u8>, is_webm: bool) {
        let limit = |value: f32, limit: f32| if is_webm { value.min(limit) } else { value };
        let mut payload = Vec::new();
        if let Some(max) = self.luminance_max {
            put_float(&mut payload, id::LUMINANCE_MAX, limit(max, MAX_WEBM_LUMINANCE));
        }
        if let Some(min) = self.luminance_min {
            put_float(&mut payload, id::LUMINANCE_MIN, limit(min, MAX_WEBM_BLACK_LUMINANCE));
        }
        for (x_id, y_id, chromaticity) in [
            (id::PRIMARY_R_CHROMATICITY_X, id::PRIMARY_R_CHROMATICITY_Y, self.red),
            (id::PRIMARY_G_CHROMATICITY_X, id::PRIMARY_G_CHROMATICITY_Y, self.green),
            (id::PRIMARY_B_CHROMATICITY_X, id::PRIMARY_B_CHROMATICITY_Y, self.blue),
            (
                id::WHITE_POINT_CHROMATICITY_X,
                id::WHITE_POINT_CHROMATICITY_Y,
                self.white_point,
            ),
        ] {
            if let Some(Chromaticity { x, y }) = chromaticity {
                put_float(&mut payload, x_id, x);
                put_float(&mut payload, y_id, y);
            }
        }
        if !payload.is_empty() {
            put_bytes(out, id::MASTERING_METADATA, &payload);
        }
    }
}

/// Projection of a spherical video.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Projection {
    /// 0 for rectangular, 1 for equirectangular, 2 for a cube map, 3 for a mesh.
    pub kind: u64,
    /// Data specific to the kind of projection.
    pub private_data: Vec<u8>,
    /// Rotation around the vertical axis, in degrees.
    pub pose_yaw: f32,
    /// Rotation around the lateral axis, in degrees.
    pub pose_pitch: f32,
    /// Rotation around the longitudinal axis, in degrees.
    pub pose_roll: f32,
}

impl Projection {
    fn write(&self, out: &mut Vec<u8>) {
        put_master(out, id::PROJECTION, |out| {
            put_uint(out, id::PROJECTION_TYPE, self.kind);
            if !self.private_data.is_empty() {
                put_bytes(out, id::PROJECTION_PRIVATE, &self.private_data);
            }
            put_float(out, id::PROJECTION_POSE_YAW, self.pose_yaw);
            put_float(out, id::PROJECTION_POSE_PITCH, self.pose_pitch);
            put_float(out, id::PROJECTION_POSE_ROLL, self.pose_roll);
        });
    }
}

/// Whether the output can be patched once the final sizes are known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputKind {
    Seekable,
    Live,
}

/// Encoded start of a file. Offsets are relative to its first byte.
#[derive(Debug)]
pub(crate) struct EncodedHeader {
    pub(crate) bytes: Vec<u8>,
    /// Size field of the segment.
    pub(crate) segment_size_offset: usize,
    /// Start of the segment payload, which is the origin of the positions stored in the seek head and in the cues.
    pub(crate) payload_offset: usize,
    /// Placeholder for the duration, in seekable files.
    pub(crate) duration_offset: usize,
    /// ID and position, relative to the segment payload, of what precedes the clusters.
    pub(crate) seek_entries: Vec<SeekEntry>,
    /// Empty element to replace with the cues, in seekable files.
    pub(crate) cues_room: Option<Range<usize>>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SeekEntry {
    pub(crate) id: u32,
    pub(crate) position: u64,
}

impl EncodedHeader {
    pub(crate) fn new(header: &SegmentHeader, kind: OutputKind) -> Result<Self, MuxError> {
        header.validate()?;

        let mut bytes = Vec::new();
        put_master(&mut bytes, id::EBML, |out| {
            put_uint(out, id::EBML_VERSION, 1);
            put_uint(out, id::EBML_READ_VERSION, 1);
            put_uint(out, id::EBML_MAX_ID_LENGTH, 4);
            put_uint(out, id::EBML_MAX_SIZE_LENGTH, 8);
            let doc_type: &[u8] = if header.is_webm() { b"webm" } else { b"matroska" };
            put_bytes(out, id::DOC_TYPE, doc_type);
            put_uint(out, id::DOC_TYPE_VERSION, 4);
            put_uint(out, id::DOC_TYPE_READ_VERSION, 2);
        });

        put_id(&mut bytes, id::SEGMENT);
        let segment_size_offset = bytes.len();
        bytes.extend_from_slice(&UNKNOWN_SIZE);
        let payload_offset = bytes.len();

        if kind == OutputKind::Seekable {
            put_void(&mut bytes, SEEK_HEAD_SIZE);
        }

        let mut seek_entries = Vec::new();
        let mut begin = |id: u32, bytes: &Vec<u8>| {
            seek_entries.push(SeekEntry {
                id,
                position: (bytes.len() - payload_offset) as u64,
            });
        };

        begin(id::INFO, &bytes);
        let mut info = Vec::new();
        put_uint(&mut info, id::TIMECODE_SCALE, header.timecode_scale_ns);
        let offset_in_info = info.len();
        if kind == OutputKind::Seekable {
            put_float(&mut info, id::DURATION, 1.0);
        }
        if let Some(date) = header.date_utc_ns {
            put_date(&mut info, id::DATE_UTC, date);
        }
        if let Some(title) = &header.title {
            put_bytes(&mut info, id::TITLE, title);
        }
        put_bytes(&mut info, id::MUXING_APP, &header.muxing_app);
        put_bytes(&mut info, id::WRITING_APP, &header.writing_app);
        if !header.is_webm() {
            header.ids.write(&mut info);
            put_others(&mut info, &header.other_elements);
        }
        put_bytes(&mut bytes, id::INFO, &info);
        let duration_offset = bytes.len() - info.len() + offset_in_info;

        begin(id::TRACKS, &bytes);
        let is_webm = header.is_webm();
        put_master(&mut bytes, id::TRACKS, |out| {
            for (track, number) in header.tracks.iter().zip(1..) {
                track.write(out, number, is_webm);
            }
        });

        if !header.tags.is_empty() {
            begin(id::TAGS, &bytes);
            put_tags(&mut bytes, &header.tags, header);
        }
        if header.has_chapters() {
            begin(id::CHAPTERS, &bytes);
            header.put_chapter_lists(&mut bytes);
        }

        let cues_room = header
            .cues_room
            .filter(|room| kind == OutputKind::Seekable && *room >= 2);
        let cues_room = cues_room.map(|room| {
            let start = bytes.len();
            put_void(&mut bytes, room);
            start..bytes.len()
        });

        begin(id::CLUSTER, &bytes);

        Ok(Self {
            bytes,
            segment_size_offset,
            payload_offset,
            duration_offset,
            seek_entries,
            cues_room,
        })
    }
}

/// Encodes a seek head that takes exactly the room reserved for it. Leaves out the first entries if there are too many.
pub(crate) fn encode_seek_head(mut entries: &[SeekEntry]) -> Vec<u8> {
    loop {
        let mut payload = Vec::with_capacity(SEEK_HEAD_SIZE);
        for entry in entries {
            put_master(&mut payload, id::SEEK, |out| {
                put_uint(out, id::SEEK_ID, entry.id.into());
                put_uint(out, id::SEEK_POSITION, entry.position);
            });
        }
        if let Some(bytes) = encode_in_room(id::SEEK_HEAD, &payload, SEEK_HEAD_SIZE) {
            return bytes;
        }
        entries = entries.get(1..).unwrap_or_default();
    }
}

/// Returns a non-zero ID of at most 56 bits, like libwebm.
///
/// Track IDs only have to be distinct, so the random keys that std generates for its hash maps are good enough.
pub(crate) fn random_uid() -> u64 {
    let random = RandomState::new().build_hasher().finish();
    (random >> 8).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_numbers_start_at_one_and_stop_at_126() {
        let mut header = SegmentHeader::new("test");
        let track = Track::video(CodecId::Vp8, Dimensions::new(2, 2));
        for expected in 1..=126 {
            let number = header.add_track(track.clone()).expect("the track fits");
            assert_eq!(number.get(), expected);
        }
        assert!(header.add_track(track).is_err());
    }

    #[test]
    fn colour_checks_follow_libwebm() {
        assert!(Colour::default().is_valid());
        assert!(Colour::full_range_bt709().is_valid());

        let display_p3 = Colour {
            primaries: Some(12),
            ..Colour::default()
        };
        assert!(!display_p3.is_valid());

        let with_luminance = |luminance_min, luminance_max| Colour {
            mastering_metadata: Some(MasteringMetadata {
                luminance_min,
                luminance_max,
                ..MasteringMetadata::default()
            }),
            ..Colour::default()
        };
        assert!(with_luminance(Some(0.01), Some(1000.0)).is_valid());
        assert!(with_luminance(Some(0.01), None).is_valid());
        assert!(!with_luminance(None, Some(1000.0)).is_valid());
        assert!(!with_luminance(Some(500.0), Some(100.0)).is_valid());
        assert!(with_luminance(Some(1000.0), Some(10_000.0)).is_valid());
        assert!(!with_luminance(Some(0.01), Some(10_001.0)).is_valid());
        assert!(!with_luminance(Some(0.01), Some(f32::NAN)).is_valid());
    }

    #[test]
    fn seek_head_always_fills_its_room() {
        let largest = SeekEntry {
            id: id::CUES,
            position: (1 << 56) - 1,
        };
        let smallest = SeekEntry {
            id: id::INFO,
            position: 0,
        };
        for entries in [vec![smallest], vec![smallest; 5], vec![largest; 5]] {
            assert_eq!(encode_seek_head(&entries).len(), SEEK_HEAD_SIZE);
        }
    }

    #[test]
    fn random_uids_are_distinct_and_fit_in_56_bits() {
        let (first, second) = (random_uid(), random_uid());
        assert_ne!(first, second);
        for uid in [first, second] {
            assert!(uid > 0 && uid < 1 << 56, "uid {uid:#x}");
        }
    }
}
