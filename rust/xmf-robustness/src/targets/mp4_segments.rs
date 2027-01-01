//! What divides any MP4 file into segments.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{self, Cursor, Write};
use std::rc::Rc;

use xmf_mp4::file::{MediaKind, Reader, SegmentOptions, WriteError};

use super::ToyCipher;
use crate::input::Input;

type Files = Rc<RefCell<HashMap<String, Vec<u8>>>>;

/// A file that stays in memory.
struct File(Files, String);

impl Write for File {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut files = self.0.borrow_mut();
        files.entry(self.1.clone()).or_default().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Divides the file, puts the segments of each track together, and compares the packets.
pub(crate) fn mp4_segments(data: &[u8]) {
    let mut input = Input(data);
    let choice = input.byte();
    let file = input.0;
    let Ok(mut reader) = Reader::new(Cursor::new(file)) else {
        return;
    };
    if choice & 1 != 0 {
        for id in reader.key_ids() {
            reader.add_key(id, ToyCipher(id[0]));
        }
    }
    let mut expected = vec![Vec::new(); reader.tracks().len()];
    while let Some(packet) = reader.next_packet().expect("a slice does not fail") {
        expected[packet.track].extend_from_slice(packet.data);
    }

    let mut options = SegmentOptions::default();
    options.min_duration_ns = u64::from(choice >> 1) * 100_000_000;
    let files = Files::default();
    let mut movie = reader.into_movie();
    // Those of a damaged file can have other numbers now.
    let tracks: Vec<_> = movie.tracks().map(|track| (track.id, track.kind)).collect();
    if choice & 1 != 0 {
        movie.decrypt();
    }
    let result = movie.write_segments(&options, |name| Ok(File(Rc::clone(&files), name.to_owned())));
    let left_out = match result {
        Ok(left_out) => left_out,
        Err(
            WriteError::NoPackets
            | WriteError::External
            | WriteError::Encrypted
            | WriteError::MissingKey(_)
            | WriteError::TooLarge,
        ) => return,
        Err(error) => panic!("the packets are not copied: {error}"),
    };
    let files = files.take();
    let size: usize = files.values().map(Vec::len).sum();
    assert!(size <= 4096 * file.len() + 8192, "{size} bytes from {}", file.len());
    for list in files
        .iter()
        .filter(|(name, _)| name.ends_with(".mpd") || name.ends_with(".m3u8"))
    {
        assert!(std::str::from_utf8(list.1).is_ok(), "{} is not a text", list.0);
    }
    let mut counts = [0; 2];
    for ((id, kind), expected) in tracks.into_iter().zip(expected) {
        let (prefix, count) = match kind {
            MediaKind::Video => ("video", &mut counts[0]),
            MediaKind::Audio => ("audio", &mut counts[1]),
            _ => continue,
        };
        if left_out.contains(&id) {
            continue;
        }
        *count += 1;
        let name = match *count {
            1 => prefix.to_owned(),
            count => format!("{prefix}{count}"),
        };
        let mut joined = files[&format!("{name}-init.mp4")].clone();
        for segment in (1..).map_while(|number| files.get(&format!("{name}-{number}.m4s"))) {
            joined.extend_from_slice(segment);
        }
        let mut reader = Reader::new(Cursor::new(&joined[..])).expect("the segments are valid");
        let mut packets = Vec::new();
        while let Some(packet) = reader.next_packet().expect("a slice does not fail") {
            packets.extend_from_slice(packet.data);
        }
        assert!(packets == expected, "{name} has other packets");
    }
}
