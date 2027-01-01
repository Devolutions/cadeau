//! Random streams, to test what the encoders at hand do not use: explicit weights in B slices, direct blocks of 4x4, all
//! the kinds of slice groups...
//!
//! The decoder makes the streams: instead of reading each element, it chooses it at random and writes it. The pictures that
//! it has then are those that the stream must give. The `ignored` test writes streams for other decoders.

mod bits;
mod cabac;
mod cavlc;
mod choices;

use bits::{Bits, Random};
use cabac::{CabacWriter, Engine};
use cavlc::CavlcWriter;
use choices::Choices;

use super::*;
use crate::decoder::cabac::all_initial_states;
use crate::decoder::sets::SliceGroupMap;
use crate::decoder::slice_groups::change_cycle_bits;
use crate::decoder::syntax::Syntax;
use crate::frame::Frame;

/// Writes the elements of macroblocks when the decoder asks for them.
trait Writer: Syntax + Clone {
    fn choices(&mut self) -> &mut Choices;

    /// Writes what is after a macroblock.
    fn end_macroblock(&mut self, is_last: bool);

    fn into_bits(self) -> Bits;
}

/// Writes the macroblocks of a slice. Returns their number.
fn write_macroblocks<S: Writer, P: Sample>(
    mut writer: S,
    slice: &Slice<'_>,
    picture: &mut Picture,
    infos: &mut [MacroblockInfo],
    has_slices: bool,
    out: &mut Bits,
) -> usize {
    let mean_len = 1 + writer.choices().random.below(infos.len() as u32);
    let mut decoder = SliceDecoder::<S, P, false>::new(writer, slice, picture, infos).expect("enough memory");
    let mut count = 0;
    let mut address = slice.header.first_macroblock as usize;
    loop {
        let mut attempts = 0;
        let start = (decoder.syntax.clone(), decoder.qp, decoder.has_qp_changed);
        while let Err(error) = decoder.decode_macroblock(address) {
            attempts += 1;
            assert!(attempts < 10_000, "no macroblock is valid: {error:?}");
            let random = decoder.syntax.choices().random.clone();
            (decoder.syntax, decoder.qp, decoder.has_qp_changed) = start.clone();
            decoder.syntax.choices().random = random;
            decoder.coefficients.fill(Default::default());
        }
        count += 1;
        address = slice.order.after(address);
        let is_last = match decoder.infos.get(address) {
            Some(info) if info.slice < slice.first_number => {
                has_slices && decoder.syntax.choices().random.below(mean_len) == 0
            }
            _ => true,
        };
        decoder.syntax.end_macroblock(is_last);
        if is_last {
            *out = decoder.syntax.into_bits();
            return count;
        }
    }
}

/// The same for the type of the samples of the picture.
fn write_samples<S: Writer>(
    writer: S,
    slice: &Slice<'_>,
    picture: &mut Picture,
    infos: &mut [MacroblockInfo],
    has_slices: bool,
    out: &mut Bits,
) -> usize {
    #[cfg(feature = "deep-color")]
    if picture.format.is_deep() {
        return write_macroblocks::<S, u16>(writer, slice, picture, infos, has_slices, out);
    }
    write_macroblocks::<S, u8>(writer, slice, picture, infos, has_slices, out)
}

/// What a stream can have.
#[derive(Debug, Clone, Copy)]
struct Features {
    /// Slice groups, which only the baseline and extended profiles have.
    has_groups: bool,
    /// Several slices in a picture, of any kind.
    has_slices: bool,
    formats: Formats,
}

/// The formats of the samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Formats {
    /// 4:2:0 with 8 bits.
    Usual,
    /// Those that FFmpeg can decode, without lossless macroblocks: it does not limit the samples if the prediction plus the
    /// residual is out of their range, which these streams do all the time.
    Known,
    All,
}

