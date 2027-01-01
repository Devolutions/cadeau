//! Tags, covers and chapters of any MP4 file.

use std::io::Cursor;

use xmf_mp4::file::{Chapter, Cover, CoverFormat, Layout, MediaKind, Reader};

use crate::input::Input;

/// The first tags have a form of their own in the file.
const NAMES: [&str; 8] = ["TITLE", "TRACK", "BPM", "DISC", "COMPILATION", "Any", "é", "COMMENT"];

/// Reads what a file has, replaces it, and reads it again.
pub(crate) fn mp4_metadata(data: &[u8]) {
    let mut input = Input(data);
    let choice = input.byte();
    let options = input.byte();
    let mut options = Input(input.take(options.into()));
    let file = input.0;
    let Ok(mut reader) = Reader::new(Cursor::new(file)) else {
        return;
    };
    let read = reader.read_chapters().expect("a slice does not fail");
    let titles_len: usize = read.iter().map(|chapter| chapter.title.len()).sum();
    let tags_len: usize = reader.tags().iter().map(|(name, value)| name.len() + value.len()).sum();
    let covers_len: usize = reader.covers().iter().map(|cover| cover.data.len()).sum();
    // A title that is not valid becomes longer, and several packets can have the same data.
    assert!(titles_len <= 8 * file.len(), "titles of {titles_len} bytes");
    assert!(tags_len <= 8 * file.len() && covers_len <= file.len());

    let mut tags = Vec::new();
    let mut chapters = Vec::new();
    for number in 0..options.byte() % 8 {
        let len = options.byte().into();
        let value = String::from_utf8_lossy(options.take(len)).into_owned();
        chapters.push(Chapter {
            start_ns: u64::from(options.u16()) << (number * 4),
            title: value.clone(),
        });
        tags.push((NAMES[usize::from(number)].to_owned(), value));
    }
    let covers: Vec<_> = (0..choice >> 6)
        .map(|_| Cover {
            format: CoverFormat::Png,
            data: options.take(5),
        })
        .collect();

    let mut movie = reader.into_movie();
    if choice & 1 != 0 {
        movie.set_tags(&tags);
    }
    if choice & 2 != 0 {
        movie.set_covers(&covers);
    }
    if choice & 4 != 0 {
        movie.retain_tracks(|track| track.kind != MediaKind::Text);
    }
    if choice & 8 != 0 {
        movie.set_chapters(&chapters);
    }
    let expected_tags = movie.tags();
    let expected_chapters = movie.read_chapters().expect("a slice does not fail");
    if choice & 1 != 0 {
        assert_eq!(expected_tags.len(), tags.len(), "tags are missing");
    }
    if choice & 2 != 0 {
        assert_eq!(movie.covers().len(), covers.len(), "covers are missing");
    }
    if choice & 8 != 0 {
        let end_ns = movie.duration_ns();
        let is_listed = |chapter: &&Chapter| chapter.start_ns < end_ns;
        assert!(expected_chapters.len() <= chapters.iter().filter(is_listed).count());
    }
    let layout = if choice & 16 == 0 {
        Layout::IndexFirst
    } else {
        Layout::Fragments { min_duration_ns: 1 }
    };
    let Ok(copy) = movie.write(Vec::new(), layout) else {
        return;
    };
    let mut reader = Reader::new(Cursor::new(&copy[..])).expect("the copy is valid");
    assert_eq!(reader.tags(), expected_tags);
    assert_eq!(reader.covers().len(), movie.covers().len());
    let chapters = reader.read_chapters().expect("a slice does not fail");
    if choice & 8 != 0 {
        assert_eq!(chapters, expected_chapters);
    }
}
