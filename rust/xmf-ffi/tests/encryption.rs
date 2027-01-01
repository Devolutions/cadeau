//! Makes, reads and changes encrypted recordings as C code does.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::cast_possible_truncation)]
#![allow(clippy::multiple_unsafe_ops_per_block)]
#![cfg_attr(not(feature = "encryption"), allow(dead_code, unused_imports))]
#![allow(clippy::undocumented_unsafe_blocks)] // The pointers all come from live variables of the same test.

use core::mem::{self, size_of};
use core::{ptr, slice};
use std::ffi::CString;
use std::path::PathBuf;
use std::{env, fs, process};

use xmf_ffi::*;

const ERROR_ARGUMENT: i32 = -1006;
#[cfg(feature = "encryption")]
const ERROR_ENCODED: i32 = -1011;
#[cfg(feature = "encryption")]
const ERROR_WRONG_KEY: i32 = -1016;
#[cfg(feature = "encryption")]
const ERROR_DIFFERENT_KEY: i32 = -1017;
#[cfg(not(feature = "encryption"))]
const ERROR_UNSUPPORTED: i32 = -1018;

const KEY: [u8; 16] = *b"key that is here";
const ID: &[u8] = b"a public name";
const EVENT: &[u8] = b"an event that is not public";

const CODECS: [u32; 3] = [VP8, 1, 2];
const VP8: u32 = 0;
const H264: u32 = 3;

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("xmf-ffi-encryption-{name}-{}", process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self, name: &str) -> CString {
        CString::new(self.0.join(name).to_str().unwrap()).unwrap()
    }

    fn exists(&self, name: &str) -> bool {
        self.0.join(name).exists()
    }

    fn read(&self, name: &str) -> Vec<u8> {
        fs::read(self.0.join(name)).unwrap()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Recorder(*mut XmfRecorder);

impl Recorder {
    fn new(codec: u32) -> Self {
        let recorder = XmfRecorder_New();
        unsafe {
            XmfRecorder_SetFrameSize(recorder, 64, 48);
            XmfRecorder_SetFrameRate(recorder, 10);
            assert!(XmfRecorder_SetCodec(recorder, codec));
            XmfRecorder_SetCurrentTime(recorder, 1);
        }
        Self(recorder)
    }

    fn set_key(&self, key: Option<&[u8; 16]>, id: &[u8]) -> bool {
        let key = key.map_or(ptr::null(), |key| key.as_ptr());
        unsafe { XmfRecorder_SetEncryptionKey(self.0, key, id.as_ptr(), id.len() as u32) }
    }

    fn start(&self, path: &CString) -> bool {
        unsafe {
            XmfRecorder_SetFileName(self.0, path.as_ptr());
            XmfRecorder_Init(self.0)
        }
    }

    fn frame(&self, index: u32) {
        let pixels: Vec<u8> = (0..64 * 48 * 4u32)
            .map(|position| (position.wrapping_mul(index + 7) >> 3) as u8)
            .collect();
        unsafe {
            XmfRecorder_SetCurrentTime(self.0, 1 + u64::from(index) * 100);
            XmfRecorder_UpdateFrame(self.0, pixels.as_ptr(), 0, 0, 64, 48, 64 * 4);
        }
    }

    fn stop(&self) {
        unsafe { XmfRecorder_Uninit(self.0) }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        unsafe { XmfRecorder_Free(self.0) }
    }
}

/// Packets of a file: the track, the time in nanoseconds and the data.
#[cfg(feature = "encryption")]
type Packets = Vec<(u32, u64, Vec<u8>)>;

#[cfg(feature = "encryption")]
struct Reader(*mut XmfWebMReader);

#[cfg(feature = "encryption")]
impl Reader {
    fn open(path: &CString) -> Self {
        let mut error = 1;
        let reader = unsafe { XmfWebMReader_Open(path.as_ptr(), &mut error) };
        assert_eq!(error, 0);
        Self(reader)
    }

    fn add_key(&self, key: &[u8; 16], id: &[u8]) -> i32 {
        unsafe { XmfWebMReader_AddKey(self.0, key.as_ptr(), id.as_ptr(), id.len() as u32) }
    }

    fn encoding(&self, track: u32) -> u32 {
        let mut info: XmfWebMTrackInfo = unsafe { mem::zeroed() };
        info.struct_size = size_of::<XmfWebMTrackInfo>() as u32;
        assert_eq!(unsafe { XmfWebMReader_GetTrack(self.0, track, &mut info) }, 0);
        info.encoding
    }

    fn key_id(&self, track: u32) -> Vec<u8> {
        let mut id = [0; 64];
        let mut size = 64;
        let result = unsafe { XmfWebMReader_GetKeyId(self.0, track, id.as_mut_ptr(), &mut size) };
        assert_eq!(result, 0);
        id[..size as usize].to_vec()
    }

    fn packets(&self) -> Result<Packets, i32> {
        let mut packets = Vec::new();
        loop {
            let mut frame: XmfWebMFrame = unsafe { mem::zeroed() };
            frame.struct_size = size_of::<XmfWebMFrame>() as u32;
            match unsafe { XmfWebMReader_NextFrame(self.0, &mut frame) } {
                0 => return Ok(packets),
                1 => {
                    let data = unsafe { slice::from_raw_parts(frame.data, frame.size) };
                    packets.push((frame.track, frame.time, data.to_vec()));
                }
                error => return Err(error),
            }
        }
    }
}

#[cfg(feature = "encryption")]
impl Drop for Reader {
    fn drop(&mut self) {
        unsafe { XmfWebMReader_Close(self.0) }
    }
}

/// Reads all the packets, with a key.
#[cfg(feature = "encryption")]
fn read(path: &CString, key: Option<&[u8; 16]>, id: &[u8]) -> Result<Packets, i32> {
    let reader = Reader::open(path);
    if let Some(key) = key {
        assert_eq!(reader.add_key(key, id), 0);
    }
    reader.packets()
}

fn contains(data: &[u8], part: &[u8]) -> bool {
    data.windows(part.len()).any(|window| window == part)
}

/// Replaces the sound, in the second track, with what a decoder gives for it. Encryption adds a byte to some packets.
#[cfg(feature = "encryption")]
fn with_decoded_sound(mut packets: Packets) -> Packets {
    let mut decoder = xmf_opus::Decoder::new(xmf_opus::SampleRate::Hz48000, xmf_opus::Channels::Stereo);
    let mut samples = vec![0.0f32; 2 * 5760];
    for (_, _, data) in packets.iter_mut().filter(|(track, ..)| *track == 2) {
        let len = decoder.decode(data, &mut samples).unwrap();
        *data = samples[..2 * len]
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
    }
    packets
}

/// Returns the sizes of the packets of the second track.
#[cfg(feature = "encryption")]
fn sound_sizes(packets: &Packets) -> Vec<usize> {
    let sound = packets.iter().filter(|(track, ..)| *track == 2);
    sound.map(|(.., data)| data.len()).collect()
}

/// Records 3 seconds of pictures, with sound that stops after one second, and an event.
#[cfg(feature = "encryption")]
fn record(recorder: &Recorder, path: &CString) {
    unsafe {
        assert!(XmfRecorder_SetAudioFormat(recorder.0, 1, 48_000, 1));
        XmfRecorder_SetEventsEnabled(recorder.0, true);
    }
    assert!(recorder.start(path));
    for index in 0..60 {
        recorder.frame(index);
        let samples: Vec<i16> = (0..4800u32).map(|x| ((x * x * index) % 9001) as i16).collect();
        if index < 10 {
            let time = 1 + u64::from(index) * 100;
            assert!(unsafe { XmfRecorder_UpdateAudio(recorder.0, samples.as_ptr().cast(), 4800, time) });
        }
        if index == 5 {
            let text = CString::new(EVENT).unwrap();
            assert!(unsafe { XmfRecorder_AddEvent(recorder.0, c"command".as_ptr(), text.as_ptr(), 501) });
        }
    }
    recorder.stop();
}

#[cfg(feature = "encryption")]
#[test]
#[cfg_attr(not(all(feature = "av1", feature = "opus")), ignore = "needs AV1 and Opus")]
fn recordings_can_only_be_read_with_their_key() {
    let directory = TempDir::new("read");
    for codec in CODECS {
        let (clear, encrypted) = (directory.path("clear.webm"), directory.path("encrypted.webm"));
        let recorder = Recorder::new(codec);
        record(&recorder, &clear);
        assert!(recorder.set_key(Some(&KEY), ID));
        record(&recorder, &encrypted);

        assert!(contains(&directory.read("clear.webm"), EVENT));
        let file = directory.read("encrypted.webm");
        assert!(!contains(&file, EVENT) && !contains(&file, &KEY));
        assert!(contains(&file, ID));

        let expected = read(&clear, None, ID).unwrap();
        let reader = Reader::open(&encrypted);
        assert_eq!(reader.packets(), Err(ERROR_ENCODED));
        for track in 1..=3 {
            assert_eq!(reader.encoding(track), 2);
            assert_eq!(reader.key_id(track), ID);
        }
        assert_eq!(reader.add_key(&KEY, b"another name"), 0);
        assert_eq!(reader.encoding(1), 2);
        assert_eq!(read(&encrypted, Some(b"key that isn't ."), ID), Err(ERROR_WRONG_KEY));
        assert_eq!(reader.add_key(&KEY, ID), 0);
        assert_eq!((reader.encoding(1), reader.encoding(2), reader.encoding(3)), (0, 0, 0));
        assert_eq!(reader.key_id(1), ID);
        assert_eq!(unsafe { XmfWebMReader_Seek(reader.0, 0, ptr::null_mut()) }, 1);
        let packets = reader.packets().unwrap();

        // The sound has another size on purpose. The VP8 encoder adapts to the time it has, so its pictures can differ from one
        // recording to the next, even without encryption.
        let comparable = |packets: &Packets| {
            let mut packets = packets.clone();
            packets.retain(|(track, ..)| *track != 2);
            for (track, _, data) in &mut packets {
                if codec == VP8 && *track == 1 {
                    data.clear();
                }
            }
            packets
        };
        assert!(comparable(&packets) == comparable(&expected), "{codec}");
        assert!(packets
            .iter()
            .any(|(track, _, data)| *track == 3 && contains(data, EVENT)));
    }
}

/// The size of the packets would say when somebody speaks.
#[cfg(feature = "encryption")]
#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn packets_of_sound_all_have_the_same_size() {
    let directory = TempDir::new("sound");
    let path = directory.path("a.webm");
    let recorder = Recorder::new(0);
    let sizes = |key| {
        let packets = read(&path, key, ID).unwrap();
        let sound = packets.iter().filter(|(track, ..)| *track == 2);
        let sound: Vec<_> = sound.map(|(_, time, data)| (*time, data.clone())).collect();
        // The last seconds are silence, and nothing is missing.
        assert!(sound.last().unwrap().0 > 5_000_000_000);
        let mut decoder = xmf_opus::Decoder::new(xmf_opus::SampleRate::Hz48000, xmf_opus::Channels::Mono);
        let mut samples = vec![0.0f32; 5760];
        let mut loudest = (0.0f32, 0.0f32);
        for (time, data) in &sound {
            let len = decoder.decode(data, &mut samples).unwrap();
            let level = samples[..len]
                .iter()
                .fold(0.0f32, |level, sample| level.max(sample.abs()));
            if *time < 1_000_000_000 {
                loudest.0 = loudest.0.max(level);
            } else if *time > 1_500_000_000 {
                loudest.1 = loudest.1.max(level);
            }
        }
        assert!(loudest.0 > 0.05 && loudest.1 < 0.001, "{loudest:?}");
        let mut sizes: Vec<_> = sound.iter().map(|(_, data)| data.len()).collect();
        sizes.sort_unstable();
        sizes.dedup();
        (sizes, sound.len())
    };
    record(&recorder, &path);
    assert!(sizes(None).0.len() > 1);
    assert!(recorder.set_key(Some(&KEY), ID));
    record(&recorder, &path);
    let (sizes, count) = sizes(Some(&KEY));
    assert_eq!(sizes, [80]); // 32 kbit/s.
    assert!(count > 290);
}

