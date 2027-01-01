//! What a file tells about its tracks.

use super::SampleEntry;
use crate::boxes::FourCc;
use crate::movie::rescale;
use crate::parse::Grouping;

/// What a track has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MediaKind {
    /// Pictures.
    Video,
    /// Sound.
    Audio,
    /// Subtitles, or another text such as the titles of chapters.
    Text,
    /// Other data, such as time codes. This is the type of its handler.
    Other([u8; 4]),
}

impl MediaKind {
    pub(crate) fn from_handler(handler: FourCc) -> Self {
        match &handler {
            b"vide" => Self::Video,
            b"soun" => Self::Audio,
            b"text" | b"sbtl" | b"subt" | b"clcp" | b"subp" => Self::Text,
            _ => Self::Other(handler),
        }
    }
}

/// A part of the edit list of a track, which tells what is played and when.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Edit {
    /// How long this part is, in units of the movie. Zero means up to the end in a file with fragments.
    pub duration: u64,
    /// Time in the track of what is played, or `None` where there is nothing to play.
    pub media_time: Option<u64>,
    /// Speed, with 16 bits after the point.
    pub rate: u32,
}

/// How to show the pictures of a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Display {
    /// Rotation, scale and position, in the order of the file. The numbers have 16 bits after the point, except the third
    /// one of each row, which has 30.
    pub matrix: [i32; 9],
    /// Width, with 16 bits after the point.
    pub width: u32,
    /// Height, with 16 bits after the point.
    pub height: u32,
}

impl Display {
    /// Returns how much the pictures must turn to the right: 0, 90, 180 or 270 degrees, or `None` if they are shown in another
    /// way, for example as in a mirror.
    #[must_use]
    pub fn rotation(&self) -> Option<u32> {
        let [a, b, _, c, d, ..] = self.matrix;
        match (a.signum(), b.signum(), c.signum(), d.signum()) {
            (1, 0, 0, 1) => Some(0),
            (0, 1, -1, 0) => Some(90),
            (-1, 0, 0, -1) => Some(180),
            (0, -1, 1, 0) => Some(270),
            _ => None,
        }
    }
}

/// A track of a file.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Track {
    /// Number of the track in the file. It is not its position.
    pub id: u32,
    /// What it has.
    pub kind: MediaKind,
    /// Type of what handles it, which is more precise than the kind: there are several ones for text.
    pub handler: [u8; 4],
    /// Units per second of its times.
    pub timescale: u32,
    /// Descriptions of its samples. Most tracks have one.
    pub entries: Vec<SampleEntry>,
    /// What is played, when this is not the whole track from the start.
    pub edits: Vec<Edit>,
    /// Whether players should use this track by default.
    pub is_enabled: bool,
    /// Tracks of the same group, other than 0, are alternatives, such as languages.
    pub alternate_group: u16,
    /// How to show the pictures.
    pub display: Display,
    /// Which one is in front of the others. The lowest number is the first one.
    pub layer: i16,
    /// Volume, with 8 bits after the point.
    pub volume: u16,
    /// Language, as `eng` or as `en-US`, if the file tells it.
    pub language: Option<String>,
    /// Name of the track, for people.
    pub name: Option<String>,
    /// Name of what handles the track. Many programs write their own name here.
    pub handler_name: String,
    /// Other tracks that this one needs or describes, as a type and numbers of tracks.
    pub references: Vec<([u8; 4], Vec<u32>)>,
    /// When it was made, in seconds since 1970.
    pub created: Option<i64>,
    /// Number of packets.
    pub(crate) packet_count: u32,
    /// Duration of the packets, together.
    pub(crate) duration: u64,
    /// Size of the packets, together.
    pub(crate) data_len: u64,
    /// Whether all the packets are key frames.
    pub(crate) has_only_key_frames: bool,
    pub(crate) is_external: bool,
    pub(super) extras: TrackExtras,
}

/// What this crate does not know in a track, or does not need: boxes that a copy keeps.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct TrackExtras {
    /// Flags of the track, besides whether it is enabled.
    pub(super) flags: u32,
    /// Version of the list of sample entries.
    pub(super) entries_version: u8,
    /// In the `trak`.
    pub(super) track: Vec<Vec<u8>>,
    /// In the `udta` of the `trak`.
    pub(super) data: Vec<Vec<u8>>,
    /// In the `mdia`.
    pub(super) media: Vec<Vec<u8>>,
    /// In the `minf`. This has the header for the type of track, such as `vmhd`.
    pub(super) information: Vec<Vec<u8>>,
}

impl Track {
    /// Returns how the sound can be grouped. Each packet that is encrypted has its own description, so there is no group then.
    pub(super) fn grouping(&self) -> Option<Grouping> {
        let [entry] = &self.entries[..] else {
            return None;
        };
        let (unit_len, unit_samples) = entry.sound_unit().filter(|_| !entry.is_encrypted())?;
        Some(Grouping { unit_len, unit_samples })
    }

    /// Returns the number of packets that can be read.
    #[must_use]
    pub fn packet_count(&self) -> u32 {
        self.packet_count
    }