/// Makes a random stream.
struct Maker {
    random: Random,
    features: Features,
    decoder: StreamDecoder,
    /// How much larger than flat ones the scaling lists can be.
    gain: i32,
    /// What the picture order count depends on: 0 to 2.
    order_kind: u32,
    /// What the slice headers need from the picture parameter set.
    has_weights_p: bool,
    weights_b: u32,
    uses_cabac: bool,
    /// Place of the pictures in the output order, for a group of them.
    orders: Vec<u32>,
    max_references: u32,
    has_long_term: bool,
}

const ORDER_BITS: u32 = 8;
const GROUP_LEN: usize = 8;
const MAX_QP: i32 = 51;

impl Maker {
    fn new(seed: u64, features: Features) -> Self {
        Self {
            random: Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1),
            features,
            decoder: StreamDecoder::new(1 << 20, false, true),
            gain: 1,
            order_kind: 0,
            has_weights_p: false,
            weights_b: 0,
            uses_cabac: false,
            orders: Vec::new(),
            max_references: 0,
            has_long_term: false,
        }
    }

    /// A scaling list that is not flat, the default one, or one that depends on others.
    fn scaling_lists(&mut self, out: &mut Bits, count: usize) {
        for i in 0..count {
            let is_written = self.random.chance(60);
            out.flag(is_written);
            if !is_written {
                continue;
            }
            if self.random.chance(20) {
                out.signed(-8); // The default list.
                continue;
            }
            let mut last = 8;
            for _ in 0..if i < 6 { 16 } else { 64 } {
                let next = self.random.between(4, 40);
                out.signed(next - last);
                last = next;
            }
        }
    }

    fn sequence_set(&mut self) -> Vec<u8> {
        let random = &mut self.random;
        let size = [1 + random.below(6), 1 + random.below(6)];
        let mut out = Bits::default();
        let has_formats = cfg!(feature = "chroma-formats") && self.features.formats != Formats::Usual;
        out.put(if has_formats { 244 } else { 100 }, 8);
        out.put(0, 8);
        out.put(40, 8);
        out.unsigned(0);
        let (mut chroma, mut depths, mut has_lossless) = (1, [8; 2], false);
        if has_formats {
            chroma = random.below(4);
            if cfg!(feature = "deep-color") && random.chance(60) {
                depths = [[9, 10, 12, 14][random.below(4) as usize]; 2];
            }
        }
        if self.features.formats == Formats::All {
            has_lossless = random.chance(40);
            if cfg!(feature = "deep-color") && random.chance(50) {
                depths = [8 + random.below(7), 8 + random.below(7)];
            }
        }
        out.unsigned(chroma);
        if chroma == 3 {
            out.flag(false); // The planes are in the same slices.
        }
        out.unsigned(depths[0] - 8);
        out.unsigned(depths[1] - 8);
        out.flag(has_lossless);
        let has_scaling = random.chance(30);
        out.flag(has_scaling);
        self.gain = 1;
        if has_scaling {
            self.gain = 3;
            self.scaling_lists(&mut out, if chroma == 3 { 12 } else { 8 });
        }
        let random = &mut self.random;
        out.unsigned(0); // 4 bits for the frame number.
        self.order_kind = random.below(5).saturating_sub(2);
        out.unsigned(self.order_kind);
        match self.order_kind {
            0 => out.unsigned(ORDER_BITS - 4),
            1 => {
                out.flag(true);
                out.signed(-1);
                out.signed(1);
                let count = 1 + random.below(3);
                out.unsigned(count);
                for _ in 0..count {
                    out.signed(random.between(2, 6));
                }
            }
            _ => {}
        }
        self.max_references = 1 + random.below(4);
        out.unsigned(self.max_references);
        out.flag(false);
        out.unsigned(size[0] - 1);
        out.unsigned(size[1] - 1);
        // Pictures that could be fields, but are frames. This doubles the height, and needs direct blocks of 8x8.
        let allows_fields = !self.features.has_groups && random.chance(30);
        out.flag(!allows_fields);
        if allows_fields {
            out.flag(false);
        }
        out.flag(allows_fields || random.chance(50)); // Direct blocks of 8x8.
        let is_cropped = random.chance(30);
        out.flag(is_cropped);
        if is_cropped {
            for max in [4, 4, 3, 3] {
                out.unsigned(random.below(max));
            }
        }
        // Usability information, for the number of pictures to reorder.
        out.put(1, 1);
        out.put(0, 8);
        out.put(0b11, 2);
        for value in [0, 0, 10, 10, GROUP_LEN as u32, GROUP_LEN as u32] {
            out.unsigned(value);
        }
        out.end();
        out.to_unit(0x67)
    }

    fn picture_set(&mut self) -> Vec<u8> {
        let random = &mut self.random;
        let mut out = Bits::default();
        out.unsigned(0);
        out.unsigned(0);
        self.uses_cabac = random.chance(50);
        out.flag(self.uses_cabac);
        out.flag(false);
        if self.features.has_groups {
            self.slice_groups(&mut out);
        } else {
            out.unsigned(0);
        }
        let random = &mut self.random;
        out.unsigned(0);
        out.unsigned(0);
        self.has_weights_p = random.chance(50);
        out.flag(self.has_weights_p);
        self.weights_b = random.below(3);
        out.put(self.weights_b, 2);
        out.signed(0);
        out.signed(0);
        let offsets = [random.between(-12, 12), random.between(-12, 12)];
        out.signed(offsets[0]);
        out.flag(true);
        out.flag(random.chance(20));
        out.flag(false);
        if random.chance(60) {
            let has_8x8 = random.chance(80);
            out.flag(has_8x8);
            let has_scaling = random.chance(30);
            out.flag(has_scaling);
            if has_scaling {
                self.gain = 3;
                let chroma = self.decoder.sets.sequences[0].format.chroma;
                let count_8x8 = if has_8x8 { ScalingLists::count_8x8(chroma) } else { 0 };
                self.scaling_lists(&mut out, 6 + count_8x8);
            }
            out.signed(offsets[1]);
        }
        out.end();
        out.to_unit(0x68)
    }

    fn slice_groups(&mut self, out: &mut Bits) {
        let sequence = &self.decoder.sets.sequences[0];
        let [width, height] = [sequence.mb_width, sequence.mb_height];
        let len = width * height;
        let random = &mut self.random;
        let kind = random.below(7);
        let count = if (3..=5).contains(&kind) {
            2
        } else {
            2 + random.below(7)
        };
        out.unsigned(count - 1);
        out.unsigned(kind);
        match kind {
            0 => (0..count).for_each(|_| out.unsigned(random.below(len))),
            2 => {
                for _ in 1..count {
                    let [left, top] = [random.below(width), random.below(height)];
                    let [right, bottom] = [left + random.below(width - left), top + random.below(height - top)];
                    out.unsigned(top * width + left);
                    out.unsigned(bottom * width + right);
                }
            }
            3..=5 => {
                out.flag(random.chance(50));
                out.unsigned(random.below(len));
            }
            6 => {
                out.unsigned(len - 1);
                let bits = 32 - (count - 1).leading_zeros();
                (0..len).for_each(|_| out.put(random.below(count), bits));
            }
            _ => {}
        }
    }

    fn weights(&mut self, out: &mut Bits, counts: [u32; 2]) {
        // The sum of two weights is at most 128.
        let shifts = [self.random.below(7), self.random.below(7)];
        out.unsigned(shifts[0]);
        let has_chroma = self.decoder.sets.sequences[0].format.chroma != ChromaFormat::Gray;
        if has_chroma {
            out.unsigned(shifts[1]);
        }
        let planes: &[usize] = if has_chroma { &[1, 2] } else { &[1] };
        for _ in 0..counts[0] + counts[1] {
            for &planes in planes {
                let is_written = self.random.chance(50);
                out.flag(is_written);
                if is_written {
                    for _ in 0..planes {
                        out.signed(self.random.between(-64, 64));
                        out.signed(self.random.between(-128, 127));
                    }
                }
            }
        }
    }

    /// Writes the header of a slice. Can be invalid if the picture has no references.
    fn slice_header(&mut self, picture: &NewPicture, first: usize) -> Bits {
        let available = self.decoder.references.ids().count() as u32;
        let random = &mut self.random;
        let kind = if picture.is_idr || available == 0 {
            2
        } else {
            [0, 0, 1, 1, 1, 2][random.below(6) as usize]
        };
        let mut out = Bits::default();
        out.unsigned(first as u32);
        out.unsigned(kind);
        out.unsigned(0);
        out.put(picture.frame_number, 4);
        if self.decoder.sets.sequences[0].allows_fields {
            out.flag(false);
        }
        if picture.is_idr {
            out.unsigned(picture.idr_id);
        }
        if self.order_kind == 0 {
            out.put(picture.order, ORDER_BITS);
        }
        if kind == 1 {
            out.flag(random.chance(50)); // Spatial or temporal direct prediction.
        }
        let mut counts = [0; 2];
        if kind != 2 {
            out.flag(true);
            for count in &mut counts[..=kind as usize] {
                *count = 1 + random.below(available);
                out.unsigned(*count - 1);
            }
            for &count in &counts[..=kind as usize] {
                let is_reordered = random.chance(30);
                out.flag(is_reordered);
                if is_reordered {
                    for _ in 0..=random.below(count) {
                        let kind = random.below(if self.has_long_term { 3 } else { 2 });
                        out.unsigned(kind);
                        out.unsigned(if kind == 2 { 0 } else { random.below(4) });
                    }
                    out.unsigned(3);
                }
            }
        }
        if (kind == 0 && self.has_weights_p) || (kind == 1 && self.weights_b == 1) {
            self.weights(&mut out, counts);
        }
        let random = &mut self.random;
        if picture.is_idr {
            out.put(0, 2);
        } else if picture.is_reference {
            out.flag(picture.becomes_long_term);
            if picture.becomes_long_term {
                [4, 1, 6, 0, 0].into_iter().for_each(|value| out.unsigned(value));
            }
        }
        if self.uses_cabac && kind != 2 {
            out.unsigned(random.below(3));
        }
        let qp_offset = self.decoder.sets.sequences[0].format.qp_offset(0);
        out.signed(random.between(-qp_offset, MAX_QP) - 26);
        let filter = random.below(4).saturating_sub(1);
        out.unsigned(filter);
        if filter != 1 {
            out.signed(random.between(-6, 6));
            out.signed(random.between(-6, 6));
        }
        let (sequence, set) = (&self.decoder.sets.sequences[0], &self.decoder.sets.pictures[0]);
        if let Some(SliceGroupMap::Changing { rate, .. }) = set.slice_groups.as_ref().map(|groups| &groups.map) {
            let bits = change_cycle_bits(sequence, *rate);
            out.put(picture.change_cycle % (1 << bits), bits);
        }
        out
    }

    /// Writes a slice that starts at a macroblock.
    fn slice(&mut self, picture: &NewPicture, first: usize) -> Vec<u8> {
        let unit_header = match (picture.is_idr, picture.is_reference) {
            (true, _) => 0x65,
            (false, is_reference) => 1 | u8::from(is_reference) << 5,
        };
        loop {
            let header = self.slice_header(picture, first);
            let mut ended = header.clone();
            ended.end();
            let escaped = ended.to_unit(unit_header);
            let unit = Unit::new(&escaped[3..]).expect("the unit is valid");
            let mut payload = Payload::default();
            payload.set(unit.data).expect("enough memory");
            let mut bits = header;
            let has_slices = self.features.has_slices;
            let format = self.decoder.sets.sequences[0].format;
            let choices = Choices {
                random: Random(self.random.0 ^ 0x5555),
                format,
                qp: 0,
                gain: self.gain,
                emptiness: self.random.below(90),
            };
            self.random.below(2);
            let result = self
                .decoder
                .decode_slice(&unit, &payload, |_, slice, picture, infos, _| {
                    let choices = Choices {
                        qp: slice.header.qp + format.qp_offset(0),
                        ..choices
                    };
                    let mut start = bits.clone();
                    Ok(if slice.set.uses_cabac {
                        start.align(true);
                        let writer = CabacWriter {
                            bits: start,
                            choices,
                            states: all_initial_states(
                                slice.header.cabac_model,
                                slice.header.qp,
                                format.chroma == ChromaFormat::Yuv444,
                            ),
                            engine: Engine::START,
                        };
                        write_samples(writer, slice, picture, infos, has_slices, &mut bits)
                    } else {
                        let writer = CavlcWriter {
                            bits: start,
                            choices,
                            skipped: 0,
                        };
                        write_samples(writer, slice, picture, infos, has_slices, &mut bits)
                    })
                });
            match result {
                Ok(()) => return bits.to_unit(unit_header),
                // A list was reordered with a picture that does not exist.
                Err(error) => assert_eq!(error, corrupt("missing reference picture")),
            }
        }
    }

    /// Writes a picture, after the parameter sets if it is the first of its group.
    fn picture(&mut self, picture: &NewPicture) -> Vec<u8> {
        let mut packet = Vec::new();
        let mut first = Some(0);
        while let Some(address) = first {
            packet.extend(self.slice(picture, address));
            let current = self.decoder.current.as_ref().expect("a picture was started");
            let first_slice = current.first_slice;
            first = self.decoder.infos.iter().position(|info| info.slice < first_slice);
        }
        packet
    }

    /// Writes an IDR picture and those that depend on it.
    fn group(&mut self, idr_id: u32) -> Vec<Vec<u8>> {
        let mut start = Vec::new();
        for kind in [UnitKind::SequenceSet, UnitKind::PictureSet] {
            let set = match kind {
                UnitKind::SequenceSet => self.sequence_set(),
                _ => self.picture_set(),
            };
            self.decoder.decode_unit(&set[3..]).expect("the parameter set is valid");
            start.extend(set);
        }
        self.has_long_term = false;
        // Any output order, but the IDR picture is the first one.
        self.orders = (1..GROUP_LEN as u32).collect();
        for i in (1..self.orders.len()).rev() {
            let other = self.random.below(i as u32 + 1) as usize;
            self.orders.swap(i, other);
        }
        let mut packets = Vec::new();
        let mut frame_number = 0;
        let mut was_reference = true;
        for i in 0..GROUP_LEN {
            let is_idr = i == 0;
            let is_reference = is_idr || self.random.chance(60) || (self.order_kind != 0 && !was_reference);
            let is_full = self.decoder.references.ids().count() as u32 == self.max_references;
            let becomes_long_term = is_reference
                && !is_idr
                && self.max_references > 1
                && (self.has_long_term || !is_full)
                && self.random.chance(20);
            let picture = NewPicture {
                is_idr,
                idr_id,
                is_reference,
                becomes_long_term,
                frame_number: frame_number % 16,
                order: if is_idr { 0 } else { 2 * self.orders[i - 1] },
                change_cycle: self.random.below(64),
            };
            let packet = self.picture(&picture);
            self.decoder.finish_picture().expect("the picture is complete");
            self.has_long_term |= becomes_long_term;
            frame_number += u32::from(is_reference);
            was_reference = is_reference;
            packets.push([core::mem::take(&mut start), packet].concat());
        }
        packets
    }
}

