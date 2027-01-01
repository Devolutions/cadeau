//! Tags, covers and chapters of any file.

use std::io::Cursor;

use xmf_mp4::file::{
    AudioSettings, Chapter, CodecName, Cover, CoverFormat, Layout, MediaKind, Movie, MovieBuilder, NewPacket, NewTrack,
    PcmFormat, Reader, TrackFormat,
};

const SECOND: u64 = 1_000_000_000;

/// Makes a movie with some seconds of sound.
fn movie(seconds: u32) -> Movie<Cursor<Vec<u8>>> {
    let codec = CodecName::Pcm(PcmFormat::new_integer(16, false));
    let format = TrackFormat::audio(codec, None, AudioSettings::new(1, 1000.0));
    let mut builder = MovieBuilder::new();
    let track = builder.add_track(NewTrack::new(format, 1000)).expect("valid");
    for number in 0..seconds {
        let data = vec![7; 2000];
        let packet = NewPacket::new(i64::from(number) * 1000, &data).with_duration(1000);
        builder.push(track, &packet.with_keyframe(true)).expect("valid");
    }
    builder.finish(Cursor::new(Vec::new())).expect("valid")
}

const LAYOUTS: [Layout; 3] = [
    Layout::IndexFirst,
    Layout::IndexLast,
    Layout::Fragments {
        min_duration_ns: SECOND,
    },
];

fn write(movie: &mut Movie<Cursor<Vec<u8>>>, layout: Layout) -> Reader<Cursor<Vec<u8>>> {
    Reader::new(Cursor::new(movie.write(Vec::new(), layout).expect("valid"))).expect("valid")
}

fn chapter(start_ns: u64, title: &str) -> Chapter {
    Chapter {
        start_ns,
        title: title.to_owned(),
    }
}

#[test]
fn tags_and_covers_are_in_each_layout() {
    let tags = [("ARTIST", "Ana"), ("TRACK", "2/9"), ("My tag", "漢")];
    let tags = tags.map(|(name, value)| (name.to_owned(), value.to_owned()));
    let cover = Cover {
        format: CoverFormat::Png,
        data: b"\x89PNG and more",
    };
    for layout in LAYOUTS {
        let mut movie = movie(2);
        movie.set_covers(&[cover]);
        movie.set_tags(&tags);
        movie.set_date(Some(1_000_000_000));
        assert_eq!(movie.tags(), tags);
        let reader = write(&mut movie, layout);
        assert_eq!(reader.tags(), tags);
        assert_eq!(reader.covers(), [cover]);
        assert_eq!(reader.info().created, Some(1_000_000_000));
        let mut movie = reader.into_movie();
        assert_eq!(movie.covers(), [cover]);
        movie.set_covers(&[]);
        movie.set_tags(&[]);
        assert!(movie.covers().is_empty() && movie.tags().is_empty());
    }
}

#[test]
fn chapters_are_in_a_track_and_in_a_list() {
    let long = "é".repeat(200);
    let chapters = [
        chapter(SECOND / 2, "One"),
        chapter(SECOND + 1_234_500, ""),
        chapter(3 * SECOND, &long),
    ];
    for layout in LAYOUTS {
        let mut movie = movie(4);
        // Those that were there are replaced, and the last one is after the end.
        movie.set_chapters(&[chapter(0, "Old")]);
        movie.set_chapters(&[&chapters[..], &[chapter(4 * SECOND, "Late")]].concat());
        assert_eq!(movie.tracks().len(), 2);
        assert_eq!(movie.read_chapters().expect("valid"), chapters);
        let mut reader = write(&mut movie, layout);
        let track = &reader.tracks()[1];
        assert!(track.kind == MediaKind::Text && !track.is_enabled);
        assert_eq!(reader.tracks()[0].references, [(*b"chap", vec![track.id])]);
        assert_eq!(reader.read_chapters().expect("valid"), chapters);
        assert_eq!(reader.duration_ns(), 4 * SECOND);

        // The list is there without the track. Its titles are shorter.
        let mut movie = reader.into_movie();
        movie.retain_tracks(|track| track.kind == MediaKind::Audio);
        let listed = movie.read_chapters().expect("valid");
        assert_eq!(listed[..2], chapters[..2]);
        assert_eq!(listed[2].title, "é".repeat(127));

        movie.set_chapters(&[]);
        assert_eq!(movie.read_chapters().expect("valid"), []);
        assert!(write(&mut movie, layout).tracks()[0].references.is_empty());
    }
}

#[test]
fn chapters_move_with_a_cut_and_a_join() {
    use xmf_mp4::file::CutStart;

    let mut first = movie(6);
    first.set_chapters(&[
        chapter(0, "One"),
        chapter(2 * SECOND, "Two"),
        chapter(5 * SECOND, "Three"),
    ]);
    first.cut(3 * SECOND, None, CutStart::Exact).expect("valid");
    let cut = [chapter(0, "Two"), chapter(2 * SECOND, "Three")];
    assert_eq!(first.read_chapters().expect("valid"), cut);
    let mut second = movie(2);
    second.set_chapters(&[chapter(SECOND, "Four")]);
    first.append(second).expect("valid");
    let mut reader = write(&mut first, Layout::IndexFirst);
    let titles: Vec<_> = reader.read_chapters().expect("valid");
    let titles: Vec<_> = titles.iter().filter(|chapter| !chapter.title.is_empty()).collect();
    assert_eq!(titles, [&cut[0], &cut[1], &chapter(4 * SECOND, "Four")]);
}
