//! Tests of the copies of any file.

use std::fs;
use std::io::Cursor;

use xmf_mp4::file::{Edit, Layout, MediaKind, Reader, Track, WriteError};
use xmf_mp4::{remux_file, MuxError, ParseError, Recording, RemuxError};

use crate::boxes::File;
use crate::foreign::{ints, make_box};
use crate::outputs::TempDir;
use crate::reader::{
    audio_entry, file, packets, read, reordered, sizes, tables, video_entry, ReadPacket, TestTrack, DATA_START,
};

const FRAGMENTS: Layout = Layout::Fragments { min_duration_ns: 0 };
const LAYOUTS: [Layout; 3] = [Layout::IndexFirst, Layout::IndexLast, FRAGMENTS];

fn copy(file: &[u8], layout: Layout) -> Vec<u8> {
    let mut movie = read(file.to_vec()).into_movie();
    movie.write(Vec::new(), layout).expect("the file can be copied")
}

/// Returns the packets of each track.
fn by_track(file: &[u8]) -> Vec<Vec<ReadPacket>> {
    let mut reader = read(file.to_vec());
    assert!(reader.damage().is_none(), "{:?}", reader.damage());
    let mut tracks = vec![Vec::new(); reader.tracks().len()];
    for packet in packets(&mut reader) {
        tracks[packet.0].push(packet);
    }
    tracks
}

/// The boxes of a `moov` with everything that this crate does not need.
fn rich_file() -> Vec<u8> {
    let video_tables = tables(
        5,
        40,
        sizes(&[1, 2, 3, 0, 2]),
        &[
            make_box(b"stss", &[&ints(&[0, 2, 1, 5])]),
            make_box(
                b"ctts",
                &[
                    &ints(&[0, 5]),
                    &[40, 120, 0, 0, 40].map(|offset| ints(&[1, offset])).concat(),
                ],
            ),
            make_box(b"sdtp", &[&[0; 4], &[0x20, 0x10, 0x18, 0x18, 0x20]]),
            make_box(b"sgpd", &[&ints(&[1 << 24]), b"roll", &ints(&[2, 2]), &[0, 1, 0, 2]]),
            make_box(b"sbgp", &[&ints(&[0]), b"roll", &ints(&[2, 3, 2, 1, 0])]),
        ],
    );
    let mut video = TestTrack::new(3, b"vide", video_entry(b"hvc1", &[]), &video_tables);
    video.language = 0x15C7;
    video.extras = [
        make_box(b"edts", &[&make_box(b"elst", &[&ints(&[0, 1, 20, 40, 1 << 16])])]),
        make_box(b"tref", &[&make_box(b"chap", &[&ints(&[7, 9])])]),
        make_box(
            b"udta",
            &[&make_box(b"name", &[b"A name"]), &make_box(b"abcd", &[b"data"])],
        ),
        make_box(b"efgh", &[b"more data"]),
    ]
    .concat();
    video.media_extras = make_box(b"elng", &[&[0; 4], b"fr-CA\0"]);

    let start = DATA_START + 8;
    let mut text_tables = tables(2, 100, sizes(&[2, 3]), &[]);
    text_tables[2] = make_box(b"stco", &[&ints(&[0, 1, start])]);
    let text_entry = make_box(b"text", &[&[0, 0, 0, 0, 0, 0, 0, 1], &[0; 43]]);
    let mut text = TestTrack::new(7, b"text", text_entry, &text_tables);
    text.extras = make_box(
        b"edts",
        &[&make_box(
            b"elst",
            &[&ints(&[0, 2, 5, u32::MAX, 1 << 16, 20, 0, 1 << 16])],
        )],
    );

    let mut sound_tables = tables(2500, 1, make_box(b"stsz", &[&ints(&[0, 1, 2500])]), &[]);
    sound_tables[2] = make_box(b"stco", &[&ints(&[0, 1, start + 5])]);
    let sound = TestTrack::new(3, b"soun", audio_entry(b"twos", 0, 16, &[]), &sound_tables);

    let tags = make_box(
        b"udta",
        &[&make_box(
            b"meta",
            &[&[0; 4], &make_box(b"free", &[b"tags and covers"])],
        )],
    );
    let sound_data: Vec<u8> = (0..=255).cycle().take(2 * 2 * 2500).collect();
    file(
        &[b"abbcccdd\0\0\0\x01x", &sound_data[..]].concat(),
        &[video, text, sound],
        &[tags, make_box(b"ijkl", &[b"unknown"])].concat(),
    )
}