/// Chromium and FFmpeg lose encrypted sound when its packets have an odd size.
#[cfg(feature = "encryption")]
#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn sound_can_be_played_with_any_bitrate() {
    let directory = TempDir::new("bitrate");
    let path = directory.path("a.webm");
    let all_sizes = (3..=40).chain((75..=1_275).step_by(150)).map(|size| size * 400);
    let others = [0, 1, 500, 6_000, 30_000, 41_000, 44_100, 510_000, 1_000_000, u32::MAX];
    let mut different = std::collections::HashSet::new();
    for (index, bit_rate) in all_sizes.chain(others).enumerate() {
        let recorder = Recorder::new(0);
        let channels = 1 + index as u32 % 2;
        unsafe {
            assert!(XmfRecorder_SetAudioFormat(recorder.0, 1, 48_000, channels));
            XmfRecorder_SetAudioBitRate(recorder.0, bit_rate);
        }
        assert!(recorder.set_key(Some(&KEY), ID));
        assert!(recorder.start(&path));
        for index in 0..3 {
            recorder.frame(index);
            let samples: Vec<i16> = (0..4800 * channels).map(|x| ((x * x) % 9001) as i16).collect();
            let time = 1 + u64::from(index) * 100;
            assert!(unsafe { XmfRecorder_UpdateAudio(recorder.0, samples.as_ptr().cast(), 4800, time) });
        }
        recorder.stop();
        let packets = read(&path, Some(&KEY), ID).unwrap();
        let sizes = sound_sizes(&packets);
        assert!(sizes.len() >= 14, "{bit_rate}: {sizes:?}");
        assert!(
            sizes[0] % 2 == 0 && sizes.iter().all(|size| *size == sizes[0]),
            "{bit_rate}: {sizes:?}"
        );
        different.insert(sizes[0]);
        with_decoded_sound(packets);
    }
    assert!(different.len() > 20, "{different:?}");
}

