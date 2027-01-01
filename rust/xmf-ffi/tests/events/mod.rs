//! Recordings with events.

use xmf_webm::{check_event_list, EventListCheck, TextCue};

use super::*;

const CODECS: [u32; 4] = [0, 1, 2, H264];

impl Recorder {
    pub(super) fn add_event(&self, kind: &str, text: &str, time: u64) -> bool {
        let (kind, text) = (CString::new(kind).unwrap(), CString::new(text).unwrap());
        // SAFETY: The recorder is valid, only this thread uses it, and the texts are strings.
        unsafe { (tested_new().add_event)(self.ptr, kind.as_ptr(), text.as_ptr(), time) }
    }

    /// Calls the recorder as an application does until this time, but looks every 10 ms.
    fn wait_until(&self, time: u64) {
        while self.time() < time {
            self.set_time((self.time() + 10).min(time));
            if self.timeout() == 0 {
                self.flush();
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Event {
    /// In milliseconds.
    pub(super) time: i64,
    kind: String,
    pub(super) text: String,
}

fn event(time: i64, kind: &str, text: &str) -> Event {
    Event {
        time,
        kind: kind.to_owned(),
        text: text.to_owned(),
    }
}

/// Reads the pictures and the events of a recording, which can be cut short, and checks their order.
pub(super) fn read(data: &[u8]) -> (Movie, Vec<Event>) {
    let (mut movie, mut events) = (Movie::default(), Vec::new());
    let contents = Contents::read(data);
    // A complete MP4 file has no track without events.
    assert!(contents.has_events || contents.codec == "H264");
    movie.codec = contents.codec;
    movie.duration = contents.duration;
    let mut last_time = 0;
    for packet in contents.packets {
        let time = i64::try_from(packet.time_ns / 1_000_000).unwrap();
        assert!(time >= last_time, "{time} after {last_time}");
        last_time = time;
        if packet.kind == Kind::Event {
            let cue = TextCue::parse(&packet.data).unwrap();
            assert_eq!(cue.settings, "");
            events.push(event(time, cue.identifier, cue.text));
        } else if packet.kind == Kind::Picture {
            movie.frames.push(Frame {
                time,
                is_key: packet.is_key,
                data: packet.data,
            });
        }
    }
    (movie, events)
}

/// A recorder with events, whose time is 1000.
fn event_recorder(path: &Path, codec: u32) -> Recorder {
    let recorder = recorder(tested(), path, 32, 32);
    // SAFETY: The recorder is valid, and only this thread uses it.
    assert!(unsafe { (tested_new().set_codec)(recorder.ptr, codec) });
    recorder.set(tested_new().set_events_enabled, true);
    recorder
}

#[test]
#[cfg_attr(not(all(feature = "av1", feature = "h264")), ignore = "needs AV1 and H.264")]
fn events_and_pictures_have_the_same_times() {
    let directory = TempDir::new("events");
    let path = directory.join("a.webm");
    let buffer = Buffer::new(tested());
    for codec in CODECS {
        let recorder = event_recorder(&path, codec);
        let record = || {
            assert!(recorder.init());
            // Before the first picture.
            assert!(recorder.add_event("login", "someone", 400));
            assert!(recorder.add_event("window", "first", 1000));
            recorder.set_time(5000);
            recorder.update(&Bgra::grey(32, 32, 20));
            assert!(recorder.add_event("window", "at the start", 5000));
            recorder.wait_until(5250);
            recorder.update(&Bgra::grey(32, 32, 60));
            assert!(recorder.add_event("window", "with a picture", 5250));
            recorder.wait_until(5400);
            // The time is before the picture, which is not encoded yet.
            assert!(recorder.add_event("command", "two\n\nlines é", 5245));
            recorder.wait_until(9000);
            // Older than the last picture, but not lost.
            assert!(recorder.add_event("alert", "", 5100));
            // The near future is now.
            assert!(recorder.add_event("alert", "soon", 10_000));
            recorder.wait_until(9100);
            recorder.update(&Bgra::grey(32, 32, 100));
            recorder.wait_until(12_000);
            assert!(recorder.add_event("window", "last", 12_000));
            recorder.uninit();
        };
        record();
        let data = fs::read(&path).unwrap();
        let (movie, events) = read(&data);
        if codec != H264 {
            assert_eq!(check_event_list(Cursor::new(&data)).unwrap(), EventListCheck::Right);
            let mut reader = Reader::new(Cursor::new(&data)).unwrap();
            let mut list = reader.event_list().unwrap().unwrap();
            for event in &events {
                let packet = reader.next_event(&mut list).unwrap().unwrap();
                assert_eq!(
                    packet.frame.timestamp_ns / 1_000_000,
                    u64::try_from(event.time).unwrap()
                );
                assert_eq!(TextCue::parse(packet.frame.data).unwrap().text, event.text);
            }
            assert_eq!(reader.next_event(&mut list).unwrap(), None);
        }
        assert_eq!(
            events,
            [
                event(0, "login", "someone"),
                event(0, "window", "first"),
                event(0, "window", "at the start"),
                event(250, "window", "with a picture"),
                event(250, "command", "two\n\nlines é"), // The picture was already in the file.
                event(900, "alert", ""),                 // After the picture that shows the last ones.
                event(4000, "alert", "soon"),
                event(7000, "window", "last"),
            ]
        );
        // The real times, a picture after the events, and one at the end.
        let times = movie.times();
        assert_eq!(
            (times[0], times[1], *times.last().unwrap()),
            (0, 250, 7000),
            "{times:?}"
        );
        assert!(times.contains(&4100) && times.len() <= 7, "{times:?}");
        // The last picture has a duration in MP4.
        assert_eq!(movie.duration, Some(if codec == H264 { 7001.0 } else { 7000.0 }));
        let level = |time: i64| {
            let index = times.iter().rposition(|other| *other <= time).unwrap();
            movie.decode_any_size()[index].color(9, 9)[0]
        };
        assert_levels(
            &[level(0), level(250), level(4099), level(4100), level(7000)],
            &[20, 60, 60, 100, 100],
        );

        recorder.set(recorder.functions.set_bip_buffer, buffer.ptr);
        recorder.set_time(1000);
        record();
        let live = buffer.read_all();
        if codec != H264 {
            assert_eq!(check_event_list(Cursor::new(&live)).unwrap(), EventListCheck::Missing);
        }
        let (live, live_events) = read(&live);
        let mut events = events;
        if codec == H264 {
            // The last picture before this event is not the same.
            events[5].time = 450;
        }
        assert_eq!(live_events, events);
        if codec == H264 {
            // Still pictures come again soon, since they are only in the stream with the next one.
            let times = live.times();
            assert!(times.contains(&200) && times.contains(&450), "{times:?}");
            assert!(
                [0, 250, 4100, 7000].iter().all(|time| times.contains(time)),
                "{times:?}"
            );
            assert_levels(&[live.decode_any_size().last().unwrap().color(9, 9)[0]], &[100]);
        } else {
            assert_eq!(live.frames, movie.frames);
        }
    }
}

/// The screen does not change, and the program can stop at any time.
#[test]
#[cfg_attr(
    not(all(feature = "av1", feature = "h264", feature = "opus")),
    ignore = "needs AV1, H.264 and Opus"
)]
fn events_are_soon_in_the_file() {
    let directory = TempDir::new("soon");
    let path = directory.join("a.webm");
    for (codec, frame_rate, has_sound) in [
        (0, 5, false),
        (1, 1, false),
        (2, 30, false),
        (0, 5, true),
        (H264, 5, false),
        (H264, 30, true),
    ] {
        let recorder = event_recorder(&path, codec);
        recorder.set(recorder.functions.set_minimum_frame_rate, frame_rate);
        if has_sound {
            // SAFETY: The recorder is valid, and only this thread uses it.
            assert!(unsafe { (tested_new().set_audio_format)(recorder.ptr, 1, 48_000, 1) });
        }
        // The device gives nothing: this is the longest wait.
        let max_delay = if has_sound { 2010 } else { 510 };
        assert!(recorder.init());
        assert!(recorder.add_event("window", "0", 1000));
        recorder.update(&Bgra::grey(32, 32, 20));
        for i in 1..6 {
            recorder.wait_until(recorder.time() + max_delay);
            let (_, events) = read(&fs::read(&path).unwrap());
            assert_eq!(events.len(), i);
            // Without a new event, no picture is necessary.
            let size = fs::metadata(&path).unwrap().len();
            recorder.wait_until(recorder.time() + 60_000);
            assert!(has_sound || fs::metadata(&path).unwrap().len() == size);
            assert!(recorder.add_event("window", &i.to_string(), recorder.time()));
        }
        recorder.uninit();
        let (movie, events) = read(&fs::read(&path).unwrap());
        assert_eq!(events.len(), 6);
        assert!(has_sound || movie.frames.len() <= 9, "{:?}", movie.times());
    }
}

#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn recordings_that_are_cut_short_have_their_events() {
    let directory = TempDir::new("cut");
    let path = directory.join("a.webm");
    let buffer = Buffer::new(tested());
    for codec in [0, H264] {
        let recorder = event_recorder(&path, codec);
        if codec == H264 {
            // The end of a file changes its start.
            recorder.set(recorder.functions.set_bip_buffer, buffer.ptr);
        }
        recorder.update(&Bgra::grey(32, 32, 20));
        for i in 0..40u64 {
            recorder.wait_until(1000 + 130 * i);
            if i % 7 == 0 {
                recorder.update(&Bgra::desktop(32, 32, u32::try_from(i).unwrap()));
            }
            assert!(recorder.add_event("window", &i.to_string(), recorder.time()));
        }
        recorder.uninit();
        let data = if codec == H264 {
            buffer.read_all()
        } else {
            fs::read(&path).unwrap()
        };
        let (_, events) = read(&data);
        assert_eq!(events.len(), 40);
        let mut count = 0;
        for len in 1200..data.len() {
            let (_, cut) = read(&data[..len]);
            assert!(cut.len() >= count && events.starts_with(&cut), "{len}");
            count = cut.len();
        }
        assert_eq!(count, 40);
    }
}

#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn wrong_events_are_refused() {
    const LIMIT: usize = 65_536;
    let directory = TempDir::new("wrong-events");
    let path = directory.join("a.webm");
    let recorder = event_recorder(&path, 0);
    assert!(!recorder.add_event("window", "no recording", 1000));
    recorder.update(&Bgra::grey(32, 32, 20));
    for kind in ["", "two\nlines", "two\rlines", &"a".repeat(LIMIT + 1)] {
        assert!(!recorder.add_event(kind, "text", 1000));
    }
    assert!(!recorder.add_event("window", &"a".repeat(LIMIT + 1), 1000));
    assert!(!recorder.add_event("window", "future", 2001));
    assert!(!recorder.add_event("window", "future", u64::MAX));
    let add = |recorder, kind: *const c_char, text: *const c_char| {
        // SAFETY: The recorder is null or valid, only this thread uses it, and the texts are null or strings.
        unsafe { (tested_new().add_event)(recorder, kind, text, 1000) }
    };
    assert!(!add(recorder.ptr, ptr::null(), c"a".as_ptr()));
    assert!(!add(recorder.ptr, c"a".as_ptr(), ptr::null()));
    assert!(!add(recorder.ptr, c"a\xFF".as_ptr(), c"a".as_ptr()));
    assert!(!add(recorder.ptr, c"a".as_ptr(), c"a\xFF".as_ptr()));
    assert!(!add(ptr::null_mut(), c"a".as_ptr(), c"a".as_ptr()));
    assert!(add(recorder.ptr, c"a".as_ptr(), c"".as_ptr()));
    assert!(recorder.add_event("window", &"a".repeat(LIMIT), 2000));