#[test]
fn copies_have_the_same_packets_and_descriptions() {
    let original = rich_file();
    let reader = read(original.clone());
    let expected = by_track(&original);
    assert_eq!(expected.iter().map(Vec::len).collect::<Vec<_>>(), [5, 2, 3]);
    for layout in LAYOUTS {
        let copied = copy(&original, layout);
        assert_eq!(by_track(&copied), expected, "{layout:?}");
        let copy = read(copied.clone());
        assert_eq!(copy.info().created, reader.info().created);
        assert_eq!(copy.info().is_fragmented, layout == FRAGMENTS);
        assert_eq!(copy.duration_ns(), reader.duration_ns(), "{layout:?}");
        for (track, copied) in reader.tracks().iter().zip(copy.tracks()) {
            let mut expected = Track::clone(track);
            // The number of the sound was already the one of the video, and there is no track 9.
            if track.kind == MediaKind::Audio {
                expected.id = 1;
            }
            for (_, ids) in &mut expected.references {
                ids.retain(|id| *id != 9);
            }
            if layout == FRAGMENTS {
                expected.edits.clone_from(&copied.edits);
            }
            assert_eq!(*copied, expected, "{layout:?}");
        }
        for unknown in [&b"abcddata"[..], b"efghmore data", b"tags and covers", b"ijklunknown"] {
            let count = copied.windows(unknown.len()).filter(|bytes| *bytes == unknown).count();
            assert_eq!(count, 1, "{layout:?}: {}", String::from_utf8_lossy(unknown));
        }
        // A copy of a copy is the same. The first one can change the units of the times.
        let second = self::copy(&copied, layout);
        assert_eq!(second == copied, layout != FRAGMENTS);
        assert!(self::copy(&second, layout) == second, "{layout:?}");
        let other = self::copy(&copied, Layout::IndexLast);
        assert_eq!(by_track(&other), expected);
        let edits = |reader: &Reader<_>| {
            let scale = 1000 / reader.info().timescale;
            let edits = reader.tracks()[0].edits.iter();
            edits
                .map(|edit| (edit.media_time, edit.duration * u64::from(scale)))
                .collect::<Vec<_>>()
        };
        assert_eq!(edits(&read(other)), edits(&reader));
    }
}

#[test]
fn copies_keep_the_groups_of_samples() {
    for layout in LAYOUTS {
        let copied = copy(&rich_file(), layout);
        let file = File::read(copied.clone());
        let descriptions = file.one("moov/trak/mdia/minf/stbl/sgpd");
        let expected = [&ints(&[1 << 24])[..], b"roll", &ints(&[2, 2]), &[0, 1, 0, 2]].concat();
        assert_eq!(file.payload(descriptions), expected);
        let path = if layout == FRAGMENTS {
            "moof/traf/sbgp"
        } else {
            "moov/trak/mdia/minf/stbl/sbgp"
        };
        let runs: Vec<Vec<u8>> = file
            .all(path)
            .into_iter()
            .map(|node| file.payload(node)[12..].to_vec())
            .collect();
        if layout != FRAGMENTS {
            assert_eq!(runs[0][..16], ints(&[3, 2, 1, 0]));
        }
        assert!(!runs.is_empty(), "{layout:?}");
        // They are still right after two changes of layout.
        let plain = File::read(copy(&copied, Layout::IndexFirst));
        let runs = plain.payload(plain.one("moov/trak/mdia/minf/stbl/sbgp"));
        assert_eq!(
            runs[4..],
            [&b"roll"[..], &ints(&[2, 3, 2, 1, 0])].concat(),
            "{layout:?}"
        );
    }
}

#[test]
fn sound_without_compression_keeps_its_samples() {
    // Players need a sample for each instant, and not one for each packet.
    let copied = copy(&rich_file(), Layout::IndexFirst);
    let file = File::read(copied);
    let durations = file.all("moov/trak/mdia/minf/stbl/stts");
    assert_eq!(file.payload(durations[2]), ints(&[0, 1, 2500, 1]));
    let sizes = file.all("moov/trak/mdia/minf/stbl/stsz");
    assert_eq!(file.payload(sizes[2]), ints(&[0, 4, 2500]));
}

