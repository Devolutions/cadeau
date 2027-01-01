//! Search for parts of a file in the data of its packets.
//!
//! When the size of a frame is wrong in a damaged file, its data goes on over what follows: texts, sound, pictures, or the list of the
//! events. A copy of this frame would have all of it, although a player never shows it. The size alone does not tell this, and the
//! data of a frame can have any bytes. So this looks for the elements of the file, with rules that random bytes almost never follow.

use core::ops::Range;

use crate::VideoCodec;

/// What the list of the events of a WebM file starts and ends with.
const EVENT_LIST_MARK: &[u8] = b"CADEAU_EVENTS";

const SIMPLE_BLOCK: u8 = 0xA3;
const BLOCK_GROUP: u8 = 0xA0;
const BLOCK: u8 = 0xA1;
const VOID: u8 = 0xEC;
const CRC: u8 = 0xBF;

/// Elements that are not in a cluster, and the cluster itself, with what each one can start with.
const TOP_ELEMENTS: [([u8; 4], &[&[u8]]); 9] = [
    // Time, previous size, position.
    ([0x1F, 0x43, 0xB6, 0x75], &[&[0xE7], &[0xAB], &[0xA7]]),
    ([0x1C, 0x53, 0xBB, 0x6B], &[&[0xBB]]),
    ([0x12, 0x54, 0xC3, 0x67], &[&[0x73, 0x73]]),
    ([0x10, 0x43, 0xA7, 0x70], &[&[0x45, 0xB9]]),
    // Time scale, duration, date, title, applications, identifier.
    (
        [0x15, 0x49, 0xA9, 0x66],
        &[
            &[0x2A, 0xD7, 0xB1],
            &[0x44, 0x89],
            &[0x44, 0x61],
            &[0x7B, 0xA9],
            &[0x4D, 0x80],
            &[0x57, 0x41],
            &[0x73, 0xA4],
        ],
    ),
    ([0x16, 0x54, 0xAE, 0x6B], &[&[0xAE]]),
    ([0x11, 0x4D, 0x9B, 0x74], &[&[0x4D, 0xBB]]),
    ([0x19, 0x41, 0xA4, 0x69], &[&[0x61, 0xA7]]),
    // The start of another file.
    ([0x1A, 0x45, 0xDF, 0xA3], &[&[0x42]]),
];

/// Track number, time and flags of a block.
const BLOCK_HEAD_LEN: usize = 4;

/// Most time between two blocks that follow each other, in units of the file, which are almost always milliseconds.
const MAX_STEP: i32 = 10_000;

/// Bytes of a text that are enough to know that a block is one.
const SURE_TEXT_LEN: usize = 8;

/// The same when the text is cut by the end of the frame.
const CUT_TEXT_LEN: usize = 4;

/// The same for a text of an MP4 file, which has only a size before it.
const SURE_MP4_TEXT_LEN: usize = 12;

/// The same when the text is cut, so that its size can be almost anything.
const CUT_MP4_TEXT_LEN: usize = 20;

/// Most bytes of a text that are checked, so that the time never grows with the square of the size of a frame.
const MAX_CHECKED_LEN: usize = 64;

/// The bytes that [`WebM::has_element_at`] looks at.
const STARTS: [bool; 256] = {
    let mut starts = [false; 256];
    starts[SIMPLE_BLOCK as usize] = true;
    starts[BLOCK_GROUP as usize] = true;
    starts[EVENT_LIST_MARK[0] as usize] = true;
    let mut index = 0;
    while index < TOP_ELEMENTS.len() {
        starts[TOP_ELEMENTS[index].0[0] as usize] = true;
        index += 1;
    }
    starts
};

/// Looks for what follows a frame of a file in its data.
#[derive(Debug, Clone, Copy)]
pub(super) enum Search {
    WebM {
        /// The largest number that a track can have in the original file.
        last_track: u8,
        has_texts: bool,
        codec: VideoCodec,
    },
    Mp4 {
        has_texts: bool,
    },
}

impl Search {
    pub(super) fn webm(tracks: usize, has_texts: bool, codec: VideoCodec) -> Self {
        /// The numbers of the original are not known. They nearly always follow each other, but a track can miss in the copy.
        const MIN_TRACKS: u8 = 4;
        /// Larger numbers take two bytes.
        const MAX_TRACKS: u8 = 126;

        let last_track = u8::try_from(tracks).map_or(MAX_TRACKS, |tracks| tracks.clamp(MIN_TRACKS, MAX_TRACKS));
        Self::WebM {
            last_track,
            has_texts,
            codec,
        }
    }

