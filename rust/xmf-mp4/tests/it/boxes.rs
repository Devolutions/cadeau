//! Reads the boxes of MP4 files. It is only for valid files, and shares nothing with the crate.

use std::ops::Range;

use crate::outputs::Bytes;

const CONTAINERS: [&str; 10] = [
    "moov", "trak", "mdia", "minf", "stbl", "dinf", "mvex", "moof", "traf", "edts",
];

/// Box with its position in the file.
#[derive(Debug, Clone)]
pub(crate) struct Node {
    pub(crate) kind: String,
    pub(crate) offset: u64,
    pub(crate) payload: Range<u64>,
    pub(crate) children: Vec<Node>,
}

/// Frame found through an index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReadSample {
    pub(crate) time: u64,
    pub(crate) duration: u64,
    pub(crate) is_keyframe: bool,
    pub(crate) offset: u64,
    pub(crate) len: u64,
}

/// Description of a video.
#[derive(Debug)]
pub(crate) struct SampleEntry {
    pub(crate) format: String,
    pub(crate) fixed_part: Vec<u8>,
    /// Types and contents.
    pub(crate) boxes: Vec<(String, Vec<u8>)>,
}

/// File whose boxes all fit in each other exactly.
#[derive(Debug)]
pub(crate) struct File<B> {
    pub(crate) bytes: B,
    pub(crate) root: Vec<Node>,
}

impl<B: Bytes> File<B> {
    pub(crate) fn read(bytes: B) -> Self {
        let root = read_boxes(&bytes, 0..bytes.len());
        Self { bytes, root }
    }

    /// Types of the top level boxes.
    pub(crate) fn kinds(&self) -> Vec<&str> {
        self.root.iter().map(|node| node.kind.as_str()).collect()
    }

    /// Returns all the boxes at a path such as `moov/trak`.
    pub(crate) fn all(&self, path: &str) -> Vec<&Node> {
        let mut nodes: Vec<&Node> = self.root.iter().collect();
        for (level, kind) in path.split('/').enumerate() {
            if level > 0 {
                nodes = nodes.into_iter().flat_map(|node| &node.children).collect();
            }
            nodes.retain(|node| node.kind == kind);
        }
        nodes
    }

    pub(crate) fn one(&self, path: &str) -> &Node {
        match self.all(path).as_slice() {
            [node] => node,
            nodes => panic!("{} boxes at {path}", nodes.len()),
        }
    }

    pub(crate) fn payload(&self, node: &Node) -> Vec<u8> {
        self.bytes
            .read(node.payload.start, node.payload.end - node.payload.start)
    }

    /// Returns a box of a track, whose number starts at 0. A live stream can have several descriptions, and this is
    /// for the first one.
    pub(crate) fn in_track(&self, track: usize, path: &str) -> Option<&Node> {
        let movie = self
            .root
            .iter()
            .find(|node| node.kind == "moov")
            .expect("a description");
        let track = movie.children.iter().filter(|node| node.kind == "trak").nth(track);
        path.split('/').try_fold(track.expect("a track"), |node, kind| {
            node.children.iter().find(|child| child.kind == kind)
        })
    }

    /// Opens a sample table.
    fn fields(&self, track: usize, kind: &str) -> Fields {
        let node = self.in_track(track, &["mdia/minf/stbl", kind].join("/"));
        Fields::new(self.payload(node.expect("a sample table")))
    }

    /// Returns the times scales and the durations of the three boxes that have some, which must be the same.
    pub(crate) fn timescale_and_duration(&self) -> (u64, u64) {
        let read = |path: &str, has_track: bool| {
            let mut fields = Fields::new(self.payload(self.one(path)));
            let is_long = fields.u32() >> 24 == 1;
            let time = |fields: &mut Fields| if is_long { fields.u64() } else { fields.u32() };
            time(&mut fields);
            time(&mut fields);
            let timescale = fields.u32();
            if has_track {
                fields.u32();
            }
            (timescale, time(&mut fields))
        };
        let movie = read("moov/mvhd", false);
        assert_eq!(read("moov/trak/mdia/mdhd", false), movie);
        assert_eq!(read("moov/trak/tkhd", true).1, movie.1);
        movie
    }

