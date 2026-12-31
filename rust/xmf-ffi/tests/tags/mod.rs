//! Recordings with tags.

use xmf_webm::Reader;

use super::*;

const LIMIT: usize = 65_536;

impl Recorder {
    fn set_tag(&self, name: &str, value: Option<&str>) -> bool {
        let name = CString::new(name).unwrap();
        let value = value.map(|value| CString::new(value).unwrap());
        self.set_tag_ptr(
            name.as_ptr(),
            value.as_ref().map_or(ptr::null(), |value| value.as_ptr()),
        )
    }

    fn set_tag_ptr(&self, name: *const c_char, value: *const c_char) -> bool {
        // SAFETY: The recorder is valid, only this thread uses it, and the texts are null or strings.
        unsafe { (tested_new().set_tag)(self.ptr, name, value) }
    }

    fn set_codec(&self, codec: u32) {
        // SAFETY: The recorder is valid, and only this thread uses it.
        assert!(unsafe { (tested_new().set_codec)(self.ptr, codec) });
    }

    /// Records two pictures.
    fn record(&self) {
        self.set_time(1000);
        self.update(&Bgra::grey(32, 32, 20));
        self.set_time(1400);
        self.update(&Bgra::grey(32, 32, 60));
        self.uninit();
    }
}

/// Returns the names and values of the tags in the header of a file, which can be cut short.
fn tags(data: &[u8]) -> Vec<(String, String)> {
    let reader = Reader::new(Cursor::new(data)).unwrap();
    let mut tags = Vec::new();
    for tag in &reader.header().tags {
        assert!(tag.targets.is_empty() && tag.level.is_none());
        for tag in &tag.simple_tags {
            let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).unwrap();
            tags.push((text(&tag.name), text(&tag.value)));
        }
    }
    tags
}

