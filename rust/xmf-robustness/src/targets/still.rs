//! Finding the parts of a recording where nothing happens.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Cursor;

use xmf_color::ChromaFormat;
use xmf_media::{Container, Picture, Silence, StillFinder, StillPart, VideoCodec, VideoDecoder};
use xmf_opus::{Channels, Decoder, SampleRate, StreamHeader};
use xmf_webm::{CodecId, Reader, TrackNumber};

use super::media::TemporaryFile;
use crate::input::Input;

const MS: u64 = 1_000_000;

/// Largest difference of a block of 8x8 samples of 8 bits. Both pictures can be this far from the last one that changed: the library
/// allows 320 for each of them.
const MAX_DIFFERENCE: u32 = 2 * 320;

/// Pictures up to this number of pixels are compared.
const MAX_PIXELS: u32 = 1 << 20;

thread_local! {
    static FILE: OnceCell<TemporaryFile> = const { OnceCell::new() };
}

/// Something in a file, in its order.
enum Item {
    Video {
        time_ns: u64,
        is_key_frame: bool,
        data: Vec<u8>,
    },
    /// When something else happens.
    Active(u64),
    /// Pictures that cannot be read.
    Damage,
}

/// Finds the still parts of a file, and checks that nothing happens there for a player that decodes everything.
pub(crate) fn still(data: &[u8]) {
    let mut input = Input(data);
    let options = input.byte();
    let silence = if options & 1 == 0 {
        Silence::Digital
    } else {
        Silence::Quiet
    };
    let min_ns = u64::from(input.byte()) * 20 * MS;
    let file = input.0;
    let result = FILE.with(|path| {
        let path = &path.get_or_init(TemporaryFile::new).0;
        fs::write(path, file).expect("the folder for temporary files is writable");
        let finder = StillFinder::new().with_silence(silence).with_min_ns(min_ns);
        finder.find(path)
    });
    let Ok(parts) = result else { return };

    let mut last_ns = 0;
    for part in &parts.still {
        assert!(part.start_ns >= last_ns, "the parts are not in order");
        assert!(part.end_ns - part.start_ns >= min_ns.max(1), "a part is too short");
        last_ns = part.end_ns;
        let is_apart = |other: &StillPart| other.end_ns <= part.start_ns || other.start_ns >= part.end_ns;
        assert!(parts.unknown.iter().all(is_apart), "an unknown part is still");
    }

    let (codec, items) = if Container::detect(&mut Cursor::new(file)).ok() == Some(Container::Mp4) {
        mp4_items(file)
    } else {
        webm_items(file, silence)
    };
    Player::new(codec, &parts.still).play(&items);
}

/// Hears the packets of a track.
struct Listener {
    decoder: Decoder,
    channels: usize,
}

impl Listener {
    fn new(header: Option<&[u8]>) -> Self {
        let header = header.and_then(StreamHeader::parse);
        let channels = header.map_or(Channels::Stereo, |header| header.channels);
        let mut decoder = Decoder::new(SampleRate::Hz48000, channels);
        decoder.set_gain(header.map_or(0, |header| header.gain));
        Self {
            decoder,
            channels: channels.count(),
        }
    }

    fn hears(&mut self, packet: &[u8], silence: Silence) -> bool {
        const MAX_LEN: usize = 5760;

        let limit = if silence == Silence::Digital { 1 } else { 32 };
        let mut samples = vec![0i16; MAX_LEN * self.channels];
        match self.decoder.decode(packet, &mut samples) {
            Ok(len) => samples[..len * self.channels]
                .iter()
                .any(|sample| sample.unsigned_abs() > limit),
            Err(_) => true,
        }
    }
}

fn webm_items(file: &[u8], silence: Silence) -> (VideoCodec, Vec<Item>) {
    let mut reader = Reader::new(Cursor::new(file)).expect("it was opened before");
    let tracks: BTreeMap<TrackNumber, _> = {
        let header = reader.header();
        let numbers = (0..header.tracks.len()).filter_map(|index| header.track_number(index));
        numbers.zip(header.tracks.iter().cloned()).collect()
    };
    let video = reader.header().tracks.iter().position(xmf_webm::Track::is_video);
    let index = video.expect("there is a video");
    let codec = VideoCodec::from_webm(&reader.header().tracks[index].codec_id).expect("the codec is supported");
    let video = reader.header().track_number(index).expect("the track has a number");
    let mut listeners: BTreeMap<TrackNumber, Listener> = BTreeMap::new();
    let mut items = Vec::new();
    loop {
        let packet = match reader.next_frame() {
            Ok(Some(packet)) => packet,
            Ok(None) => return (codec, items),
            Err(_) => {
                items.push(Item::Damage);
                continue;
            }
        };
        let frame = packet.frame;
        let time_ns = frame.timestamp_ns;
        if frame.track == video {
            items.push(Item::Video {
                time_ns,
                is_key_frame: frame.is_keyframe,
                data: frame.data.to_vec(),
            });
            if !packet.additions.is_empty() {
                items.push(Item::Active(time_ns));
            }
            continue;
        }
        let Some(track) = tracks.get(&frame.track).filter(|track| !track.is_signatures()) else {
            continue;
        };
        let is_active = track.codec_id != CodecId::Opus || {
            let listener = listeners.entry(frame.track);
            let listener = listener.or_insert_with(|| Listener::new(track.codec_private.as_deref()));
            listener.hears(frame.data, silence)
        };
        if is_active {
            items.push(Item::Active(time_ns.saturating_sub(track.codec_delay_ns)));
        }
    }
}