    /// Reads the samples of the video from the tables of a plain file.
    pub(crate) fn indexed_samples(&self) -> Vec<ReadSample> {
        self.indexed_samples_of(0)
    }

    /// Reads the samples of a track, whose number starts at 0.
    pub(crate) fn indexed_samples_of(&self, track: usize) -> Vec<ReadSample> {
        let has_table = |kind: &str| {
            let path = ["mdia/minf/stbl", kind].join("/");
            self.in_track(track, &path).is_some()
        };
        let mut fields = self.fields(track, "stts");
        fields.u32();
        let durations: Vec<u64> = (0..fields.u32())
            .flat_map(|_| {
                let count = fields.u32();
                let duration = fields.u32();
                (0..count).map(move |_| duration)
            })
            .collect();
        assert!(fields.is_empty());

        let keyframes: Option<Vec<u64>> = has_table("stss").then(|| {
            let mut fields = self.fields(track, "stss");
            fields.u32();
            let numbers = (0..fields.u32()).map(|_| fields.u32()).collect();
            assert!(fields.is_empty());
            numbers
        });

        let mut fields = self.fields(track, "stsz");
        assert_eq!((fields.u32(), fields.u32()), (0, 0));
        let lens: Vec<u64> = (0..fields.u32()).map(|_| fields.u32()).collect();
        assert!(fields.is_empty());
        assert_eq!(lens.len(), durations.len());

        let has_large_offsets = has_table("co64");
        let mut fields = self.fields(track, if has_large_offsets { "co64" } else { "stco" });
        fields.u32();
        let offsets: Vec<u64> = (0..fields.u32())
            .map(|_| if has_large_offsets { fields.u64() } else { fields.u32() })
            .collect();
        assert!(fields.is_empty());

        let mut fields = self.fields(track, "stsc");
        fields.u32();
        let runs: Vec<(u64, u64)> = (0..fields.u32())
            .map(|_| {
                let run = (fields.u32(), fields.u32());
                assert_eq!(fields.u32(), 1, "sample entry");
                run
            })
            .collect();
        assert!(fields.is_empty());

        let mut samples = Vec::new();
        let mut time = 0;
        for (number, mut offset) in (1..).zip(offsets) {
            let run = runs.iter().rev().find(|(first, _)| *first <= number);
            for _ in 0..run.expect("chunk without a run").1 {
                let position = samples.len();
                let (len, duration) = (lens[position], durations[position]);
                samples.push(ReadSample {
                    time,
                    duration,
                    is_keyframe: keyframes
                        .as_ref()
                        .map_or(true, |numbers| numbers.contains(&(position as u64 + 1))),
                    offset,
                    len,
                });
                offset += len;
                time += duration;
            }
        }
        assert_eq!(samples.len(), lens.len());
        samples
    }

    /// Reads the samples of each fragment of a file without sound.
    pub(crate) fn fragments(&self) -> Vec<Vec<ReadSample>> {
        let fragments = self.fragments_of_tracks().into_iter();
        fragments
            .map(|[video, sound, events]| {
                assert!(!video.is_empty() && sound.is_empty() && events.is_empty());
                video
            })
            .collect()
    }

    /// Reads the samples of the video, of the sound and of the events in each fragment, and checks that they are exactly the `mdat` that
    /// follows.
    pub(crate) fn fragments_of_tracks(&self) -> Vec<[Vec<ReadSample>; 3]> {
        let mut fragments = Vec::new();
        for (number, pair) in self.root.windows(2).enumerate() {
            if pair[0].kind != "moof" {
                continue;
            }
            let (moof, data) = (&pair[0], &pair[1]);
            assert_eq!(data.kind, "mdat", "box {number}");
            let (header, tracks) = moof.children.split_first().expect("a header");
            let mut fields = Fields::new(self.payload(header));
            assert_eq!((fields.u32(), fields.u32()), (0, fragments.len() as u64 + 1));
            assert!(!tracks.is_empty());

            let mut samples = [Vec::new(), Vec::new(), Vec::new()];
            let mut offset = data.payload.start;
            for track in tracks {
                let (track, track_samples, end) = self.track_fragment(moof, track, offset);
                assert!(!track_samples.is_empty() && samples[track..].iter().all(Vec::is_empty));
                samples[track] = track_samples;
                offset = end;
            }
            assert_eq!(offset, data.payload.end);
            fragments.push(samples);
        }
        fragments
    }

