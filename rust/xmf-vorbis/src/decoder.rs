//! Decodes the packets.

use wide::{f32x4, CmpGt};

use crate::bits::{bit_width, BitReader};
use crate::floor1::Heights;
use crate::header::{Coupling, Floor, Mapping, Setup};
use crate::mdct::{Mdct, Scratch};
use crate::residue::Classes;
use crate::sample::Sample;
use crate::vector::as_vectors_mut;
use crate::{window, DecodeError, HeaderError, MAX_CHANNELS};

/// Decodes the packets of a stream.
#[derive(Clone, Debug)]
pub struct Decoder {
    setup: Setup,
    /// For short and long blocks.
    transforms: [(Mdct, Scratch); 2],
    /// For short and long blocks, the rising half of the window.
    windows: [Vec<f32>; 2],
    /// Length of the last block, if there was one since the start or the last reset.
    last_block: Option<usize>,
    /// For each channel, a quarter of the last block, to add to the next one. See [`window::overlap`].
    overlaps: Vec<Vec<f32>>,
    memory: Memory,
}

/// Values that only live during a packet.
#[derive(Clone, Debug)]
struct Memory {
    /// For each channel, half of a block.
    spectra: Vec<Vec<f32>>,
    /// For each channel, the floor.
    curves: Vec<Curve>,
    /// The residue of several channels in turn.
    interleaved: Vec<f32>,
    classes: Classes,
    /// A quarter of a block, two times.
    first: Vec<f32>,
    second: Vec<f32>,
    /// The samples of the channels, one after the other.
    samples: Vec<f32>,
}

#[derive(Clone, Debug)]
struct Curve {
    /// Whether there is sound.
    is_used: bool,
    heights: Heights,
    amplitude: f32,
    coefficients: Vec<f32>,
}

/// The start of a packet.
struct Start<'a> {
    reader: BitReader<'a>,
    is_long: bool,
    /// Whether the block before was long, for a long block. This is not known for a short one.
    is_after_long: bool,
    mapping: usize,
}

impl Decoder {
    /// Reads the three headers of the stream, as they are in the private data of a WebM or Matroska track.
    ///
    /// # Errors
    ///
    /// The headers are damaged, or ask for more than what is supported.
    pub fn new(private_data: &[u8]) -> Result<Self, HeaderError> {
        let setup = Setup::parse(private_data)?;
        let [_, long] = setup.blocks;
        let curve = Curve {
            is_used: false,
            heights: [0; 65],
            amplitude: 0.0,
            coefficients: Vec::new(),
        };
        let memory = Memory {
            spectra: vec![vec![0.0; long / 2]; setup.channels],
            curves: vec![curve; setup.channels],
            interleaved: Vec::new(),
            classes: Classes::new(),
            first: vec![0.0; long / 4],
            second: vec![0.0; long / 4],
            samples: vec![0.0; long / 2 * setup.channels],
        };
        Ok(Self {
            transforms: setup.blocks.map(|block| (Mdct::new(block), Scratch::new(block))),
            windows: setup.blocks.map(|block| window::make(block / 2)),
            last_block: None,
            overlaps: vec![vec![0.0; long / 4]; setup.channels],
            memory,
            setup,
        })
    }

    /// Number of channels, from 1 to [`MAX_CHANNELS`]. Their order is:
    ///
    /// - 1: mono
    /// - 2: left, right
    /// - 3: left, center, right
    /// - 4: front left, front right, back left, back right
    /// - 5: front left, center, front right, back left, back right
    /// - 6: front left, center, front right, back left, back right, low frequencies
    /// - 7: front left, center, front right, side left, side right, back center, low frequencies
    /// - 8: front left, center, front right, side left, side right, back left, back right, low frequencies
    #[must_use]
    pub fn channels(&self) -> usize {
        self.setup.channels
    }