/// What the slices of a picture have in common.
struct NewPicture {
    is_idr: bool,
    idr_id: u32,
    is_reference: bool,
    becomes_long_term: bool,
    frame_number: u32,
    order: u32,
    change_cycle: u32,
}

/// The packets of a random stream, and its frames.
fn make(seed: u64, features: Features) -> (Vec<Vec<u8>>, Vec<Frame>) {
    let mut maker = Maker::new(seed, features);
    let mut packets = maker.group(0);
    packets.extend(maker.group(1));
    maker.decoder.flush();
    let frames = core::iter::from_fn(|| maker.decoder.next_picture()).map(Frame::new);
    (packets, frames.collect())
}

fn any_decoder() -> crate::Decoder {
    crate::Decoder::new(crate::DecoderConfig {
        any_format: true,
        ..Default::default()
    })
}

fn check(seeds: core::ops::Range<u64>, features: Features) {
    for seed in seeds {
        let (packets, expected) = make(seed, features);
        let mut decoder = any_decoder();
        let mut frames = Vec::new();
        for (i, packet) in packets.iter().enumerate() {
            assert_eq!(decoder.decode(packet), Ok(()), "seed {seed}, packet {i}");
            frames.extend(core::iter::from_fn(|| decoder.next_frame()));
        }
        decoder.flush();
        frames.extend(core::iter::from_fn(|| decoder.next_frame()));
        assert_eq!(frames.len(), expected.len(), "seed {seed}");
        let different = frames
            .iter()
            .zip(&expected)
            .position(|(frame, expected)| frame != expected);
        assert_eq!(different, None, "seed {seed}");
        let units: Vec<&[u8]> = packets.iter().map(Vec::as_slice).collect();
        assert_eq!(crate::access_units(&packets.concat()).collect::<Vec<_>>(), units);
    }
}