#[test]
fn nothing_is_recorded_when_the_key_is_not_accepted() {
    let directory = TempDir::new("refused");
    let path = directory.path("a.webm");
    let recorder = Recorder::new(0);
    let long = [1; 65];
    #[cfg(feature = "encryption")]
    let refused = [&b""[..], &long];
    #[cfg(not(feature = "encryption"))]
    let refused = [&b""[..], &long, ID];
    for id in refused {
        assert!(!recorder.set_key(Some(&KEY), id));
        // The application did not look at the result.
        assert!(!recorder.start(&path));
        for index in 0..3 {
            recorder.frame(index);
        }
        recorder.stop();
        assert!(!directory.exists("a.webm"));
    }
    assert!(!unsafe { XmfRecorder_SetEncryptionKey(recorder.0, KEY.as_ptr(), ptr::null(), 4) });
    assert!(!recorder.start(&path));
    assert!(!unsafe { XmfRecorder_SetEncryptionKey(ptr::null_mut(), KEY.as_ptr(), ID.as_ptr(), 4) });

    assert!(recorder.set_key(None, b""));
    assert!(recorder.start(&path));
    recorder.frame(0);
    // This is for the next one.
    recorder.set_key(Some(&KEY), ID);
    recorder.frame(1);
    recorder.stop();
    assert!(!contains(&directory.read("a.webm"), ID));
    #[cfg(feature = "encryption")]
    {
        assert!(!recorder.set_key(Some(&KEY), b""));
        assert!(recorder.set_key(Some(&KEY), ID));
        assert!(recorder.start(&path));
        recorder.frame(0);
        recorder.stop();
        assert!(contains(&directory.read("a.webm"), ID));
    }
}