fn pairs(tags: &[(&str, &str)]) -> Vec<(String, String)> {
    tags.iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

#[test]
fn tags_are_those_of_the_next_recordings() {
    let directory = TempDir::new("tags");
    let path = directory.join("a.webm");
    let recorder = recorder(tested(), &path, 32, 32);
    let read = || tags(&fs::read(&path).unwrap());
    recorder.record();
    let plain = Movie::open(&path);
    assert!(read().is_empty());

    assert!(recorder.set_tag("TITLE", Some("Première\nsession 🎁")));
    assert!(recorder.set_tag("USER", Some("someone")));
    assert!(recorder.set_tag("SESSION_ID", Some("1")));
    recorder.set_time(1000);
    recorder.update(&Bgra::grey(32, 32, 20));
    // This recording does not change.
    assert!(recorder.set_tag("SESSION_ID", Some("2")));
    assert!(recorder.set_tag("USER", None));
    recorder.record();
    assert_eq!(
        read(),
        pairs(&[
            ("TITLE", "Première\nsession 🎁"),
            ("USER", "someone"),
            ("SESSION_ID", "1")
        ])
    );

    for codec in [0, 1, 2] {
        recorder.set_codec(codec);
        recorder.record();
        assert_eq!(read(), pairs(&[("TITLE", "Première\nsession 🎁"), ("SESSION_ID", "2")]));
        assert_eq!(Movie::open(&path).times(), plain.times());
    }

    let buffer = Buffer::new(tested());
    recorder.set(recorder.functions.set_bip_buffer, buffer.ptr);
    recorder.record();
    assert_eq!(tags(&buffer.read_all()), read());
}

/// Neither the pictures nor the header depend on tags that are not there anymore.
#[test]
fn recordings_without_tags_are_the_same() {
    let directory = TempDir::new("no-tags");
    let path = directory.join("a.webm");
    let recorder = recorder(tested(), &path, 32, 32);
    let record = || {
        recorder.record();
        let mut data = fs::read(&path).unwrap();
        // The date of the recording, and the ID of its track, which is random. Its first bytes can be zero, and are then left out.
        for id in [[0x44, 0x61], [0x73, 0xC5]] {
            let start = data.windows(2).position(|bytes| bytes == id).unwrap() + 2;
            let len = usize::from(data[start] & 0x7F);
            data[start + 1..][..len].fill(0);
        }
        data
    };
    // The encoder can choose another speed when the computer is busy, which sometimes changes some bytes. The size of the ID can
    // change too.
    let is_same = (0..10).any(|_| {
        let expected = record();
        assert!(recorder.set_tag("USER", Some("someone")));
        assert_ne!(record().len(), expected.len());
        assert!(recorder.set_tag("USER", None));
        assert!(recorder.set_tag("USER", None));
        record() == expected
    });
    assert!(is_same);
}

#[test]
fn wrong_tags_are_refused() {
    let directory = TempDir::new("wrong-tags");
    let path = directory.join("a.webm");
    let recorder = recorder(tested(), &path, 32, 32);
    assert!(recorder.set_tag("A", Some("1")));
    let long = "a".repeat(LIMIT + 1);
    assert!(!recorder.set_tag("", Some("2")));
    assert!(!recorder.set_tag("", None));
    assert!(!recorder.set_tag(&long, Some("2")));
    assert!(!recorder.set_tag("A", Some("")));
    assert!(!recorder.set_tag("A", Some(&long)));
    assert!(!recorder.set_tag_ptr(ptr::null(), c"2".as_ptr()));
    assert!(!recorder.set_tag_ptr(ptr::null(), ptr::null()));
    assert!(!recorder.set_tag_ptr(c"A\xFF".as_ptr(), c"2".as_ptr()));
    assert!(!recorder.set_tag_ptr(c"A\xFF".as_ptr(), ptr::null()));
    assert!(!recorder.set_tag_ptr(c"A".as_ptr(), c"2\xFF".as_ptr()));
    // SAFETY: Null is possible.
    assert!(!unsafe { (tested_new().set_tag)(ptr::null_mut(), c"A".as_ptr(), c"2".as_ptr()) });
    recorder.record();
    assert_eq!(tags(&fs::read(&path).unwrap()), pairs(&[("A", "1")]));

    // MP4 files have no tags yet.
    recorder.set_codec(H264);
    fs::remove_file(&path).unwrap();
    assert!(!recorder.init());
    assert!(!path.exists());
    assert!(recorder.set_tag("A", None));
    assert!(recorder.init());
}

/// All the tags have at most 1 MB, and are complete even if the recording is cut short.
#[test]
fn many_tags_are_before_the_frames() {
    let directory = TempDir::new("many-tags");
    let path = directory.join("a.webm");
    let recorder = recorder(tested(), &path, 32, 32);
    let value = |i: usize| char::from(b'a' + u8::try_from(i).unwrap()).to_string().repeat(LIMIT);
    let count = (0..20)
        .filter(|i| recorder.set_tag(&i.to_string(), Some(&value(*i))))
        .count();
    assert_eq!(count, 15);
    // A replaced value does not count.
    assert!(recorder.set_tag("3", Some(&value(25))));
    let expected: Vec<_> = (0..15)
        .map(|i| (i.to_string(), value(if i == 3 { 25 } else { i })))
        .collect();
    recorder.set_time(1000);
    recorder.update(&Bgra::grey(32, 32, 20));
    // Everything except the last block of the file is there while it is recorded.
    let mut data = fs::read(&path).unwrap();
    assert!(data.len() > 15 * LIMIT);
    recorder.uninit();
    let whole = fs::read(&path).unwrap();
    assert_eq!(tags(&whole), expected);
    let cluster = whole.windows(4).rposition(|id| id == [0x1F, 0x43, 0xB6, 0x75]).unwrap();
    assert!(cluster > 15 * LIMIT);
    data = whole[..cluster + 40].to_vec();
    assert_eq!(tags(&data), expected);
}

#[test]
fn tags_can_be_remuxed() {
    const CUES_FIRST: u32 = 1;
    const KEEP_ALL: u32 = 2;
    let directory = TempDir::new("remux-tags");
    let (path, copy) = (directory.join("a.webm"), directory.join("b.webm"));
    let recorder = recorder(tested(), &path, 32, 32);
    recorder.set(tested_new().set_events_enabled, true);
    assert!(recorder.set_tag("USER", Some("someone")));
    assert!(recorder.set_tag("COMPUTER", Some("server")));
    recorder.record();
    let expected = pairs(&[("USER", "someone"), ("COMPUTER", "server")]);
    for flags in [0, CUES_FIRST, KEEP_ALL, CUES_FIRST | KEEP_ALL] {
        // SAFETY: There are no preconditions.
        let muxer = unsafe { (tested().new_muxer)() };
        // SAFETY: The muxer and the paths are valid.
        let result = unsafe { (tested_new().remux_ex)(muxer, c_path(&path).as_ptr(), c_path(&copy).as_ptr(), flags) };
        // SAFETY: The muxer is not used again.
        unsafe { (tested().free_muxer)(muxer) };
        assert_eq!(result, 0);
        assert_eq!(tags(&fs::read(&copy).unwrap()), expected, "{flags}");
    }
}