#[test]
fn random_streams_give_their_pictures() {
    check(
        1..100,
        Features {
            has_groups: false,
            has_slices: true,
            formats: Formats::Usual,
        },
    );
}

#[test]
fn random_streams_with_slice_groups_give_their_pictures() {
    check(
        1..100,
        Features {
            has_groups: true,
            has_slices: true,
            formats: Formats::Usual,
        },
    );
}

#[test]
fn random_streams_of_any_format_give_their_pictures() {
    check(
        1..200,
        Features {
            has_groups: false,
            has_slices: true,
            formats: Formats::All,
        },
    );
}

/// Without this, a program that expects 4:2:0 with 8 bits would read the planes wrongly.
#[cfg(feature = "chroma-formats")]
#[test]
fn other_formats_need_an_option() {
    let features = Features {
        has_groups: false,
        has_slices: false,
        formats: Formats::Known,
    };
    for seed in 1..40 {
        let (packets, frames) = make(seed, features);
        let is_usual = frames[0].bit_depths() == [8; 2]
            && matches!(frames[0].chroma_format(), ChromaFormat::Gray | ChromaFormat::Yuv420);
        let result = crate::Decoder::default().decode(&packets[0]);
        assert_eq!(result.is_ok(), is_usual, "seed {seed}");
        assert!(
            is_usual || matches!(result, Err(DecodeError::Unsupported(_))),
            "seed {seed}"
        );
    }
}