#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn mp4_files_are_never_encrypted() {
    let directory = TempDir::new("mp4");
    let recorder = Recorder::new(H264);
    recorder.set_key(Some(&KEY), ID);
    assert!(!recorder.start(&directory.path("a.mp4")));
    recorder.frame(0);
    assert!(!directory.exists("a.mp4"));
    assert!(recorder.set_key(None, ID));
    assert!(recorder.start(&directory.path("a.mp4")));
}

/// Returns the IVs of all the blocks of a file without lacing, where the key is used from the first to the last frame.
#[cfg(feature = "encryption")]
fn ivs(file: &[u8], count: usize) -> Vec<u64> {
    // Each IV follows the previous one, so the first one gives the others.
    let candidates = file.windows(9).filter(|bytes| bytes[0] == 1);
    let ivs: Vec<u64> = candidates
        .map(|bytes| u64::from_be_bytes(bytes[1..].try_into().unwrap()))
        .collect();
    let is_first = |iv: &u64| (1..count as u64).all(|index| ivs.contains(&iv.wrapping_add(index)));
    let first = ivs.iter().find(|iv| is_first(iv)).unwrap();
    (0..count as u64).map(|index| first.wrapping_add(index)).collect()
}

#[cfg(feature = "encryption")]
#[test]
fn recordings_with_the_same_key_have_other_ivs() {
    let directory = TempDir::new("iv");
    let recorder = Recorder::new(0);
    assert!(recorder.set_key(Some(&KEY), ID));
    let mut all = Vec::new();
    for name in ["a.webm", "b.webm", "c.webm"] {
        assert!(recorder.start(&directory.path(name)));
        (0..8).for_each(|index| recorder.frame(index));
        recorder.stop();
        let count = read(&directory.path(name), Some(&KEY), ID).unwrap().len();
        assert!(count >= 7);
        all.extend(ivs(&directory.read(name), count));
    }
    let len = all.len();
    all.sort_unstable();
    all.dedup();
    assert_eq!(all.len(), len);
}