    /// Tells whether the data of a packet has something else of the file.
    pub(super) fn finds_in(self, data: &[u8]) -> bool {
        match self {
            Self::WebM {
                last_track,
                has_texts,
                codec,
            } => {
                let webm = WebM {
                    data,
                    last_track,
                    has_texts,
                    codec,
                };
                let mut starts = data.iter().enumerate().filter(|(_, byte)| STARTS[usize::from(**byte)]);
                starts.any(|(position, _)| webm.has_element_at(position))
            }
            Self::Mp4 { has_texts } => (0..data.len()).any(|position| {
                let data = &data[position..];
                is_mp4_header(data) || has_texts && is_mp4_event(data)
            }),
        }
    }

    /// The same for a packet of a text track. Any text is right there, even one that looks like something else. What follows a text in
    /// a file always has bytes that a text does not have.
    pub(super) fn finds_in_text(self, data: &[u8]) -> bool {
        let is_only_text = std::str::from_utf8(data).is_ok_and(|text| text.bytes().all(is_letter));
        !is_only_text && self.finds_in(data)
    }
}

#[derive(Clone, Copy)]
struct WebM<'a> {
    data: &'a [u8],
    last_track: u8,
    has_texts: bool,
    codec: VideoCodec,
}

/// Start of a block, which can go over the end of the data.
struct FoundBlock {
    time: i16,
    flags: u8,
    /// Where the content of the block should be.
    content: Range<usize>,
    /// Where the next element should be.
    end: usize,
    is_in_group: bool,
}

impl WebM<'_> {
    fn has_element_at(self, position: usize) -> bool {
        let data = &self.data[position..];
        match data[0] {
            SIMPLE_BLOCK | BLOCK_GROUP => self.has_block_at(position),
            _ => data.starts_with(EVENT_LIST_MARK) || is_top_element(data),
        }
    }

    fn has_block_at(self, position: usize) -> bool {
        let Some(block) = self.block_at(position) else {
            return false;
        };
        if self.has_texts && self.is_text(&block) || self.is_key_frame(&block) {
            return true;
        }
        // One block of sound looks too much like random bytes, so it is not found. So does another picture, but the one that follows
        // a group that is copied is always a key frame.
        self.block_at(block.end)
            .is_some_and(|next| (i32::from(next.time) - i32::from(block.time)).abs() <= MAX_STEP)
    }

    fn block_at(self, position: usize) -> Option<FoundBlock> {
        let id = *self.data.get(position)?;
        let (mut start, size) = size_at(self.data, position + 1)?;
        let end = start.checked_add(size)?;
        let mut content_end = end;
        if id == BLOCK_GROUP {
            if *self.data.get(start)? != BLOCK {
                return None;
            }
            let (block_start, block_size) = size_at(self.data, start + 1)?;
            start = block_start;
            content_end = start.checked_add(block_size).filter(|block_end| *block_end <= end)?;
        } else if id != SIMPLE_BLOCK {
            return None;
        }
        let &[track, time_high, time_low, flags] = self.data.get(start..start + BLOCK_HEAD_LEN)? else {
            return None;
        };
        let content = start + BLOCK_HEAD_LEN..content_end;
        let is_track = (0x81..=0x80 | self.last_track).contains(&track);
        // Those of the lacing, which is rare, and those that have no meaning.
        let has_other_flags = flags & 0x76 != 0;
        (is_track && !has_other_flags && content.start < content.end).then_some(FoundBlock {
            time: i16::from_be_bytes([time_high, time_low]),
            flags,
            content,
            end,
            is_in_group: id == BLOCK_GROUP,
        })
    }

    fn is_key_frame(self, block: &FoundBlock) -> bool {
        const KEY_FRAME: u8 = 0x80;

        let content = &self.data[block.content.start..block.content.end.min(self.data.len())];
        // A group does not have this flag, and tells it in another way. A key frame has no other flag.
        let has_flag = block.flags == KEY_FRAME || block.is_in_group && block.flags == 0;
        has_flag
            && match self.codec {
                VideoCodec::Vp8 | VideoCodec::Vp9 => self.codec.is_key_frame(content),
                VideoCodec::Av1 => is_av1_key_frame(content),
                // It is only in MP4 files.
                VideoCodec::H264 => false,
            }
    }

    fn is_text(self, block: &FoundBlock) -> bool {
        // Texts are key frames, and nothing else.
        if block.flags & 0x7F != 0 {
            return false;
        }
        let is_cut = block.content.end > self.data.len();
        let content = &self.data[block.content.start..block.content.end.min(self.data.len())];
        if content.is_empty() || !is_text(content, is_cut) {
            return false;
        }
        // The header of a group is already hard to find in random bytes.
        block.is_in_group
            || content.len() >= if is_cut { CUT_TEXT_LEN } else { SURE_TEXT_LEN }
            || !is_cut && content.len() > 1 && self.can_follow_block(block.end)
    }

    /// Tells whether an element that can be after a block starts there, or whether this is the end.
    fn can_follow_block(self, position: usize) -> bool {
        let Some(rest) = self.data.get(position..).filter(|rest| !rest.is_empty()) else {
            return true;
        };
        let is_cut_top_element = || {
            TOP_ELEMENTS
                .iter()
                .any(|(id, _)| id.starts_with(&rest[..rest.len().min(4)]))
        };
        matches!(rest[0], SIMPLE_BLOCK | BLOCK_GROUP | VOID | CRC) || is_cut_top_element()
    }
}

