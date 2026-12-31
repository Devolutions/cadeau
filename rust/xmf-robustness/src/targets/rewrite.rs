//! Copies with some groups of pictures encoded again.

use std::cell::{Cell, OnceCell};
use std::collections::HashSet;
use std::fs;
use std::ops::{ControlFlow, Range};
use std::path::Path;
use std::rc::Rc;
use std::sync::OnceLock;

use xmf_h264::{Encoder, EncoderConfig, FrameFlags, Image, ImagePlane};
use xmf_media::{
    rewrite_file, EncodeError, EncodedPicture, Error, Group, Loss, PictureBuffer, PictureEncoder, PictureFormat,
    Progress, Rewrite, RewriteError, VideoCodec, VideoDecoder, VideoFile,
};
use xmf_webm::{Packet, ParseError, Track};

use super::media::TemporaryFile;
use crate::input::Input;

/// Is in all the packets of [`Marker`].
const MARK: &[u8] = b"encoded again";

fn is_marked(data: &[u8]) -> bool {
    data.windows(MARK.len()).any(|bytes| bytes == MARK)
}

/// Encoder whose packets are only recognizable: nothing decodes them.
struct Marker {
    codec: VideoCodec,
    /// Number of packets that all the encoders made.
    packets: Rc<Cell<u64>>,
    count: u8,
    data: Vec<u8>,
}

/// Returns the parameter sets of a small picture, and the start of a key frame.
fn h264_start() -> &'static [u8] {
    static START: OnceLock<Vec<u8>> = OnceLock::new();
    START.get_or_init(|| {
        const KEY_FRAME: [u8; 4] = [0, 0, 1, 0x65];

        let config = EncoderConfig::new(16, 16);
        let mut encoder = Encoder::new(config).expect("the size is valid");
        let plane = |len, stride| ImagePlane {
            data: &[0; 256][..len],
            stride,
        };
        let image = Image::new(16, 16, [plane(256, 16), plane(64, 8), plane(64, 8)]).expect("the planes are complete");
        let packet = encoder.encode(&image, 0, FrameFlags::default());
        let packet = packet
            .expect("the image is valid")
            .expect("the first picture is never left out");
        let start = packet.data.windows(4).position(|bytes| bytes == KEY_FRAME);
        packet.data[..start.expect("it is a key frame") + KEY_FRAME.len()].to_vec()
    })
}

impl PictureEncoder for Marker {
    fn encode(&mut self, picture: &PictureBuffer, shown: Range<u64>) -> Result<EncodedPicture<'_>, EncodeError> {
        assert!(shown.start < shown.end);
        for plane in picture.planes() {
            assert!(plane.data.iter().all(|byte| *byte == 0), "the original picture");
        }
        // What the containers need to know about a packet.
        let start: &[u8] = match self.codec {
            VideoCodec::H264 => h264_start(),
            // A frame, with its length. The writers remove padding.
            VideoCodec::Av1 => &[0x32, 14],
            _ => &[],
        };
        self.data = [start, MARK, &[self.count | 1]].concat();
        let is_key_frame = self.count % 4 == 0;
        self.count = self.count.wrapping_add(1);
        self.packets.set(self.packets.get() + 1);
        Ok(EncodedPicture {
            data: &self.data,
            is_key_frame,
        })
    }
}

/// What to do, from the input.
struct Choices {
    codec: VideoCodec,
    options: u8,
    /// One bit for each group.
    encoded: u16,
    /// Part of the work after which the copy stops, from 0 to 255, or `None`.
    last_progress: Option<u8>,
    groups: Vec<(Group, bool)>,
    changed: u64,
    packets: Rc<Cell<u64>>,
    last_done: u64,
    is_cancelled: bool,
}