#[cfg(feature = "encryption")]
#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn live_streams_are_encrypted() {
    let directory = TempDir::new("live");
    let recorder = Recorder::new(1);
    let buffer = XmfBipBuffer_New(1 << 22);
    assert!(recorder.set_key(Some(&KEY), ID));
    unsafe {
        XmfRecorder_SetBipBuffer(recorder.0, buffer);
    }
    record(&recorder, &directory.path("unused.webm"));
    let mut stream = vec![0; unsafe { XmfBipBuffer_UsedSize(buffer) }];
    let len = unsafe { XmfBipBuffer_Read(buffer, stream.as_mut_ptr(), stream.len()) };
    assert_eq!(usize::try_from(len).unwrap(), stream.len());
    unsafe { XmfBipBuffer_Free(buffer) };
    assert!(contains(&stream, ID) && !contains(&stream, EVENT));
    fs::write(directory.0.join("a.webm"), stream).unwrap();
    let path = directory.path("a.webm");
    assert_eq!(read(&path, None, ID), Err(ERROR_ENCODED));
    let packets = read(&path, Some(&KEY), ID).unwrap();
    assert!(packets.iter().any(|(_, _, data)| contains(data, EVENT)));
}

fn change(input: &CString, output: &CString, old: Option<&[u8; 16]>, new: Option<(&[u8; 16], &[u8])>) -> i32 {
    let old = old.map_or(ptr::null(), |key| key.as_ptr());
    let (new, id) = new.map_or((ptr::null(), &[][..]), |(key, id)| (key.as_ptr(), id));
    unsafe { XmfWebM_ChangeKey(input.as_ptr(), output.as_ptr(), old, new, id.as_ptr(), id.len() as u32) }
}

#[cfg(feature = "encryption")]
#[test]
#[cfg_attr(not(all(feature = "av1", feature = "opus")), ignore = "needs AV1 and Opus")]
fn the_key_of_a_file_can_change() {
    const OTHER: [u8; 16] = [7; 16];
    let directory = TempDir::new("change");
    let path = |name: &str| directory.path(name);
    let recorder = Recorder::new(2);
    record(&recorder, &path("clear"));
    let expected = read(&path("clear"), None, ID).unwrap();
    assert!(sound_sizes(&expected).iter().any(|size| size % 2 == 1));
    let expected = with_decoded_sound(expected);
    let read = |path: &CString, key: Option<&[u8; 16]>, id: &[u8]| {
        let packets = read(path, key, id).unwrap();
        assert!(sound_sizes(&packets).iter().all(|size| size % 2 == 0));
        with_decoded_sound(packets)
    };

    assert_eq!(change(&path("clear"), &path("a"), None, Some((&KEY, ID))), 0);
    assert_eq!(change(&path("a"), &path("b"), Some(&KEY), Some((&OTHER, b"other"))), 0);
    assert_eq!(change(&path("b"), &path("c"), Some(&OTHER), None), 0);
    assert!(read(&path("a"), Some(&KEY), ID) == expected);
    assert!(read(&path("b"), Some(&OTHER), b"other") == expected);
    assert!(read(&path("c"), None, ID) == expected);
    assert_eq!(change(&path("a"), &path("e"), Some(&KEY), Some((&KEY, ID))), 0);
    assert!(read(&path("e"), Some(&KEY), ID) == expected);
    assert_ne!(directory.read("e"), directory.read("a"));
    assert!(!contains(&directory.read("b"), EVENT) && !contains(&directory.read("b"), ID));
    assert!(contains(&directory.read("c"), EVENT) && !contains(&directory.read("c"), b"other"));

    // The output is not touched when a key is wrong or absent.
    fs::write(directory.0.join("d"), "before").unwrap();
    let new: (&[u8; 16], &[u8]) = (&OTHER, b"other");
    assert_eq!(change(&path("a"), &path("d"), Some(&OTHER), None), ERROR_WRONG_KEY);
    assert_eq!(change(&path("a"), &path("d"), Some(&OTHER), Some(new)), ERROR_WRONG_KEY);
    assert_eq!(change(&path("a"), &path("d"), None, Some(new)), ERROR_ENCODED);
    assert_eq!(
        change(&path("clear"), &path("d"), Some(&KEY), Some(new)),
        ERROR_WRONG_KEY
    );
    assert_eq!(change(&path("clear"), &path("d"), Some(&KEY), None), ERROR_WRONG_KEY);
    assert_eq!(change(&path("a"), &path("d"), None, None), ERROR_ARGUMENT);
    assert_eq!(
        change(&path("clear"), &path("d"), None, Some((&KEY, b""))),
        ERROR_ARGUMENT
    );
    assert_eq!(
        change(&path("clear"), &path("d"), None, Some((&KEY, &[1; 65]))),
        ERROR_ARGUMENT
    );
    assert_eq!(directory.read("d"), b"before");
    // A file cannot replace itself.
    let before = directory.read("a");
    assert_ne!(change(&path("a"), &path("a"), Some(&KEY), None), 0);
    assert_eq!(directory.read("a"), before);
}

