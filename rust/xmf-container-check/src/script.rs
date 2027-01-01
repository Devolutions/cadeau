//! What the recordings of the tests have.

/// Events of the recordings that have some, with their times in milliseconds.
pub(crate) const EVENTS: [(u64, &str, &str); 4] = [
    (0, "login", "Zoé"),
    (700, "window", "Le titre \"漢\" & <b>1 --> 2</b>"),
    (1500, "command", "first line\nsecond line\n\nafter a blank line"),
    (2900, "alert", "end"),
];

/// Tags of the recordings that have some.
pub(crate) const TAGS: [(&str, &str); 4] = [
    ("TITLE", "Une séance \"漢\""),
    ("COMMENT", "a=b;c\nd"),
    ("DATE_RECORDED", "2026-12-31"),
    ("USER", "zoé"),
];

/// What to record.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(not(feature = "recorder"), allow(dead_code))] // Some fields are only for the recorder.
pub(crate) struct Script {
    pub(crate) name: &'static str,
    pub(crate) size: (u32, u32),
    /// Size from the middle on.
    pub(crate) second_size: Option<(u32, u32)>,
    /// End, in milliseconds.
    pub(crate) end: u64,
    /// Time between the pictures, and when they stop, in milliseconds.
    pub(crate) pictures: (u64, u64),
    /// Whether the samples are floating point numbers, rate and channels.
    pub(crate) audio: Option<(bool, u32, u32)>,
    /// When there is sound, in milliseconds.
    pub(crate) sound: [(u64, u64); 2],
    pub(crate) has_events: bool,
    pub(crate) has_tags: bool,
    pub(crate) cues_first: bool,
    pub(crate) is_encrypted: bool,
    pub(crate) is_signed: bool,
    /// Time between two key frames, in seconds, or 0 for the one of the recorder, which counts the pictures.
    pub(crate) key_frame_interval: u64,
}

impl Script {
    const PLAIN: Self = Self {
        name: "plain",
        size: (128, 96),
        second_size: None,
        end: 3000,
        pictures: (100, 3000),
        audio: None,
        sound: [(0, 3000), (0, 0)],
        has_events: false,
        has_tags: false,
        cues_first: false,
        is_encrypted: false,
        is_signed: false,
        key_frame_interval: 1,
    };

    /// Returns what a recording has, from its file name without the extension.
    pub(crate) fn find(stem: &str) -> Option<Self> {
        let codecs = ["vp8-", "vp9-444-", "vp9-", "av1-", "h264-"];
        let name = codecs.iter().find_map(|codec| stem.strip_prefix(codec))?;
        let name = name.strip_suffix("-webm").unwrap_or(name);
        SCRIPTS
            .into_iter()
            .chain(LONG_SCRIPTS)
            .find(|script| script.name == name)
    }

    /// Returns when each picture was given, in milliseconds, with its size.
    pub(crate) fn pictures(&self) -> Vec<(u64, (u32, u32))> {
        let (interval, end) = self.pictures;
        let size = |time: u64| self.second_size.filter(|_| time >= self.end / 2).unwrap_or(self.size);
        let times = (0..end).filter(|time| time % interval == 0);
        times.map(|time| (time, size(time))).collect()
    }

    const FULL: Self = Self {
        name: "full",
        audio: Some((false, 48_000, 1)),
        has_events: true,
        has_tags: true,
        ..Self::PLAIN
    };
}

const HOUR: Script = Script {
    name: "hour",
    size: (160, 96),
    end: 3_600_000,
    pictures: (500, 3_600_000),
    sound: [(0, 3_600_000), (0, 0)],
    key_frame_interval: 10,
    ..Script::FULL
};

/// Recordings of an hour.
pub(crate) const LONG_SCRIPTS: [Script; 2] = [
    HOUR,
    Script {
        name: "hour-secret",
        is_encrypted: true,
        is_signed: true,
        ..HOUR
    },
];

/// Small, for the test that needs no FFmpeg. It has all that a recording can have.
pub(crate) const SMALL: &str = "small";

/// The same, encrypted and signed.
pub(crate) const SMALL_SECRET: &str = "small-secret";

const SMALL_SCRIPT: Script = Script {
    name: SMALL,
    size: (64, 48),
    second_size: Some((48, 64)),
    pictures: (200, 3000),
    sound: [(0, 900), (2000, 2400)],
    ..Script::FULL
};

pub(crate) const SCRIPTS: [Script; 16] = [
    SMALL_SCRIPT,
    Script {
        name: SMALL_SECRET,
        is_encrypted: true,
        is_signed: true,
        ..SMALL_SCRIPT
    },
    Script {
        name: "secret",
        second_size: Some((96, 128)),
        is_encrypted: true,
        ..Script::FULL
    },
    // There is a signature every 10 seconds.
    Script {
        name: "signed",
        end: 21_000,
        pictures: (200, 21_000),
        sound: [(0, 21_000), (0, 0)],
        is_signed: true,
        ..Script::FULL
    },
    Script {
        name: "secret-signed",
        end: 12_000,
        pictures: (200, 12_000),
        audio: Some((true, 44_100, 2)),
        sound: [(0, 5000), (8000, 12_000)],
        is_encrypted: true,
        is_signed: true,
        ..Script::FULL
    },
    Script::PLAIN,
    Script::FULL,
    Script {
        name: "stereo",
        audio: Some((true, 44_100, 2)),
        ..Script::PLAIN
    },
    Script {
        name: "events",
        has_events: true,
        ..Script::PLAIN
    },
    Script {
        name: "tags",
        has_tags: true,
        ..Script::PLAIN
    },
    Script {
        name: "sizes",
        second_size: Some((96, 128)),
        ..Script::FULL
    },
    Script {
        name: "odd",
        size: (121, 91),
        ..Script::PLAIN
    },
    Script {
        name: "gaps",
        sound: [(500, 1100), (1900, 2400)],
        ..Script::FULL
    },
    Script {
        name: "still",
        end: 9000,
        pictures: (100, 1000),
        sound: [(0, 9000), (0, 0)],
        cues_first: true,
        ..Script::FULL
    },
    Script {
        name: "short",
        end: 100,
        pictures: (100, 100),
        ..Script::PLAIN
    },
    // The key frames are far from each other.
    Script {
        name: "frozen",
        end: 150_000,
        pictures: (40_000, 150_000),
        key_frame_interval: 0,
        ..Script::PLAIN
    },
];