impl Rewrite for Choices {
    fn needs_encoding(&mut self, group: &Group) -> bool {
        assert!(group.start_ns <= group.end_ns && group.packets > 0);
        let is_encoded = self.encoded >> (self.groups.len() % 16) & 1 != 0;
        self.groups.push((*group, is_encoded));
        is_encoded
    }

    fn accepts(&mut self, _: Loss) -> bool {
        self.options & 1 != 0
    }

    fn keeps_encoder(&self) -> bool {
        self.options & 2 != 0
    }

    fn create_encoder(&mut self, _: &Group, format: &PictureFormat) -> Result<Box<dyn PictureEncoder>, EncodeError> {
        assert!(format.width > 0 && format.height > 0);
        Ok(Box::new(Marker {
            codec: self.codec,
            packets: Rc::clone(&self.packets),
            count: 0,
            data: Vec::new(),
        }))
    }

    fn change(&mut self, picture: &mut PictureBuffer, shown: Range<u64>) {
        assert!(shown.start < shown.end);
        for plane in picture.planes_mut() {
            plane.data.fill(0);
        }
        self.changed += 1;
    }

    fn other_packet<'a>(&mut self, _: &Track, packet: Packet<'a>) -> Option<Packet<'a>> {
        (self.options & 4 == 0).then_some(packet)
    }

    fn progress(&mut self, progress: Progress) -> ControlFlow<()> {
        assert!(self.last_done <= progress.done && progress.done <= progress.total);
        assert!(!self.is_cancelled);
        self.last_done = progress.done;
        self.is_cancelled = self
            .last_progress
            .is_some_and(|last| progress.done / (progress.total / 256) > u64::from(last));
        if self.is_cancelled {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    }
}

/// Returns what a copy keeps of a packet.
fn comparable(codec: VideoCodec, data: &[u8]) -> Vec<u8> {
    match codec {
        VideoCodec::H264 => without_other_units(data),
        VideoCodec::Av1 => without_useless_units(data).unwrap_or_else(|| data.to_vec()),
        _ => data.to_vec(),
    }
}

/// Removes the units of H.264 that MP4 does not have, or only in the header of the file.
fn without_other_units(data: &[u8]) -> Vec<u8> {
    const START: [u8; 3] = [0, 0, 1];
    /// Two kinds of parameter sets, delimiter, filler.
    const REMOVED: [u8; 4] = [7, 8, 9, 12];

    let find_start = |data: &[u8]| data.windows(START.len()).position(|bytes| bytes == START);
    let mut units = Vec::new();
    let mut rest = data;
    while let Some(start) = find_start(rest) {
        rest = &rest[start + START.len()..];
        let unit = &rest[..find_start(rest).unwrap_or(rest.len())];
        // The zeros at the end can belong to the next start.
        let len = unit.iter().rposition(|byte| *byte != 0).map_or(0, |last| last + 1);
        if len > 0 && !REMOVED.contains(&(unit[0] & 31)) {
            units.extend(START);
            units.extend(&unit[..len]);
        }
    }
    units
}

/// Returns the length of a number of AV1, and its value.
fn read_leb128(data: &[u8]) -> Option<(usize, usize)> {
    let len = data.iter().take(8).position(|byte| byte & 0x80 == 0)? + 1;
    let value = data[..len]
        .iter()
        .rev()
        .fold(0u64, |value, byte| value << 7 | u64::from(byte & 0x7F));
    Some((len, usize::try_from(value).ok().filter(|value| *value < 1 << 30)?))
}

/// Removes the units of AV1 that a file should not have. Returns `None` if the packet is damaged, and stored as it is.
pub(super) fn without_useless_units(data: &[u8]) -> Option<Vec<u8>> {
    /// Delimiter, repeated frame header, padding.
    const REMOVED: [u8; 3] = [2, 7, 15];

    let mut units = Vec::new();
    let mut rest = data;
    while let Some(&header) = rest.first() {
        let header_len = if header & 4 == 0 { 1 } else { 2 };
        let len = if header & 2 == 0 {
            rest.len()
        } else {
            let (size_len, payload_len) = read_leb128(rest.get(header_len..)?)?;
            header_len + size_len + payload_len
        };
        let unit = rest.get(..len)?;
        if !REMOVED.contains(&(header >> 3 & 15)) {
            units.extend(unit);
        }
        rest = &rest[len..];
    }
    Some(units)
}