/// Without the key, an encrypted file is cut and split like the clear one that it comes from.
#[cfg(feature = "encryption")]
#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn encrypted_recordings_are_cut_split_and_joined_without_the_key() {
    const SECOND: u64 = 1_000_000_000;
    let directory = TempDir::new("edit");
    let path = |name: &str| directory.path(name);
    let recorder = Recorder::new(1);
    unsafe { XmfRecorder_SetKeyFrameInterval(recorder.0, 1000) };
    record(&recorder, &path("source.webm"));
    for (name, id) in [("a.webm", ID), ("b.webm", ID), ("other.webm", b"other")] {
        assert_eq!(change(&path("source.webm"), &path(name), None, Some((&KEY, id))), 0);
    }
    // Encryption makes some packets of sound longer.
    assert_eq!(change(&path("a.webm"), &path("clear.webm"), Some(&KEY), None), 0);
    let decrypted = |name: &str| {
        assert_eq!(read(&path(name), None, ID), Err(ERROR_ENCODED), "{name}");
        read(&path(name), Some(&KEY), ID).unwrap()
    };
    let clear = |name: &str| read(&path(name), None, ID).unwrap();

    let cut = |input: &str, output: &str| {
        let (input, output) = (path(input), path(output));
        let mut start = 0;
        let result = unsafe { XmfWebM_CutFile(input.as_ptr(), output.as_ptr(), 2 * SECOND, 4 * SECOND, &mut start) };
        assert_eq!(result, 0);
        start
    };
    assert_eq!(cut("a.webm", "a-cut.webm"), cut("clear.webm", "clear-cut.webm"));
    let expected = clear("clear-cut.webm");
    assert!(expected.len() > 10 && expected.len() < clear("clear.webm").len());
    assert!(decrypted("a-cut.webm") == expected);

    let split = |name: &str| {
        let path = path(name);
        unsafe { XmfWebM_SplitFile(path.as_ptr(), path.as_ptr(), 2 * SECOND, 0) }
    };
    let count = split("clear.webm");
    assert!(count > 1);
    assert_eq!(split("a.webm"), count);
    for index in 1..=count {
        assert!(decrypted(&format!("a-{index}.webm")) == clear(&format!("clear-{index}.webm")));
    }

    let join = |names: [&str; 2]| {
        let (paths, output) = (names.map(path), path("joined.webm"));
        let paths = [paths[0].as_ptr(), paths[1].as_ptr()];
        let mut failed = u32::MAX;
        let result = unsafe { XmfWebM_JoinFiles(paths.as_ptr(), 2, output.as_ptr(), ptr::null_mut(), &mut failed) };
        (result, failed)
    };
    fs::write(directory.0.join("joined.webm"), "before").unwrap();
    for names in [
        ["a.webm", "other.webm"],
        ["a.webm", "clear.webm"],
        ["clear.webm", "a.webm"],
    ] {
        assert_eq!(join(names), (ERROR_DIFFERENT_KEY, 1), "{names:?}");
    }
    assert_eq!(directory.read("joined.webm"), b"before");
    assert_eq!(join(["a.webm", "b.webm"]).0, 0);
    let of = |track: u32, packets: Packets| -> Vec<Vec<u8>> {
        let packets = packets.into_iter().filter(|(number, ..)| *number == track);
        packets.map(|(_, _, data)| data).collect()
    };
    for track in 1..=3 {
        let one = of(track, clear("clear.webm"));
        assert!(!one.is_empty());
        assert!(
            of(track, decrypted("joined.webm")) == [&one[..], &one[..]].concat(),
            "{track}"
        );
    }
}

#[cfg(feature = "encryption")]
struct Preview(*mut XmfPreview);

#[cfg(feature = "encryption")]
impl Preview {
    fn open(path: &CString, key: Option<&[u8; 16]>) -> Result<Self, i32> {
        let mut error = 1;
        let preview = match key {
            Some(key) => unsafe { XmfPreview_OpenWithKey(path.as_ptr(), key.as_ptr(), &mut error) },
            None => unsafe { XmfPreview_Open(path.as_ptr(), &mut error) },
        };
        assert_eq!(preview.is_null(), error != 0);
        if preview.is_null() {
            Err(error)
        } else {
            Ok(Self(preview))
        }
    }