    // The setting is for the next recording.
    recorder.set(tested_new().set_events_enabled, false);
    assert!(recorder.add_event("window", "still", 0));
    recorder.uninit();
    assert_eq!(read(&fs::read(&path).unwrap()).1.len(), 3);
    recorder.update(&Bgra::grey(32, 32, 20));
    assert!(!recorder.add_event("window", "not enabled", 1000));
    recorder.uninit();
    assert_eq!(Movie::open(&path).times(), [1]);

    // In MP4, both texts have at most 65,534 bytes together.
    let recorder = event_recorder(&path, H264);
    recorder.update(&Bgra::grey(32, 32, 20));
    assert!(!recorder.add_event("window", &"a".repeat(65_529), 1000));
    assert!(recorder.add_event("window", &"a".repeat(65_528), 1000));
    recorder.uninit();
    let events = read(&fs::read(&path).unwrap()).1;
    assert_eq!((events.len(), events[0].text.len()), (1, 65_528));
}

#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn events_use_little_memory() {
    let directory = TempDir::new("flood");
    let path = directory.join("a.webm");
    for codec in [0, H264] {
        let recorder = event_recorder(&path, codec);
        assert!(recorder.init());
        let text = "a".repeat(60_000);
        // Before the first picture, they wait in memory.
        let count = (0..100).filter(|_| recorder.add_event("window", &text, 1000)).count();
        assert_eq!(count, 17);
        recorder.update(&Bgra::grey(32, 32, 20));
        // After that, pictures are encoded so that the file can have them all, even if the time does not change.
        for _ in 0..100 {
            assert!(recorder.add_event("window", &text, 1000));
        }
        recorder.uninit();
        let (movie, events) = read(&fs::read(&path).unwrap());
        assert_eq!(events.len(), 117);
        assert!(movie.frames.len() < 12, "{:?}", movie.times());
    }
}