/// The packets of the first video of a file.
#[derive(Debug, Default)]
struct Packets {
    /// The time and the content of each one.
    list: Vec<(u64, Vec<u8>)>,
    /// How many there are before the first key frame.
    before_key_frame: Option<usize>,
    is_damaged: bool,
}

/// Returns how many pictures the encoded groups have.
fn count_pictures(path: &Path, groups: &[(Group, bool)]) -> u64 {
    let mut file = VideoFile::open(path).expect("the file was read before");
    let codec = file.track().codec;
    let mut times = Vec::new();
    let mut take_times = |decoder: &mut VideoDecoder| {
        while let Some(picture) = decoder.next_picture() {
            times.push(picture.time_ns);
        }
    };
    for (group, is_encoded) in groups {
        let mut decoder = VideoDecoder::new(codec, 1);
        for _ in 0..group.packets {
            let packet = file.next_packet().expect("nothing is damaged");
            let packet = packet.expect("the groups are the same");
            if *is_encoded {
                decoder
                    .decode(packet.data, packet.time_ns)
                    .expect("no picture was lost");
                take_times(&mut decoder);
            }
        }
        decoder.flush();
        take_times(&mut decoder);
    }
    // Only the last picture of a time is shown.
    times.dedup();
    times.len() as u64
}

impl Packets {
    fn read(path: &Path) -> Self {
        let mut packets = Self::default();
        let mut file = VideoFile::open(path).expect("the file was read before");
        let codec = file.track().codec;
        loop {
            match file.next_packet() {
                Ok(Some(packet)) => {
                    if packet.is_key_frame && codec.is_key_frame(packet.data) {
                        packets.before_key_frame.get_or_insert(packets.list.len());
                    }
                    packets.list.push((packet.time_ns, comparable(codec, packet.data)));
                }
                Ok(None) => return packets,
                Err(Error::Webm(ParseError::Invalid { .. }) | Error::Mp4(xmf_mp4::ParseError::Invalid { .. })) => {
                    packets.is_damaged = true;
                }
                Err(error) => panic!("the file was read before: {error}"),
            }
        }
    }

    /// Tells whether each packet has a later time than the one before.
    fn has_different_times(&self) -> bool {
        self.list.windows(2).all(|pair| pair[0].0 < pair[1].0)
    }

    fn is_sorted(&self) -> bool {
        self.list.windows(2).all(|pair| pair[0].0 <= pair[1].0)
    }
}

thread_local! {
    /// Number of copies that were made, so that the tests can tell that there are some.
    static COPIED: Cell<u64> = const { Cell::new(0) };
    static FILES: OnceCell<[TemporaryFile; 2]> = const { OnceCell::new() };
}

pub(crate) fn rewrite(data: &[u8]) {
    let mut input = Input(data);
    let (options, encoded, last_progress) = (input.byte(), input.u16(), input.byte());
    if is_marked(input.0) {
        // libFuzzer finds the mark in this program.
        return;
    }
    FILES.with(|files| {
        let [original, copy] = files.get_or_init(|| [TemporaryFile::new(), TemporaryFile::new()]);
        fs::write(&original.0, input.0).expect("the folder for temporary files is writable");
        check(&original.0, &copy.0, options, encoded, last_progress);
    });
}