    /// Samples per second.
    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        self.setup.sample_rate
    }

    /// The most samples that a packet can give, for each channel. This is at most 4096.
    #[must_use]
    pub fn max_packet_len(&self) -> usize {
        self.setup.blocks[1] / 2
    }

    /// The number of samples that [`decode`](Self::decode) would give now for a packet, for each channel.
    ///
    /// # Errors
    ///
    /// [`DecodeError::InvalidPacket`]
    pub fn packet_len(&self, packet: &[u8]) -> Result<usize, DecodeError> {
        let start = self.start(packet)?;
        Ok(self.output_len(start.is_long))
    }

    /// The length of the block of a packet, for each channel. It is a power of two from 64 to 8192. The parts that two blocks share
    /// are added, so that this is more than [`packet_len`](Self::packet_len).
    ///
    /// # Errors
    ///
    /// [`DecodeError::InvalidPacket`]
    pub fn block_len(&self, packet: &[u8]) -> Result<usize, DecodeError> {
        let start = self.start(packet)?;
        Ok(self.setup.blocks[usize::from(start.is_long)])
    }

    /// The number of samples that a packet stands for in the stream, for each channel.
    ///
    /// This is what [`decode`](Self::decode) gives when the packet before was decoded, and also what is missing when it was not:
    /// long blocks tell the size of the block before. Short blocks do not, so that this is the length after another short one.
    ///
    /// # Errors
    ///
    /// [`DecodeError::InvalidPacket`]
    pub fn nominal_len(&self, packet: &[u8]) -> Result<usize, DecodeError> {
        let start = self.start(packet)?;
        let blocks = [start.is_after_long, start.is_long].map(|is_long| self.setup.blocks[usize::from(is_long)]);
        Ok((blocks[0] + blocks[1]) / 4)
    }

    /// Forgets the previous packet, before one from another place of the stream.
    pub fn reset(&mut self) {
        self.last_block = None;
    }

    /// Decodes a packet. The samples of the channels alternate in `out`. Returns the number of samples of each channel.
    ///
    /// The first packet, and the first one after a [`reset`](Self::reset), gives no samples: each packet only gives those that
    /// it shares with the one before. A packet that is cut gives samples too, with some of the sound missing.
    ///
    /// # Errors
    ///
    /// This packet is ignored, and the next ones can be decoded.
    pub fn decode<S: Sample>(&mut self, packet: &[u8], out: &mut [S]) -> Result<usize, DecodeError> {
        let Start {
            mut reader,
            is_long,
            mapping,
            ..
        } = self.start(packet)?;
        let len = self.output_len(is_long);
        let channels = self.setup.channels;
        let out = out.get_mut(..len * channels).ok_or(DecodeError::BufferTooSmall)?;

        let block = self.setup.blocks[usize::from(is_long)];
        self.read_spectra(&mut reader, is_long, mapping);

        let quarter = block / 4;
        let last_block = self.last_block.replace(block);
        let (mdct, scratch) = &mut self.transforms[usize::from(is_long)];
        let first = &mut self.memory.first[..quarter];
        let second = &mut self.memory.second[..quarter];
        for channel in 0..channels {
            if self.memory.curves[channel].is_used {
                mdct.inverse(&self.memory.spectra[channel][..block / 2], first, second, scratch);
            } else {
                first.fill(0.0);
                second.fill(0.0);
            }
            let overlap = &mut self.overlaps[channel];
            if let Some(last_block) = last_block {
                let samples = &mut self.memory.samples[channel * len..][..len];
                let is_long_window = block.min(last_block) == self.setup.blocks[1];
                let window = &self.windows[usize::from(is_long_window)];
                window::overlap(&overlap[..last_block / 4], first, window, samples);
            }
            overlap[..quarter].copy_from_slice(second);
        }
        if len > 0 {
            S::interleave(&self.memory.samples[..len * channels], channels, out);
        }
        Ok(len)
    }

    fn start<'a>(&self, packet: &'a [u8]) -> Result<Start<'a>, DecodeError> {
        let mut reader = BitReader::new(packet);
        let mut start = || {
            if reader.read_flag()? {
                return None; // A header.
            }
            let mode = reader.read_usize(bit_width(self.setup.modes.len() as u32 - 1))?;
            let mode = self.setup.modes.get(mode)?;
            let mut is_after_long = false;
            if mode.is_long {
                // The sizes of the blocks around.
                is_after_long = reader.read_flag()?;
                reader.read_flag()?;
            }
            Some((mode.is_long, is_after_long, mode.mapping))
        };
        let (is_long, is_after_long, mapping) = start().ok_or(DecodeError::InvalidPacket)?;
        Ok(Start {
            reader,
            is_long,
            is_after_long,
            mapping,
        })
    }

    fn output_len(&self, is_long: bool) -> usize {
        let block = self.setup.blocks[usize::from(is_long)];
        self.last_block.map_or(0, |last_block| (last_block + block) / 4)
    }

    /// Reads the packet, up to the spectrum of each channel.
    fn read_spectra(&mut self, reader: &mut BitReader<'_>, is_long: bool, mapping: usize) {
        let Setup {
            books,
            floors,
            residues,
            mappings,
            ..
        } = &self.setup;
        let Memory {
            spectra,
            curves,
            interleaved,
            classes,
            ..
        } = &mut self.memory;
        let len = self.setup.blocks[usize::from(is_long)] / 2;
        let Mapping {
            couplings,
            floors: floor_of,
            submaps,
        } = &mappings[mapping];

        let mut has_residue = [false; MAX_CHANNELS];
        for (i, (curve, spectrum)) in curves.iter_mut().zip(&mut *spectra).enumerate() {
            curve.is_used = match &floors[floor_of[i]] {
                Floor::Zero(floor) => {
                    let amplitude = floor.read(reader, books, &mut curve.coefficients);
                    curve.amplitude = amplitude.unwrap_or(0.0);
                    amplitude.is_some()
                }
                Floor::One(floor) => floor.read(reader, books, &mut curve.heights).is_some(),
            };
            has_residue[i] = curve.is_used;
            spectrum[..len].fill(0.0);
        }
        for &Coupling { magnitude, angle } in couplings {
            let either = has_residue[magnitude] || has_residue[angle];
            has_residue[magnitude] = either;
            has_residue[angle] = either;
        }

        for submap in submaps {
            let residue = &residues[submap.residue];
            let count = submap.channels.len();
            if residue.is_interleaved() {
                if submap.channels.iter().any(|&channel| has_residue[channel]) {
                    interleaved.clear();
                    interleaved.resize(len * count, 0.0);
                    residue.read(reader, books, &mut [&mut interleaved[..]], count, classes);
                    for (i, &channel) in submap.channels.iter().enumerate() {
                        let values = interleaved[i..].iter().step_by(count);
                        for (out, &value) in spectra[channel][..len].iter_mut().zip(values) {
                            *out = value;
                        }
                    }
                }
            } else {
                let used = spectra.iter_mut().enumerate();
                let used = used.filter(|(i, _)| has_residue[*i] && submap.channels.contains(i));
                let mut used: Vec<&mut [f32]> = used.map(|(_, spectrum)| &mut spectrum[..len]).collect();
                residue.read(reader, books, &mut used, 1, classes);
            }
        }

        for &Coupling { magnitude, angle } in couplings.iter().rev() {
            let [magnitude, angle] = two_of(spectra, magnitude, angle);
            uncouple(&mut magnitude[..len], &mut angle[..len]);
        }
        for (i, (curve, spectrum)) in curves.iter_mut().zip(spectra).enumerate() {
            let spectrum = &mut spectrum[..len];
            if curve.is_used {
                match &floors[floor_of[i]] {
                    Floor::Zero(floor) => {
                        floor.apply(is_long, curve.amplitude, &mut curve.coefficients, spectrum);
                    }
                    Floor::One(floor) => floor.apply(&curve.heights, spectrum),
                }
            }
        }
    }
}

/// Borrows two different items.
fn two_of<T>(items: &mut [T], first: usize, second: usize) -> [&mut T; 2] {
    if first < second {
        let (before, after) = items.split_at_mut(second);
        [&mut before[first], &mut after[0]]
    } else {
        let (before, after) = items.split_at_mut(first);
        [&mut after[0], &mut before[second]]
    }
}

/// Changes the magnitude and the angle back to the values of two channels.
fn uncouple(magnitudes: &mut [f32], angles: &mut [f32]) {
    let sign = f32x4::splat(-0.0);
    for (magnitude, angle) in as_vectors_mut(magnitudes).iter_mut().zip(as_vectors_mut(angles)) {
        let (m, a) = (f32x4::from(*magnitude), f32x4::from(*angle));
        let zero = f32x4::splat(0.0);
        let turned = m.cmp_gt(zero).blend(a, a ^ sign);
        let is_positive = a.cmp_gt(zero);
        *magnitude = is_positive.blend(m, m + turned).into();
        *angle = is_positive.blend(m - turned, m).into();
    }
}