    /// Returns how long the packets last together, in units of the track. The edit list does not count.
    #[must_use]
    pub fn duration(&self) -> u64 {
        self.duration
    }

    /// Returns the size of the packets together, in bytes.
    #[must_use]
    pub fn data_len(&self) -> u64 {
        self.data_len
    }

    /// Returns whether decoding can start at any packet.
    #[must_use]
    pub fn has_only_key_frames(&self) -> bool {
        self.has_only_key_frames
    }

    /// Returns whether the packets are in another file, which cannot be read.
    #[must_use]
    pub fn is_external(&self) -> bool {
        self.is_external
    }

    /// Converts a time of the track to nanoseconds.
    #[must_use]
    pub fn to_ns(&self, time: i64) -> i64 {
        let ns = rescale(time.unsigned_abs(), self.timescale, 1_000_000_000);
        let ns = i64::try_from(ns).unwrap_or(i64::MAX);
        if time < 0 {
            -ns
        } else {
            ns
        }
    }

    /// Converts nanoseconds to a time of the track.
    #[must_use]
    pub fn from_ns(&self, ns: i64) -> i64 {
        let time = rescale(ns.unsigned_abs(), 1_000_000_000, self.timescale);
        let time = i64::try_from(time).unwrap_or(i64::MAX);
        if ns < 0 {
            -time
        } else {
            time
        }
    }
}

/// Packs a language in three letters. Returns `None` for other forms.
pub(super) fn pack_language(name: &str) -> Option<u16> {
    let &[a, b, c] = name.as_bytes() else {
        return None;
    };
    let is_valid = [a, b, c].iter().all(u8::is_ascii_lowercase);
    is_valid.then(|| {
        [a, b, c]
            .iter()
            .fold(0, |code, letter| code << 5 | u16::from(letter - 0x60))
    })
}

/// The languages that have a code of two letters, each followed by its code of three letters.
const SHORT_CODES: &str = "\
    aaaar ababk aeave afafr akaka amamh anarg arara asasm avava ayaym azaze babak bebel bgbul bibis bmbam bnben \
    bobod brbre bsbos cacat ceche chcha cocos crcre csces cuchu cvchv cycym dadan dedeu dvdiv dzdzo eeewe elell \
    eneng eoepo esspa etest eueus fafas ffful fifin fjfij fofao frfra fyfry gagle gdgla glglg gngrn guguj gvglv \
    hahau heheb hihin hohmo hrhrv hthat huhun hyhye hzher iaina idind ieile igibo iiiii ioido isisl itita iuiku \
    jajpn jvjav kakat kgkon kikik kjkua kkkaz klkal kmkhm knkan kokor krkau kskas kukur kvkom kwcor kykir lalat \
    lbltz lglug lilim lnlin lolao ltlit lulub lvlav mgmlg mhmah mimri mkmkd mlmal mnmon mrmar msmsa mtmlt mymya \
    nanau nbnob ndnde nenep ngndo nlnld nnnno nonor nrnbl nvnav nynya ococi ojoji omorm orori ososs papan pipli \
    plpol pspus ptpor quque rmroh rnrun roron rurus rwkin sasan scsrd sdsnd sesme sgsag sisin skslk slslv smsmo \
    snsna sosom sqsqi srsrp ssssw stsot susun svswe swswa tatam tetel tgtgk ththa titir tktuk tltgl tntsn toton \
    trtur tstso tttat twtwi tytah uguig ukukr ururd uzuzb veven vivie vovol wowol xhxho yiyid yoyor zazha zhzho \
    zuzul";

/// Returns the code of three letters, of ISO 639-2, of a language given as a tag such as `pt` or `pt-BR`.
///
/// Most programs only know these codes. They are those of the languages themselves, such as `fra`, and not `fre`. Returns `None` when there is no such code.
#[must_use]
pub fn language_code(tag: &str) -> Option<&str> {
    let language = tag.split('-').next()?;
    if pack_language(language).is_some() {
        return Some(language);
    }
    let mut codes = SHORT_CODES.split(' ').map(|codes| codes.split_at(2));
    codes.find(|(short, _)| *short == language).map(|(_, code)| code)
}

/// Returns the name of a language of old QuickTime files.
pub(super) fn macintosh_language(code: u16) -> Option<&'static str> {
    const LANGUAGES: [&str; 34] = [
        "eng", "fra", "deu", "ita", "nld", "swe", "spa", "dan", "por", "nor", "heb", "jpn", "ara", "fin", "ell", "isl",
        "mlt", "tur", "hrv", "zho", "urd", "hin", "tha", "kor", "lit", "pol", "hun", "est", "lav", "smi", "fao", "fas",
        "rus", "zho",
    ];
    LANGUAGES.get(usize::from(code)).copied()
}

/// Reads a language in three letters of 5 bits. Returns `None` for `und`, which is for a language that is not known.
pub(super) fn unpack_language(code: u16) -> Option<String> {
    let letters = [code >> 10, code >> 5, code].map(|letter| (letter & 31).to_le_bytes()[0] + 0x60);
    let name = String::from_utf8(letters.to_vec()).ok()?;
    (letters.iter().all(u8::is_ascii_lowercase) && name != "und").then_some(name)
}