fn check(original: &Path, copy: &Path, options: u8, encoded: u16, last_progress: u8) {
    const OLD: &[u8] = b"a file that was there before";

    let Ok(file) = VideoFile::open(original) else { return };
    let mut choices = Choices {
        codec: file.track().codec,
        options,
        encoded,
        last_progress: (last_progress >= 200).then(|| (last_progress - 200) * 4),
        groups: Vec::new(),
        changed: 0,
        packets: Rc::default(),
        last_done: 0,
        is_cancelled: false,
    };
    drop(file);
    fs::write(copy, OLD).expect("the folder for temporary files is writable");
    let result = rewrite_file(original, copy, &mut choices);

    let mut part = copy.as_os_str().to_owned();
    part.push(".part");
    assert!(!Path::new(&part).exists(), "a part of the copy stays");
    let summary = match result {
        Ok(summary) => summary,
        Err(error) => {
            assert_eq!(matches!(error, RewriteError::Cancelled), choices.is_cancelled);
            let file = fs::read(copy).expect("the file was there");
            assert!(file == OLD, "the file was changed, with {error:?}");
            return;
        }
    };
    COPIED.set(COPIED.get() + 1);
    assert!(!choices.is_cancelled);
    assert_eq!(summary.encoded_pictures, choices.changed);

    // The copy has the packets of the groups that are copied, and only those of the encoder for the others.
    let path = original;
    let original = Packets::read(path);
    let mut originals = original
        .list
        .iter()
        .skip(original.before_key_frame.expect("there is a group"));
    let mut packets = Vec::new();
    for (group, _) in &choices.groups {
        let group = (0..group.packets).map(|_| originals.next().expect("the groups are the same"));
        // The writers leave out packets with nothing useful, unless they are damaged.
        let group = group.map(|(_, data)| data).filter(|data| !data.is_empty());
        packets.push(group.collect::<Vec<_>>());
    }
    assert!(originals.next().is_none(), "the groups are the same");

    let copy = Packets::read(copy);
    assert!(!copy.is_damaged && copy.is_sorted());
    let list = copy.list.iter().map(|(_, data)| data).filter(|data| !data.is_empty());
    let (marked, others): (Vec<_>, Vec<_>) = list.partition(|data| is_marked(data));
    assert_eq!(marked.len() as u64, choices.packets.get());
    // A picture that stays for hours has several packets.
    assert!(choices.packets.get() >= summary.encoded_pictures);
    if !original.is_sorted() {
        // The copy is sorted by time.
        let groups = choices.groups.iter().zip(&packets);
        let allowed: HashSet<_> = groups
            .filter(|((_, is_encoded), _)| !is_encoded)
            .flat_map(|(_, packets)| packets)
            .collect();
        assert!(
            others.iter().all(|packet| allowed.contains(packet)),
            "a packet of a changed group"
        );
        return;
    }

    let mut rest = &others[..];
    let last_encoded = choices.groups.iter().rposition(|(_, is_encoded)| *is_encoded);
    // From the end, since only a group before an encoded one can be encoded too.
    let groups = choices.groups.iter_mut().zip(&packets).enumerate();
    for (index, ((_, is_encoded), packets)) in groups.rev() {
        if *is_encoded {
            continue;
        }
        if let Some(others) = rest.strip_suffix(&packets[..]) {
            rest = others;
        } else {
            // Its frames that are not shown could have something of the next groups.
            assert!(
                Some(index) < last_encoded && choices.codec != VideoCodec::H264,
                "a group is missing"
            );
            *is_encoded = true;
        }
    }
    assert!(rest.is_empty(), "other packets than those of the copied groups");
    if summary.lost_pictures == 0 && !original.is_damaged && original.has_different_times() {
        assert_eq!(count_pictures(path, &choices.groups), summary.encoded_pictures);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seeds;

    #[test]
    fn valid_files_are_copied() {
        for seed in seeds::media_rewrite() {
            // Without cancelling.
            let input = [&seed.data[..3], &[0], &seed.data[4..]].concat();
            let copied = COPIED.get();
            rewrite(&input);
            assert_eq!(COPIED.get(), copied + 1);
        }
    }
}