    /// Returns the number of the track of a `traf`, its samples, and the end of their data, which starts at `offset`.
    fn track_fragment(&self, moof: &Node, node: &Node, mut offset: u64) -> (usize, Vec<ReadSample>, u64) {
        const KEY_FRAME: u64 = 0x0200_0000;
        const OTHER_FRAME: u64 = 0x0101_0000;

        let [header, start, run] = node.children.as_slice() else {
            panic!("unexpected children");
        };
        let mut fields = Fields::new(self.payload(header));
        assert_eq!(fields.u32(), 0x02_0020, "default-base-is-moof, and default flags");
        let (track, default_flags) = match (fields.u32(), fields.u32()) {
            (1, flags @ OTHER_FRAME) => (0, flags),
            (2, flags @ KEY_FRAME) => (1, flags),
            (3, flags @ KEY_FRAME) => (2, flags),
            other => panic!("unexpected track or flags: {other:?}"),
        };
        let mut fields = Fields::new(self.payload(start));
        assert_eq!(fields.u32() >> 24, 1);
        let mut time = fields.u64();

        let mut fields = Fields::new(self.payload(run));
        assert_eq!(fields.u32(), if track == 0 { 0x305 } else { 0x301 });
        let count = fields.u32();
        assert_eq!(moof.offset + fields.u32(), offset);
        let mut flags = if track == 0 { fields.u32() } else { default_flags };
        let samples = (0..count)
            .map(|_| {
                let (duration, len) = (fields.u32(), fields.u32());
                let sample = ReadSample {
                    time,
                    duration,
                    is_keyframe: flags & 0x1_0000 == 0,
                    offset,
                    len,
                };
                flags = default_flags;
                time += duration;
                offset += len;
                sample
            })
            .collect();
        assert!(fields.is_empty());
        (track, samples, offset)
    }

    pub(crate) fn data(&self, sample: &ReadSample) -> Vec<u8> {
        self.bytes.read(sample.offset, sample.len)
    }

    /// Returns the first sample entry, which must be the only one of its table.
    pub(crate) fn sample_entry(&self) -> SampleEntry {
        let node = self
            .all("moov/trak/mdia/minf/stbl/stsd")
            .first()
            .copied()
            .expect("sample entries");
        let start = node.payload.start;
        assert_eq!(self.bytes.read(start, 8), [0, 0, 0, 0, 0, 0, 0, 1]);
        let entry = &read_boxes(&self.bytes, start + 8..node.payload.end)[0];
        let boxes = read_boxes(&self.bytes, entry.payload.start + 78..entry.payload.end);
        SampleEntry {
            format: entry.kind.clone(),
            fixed_part: self.bytes.read(entry.payload.start, 78),
            boxes: boxes
                .iter()
                .map(|node| (node.kind.clone(), self.payload(node)))
                .collect(),
        }
    }
}

fn read_boxes<B: Bytes>(bytes: &B, range: Range<u64>) -> Vec<Node> {
    let mut nodes = Vec::new();
    let mut offset = range.start;
    while offset < range.end {
        let mut header = Fields::new(bytes.read(offset, 8));
        let mut len = header.u32();
        let kind = String::from_utf8(header.0).expect("box type");
        let mut payload = offset + 8;
        if len == 1 {
            len = Fields::new(bytes.read(payload, 8)).u64();
            payload += 8;
        }
        let end = offset + len;
        assert!(
            end >= payload && end <= range.end,
            "{kind} at {offset} overlaps its parent"
        );
        let children = if CONTAINERS.contains(&kind.as_str()) {
            read_boxes(bytes, payload..end)
        } else {
            Vec::new()
        };
        nodes.push(Node {
            kind,
            offset,
            payload: payload..end,
            children,
        });
        offset = end;
    }
    nodes
}

/// Reads integers one after the other.
struct Fields(Vec<u8>);

impl Fields {
    fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    fn u32(&mut self) -> u64 {
        self.0.drain(..4).fold(0, |value, byte| value << 8 | u64::from(byte))
    }

    fn u64(&mut self) -> u64 {
        self.u32() << 32 | self.u32()
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