fn mp4_items(file: &[u8]) -> (VideoCodec, Vec<Item>) {
    let recording = xmf_mp4::Recording::parse(Cursor::new(file)).expect("it was opened before");
    let codec = match recording.codec() {
        xmf_mp4::Codec::H264 => VideoCodec::H264,
        xmf_mp4::Codec::Av1 => VideoCodec::Av1,
        xmf_mp4::Codec::Vp9 => VideoCodec::Vp9,
        _ => VideoCodec::Vp8,
    };
    let mut frames = recording.into_frames();
    let mut items = Vec::new();
    loop {
        match frames.next_frame() {
            Ok(Some(frame)) if frame.track == xmf_mp4::Track::Video => items.push(Item::Video {
                time_ns: frame.timestamp_ns,
                is_key_frame: frame.is_keyframe,
                data: frame.data.to_vec(),
            }),
            // The sound is the same code as in WebM.
            Ok(Some(frame)) if frame.track == xmf_mp4::Track::Audio => {}
            Ok(Some(frame)) => items.push(Item::Active(frame.timestamp_ns)),
            Ok(None) => return (codec, items),
            Err(_) => {
                if frames.last_track() == Some(xmf_mp4::Track::Video) {
                    items.push(Item::Damage);
                }
            }
        }
    }
}

/// Copy of a picture.
struct Kept {
    /// Size, bits and format of the colors.
    format: (u32, u32, u8, ChromaFormat),
    planes: Vec<KeptPlane>,
}

struct KeptPlane {
    width: usize,
    samples: Vec<u16>,
}

impl Kept {
    fn new(picture: &Picture<'_>) -> Self {
        let (width, height) = (picture.width as usize, picture.height as usize);
        let is_small = picture.width.checked_mul(picture.height);
        let is_small = is_small.is_some_and(|count| count <= MAX_PIXELS);
        let count = match picture.chroma {
            _ if !is_small => 0,
            ChromaFormat::Monochrome => 1,
            _ => 3,
        };
        let planes = picture.planes.iter().take(count).enumerate().map(|(index, plane)| {
            let (width, height) = match picture.chroma {
                _ if index == 0 => (width, height),
                ChromaFormat::I420 => (width.div_ceil(2), height.div_ceil(2)),
                ChromaFormat::I422 => (width.div_ceil(2), height),
                ChromaFormat::I440 => (width, height.div_ceil(2)),
                _ => (width, height),
            };
            let sample = |row: &[u8], column: usize| {
                if picture.bit_depth > 8 {
                    u16::from_ne_bytes([row[2 * column], row[2 * column + 1]])
                } else {
                    row[column].into()
                }
            };
            let rows = plane.data.chunks(plane.stride).take(height);
            let samples: Vec<u16> = rows
                .flat_map(|row| (0..width).map(move |column| sample(row, column)))
                .collect();
            assert_eq!(samples.len(), width * height);
            KeptPlane { width, samples }
        });
        Self {
            format: (picture.width, picture.height, picture.bit_depth, picture.chroma),
            planes: planes.collect(),
        }
    }

    fn is_like(&self, other: &Self) -> bool {
        let max = MAX_DIFFERENCE << self.format.2.saturating_sub(8);
        let is_like = |(plane, other): (&KeptPlane, &KeptPlane)| {
            let mut blocks = BTreeMap::new();
            for (index, (sample, other)) in plane.samples.iter().zip(&other.samples).enumerate() {
                let block = (index / plane.width / 8, index % plane.width / 8);
                *blocks.entry(block).or_insert(0) += u32::from(sample.abs_diff(*other));
            }
            blocks.values().all(|difference| *difference <= max)
        };
        self.format == other.format && self.planes.iter().zip(&other.planes).all(is_like)
    }
}