#[test]
fn fragments_start_with_key_frames() {
    // Ten seconds with a key frame every second.
    let keyframes: Vec<u32> = (0..10).map(|second| second * 10 + 1).collect();
    let more = [make_box(b"stss", &[&ints(&[0, 10]), &ints(&keyframes)])];
    let video = TestTrack::new(
        1,
        b"vide",
        video_entry(b"avc1", &[]),
        &tables(100, 100, sizes(&[1; 100]), &more),
    );
    let sound = TestTrack::new(
        2,
        b"soun",
        audio_entry(b"mp4a", 0, 16, &[]),
        &tables(400, 25, sizes(&[1; 400]), &[]),
    );
    let original = file(&[7; 400], &[sound, video], &[]);
    for (min_duration_ns, expected) in [(0, 10), (1_000_000_000, 10), (1_500_000_000, 5), (u64::MAX, 1)] {
        let copied = copy(&original, Layout::Fragments { min_duration_ns });
        assert_eq!(by_track(&copied), by_track(&original));
        let file = File::read(copied);
        assert_eq!(file.all("moof").len(), expected, "{min_duration_ns}");
        // Each one has both tracks.
        assert_eq!(file.all("moof/traf").len(), 2 * expected);
    }
}

#[test]
fn packets_can_have_no_duration() {
    let video = TestTrack::new(
        1,
        b"vide",
        video_entry(b"avc1", &[]),
        &tables(5, 0, sizes(&[1; 5]), &[]),
    );
    let original = file(b"abcde", &[video], &[]);
    for layout in LAYOUTS {
        assert_eq!(by_track(&copy(&original, layout)), by_track(&original));
    }
}

#[test]
fn a_late_start_becomes_an_edit() {
    let extension = make_box(b"mvex", &[&make_box(b"trex", &[&ints(&[0, 1, 1, 10, 2, 0])])]);
    let fragment = |time| {
        let make = |data_offset: u32| {
            let run = make_box(
                b"traf",
                &[
                    &make_box(b"tfhd", &[&ints(&[0x2_0000, 1])]),
                    &make_box(b"tfdt", &[&ints(&[0, time])]),
                    &make_box(b"trun", &[&ints(&[1, 2, data_offset])]),
                ],
            );
            make_box(b"moof", &[&run])
        };
        let len = u32::try_from(make(0).len()).expect("small box");
        [make(len + 8), make_box(b"mdat", &[b"aabb"])].concat()
    };
    let with_edits = |edits: &[u32]| {
        let mut track = TestTrack::new(1, b"vide", video_entry(b"avc1", &[]), &tables(0, 1, sizes(&[]), &[]));
        if !edits.is_empty() {
            let count = u32::try_from(edits.len() / 3).expect("small table");
            track.extras = make_box(b"edts", &[&make_box(b"elst", &[&ints(&[0, count]), &ints(edits)])]);
        }
        [file(b"", &[track], &extension), fragment(533)].concat()
    };
    let edit = |duration, media_time| (duration, media_time);
    // Without an edit list, with one that starts in the middle of the packets, and with one that starts before them.
    for (edits, start, expected) in [
        (&[][..], 533, vec![edit(533, None), edit(20, Some(0))]),
        (&[0, 538, 1 << 16], -5, vec![edit(15, Some(5))]),
        (&[0, 500, 1 << 16], 33, vec![edit(33, None), edit(20, Some(0))]),
    ] {
        let original = with_edits(edits);
        let times: Vec<i64> = by_track(&original)[0].iter().map(|packet| packet.2).collect();
        assert_eq!(times, [start, start + 10]);
        for layout in LAYOUTS {
            let copied = copy(&original, layout);
            assert_eq!(by_track(&copied), by_track(&original), "{layout:?} {start}");
            if layout != FRAGMENTS {
                let reader = read(copied);
                // Times that are not a multiple of 10 ms need more precise ones.
                assert_eq!(reader.info().timescale, 1000);
                let edits = &reader.tracks()[0].edits;
                let edits: Vec<_> = edits
                    .iter()
                    .map(
                        |Edit {
                             duration, media_time, ..
                         }| (*duration, *media_time),
                    )
                    .collect();
                assert_eq!(edits, expected);
            }
        }
    }
}

