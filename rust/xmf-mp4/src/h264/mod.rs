//! H.264: from the byte stream of an encoder to the samples of a file, and back.

mod sps;

use crate::boxes::{kind, put_box, put_u16, put_u32, to_u32, FourCc, BOX_HEADER_LEN};
use crate::codec::{entry_boxes, Description};
use sps::{parse_pps_id, parse_sps_id, Sps};

/// Longest parameter set that a file can store.
const MAX_SET_LEN: usize = 0xFFFF;
const MAX_SPS_COUNT: usize = 31;
const MAX_PPS_COUNT: usize = 255;

/// Sample entry type of a track whose parameter sets are all in its description.
const FORMAT: FourCc = *b"avc1";

/// Sample entry type of a track whose samples may have parameter sets too.
pub(crate) const FORMAT_WITH_SETS: FourCc = *b"avc3";

const START_CODE: [u8; 4] = [0, 0, 0, 1];

mod unit_type {
    pub(super) const FIRST_SLICE: u8 = 1;
    pub(super) const LAST_SLICE: u8 = 5;
    pub(super) const SPS: u8 = 7;
    pub(super) const PPS: u8 = 8;
    pub(super) const DELIMITER: u8 = 9;
    pub(super) const FILLER: u8 = 12;
}

/// Returns the type of a NAL unit.
fn unit_type(unit: &[u8]) -> u8 {
    unit.first().map_or(0, |byte| byte & 0x1F)
}

fn is_slice(unit: &[u8]) -> bool {
    (unit_type::FIRST_SLICE..=unit_type::LAST_SLICE).contains(&unit_type(unit))
}

/// Returns the position of the next start code, without its optional leading null byte.
fn find_start_code(data: &[u8]) -> Option<usize> {
    let mut position = 2;
    while let Some(byte) = data.get(position) {
        match byte {
            0 => position += 1,
            1 if data[position - 2..position] == [0, 0] => return Some(position - 2),
            _ => position += 3,
        }
    }
    None
}

/// Iterates over the NAL units of a byte stream. Returns `None` when it does not start with a start code.
fn annex_b_units(data: &[u8]) -> Option<impl Iterator<Item = &[u8]>> {
    let start = find_start_code(data).filter(|start| data[..*start].iter().all(|byte| *byte == 0))?;
    let mut rest = Some(&data[start + 3..]);
    let units = std::iter::from_fn(move || {
        let current = rest.take()?;
        let unit = match find_start_code(current) {
            Some(end) => {
                rest = Some(&current[end + 3..]);
                &current[..end]
            }
            None => current,
        };
        // A unit cannot end with a null byte: these belong to the next start code, or are padding.
        let len = unit.iter().rposition(|byte| *byte != 0).map_or(0, |last| last + 1);
        Some(&unit[..len])
    });
    Some(units.filter(|unit| !unit.is_empty()))
}

/// Returns the ID of a parameter set, or `None` when it is invalid.
type ParseIdFn = fn(&[u8]) -> Option<u32>;

/// Sequence and picture parameter sets, at most one for each ID.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ParameterSets {
    sps: Vec<Vec<u8>>,
    pps: Vec<Vec<u8>>,
}

impl ParameterSets {
    /// Adds a parameter set, in place of the one with the same ID.
    fn insert(&mut self, unit: &[u8]) -> Result<(), &'static str> {
        if unit.len() > MAX_SET_LEN {
            return Err("a parameter set is too large");
        }
        let (sets, parse_id): (_, ParseIdFn) = if unit_type(unit) == unit_type::SPS {
            (&mut self.sps, parse_sps_id)
        } else {
            (&mut self.pps, parse_pps_id)
        };
        let id = parse_id(unit).ok_or("a parameter set is invalid")?;
        match sets.iter_mut().find(|set| parse_id(set) == Some(id)) {
            Some(set) => *set = unit.to_vec(),
            None => sets.push(unit.to_vec()),
        }
        Ok(())
    }

    fn contains(&self, unit: &[u8]) -> bool {
        self.units().any(|set| set == unit)
    }

    fn is_complete(&self) -> bool {
        !self.sps.is_empty() && !self.pps.is_empty()
    }

    fn units(&self) -> impl Iterator<Item = &[u8]> {
        self.sps.iter().chain(&self.pps).map(Vec::as_slice)
    }

    /// Updates the sets with the ones of a key frame.
    ///
    /// A frame with new sets of both kinds replaces everything: an encoder that never uses the same ID twice would
    /// otherwise fill the description with sets that are not used anymore.
    fn update_at_keyframe(&mut self, frame: Self) -> Result<(), &'static str> {
        if frame.units().all(|unit| self.contains(unit)) {
            return Ok(());
        }
        if frame.is_complete() {
            *self = frame;
            return Ok(());
        }
        frame.units().try_for_each(|unit| self.insert(unit))
    }

    /// Returns `None` when there is no valid sequence parameter set, or when there are too many sets.
    fn description(&self) -> Option<Description> {
        let first = self.sps.first()?;
        let sps = Sps::parse(first)?;
        let sps_count = u8::try_from(self.sps.len()).ok()?;
        let pps_count = u8::try_from(self.pps.len()).ok()?;
        if self.sps.len() > MAX_SPS_COUNT || self.pps.len() > MAX_PPS_COUNT {
            return None;
        }

        let mut config = Vec::new();
        put_box(&mut config, kind::AVCC, |out| {
            out.push(1); // Version.
            out.extend_from_slice(&first[1..4]); // Profile, constraints and level.
            out.push(0xFC | 3); // Lengths of NAL units have 4 bytes, and this is one less.
            out.push(0xE0 | sps_count);
            put_sets(out, &self.sps);
            out.push(pps_count);
            put_sets(out, &self.pps);
            // Baseline, main and extended profiles have a single format.
            if !matches!(sps.profile, 66 | 77 | 88) {
                let low_bits = |value: u32| value.to_le_bytes()[0];
                out.push(0xFC | low_bits(sps.chroma_format));
                out.push(0xF8 | low_bits(sps.luma_depth - 8));
                out.push(0xF8 | low_bits(sps.chroma_depth - 8));
                out.push(0); // Number of extended sequence parameter sets.
            }
        });
        Some(Description {
            format: FORMAT,
            size: sps.size,
            config,
        })
    }
}