/// Plays a file, and knows where it should be still.
struct Player<'a> {
    codec: VideoCodec,
    still: &'a [StillPart],
    /// `None` until a key frame.
    decoder: Option<VideoDecoder>,
    /// Pictures that the decoder did not give yet.
    waiting: BTreeSet<u64>,
    last: Option<Kept>,
    /// Picture at the start of the current still part.
    first: Option<Kept>,
}

impl<'a> Player<'a> {
    fn new(codec: VideoCodec, still: &'a [StillPart]) -> Self {
        Self {
            codec,
            still,
            decoder: None,
            waiting: BTreeSet::new(),
            last: None,
            first: None,
        }
    }

    fn is_still(&self, time_ns: u64) -> bool {
        let is_inside = |part: &StillPart| part.start_ns < time_ns && time_ns < part.end_ns;
        self.still.iter().any(is_inside)
    }

    /// Checks that a part that cannot be decoded is not still.
    fn check_unknown(&self, start_ns: u64, end_ns: u64) {
        let is_apart = |part: &StillPart| part.end_ns <= start_ns || part.start_ns >= end_ns;
        assert!(
            start_ns >= end_ns || self.still.iter().all(is_apart),
            "still, but unknown from {start_ns} to {end_ns} ns: {:?}",
            self.still
        );
    }

    fn play(mut self, items: &[Item]) {
        let mut last_ns = 0;
        let mut unknown_since = Some(0);
        for item in items {
            match item {
                Item::Active(time_ns) => assert!(!self.is_still(*time_ns), "something happens at {time_ns} ns"),
                Item::Damage => {
                    self.lose_decoder();
                    unknown_since.get_or_insert(last_ns);
                }
                Item::Video {
                    time_ns,
                    is_key_frame,
                    data,
                } => {
                    // Times can go back in a damaged file. The library then uses the last one.
                    last_ns = last_ns.max(*time_ns);
                    if *is_key_frame && self.codec.is_key_frame(data) {
                        self.lose_decoder();
                        self.decoder = Some(VideoDecoder::new(self.codec, 1));
                        if let Some(start_ns) = unknown_since.take() {
                            self.check_unknown(start_ns, last_ns);
                        }
                    }
                    let Some(decoder) = &mut self.decoder else {
                        unknown_since.get_or_insert(last_ns);
                        continue;
                    };
                    self.waiting.insert(last_ns);
                    if decoder.decode(data, last_ns).is_ok() {
                        self.show();
                    } else {
                        unknown_since = Some(last_ns);
                        self.decoder = None;
                        self.check_waiting();
                    }
                }
            }
        }
        self.lose_decoder();
        if let Some(start_ns) = unknown_since {
            self.check_unknown(start_ns, u64::MAX);
        }
    }

    /// Shows the last pictures of the decoder, before one that does not need them.
    fn lose_decoder(&mut self) {
        if let Some(decoder) = &mut self.decoder {
            decoder.flush();
            self.show();
        }
        self.decoder = None;
        self.check_waiting();
    }

    /// Checks the time of the pictures that the decoder never gave.
    fn check_waiting(&mut self) {
        for time_ns in std::mem::take(&mut self.waiting) {
            assert!(!self.is_still(time_ns), "there is no picture for {time_ns} ns");
        }
    }

    fn show(&mut self) {
        let Some(mut decoder) = self.decoder.take() else { return };
        while let Some(picture) = decoder.next_picture() {
            let time_ns = picture.time_ns;
            self.waiting.remove(&time_ns);
            let picture = Kept::new(&picture);
            if self.is_still(time_ns) {
                if self.first.is_none() {
                    self.first = self.last.take();
                }
                let first = self.first.as_ref().expect("a still part starts with a picture");
                assert!(first.is_like(&picture), "the picture changes at {time_ns} ns");
            } else {
                self.first = None;
            }
            self.last = Some(picture);
        }
        self.decoder = Some(decoder);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seeds;

    #[test]
    fn valid_files_have_still_parts() {
        let file = TemporaryFile::new();
        for seed in seeds::media_still() {
            still(&seed.data);
            fs::write(&file.0, &seed.data[2..]).expect("the folder for temporary files is writable");
            let parts = StillFinder::new().with_min_ns(400 * MS).find(&file.0);
            let parts = parts.expect("the file is valid");
            let parts: Vec<_> = parts
                .still
                .iter()
                .map(|part| (part.start_ns / MS, part.end_ns / MS))
                .collect();
            // The first change, the event, which an MP4 file shows for a second, the second change, and the sound.
            let webm = [(0, 600), (600, 1900), (1901, 3200), (3200, 4000)];
            let mp4 = [(0, 600), (600, 1900), (1900, 2900), (3200, 3993)];
            assert!(parts == webm || parts == mp4, "{parts:?}");
        }
    }
}
