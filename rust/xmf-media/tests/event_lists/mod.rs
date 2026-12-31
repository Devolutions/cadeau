//! Recordings with events and a list of them, which is not always right. The tests of `cadeau-cli` use them too.

use std::io::Cursor;

use xmf_media::VideoCodec;
use xmf_webm::{Encryption, Muxer, Reader, TextCue, TextKind, Track};

use crate::recordings::{encode, frame, webm_header};

const MS: u64 = 1_000_000;

/// What the list has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum List {
    Right,
    /// Events at the same times, with other texts.
    OtherTexts,
    /// All the events, and one that is not between the pictures.
    OneMore,
}

impl List {
    pub(crate) const ALL: [Self; 3] = [Self::Right, Self::OtherTexts, Self::OneMore];
}

/// Texts that are in these recordings, all of them for at least one [`List`]. The third event is from 2 to 2.5 s.
pub(crate) const TEXTS: [&str; 9] = [
    "event0", "event1", "event2", "event3", "other0", "other1", "other2", "other3", "missing",
];

type FileMuxer = Muxer<Cursor<Vec<u8>>>;

/// Makes a recording with four events of half a second, from 0, 1, 2 and 3 s. To encrypt it, `set_cipher` gives the key.
pub(crate) fn recording(list: List, set_cipher: Option<&dyn Fn(&mut FileMuxer)>) -> Vec<u8> {
    let events =
        |name: &str| -> Vec<(u64, String)> { (0..4).map(|index| (index * 1000, format!("{name}{index}"))).collect() };
    let write = |events: &[(u64, String)], has_list: bool| {
        let video = encode(VideoCodec::Vp8);
        let (mut header, track) = webm_header(VideoCodec::Vp8, &video[0].data);
        let text = header.add_track(Track::text(TextKind::Metadata)).unwrap();
        header.has_event_list = has_list;
        for track in &mut header.tracks {
            track.encryption = set_cipher.map(|_| Encryption::new(b"key"));
        }
        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
        if let Some(set_cipher) = set_cipher {
            set_cipher(&mut muxer);
        }
        let mut events = events.iter().peekable();
        for packet in &video {
            muxer.write_frame(frame(track, packet)).unwrap();
            while let Some((time_ms, content)) = events.next_if(|(time_ms, _)| time_ms * MS <= packet.time_ns) {
                let cue = TextCue::new(content);
                muxer.write_text(text, time_ms * MS, Some(500 * MS), &cue).unwrap();
            }
        }
        muxer.finalize().unwrap().into_inner()
    };
    let right = events("event");
    let listed = match list {
        List::Right => return write(&right, true),
        List::OtherTexts => events("other"),
        List::OneMore => {
            let mut events = right.clone();
            events.insert(3, (2200, "missing".to_owned()));
            events
        }
    };
    let with_list = write(&listed, true);
    let mut reader = Reader::new(Cursor::new(&with_list)).unwrap();
    let range = reader.event_list_range().unwrap().unwrap();
    let range = usize::try_from(range.start).unwrap()..usize::try_from(range.end).unwrap();
    insert_list(&write(&right, false), &with_list[range])
}

/// Adds the list of another file before the index, and corrects the positions, so that a reader accepts it.
fn insert_list(file: &[u8], list: &[u8]) -> Vec<u8> {
    const SEGMENT: [u8; 4] = [0x18, 0x53, 0x80, 0x67];
    const CUES: [u8; 4] = [0x1C, 0x53, 0xBB, 0x6B];

    let start = file.windows(4).position(|bytes| bytes == SEGMENT).unwrap() + 12;
    let cues = file.windows(4).rposition(|bytes| bytes == CUES).unwrap();
    let mut list = list.to_vec();
    // After the header of the element, the mark and the version.
    list[23..31].copy_from_slice(&((cues - start) as u64).to_be_bytes());
    let mut changed = [&file[..cues], &list, &file[cues..]].concat();
    let size = (changed.len() - start) as u64 | 1 << 56;
    changed[start - 8..start].copy_from_slice(&size.to_be_bytes());
    // The seek head has the ID of the index, then its position: an ID of two bytes, a size and the value.
    let entry = file.windows(4).position(|bytes| bytes == CUES).unwrap() + 4;
    assert_eq!(file[entry..entry + 2], [0x53, 0xAC]);
    let len = usize::from(file[entry + 2] & 0x7F);
    let position = (cues + list.len() - start) as u64;
    changed[entry + 3..][..len].copy_from_slice(&position.to_be_bytes()[8 - len..]);
    changed
}