fn put_sets(out: &mut Vec<u8>, sets: &[Vec<u8>]) {
    for set in sets {
        put_u16(out, u16::try_from(set.len()).unwrap_or(u16::MAX));
        out.extend_from_slice(set);
    }
}

/// Converts frames into samples, and follows the parameter sets.
#[derive(Debug, Clone, Default)]
pub(crate) struct Packager {
    /// The sets in use.
    current: ParameterSets,
    /// Whether some sets are not in the description, which has the ones of the first frame.
    has_changed: bool,
}

impl Packager {
    /// See [`crate::codec::Packager::package`].
    ///
    /// Access unit delimiters and filler data are dropped, since a file gives the limits of each frame. Each key frame
    /// has all the parameter sets, once: when they change, a player that goes back to an earlier key frame needs the
    /// ones of this frame again.
    pub(crate) fn package(
        &mut self,
        data: &[u8],
        is_keyframe: bool,
        sample: &mut Vec<u8>,
    ) -> Result<Option<Description>, &'static str> {
        let mut next = self.clone();
        let mut frame_sets = ParameterSets::default();
        let mut has_slice = false;
        let mut slices = Vec::new();
        for unit in annex_b_units(data).ok_or("the frame does not begin with a start code")? {
            match unit_type(unit) {
                unit_type::SPS | unit_type::PPS if is_keyframe => frame_sets.insert(unit)?,
                unit_type::SPS | unit_type::PPS => {
                    if !next.current.contains(unit) {
                        next.current.insert(unit)?;
                        next.has_changed = true;
                        slices.push(unit);
                    }
                }
                unit_type::DELIMITER | unit_type::FILLER => {}
                _ => {
                    has_slice |= is_slice(unit);
                    slices.push(unit);
                }
            }
        }
        if !has_slice {
            return Err("the frame has no picture");
        }

        let mut description = None;
        if is_keyframe {
            next.current.update_at_keyframe(frame_sets)?;
            if !next.current.is_complete() {
                return Err("the first key frame has no parameter sets");
            }
            if next.current != self.current {
                description = Some(next.current.description().ok_or("there are too many parameter sets")?);
                next.has_changed |= self.current.is_complete();
            }
        }

        sample.clear();
        if is_keyframe {
            next.current.units().for_each(|unit| put_unit(sample, unit));
        }
        slices.iter().for_each(|unit| put_unit(sample, unit));
        *self = next;
        Ok(description)
    }

    /// See [`crate::codec::Packager::final_format`].
    pub(crate) fn final_format(&self) -> Option<FourCc> {
        self.has_changed.then_some(FORMAT_WITH_SETS)
    }
}

/// Converts frames from an encoder to what MP4 and Matroska files have: each NAL unit has its length in front of it.
///
/// [`Muxer`](crate::Muxer) does this by itself. This is for the other files.
#[derive(Debug, Clone, Default)]
pub struct FramePacker(Packager);

impl FramePacker {
    /// Creates a packer for a new stream.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Converts a frame that is a byte stream (Annex B). The first one must be a key frame. `sample` is replaced.
    ///
    /// Returns the configuration that [`DecoderConfig::parse`] reads, for the first frame and for each key frame that changes it.
    /// The first one is enough for a file: each key frame also has its parameter sets.
    ///
    /// # Errors
    ///
    /// Fails with the reason when the frame is not valid, or has 2 GiB or more. The next ones are converted as if it were not there.
    pub fn pack(
        &mut self,
        frame: &[u8],
        is_keyframe: bool,
        sample: &mut Vec<u8>,
    ) -> Result<Option<Vec<u8>>, &'static str> {
        /// The lengths take at most one byte more than a start code, and a unit has at least one byte.
        const MAX_LEN: usize = i32::MAX as usize;