fn is_top_element(data: &[u8]) -> bool {
    let Some((_, starts)) = TOP_ELEMENTS.iter().find(|(id, _)| data.starts_with(id)) else {
        return false;
    };
    let Some((content, _)) = size_at(data, 4) else {
        return false;
    };
    let content = &data[content..];
    matches!(content.first(), Some(&(VOID | CRC))) || starts.iter().any(|start| content.starts_with(start))
}

/// Reads the size of an element. Returns where it ends, and the size. One that is not known is very large, also in 32 bits.
fn size_at(data: &[u8], position: usize) -> Option<(usize, usize)> {
    const MAX_SIZE: usize = usize::MAX / 4;

    let first = *data.get(position)?;
    let len = first.leading_zeros() as usize + 1;
    let bytes = data.get(position..position.checked_add(len)?)?;
    let marker = 1 << u8::BITS.checked_sub(first.leading_zeros() + 1)?;
    let first_bits = u64::from(first ^ marker);
    let size = bytes[1..]
        .iter()
        .fold(first_bits, |size, byte| size << 8 | u64::from(*byte));
    Some((position + len, usize::try_from(size).unwrap_or(MAX_SIZE).min(MAX_SIZE)))
}

/// Tells whether this is the start of a key frame of AV1: a sequence header, and then a frame. It can be cut anywhere after that.
fn is_av1_key_frame(data: &[u8]) -> bool {
    const DELIMITER: [u8; 2] = [0x12, 0];
    const SEQUENCE_HEADER: u8 = 0x0A;
    const FRAME_HEADER: u8 = 3;
    const FRAME: u8 = 6;

    let data = data.strip_prefix(&DELIMITER).unwrap_or(data);
    let &[SEQUENCE_HEADER, len @ 4..=0x20, ref rest @ ..] = data else {
        return false;
    };
    // The profile, from 0 to 2, and two flags that only single pictures have.
    let is_video = rest.first().is_some_and(|start| *start < 0x60 && start & 0x18 == 0);
    let has_frame = |start: &u8| start & 0x81 == 0 && [FRAME_HEADER, FRAME].contains(&(start >> 3));
    is_video && rest.get(usize::from(len)).is_some_and(has_frame)
}

/// Tells whether a text can have this byte.
fn is_letter(byte: u8) -> bool {
    !byte.is_ascii_control() || matches!(byte, b'\n' | b'\r' | b'\t')
}

/// Tells whether this starts with a text. The end of a text that is cut can be in the middle of a character.
fn is_text(data: &[u8], is_cut: bool) -> bool {
    let is_cut = is_cut || data.len() > MAX_CHECKED_LEN;
    let data = &data[..data.len().min(MAX_CHECKED_LEN)];
    data.iter().all(|byte| is_letter(*byte))
        && match std::str::from_utf8(data) {
            Ok(_) => true,
            Err(error) => is_cut && error.error_len().is_none(),
        }
}