    /// Returns the time and the pixels of the exact picture of a time in milliseconds.
    fn picture(&self, time_ms: u64) -> Result<(u64, Vec<u8>), i32> {
        let mut picture: XmfPreviewPicture = unsafe { mem::zeroed() };
        picture.struct_size = size_of::<XmfPreviewPicture>() as u32;
        match unsafe { XmfPreview_GetPicture(self.0, time_ms * 1_000_000, 1, 0, 0, &mut picture) } {
            0 => {
                let len = (picture.height * picture.step) as usize;
                Ok((
                    picture.time,
                    unsafe { slice::from_raw_parts(picture.data, len) }.to_vec(),
                ))
            }
            error => Err(error),
        }
    }

    /// Saves a clip of 5 pictures.
    fn clip(&self, path: &CString) -> i32 {
        unsafe { XmfPreview_SaveClip(self.0, path.as_ptr(), 5, 200_000_000, 0, 0) }
    }
}

#[cfg(feature = "encryption")]
impl Drop for Preview {
    fn drop(&mut self) {
        unsafe { XmfPreview_Close(self.0) }
    }
}

#[cfg(feature = "encryption")]
#[test]
#[cfg_attr(not(all(feature = "av1", feature = "opus")), ignore = "needs AV1 and Opus")]
fn previews_of_encrypted_recordings_need_the_key() {
    for codec in CODECS {
        let directory = TempDir::new(&format!("preview-{codec}"));
        let (clear, encrypted) = (directory.path("clear.webm"), directory.path("encrypted.webm"));
        record(&Recorder::new(codec), &clear);
        assert_eq!(change(&clear, &encrypted, None, Some((&KEY, ID))), 0);

        assert_eq!(Preview::open(&encrypted, None).err(), Some(ERROR_ENCODED));
        let (expected, preview) = (
            Preview::open(&clear, None).unwrap(),
            Preview::open(&encrypted, Some(&KEY)).unwrap(),
        );
        for time_ms in [2500, 0, 1234, 5900] {
            assert!(
                preview.picture(time_ms).unwrap() == expected.picture(time_ms).unwrap(),
                "{codec}"
            );
        }

        let wrong = Preview::open(&encrypted, Some(b"another good key")).unwrap();
        assert_eq!(wrong.picture(0).err(), Some(ERROR_WRONG_KEY));
        assert_eq!(wrong.picture(2500).err(), Some(ERROR_WRONG_KEY));
        fs::write(directory.0.join("clip.webm"), "before").unwrap();
        assert_eq!(wrong.clip(&directory.path("clip.webm")), ERROR_WRONG_KEY);
        assert_eq!(directory.read("clip.webm"), b"before");
    }
}

#[cfg(feature = "encryption")]
#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn clips_have_the_encryption_of_their_recording() {
    let directory = TempDir::new("clips");
    let path = |name: &str| directory.path(name);
    record(&Recorder::new(1), &path("clear.webm"));
    assert_eq!(
        change(&path("clear.webm"), &path("encrypted.webm"), None, Some((&KEY, ID))),
        0
    );
    let preview = Preview::open(&path("encrypted.webm"), Some(&KEY)).unwrap();
    for name in ["a.webm", "b.webm"] {
        assert_eq!(preview.clip(&path(name)), 0);
        let reader = Reader::open(&path(name));
        assert_eq!(reader.key_id(1), ID);
        assert_eq!(reader.packets(), Err(ERROR_ENCODED));
        let packets = read(&path(name), Some(&KEY), ID).unwrap();
        let times: Vec<_> = packets.iter().map(|(_, time, _)| time / 1_000_000).collect();
        assert_eq!(times[0], 0);
        assert_eq!(times.last(), Some(&1000));
        let file = directory.read(name);
        assert!(packets
            .iter()
            .all(|(.., data)| data.len() < 16 || !contains(&file, data)));
        assert!(Preview::open(&path(name), Some(&KEY)).unwrap().picture(500).is_ok());
    }
    // No two frames can have the same IV with the same key.
    let mut all: Vec<_> = ["encrypted.webm", "a.webm", "b.webm"]
        .iter()
        .flat_map(|name| ivs(&directory.read(name), 5))
        .collect();
    assert_eq!(all.len(), 15);
    all.sort_unstable();
    all.dedup();
    assert_eq!(all.len(), 15);

    // The recording is not encrypted, so the clip is not either.
    let preview = Preview::open(&path("clear.webm"), Some(&KEY)).unwrap();
    assert_eq!(preview.clip(&path("clear-clip.webm")), 0);
    assert!(read(&path("clear-clip.webm"), None, ID).is_ok());
}