#[test]
fn the_clock_can_go_back_with_events() {
    let directory = TempDir::new("back-events");
    let path = directory.join("a.webm");
    let recorder = event_recorder(&path, 0);
    recorder.set_time(1_000_000);
    recorder.update(&Bgra::grey(32, 32, 20));
    recorder.wait_until(1_003_000);
    assert!(recorder.add_event("window", "before", 1_003_000));
    recorder.set_time(500_000);
    assert!(recorder.add_event("window", "after", 500_000));
    recorder.wait_until(500_600);
    // It is in the file even though the clock is still late.
    assert_eq!(read(&fs::read(&path).unwrap()).1.len(), 2);
    recorder.update(&Bgra::grey(32, 32, 60));
    recorder.wait_until(501_000);
    assert!(recorder.add_event("window", "later", 501_000));
    recorder.uninit();
    let (movie, events) = read(&fs::read(&path).unwrap());
    assert_eq!(
        events.iter().map(|event| &*event.text).collect::<Vec<_>>(),
        ["before", "after", "later"]
    );
    assert!(
        events.iter().all(|event| (3000..3020).contains(&event.time)),
        "{events:?}"
    );
    let last = movie.decode_any_size().pop().unwrap();
    assert_levels(&[last.color(9, 9)[0]], &[60]);
}

/// The codec cannot encode the size of the last frame, so that no picture can follow the events.
#[test]
fn events_are_kept_when_pictures_cannot_be_encoded() {
    let directory = TempDir::new("size-events");
    let path = directory.join("a.webm");
    let recorder = event_recorder(&path, 0);
    // SAFETY: The recorder is valid, and only this thread uses it.
    assert!(unsafe { (tested_new().set_resize_mode)(recorder.ptr, 1) });
    recorder.update(&Bgra::grey(32, 32, 20));
    recorder.wait_until(2000);
    recorder.set_size(70_000, 2);
    recorder.update(&Bgra::grey(70_000, 2, 20));
    for i in 0..20 {
        assert!(recorder.add_event("window", &i.to_string(), recorder.time()));
        recorder.set_time(recorder.time() + 300);
        recorder.flush();
        // The application does not have to call again at once.
        assert!(recorder.timeout() > 0);
    }
    recorder.uninit();
    let (_, events) = read(&fs::read(&path).unwrap());
    let times: Vec<_> = events.iter().map(|event| event.time).collect();
    assert_eq!(times, (0..20).map(|i| 1000 + 300 * i).collect::<Vec<_>>());
}