/// Tells whether the header of an MP4 file, which has the tags, or the one of a fragment starts here.
fn is_mp4_header(data: &[u8]) -> bool {
    // Each box has its size, and then its name. The first one in these has a name too.
    matches!(data.get(4..8), Some(b"moov" | b"moof"))
        && data
            .get(12..16)
            .is_some_and(|name| name.iter().all(u8::is_ascii_lowercase))
}

/// Tells whether an event of an MP4 file starts here: the size of a text, its kind, a new line, and the rest.
fn is_mp4_event(data: &[u8]) -> bool {
    /// Longer events are not looked for when they are cut.
    const MAX_CUT_LEN: usize = 4096;
    const MIN_KIND_LEN: usize = 2;

    let &[high, low, ref rest @ ..] = data else {
        return false;
    };
    let len = usize::from(u16::from_be_bytes([high, low]));
    let text = &rest[..len.min(rest.len()).min(MAX_CHECKED_LEN)];
    let is_cut = len > rest.len();
    let min_len = if is_cut { CUT_MP4_TEXT_LEN } else { SURE_MP4_TEXT_LEN };
    if text.len() < min_len || is_cut && len > MAX_CUT_LEN {
        return false;
    }
    // Any other text is possible, but a kind is nearly always a word, which has more than one letter.
    let is_word = |byte: &u8| byte.is_ascii_alphanumeric() || b" -_.:/".contains(byte);
    let kind_len = text.iter().take_while(|byte| is_word(byte)).count();
    kind_len >= MIN_KIND_LEN
        && text[0].is_ascii_alphabetic()
        && text.get(kind_len) == Some(&b'\n')
        && is_text(text, len > text.len())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)] // A panic is how a test fails.
mod tests {
    use std::io::Cursor;

    use xmf_webm::{CodecId, Dimensions, Frame, Muxer, SegmentHeader, Tag, TextCue, TextKind, Track, TrackNumber};

    use super::*;

    const MP4: Search = Search::Mp4 { has_texts: true };