#[test]
fn tracks_can_be_left_out() {
    let mut movie = read(rich_file()).into_movie();
    movie.retain_tracks(|track| track.kind != MediaKind::Text);
    assert_eq!(movie.tracks().len(), 2);
    let copied = movie.write(Vec::new(), Layout::IndexFirst).expect("copy");
    let all = by_track(&rich_file());
    let kept = by_track(&copied);
    assert_eq!(kept[0], all[0]);
    let without_track = |packets: &[ReadPacket]| {
        packets
            .iter()
            .map(|packet| (packet.1, packet.5.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(without_track(&kept[1]), without_track(&all[2]));
    // The chapters were in this track.
    assert_eq!(read(copied).tracks()[0].references, []);

    movie.retain_tracks(|_| false);
    let result = movie.write(Vec::new(), Layout::IndexFirst);
    assert!(matches!(result, Err(WriteError::NoPackets)));
}

#[test]
fn some_tracks_cannot_be_copied() {
    let encrypted = make_box(b"sinf", &[&make_box(b"frma", &[b"avc1"])]);
    let good = |id| TestTrack::new(id, b"vide", video_entry(b"avc1", &[]), &tables(1, 1, sizes(&[1]), &[]));
    let hidden = TestTrack::new(
        2,
        b"vide",
        video_entry(b"encv", &[encrypted]),
        &tables(1, 1, sizes(&[1]), &[]),
    );
    let mut movie = read(file(b"a", &[good(1), hidden], &[])).into_movie();
    for layout in LAYOUTS {
        let mut output = Vec::new();
        assert!(matches!(movie.write(&mut output, layout), Err(WriteError::Encrypted)));
        assert!(output.is_empty());
    }
    movie.retain_tracks(|track| !track.entries[0].is_encrypted());
    assert!(movie.write(Vec::new(), Layout::IndexFirst).is_ok());
}

/// Returns a file with its frames in another order, in fragments.
fn reordered_fragments() -> Vec<u8> {
    let mut plain = reordered([40, 120, 0, 0, 40], &[]);
    // `Recording` only reads some codecs.
    let position = plain
        .windows(4)
        .position(|kind| kind == b"hvc1")
        .expect("there is an entry");
    plain[position..position + 4].copy_from_slice(b"vp09");
    copy(&plain, FRAGMENTS)
}

#[test]
fn recordings_do_not_ignore_the_order_of_frames() {
    let result = Recording::parse(Cursor::new(reordered_fragments()));
    assert!(matches!(result, Err(ParseError::Invalid { .. })), "{result:?}");
}

#[test]
fn any_file_is_remuxed() {
    let directory = TempDir::new("any_file_is_remuxed");
    let (input, output) = (directory.join("input.mp4"), directory.join("output.mp4"));
    let sound = TestTrack::new(
        2,
        b"soun",
        audio_entry(b"mp4a", 0, 16, &[]),
        &tables(4, 25, sizes(&[1; 4]), &[]),
    );
    for original in [rich_file(), reordered_fragments(), file(b"abcd", &[sound], &[])] {
        fs::write(&input, &original).expect("write input");
        remux_file(&input, &output).expect("remux");
        let copied = fs::read(&output).expect("read output");
        assert_eq!(by_track(&copied), by_track(&original));
        assert!(!read(copied).info().is_fragmented);
    }

    let empty = TestTrack::new(
        2,
        b"soun",
        audio_entry(b"mp4a", 0, 16, &[]),
        &tables(0, 25, sizes(&[]), &[]),
    );
    let encrypted = TestTrack::new(1, b"vide", video_entry(b"encv", &[]), &tables(1, 1, sizes(&[1]), &[]));
    fs::write(&output, b"previous").expect("write output");
    for original in [file(b"abcd", &[empty], &[]), file(b"a", &[encrypted], &[])] {
        fs::write(&input, original).expect("write input");
        let result = remux_file(&input, &output);
        assert!(
            matches!(
                result,
                Err(RemuxError::Mux(MuxError::NoFrames) | RemuxError::Parse(ParseError::Invalid { .. }))
            ),
            "{result:?}"
        );
        assert_eq!(fs::read(&output).expect("read output"), b"previous");
    }
}

#[test]
fn a_file_that_is_cut_gives_a_complete_copy() {
    let original = copy(&rich_file(), Layout::IndexFirst);
    let all = by_track(&original);
    let mut counts = Vec::new();
    for len in (0..=original.len()).rev().step_by(97) {
        let Ok(reader) = Reader::new(Cursor::new(original[..len].to_vec())) else {
            break;
        };
        let mut movie = reader.into_movie();
        for layout in LAYOUTS {
            let copied = match movie.write(Vec::new(), layout) {
                Err(WriteError::NoPackets) => continue,
                result => result.expect("copy"),
            };
            for (packets, all) in by_track(&copied).iter().zip(&all) {
                assert!(all.starts_with(packets), "{len} {layout:?}");
            }
            counts.push(by_track(&copied).iter().map(Vec::len).sum::<usize>());
        }
    }
    assert!(
        counts.windows(2).all(|pair| pair[1] <= pair[0]) && counts.len() > 9,
        "{counts:?}"
    );
}