/// The first two packets of each stream, cut at every length.
#[test]
fn truncated_packets_are_errors() {
    for seed in 1..4 {
        let features = Features {
            has_groups: seed % 2 == 0,
            has_slices: true,
            formats: if seed == 3 { Formats::All } else { Formats::Usual },
        };
        let (packets, _) = make(seed, features);
        for (i, packet) in packets[..2].iter().enumerate() {
            for len in 0..packet.len() {
                let mut decoder = any_decoder();
                for before in &packets[..i] {
                    decoder.decode(before).expect("the packet is valid");
                }
                let has_slice = Units::new(&packet[..len], Framing::StartCodes).any(|unit| {
                    let unit = unit.ok().and_then(Unit::new);
                    unit.is_some_and(|unit| matches!(unit.kind, UnitKind::Slice | UnitKind::IdrSlice))
                });
                let result = decoder.decode(&packet[..len]);
                assert!(result.is_err() || !has_slice, "seed {seed}, packet {i}, {len} bytes");
            }
        }
    }
}

/// Writes streams, to compare the frames with those of other decoders.
///
/// Some decoders have limits with several slices. FFmpeg 9.1 gives the same frames as this one with a single slice.
#[test]
#[ignore = "needs XMF_RANDOM_STREAMS, a folder to write to"]
fn write_random_streams() {
    let folder = std::env::var("XMF_RANDOM_STREAMS").expect("XMF_RANDOM_STREAMS is set");
    for seed in 1000..1600 {
        let features = Features {
            has_groups: false,
            has_slices: false,
            formats: if seed < 1200 { Formats::Usual } else { Formats::Known },
        };
        let (packets, _) = make(seed, features);
        // The size changes after them, which some tools do not expect.
        let packets = &packets[..GROUP_LEN];
        std::fs::write(format!("{folder}/{seed}.264"), packets.concat()).expect("the folder is writable");
    }
}