        if frame.len() > MAX_LEN {
            return Err("the frame is too large");
        }
        if !is_keyframe && !self.0.current.is_complete() {
            return Err("the first frame is not a key frame");
        }
        let description = self.0.package(frame, is_keyframe, sample)?;
        Ok(description.and_then(|description| Some(description.config.get(BOX_HEADER_LEN..)?.to_vec())))
    }
}

/// The caller checks that a whole frame is below 4 GiB.
fn put_unit(sample: &mut Vec<u8>, unit: &[u8]) {
    put_u32(sample, to_u32(unit.len()));
    sample.extend_from_slice(unit);
}

/// What a file tells about its H.264 frames, apart from them: their parameter sets, and how they are stored.
///
/// This is the content of the `avcC` box of MP4 files, and the private data of the tracks of Matroska files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecoderConfig {
    /// Bytes of the length in front of each NAL unit: 1, 2 or 4.
    length_size: usize,
    sets: ParameterSets,
}

impl DecoderConfig {
    /// Reads the `avcC` box of a sample entry.
    pub(crate) fn from_entry(entry: &[u8]) -> Option<Self> {
        entry_boxes(entry)
            .find(|(kind, _)| *kind == kind::AVCC)
            .and_then(|(_, config)| Self::parse(config.get(BOX_HEADER_LEN..)?))
    }

    /// Parses the content of an `avcC` box. Returns `None` if it is not valid.
    #[must_use]
    pub fn parse(config: &[u8]) -> Option<Self> {
        let mut bytes = config;
        let &[1, _, _, _, length_byte, sps_count] = take(&mut bytes, 6)? else {
            return None;
        };
        let length_size = usize::from(length_byte & 3) + 1;
        if length_size == 3 {
            return None;
        }
        let sps = take_sets(&mut bytes, sps_count & 0x1F)?;
        let pps_count = *take(&mut bytes, 1)?.first()?;
        let pps = take_sets(&mut bytes, pps_count)?;
        Some(Self {
            length_size,
            sets: ParameterSets { sps, pps },
        })
    }

    pub(crate) fn length_size(&self) -> usize {
        self.length_size
    }

    /// Returns whether a parameter set is in the configuration.
    pub(crate) fn contains(&self, unit: &[u8]) -> bool {
        self.sets.contains(unit)
    }

    /// Converts a frame of the file to a byte stream (Annex B), with the parameter sets in front of key frames.
    ///
    /// `frame` is replaced. Returns `None` when a length does not match the sample.
    #[must_use = "the frame can be invalid"]
    pub fn unpack(&self, sample: &[u8], is_keyframe: bool, frame: &mut Vec<u8>) -> Option<()> {
        frame.clear();
        let mut has_sets = false;
        self.for_each_unit(sample, |unit| has_sets |= unit_type(unit) == unit_type::SPS)?;
        let mut put = |unit: &[u8]| {
            frame.extend_from_slice(&START_CODE);
            frame.extend_from_slice(unit);
        };
        if is_keyframe && !has_sets {
            self.sets.units().for_each(&mut put);
        }
        self.for_each_unit(sample, put)
    }

    fn for_each_unit<'data>(&self, mut sample: &'data [u8], mut body: impl FnMut(&'data [u8])) -> Option<()> {
        while !sample.is_empty() {
            let len = take(&mut sample, self.length_size)?
                .iter()
                .fold(0, |len, byte| len << 8 | usize::from(*byte));
            body(take(&mut sample, len)?);
        }
        Some(())
    }
}

/// Returns whether a NAL unit that begins with `first_byte` is a parameter set, or `None` if it is part of a picture.
pub(crate) fn is_parameter_set(first_byte: u8) -> Option<bool> {
    let unit = [first_byte];
    (!is_slice(&unit)).then(|| matches!(unit_type(&unit), unit_type::SPS | unit_type::PPS))
}

/// Removes `len` bytes from the start of `bytes`.
fn take<'data>(bytes: &mut &'data [u8], len: usize) -> Option<&'data [u8]> {
    let taken = bytes.get(..len)?;
    *bytes = &bytes[len..];
    Some(taken)
}

fn take_sets(bytes: &mut &[u8], count: u8) -> Option<Vec<Vec<u8>>> {
    (0..count)
        .map(|_| {
            let len = take(bytes, 2)?.try_into().map(u16::from_be_bytes).ok()?;
            Some(take(bytes, len.into())?.to_vec())
        })
        .collect()
}