#[cfg(feature = "encryption")]
#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn arguments_of_the_preview_are_checked() {
    let directory = TempDir::new("preview-arguments");
    let path = directory.path("a.webm");
    record(&Recorder::new(1), &path);
    unsafe {
        for (path, key) in [(path.as_ptr(), ptr::null()), (ptr::null(), KEY.as_ptr())] {
            let mut error = 0;
            assert!(XmfPreview_OpenWithKey(path, key, &mut error).is_null());
            assert_eq!(error, ERROR_ARGUMENT);
        }
        assert!(XmfPreview_OpenWithKey(ptr::null(), ptr::null(), ptr::null_mut()).is_null());
    }
}

#[cfg(feature = "encryption")]
#[test]
fn arguments_of_the_reader_are_checked() {
    let directory = TempDir::new("arguments");
    let recorder = Recorder::new(0);
    assert!(recorder.set_key(Some(&KEY), ID));
    assert!(recorder.start(&directory.path("a.webm")));
    recorder.frame(0);
    recorder.stop();
    let reader = Reader::open(&directory.path("a.webm"));
    let (key, id) = (KEY.as_ptr(), ID.as_ptr());
    unsafe {
        assert_eq!(XmfWebMReader_AddKey(ptr::null_mut(), key, id, 4), ERROR_ARGUMENT);
        assert_eq!(XmfWebMReader_AddKey(reader.0, ptr::null(), id, 4), ERROR_ARGUMENT);
        assert_eq!(XmfWebMReader_AddKey(reader.0, key, ptr::null(), 4), ERROR_ARGUMENT);
        assert_eq!(XmfWebMReader_AddKey(reader.0, key, id, 0), ERROR_ARGUMENT);
        assert_eq!(XmfWebMReader_AddKey(reader.0, key, id, 65), ERROR_ARGUMENT);

        let (mut small, mut size) = ([9; 4], 4);
        assert_eq!(
            XmfWebMReader_GetKeyId(ptr::null(), 1, ptr::null_mut(), &mut size),
            ERROR_ARGUMENT
        );
        assert_eq!(
            XmfWebMReader_GetKeyId(reader.0, 1, ptr::null_mut(), ptr::null_mut()),
            ERROR_ARGUMENT
        );
        assert_eq!(
            XmfWebMReader_GetKeyId(reader.0, 0, ptr::null_mut(), &mut size),
            ERROR_ARGUMENT
        );
        assert_eq!(
            XmfWebMReader_GetKeyId(reader.0, 2, ptr::null_mut(), &mut size),
            ERROR_ARGUMENT
        );
        assert_eq!(size, 4);
        assert_eq!(
            XmfWebMReader_GetKeyId(reader.0, 1, small.as_mut_ptr(), &mut size),
            ERROR_ARGUMENT
        );
        assert_eq!((size as usize, small), (ID.len(), [9; 4]));
        size = 0;
        assert_eq!(XmfWebMReader_GetKeyId(reader.0, 1, ptr::null_mut(), &mut size), 0);
        assert_eq!(size as usize, ID.len());
    }
}

#[cfg(not(feature = "encryption"))]
#[test]
fn keys_are_refused_without_the_feature() {
    let directory = TempDir::new("feature");
    let recorder = Recorder::new(0);
    assert!(recorder.start(&directory.path("a.webm")));
    recorder.frame(0);
    recorder.stop();
    let (input, output) = (directory.path("a.webm"), directory.path("b.webm"));
    assert_eq!(change(&input, &output, None, Some((&KEY, ID))), ERROR_UNSUPPORTED);
    assert_eq!(change(&input, &output, Some(&KEY), None), ERROR_UNSUPPORTED);
    assert_eq!(change(&input, &output, None, None), ERROR_ARGUMENT);
    assert!(!directory.exists("b.webm"));
    let mut error = 1;
    unsafe {
        let reader = XmfWebMReader_Open(input.as_ptr(), &mut error);
        assert_eq!(
            XmfWebMReader_AddKey(reader, KEY.as_ptr(), ID.as_ptr(), 4),
            ERROR_UNSUPPORTED
        );
        XmfWebMReader_Close(reader);
        assert!(XmfPreview_OpenWithKey(input.as_ptr(), KEY.as_ptr(), &mut error).is_null());
        assert_eq!(error, ERROR_UNSUPPORTED);
    }
}