    /// Bytes that look random.
    fn noise(seed: u64) -> impl Iterator<Item = u8> {
        let mut state = seed;
        core::iter::repeat_with(move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_be_bytes()[0]
        })
    }

    const TEXTS: [&str; 5] = ["a", "ab", "abcd", "the first secret", "\u{e9}\u{e8} \u{20ac}"];

    /// Writes pictures, sound and texts. Returns the file, and where the pictures and the sound are in it.
    fn file(is_live: bool, duration_ns: Option<u64>) -> (Vec<u8>, Vec<Range<usize>>) {
        fn write<W: std::io::Write>(
            muxer: &mut Muxer<W>,
            tracks: [TrackNumber; 3],
            duration_ns: Option<u64>,
        ) -> Vec<Vec<u8>> {
            let mut frames = Vec::new();
            for (index, text) in (0u8..).zip(TEXTS) {
                for (track, is_video) in [(tracks[0], true), (tracks[1], false)] {
                    let start: &[u8] = if is_video {
                        b"\x10\0\0\x9D\x01\x2A\x80\x02\xE0\x01"
                    } else {
                        b"\xF8"
                    };
                    let seed = u64::from(index) << 1 | u64::from(is_video) | 1 << 40;
                    let data: Vec<u8> = start.iter().copied().chain(noise(seed).take(90)).collect();
                    let frame = Frame {
                        track,
                        timestamp_ns: u64::from(index) * 100_000_000,
                        is_keyframe: true,
                        discard_padding_ns: None,
                        data: &data,
                    };
                    muxer.write_frame(frame).unwrap();
                    frames.push(data);
                }
                let time_ns = u64::from(index) * 100_000_000;
                muxer
                    .write_text(tracks[2], time_ns, duration_ns, &TextCue::new(text))
                    .unwrap();
            }
            frames
        }
        let mut header = SegmentHeader::new("test");
        header.has_event_list = !is_live;
        let video = header
            .add_track(Track::video(CodecId::Vp8, Dimensions::new(640, 480)))
            .unwrap();
        let mut sound = Track::audio(CodecId::Opus, 48_000.0, 2);
        sound.codec_private = Some(b"OpusHead\x01\x02\0\0\x80\xBB\0\0\0\0\0".to_vec());
        let sound = header.add_track(sound).unwrap();
        let text = header.add_track(Track::text(TextKind::Metadata)).unwrap();
        let tracks = [video, sound, text];
        let (file, frames) = if is_live {
            let mut muxer = Muxer::new_live(Vec::new(), header).unwrap();
            let frames = write(&mut muxer, tracks, duration_ns);
            (muxer.finalize().unwrap(), frames)
        } else {
            let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
            let frames = write(&mut muxer, tracks, duration_ns);
            muxer.add_tag(Tag::new("COMMENT", "about the secret")).unwrap();
            (muxer.finalize().unwrap().into_inner(), frames)
        };
        let find = |data: &Vec<u8>| file.windows(data.len()).position(|bytes| bytes == data).unwrap();
        let ranges = frames.iter().map(|data| find(data)..find(data) + data.len()).collect();
        (file, ranges)
    }

    fn search() -> Search {
        Search::webm(3, true, VideoCodec::Vp8)
    }

    #[test]
    fn a_frame_that_goes_over_a_text_is_found() {
        for is_live in [false, true] {
            for duration_ns in [Some(50_000_000), None] {
                let (file, frames) = file(is_live, duration_ns);
                for frame in &frames {
                    assert!(!search().finds_in(&file[frame.clone()]));
                }
                for frame in &frames {
                    // Where the next text starts, after the lines of the cue that are before it.
                    let text = TEXTS.iter().filter_map(|text| {
                        // A cue without an identifier nor settings.
                        let encoded = format!("\n\n{text}").into_bytes();
                        let position = file[frame.end..]
                            .windows(encoded.len())
                            .position(|bytes| bytes == encoded)?;
                        Some((frame.end + position, encoded.len()))
                    });
                    let (start, len) = text.min().unwrap();
                    let first = start
                        + if duration_ns.is_some() {
                            1
                        } else {
                            len.min(CUT_TEXT_LEN)
                        };
                    for end in first..=file.len() {
                        let message = format!("live: {is_live}, {duration_ns:?}, {frame:?}, up to {end}");
                        assert!(search().finds_in(&file[frame.start..end]), "{message}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_frame_that_goes_over_sound_and_pictures_is_found() {
        let (file, frames) = file(false, None);
        let search = Search::webm(2, false, VideoCodec::Vp8);
        for pair in frames.windows(3) {
            // The text between them counts as a block too, and one block is not enough.
            let end = pair[2].start + 1;
            assert!(search.finds_in(&file[pair[0].start..end]), "{pair:?}");
        }
    }

    #[test]
    fn the_start_of_a_key_frame_is_found() {
        let vp8: &[u8] = b"\x10\0\0\x9D\x01\x2A\x80\x02\xE0\x01";
        let vp9: &[u8] = b"\x82\x49\x83\x42\x40\x27\xF0\x1D\xF6\0\x38";
        let sequence = b"\x0A\x0B\0\0\0\x04\x3C\xFF\xBC\xFB\x1E\x04\x41";
        let av1 = [sequence, &b"\x32\x40\x10"[..]].concat();
        let av1_with_delimiter = [b"\x12\0", &av1[..]].concat();
        for (codec, key) in [
            (VideoCodec::Vp8, vp8),
            (VideoCodec::Vp9, vp9),
            (VideoCodec::Av1, &av1),
            (VideoCodec::Av1, &av1_with_delimiter),
        ] {
            let sound: Vec<u8> = noise(13).take(50).collect();
            let search = Search::webm(2, false, codec);
            for (flags, is_key) in [(0x80, true), (0, false)] {
                // A block of 1000 bytes, whose end is not there.
                let head = [0xA3, 0x43, 0xE8, 0x81, 0, 20, flags];
                let data = [&sound[..], &head, key].concat();
                assert_eq!(search.finds_in(&data), is_key, "{codec}");
            }
            let group = [0xA0, 0x43, 0xF0, 0xA1, 0x43, 0xE8, 0x81, 0, 20, 0];
            assert!(search.finds_in(&[&sound[..], &group, key].concat()), "{codec}");
            assert!(!search.finds_in(key), "{codec}");
        }
    }

    #[test]
    fn the_end_of_a_file_is_found() {
        let (file, frames) = file(false, None);
        let last = frames.last().unwrap();
        // Without the last text.
        let mark = file.windows(13).position(|bytes| bytes == EVENT_LIST_MARK).unwrap();
        let search = Search::webm(2, false, VideoCodec::Vp8);
        let data = |from: usize, to: usize| [&file[last.clone()], &file[from..to]].concat();
        assert!(!search.finds_in(&data(mark, mark + 12)));
        assert!(search.finds_in(&data(mark, mark + 13)));
        let tag = file
            .windows(16)
            .rposition(|bytes| bytes == b"about the secret")
            .unwrap();
        let tags = file[..tag]
            .windows(4)
            .rposition(|bytes| bytes == TOP_ELEMENTS[2].0)
            .unwrap();
        assert!(search.finds_in(&data(tags, tag + 1)));
    }

    #[test]
    fn a_cluster_without_a_size_is_found() {
        let cluster = b"\x1F\x43\xB6\x75\x01\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xE7";
        let sound: Vec<u8> = noise(19).take(50).collect();
        assert!(search().finds_in(&[&sound, &cluster[..]].concat()));
        assert!(!search().finds_in(&[&sound, &cluster[..12]].concat()));
    }

    #[test]
    fn events_of_mp4_files_are_found_in_sound() {
        let sound: Vec<u8> = noise(7).take(100).collect();
        let short = b"\0\x0Dwindow\nsecret";
        let long = b"\x01\0window\nThe title of a window with a secret";
        for sample in [&short[..], &long[..2 + CUT_MP4_TEXT_LEN], long] {
            let data = [&sound, sample].concat();
            assert!(MP4.finds_in(&data));
        }
        assert!(!MP4.finds_in(&sound));
    }

    #[test]
    fn the_header_of_an_mp4_file_is_found() {
        let sound: Vec<u8> = noise(17).take(100).collect();
        let search = Search::Mp4 { has_texts: false };
        for header in [b"\0\0\x10\0moov\0\0\0\x6Cmvhd", b"\0\0\x10\0moof\0\0\0\x10mfhd"] {
            assert!(search.finds_in(&[&sound, &header[..]].concat()));
            assert!(!search.finds_in(&[&sound, &header[..15]].concat()));
        }
    }

    #[test]
    fn any_text_is_right_in_a_text_track() {
        let texts = [
            "window\n\nfirst line\nsecond line, which is longer",
            "window\n\nCADEAU_EVENTS",
            "\n\n\u{a3}\u{c1}A\u{c0} is a text",
        ];
        for text in texts {
            for search in [MP4, search()] {
                assert!(!search.finds_in_text(text.as_bytes()), "{text}");
            }
        }
        // They would be found somewhere else.
        assert!(MP4.finds_in(texts[0].as_bytes()));
        assert!(search().finds_in(texts[1].as_bytes()));
        assert!(search().finds_in(texts[2].as_bytes()));

        let (file, _) = file(true, None);
        let start = file.windows(4).position(|bytes| bytes == b"\n\nab").unwrap();
        assert!(!search().finds_in_text(&file[start..start + 4]));
        assert!(search().finds_in_text(&file[start..]));
    }

    #[test]
    fn the_time_does_not_grow_with_long_texts() {
        // Each position could be a text that goes up to the end, where it is not one.
        let sound = [&vec![b'a'; 1 << 22][..], b"\0"].concat();
        assert!(!MP4.finds_in(&sound));
        // A block of 2 MB without a track that is known, in valid UTF-8.
        let blocks = b"\xC2\xA3\x21aaa".repeat(1 << 19);
        assert!(!search().finds_in(&blocks));
    }

    #[test]
    #[ignore = "takes minutes; run with --release"]
    fn random_bytes_are_accepted() {
        const LEN: usize = 1 << 20;
        const GIGABYTES: usize = 16;
        let mut bytes = noise(11);
        let mut data = vec![0; LEN];
        let mut found = [0; 4];
        let codecs = [VideoCodec::Vp8, VideoCodec::Vp9, VideoCodec::Av1];
        for _ in 0..GIGABYTES << 10 {
            data.iter_mut()
                .zip(&mut bytes)
                .for_each(|(byte, random)| *byte = random);
            // Frames of 16 KB.
            for frame in data.chunks(1 << 14) {
                for (codec, found) in codecs.into_iter().zip(&mut found) {
                    *found += u32::from(Search::webm(3, true, codec).finds_in(frame));
                }
                found[3] += u32::from(MP4.finds_in(frame));
            }
        }
        // The events of MP4 files have little to recognize. This is weeks of sound.
        assert!(found[..3] == [0; 3] && found[3] <= 2, "{found:?}");
    }
}
