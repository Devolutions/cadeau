//! The encoder.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use super::analysis::{Analysis, Pictures};
use super::changes::Changes;
use super::config::EncoderConfig;
use super::error::{ConfigError, EncodeError};
use super::headers::{frame_header, sequence_header};
use super::image::{Image, Source};
use super::moves::MoveFinder;
use super::rate::RateControl;
use super::samples::Samples;
use super::tile::{encode_tile, FrameInput};
use super::units::{set_size_bytes, write_frame, write_unit, UnitKind};
use crate::bits::BitWriter;
use crate::block::FrameInfo;
use crate::entropy::Cdfs;
use crate::filter::filter_frame;
use crate::header::{FrameType, References, SequenceHeader, REFS_PER_FRAME};
use crate::picture::Plane;
use crate::recon::{Reference, ReferenceList};

/// A coded frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    /// A temporal unit, as WebM and MP4 store it: without temporal delimiter.
    pub data: Vec<u8>,
    /// Whether decoding can start here.
    pub is_key: bool,
}

/// AV1 encoder for the recording of a screen while it is used.
///
/// Each frame gives a packet at once.
pub struct Encoder {
    config: EncoderConfig,
    sequence: SequenceHeader,
    rate: RateControl,
    /// The image to code, and the previous one.
    sources: [Source; 2],
    changes: Changes,
    move_finder: MoveFinder,
    analysis: Analysis,
    /// The last frame, as the decoder has it. `None` before the first one.
    last: Option<LastFrame>,
    /// Memory of an older frame.
    spare: [Plane<u8>; 3],
}

struct LastFrame {
    headers: References,
    planes: [Plane<u8>; 3],
    cdfs: Cdfs,
    /// The quantizer of each square of 8x8.
    qualities: Vec<u8>,
}

impl Encoder {
    /// Creates an encoder.
    ///
    /// # Errors
    ///
    /// Returns an error if a setting is out of its range.
    pub fn new(config: EncoderConfig) -> Result<Self, ConfigError> {
        config.check()?;
        let source = Source::new(config.width as usize, config.height as usize);
        Ok(Self {
            sequence: sequence_header(&config),
            rate: RateControl::new(config.bitrate),
            sources: [source.clone(), source],
            changes: Changes::default(),
            move_finder: MoveFinder::default(),
            analysis: Analysis::default(),
            last: None,
            spare: Default::default(),
            config,
        })
    }

    pub fn config(&self) -> &EncoderConfig {
        &self.config
    }

    /// Returns the sequence header, as containers store it: one unit.
    pub fn sequence_header(&self) -> Vec<u8> {
        let mut unit = Vec::new();
        self.write_sequence_header(&mut unit);
        unit
    }

    fn write_sequence_header(&self, packet: &mut Vec<u8>) {
        let mut w = BitWriter::new();
        self.sequence.write(&mut w);
        write_unit(UnitKind::SequenceHeader, &w.finish_with_trailing_bits(), packet);
    }

    /// Encodes an image. `time` is when it is shown, from the start of the recording: the bitrate depends on it.
    ///
    /// The first frame is always a key frame. `needs_key` asks for another one.
    ///
    /// # Errors
    ///
    /// Returns an error if the image does not have the size of the configuration. The encoder can go on.
    pub fn encode(&mut self, image: &Image<'_>, time: Duration, needs_key: bool) -> Result<Packet, EncodeError> {
        if (image.width(), image.height()) != (self.config.width, self.config.height) {
            return Err(EncodeError::WrongSize);
        }
        self.sources.swap(0, 1);
        self.sources[0].copy_from(image);
        let [source, previous] = self.sources.each_ref().map(Source::view);
        let last = self.last.take().filter(|_| !needs_key);
        let is_key = last.is_none();

        let mut moves = Vec::new();
        if is_key {
            self.changes.set_all(source.width, source.height);
        } else {
            self.changes.compare(&previous, &source);
            let size = (source.width, source.height);
            moves = self
                .move_finder
                .find(previous.planes[0], source.planes[0], size, &self.changes);
        }
        let (headers, planes, cdfs, qualities) = match last {
            Some(last) => (last.headers, Some(last.planes), Some(last.cdfs), last.qualities),
            None => Default::default(),
        };
        let decoded = planes
            .as_ref()
            .map(|[luma, ..]| Samples::new(&luma.samples, luma.stride));
        let pictures = Pictures {
            source,
            previous: decoded.map(|decoded| (previous, decoded)),
            changes: &self.changes,
            moves: &moves,
        };
        self.rate.start(time);
        let mut residuals = self.analysis.run(&pictures);
        self.analysis.refine(&pictures, &qualities, &self.rate, &mut residuals);
        let quantizer = self.rate.quantizer(is_key, &residuals);

        let frame_type = if is_key { FrameType::Key } else { FrameType::Inter };
        let mut header = frame_header(&self.config, frame_type, quantizer);
        let cdfs = cdfs.unwrap_or_else(|| Cdfs::new(quantizer));
        let reference = planes.as_ref().map(|planes| Reference {
            planes: planes.each_ref().map(Plane::as_reference),
            scale: None,
        });
        let references: ReferenceList<'_, u8> = [reference; REFS_PER_FRAME];

        let info = FrameInfo::new(&self.sequence, &header, None, None, [false; REFS_PER_FRAME]);
        let input = FrameInput {
            pictures,
            analysis: &self.analysis,
            qualities: &qualities,
        };
        let area = (0..info.rows, 0..info.columns);
        let tile = encode_tile(&info, &references, area, input, cdfs, std::mem::take(&mut self.spare));
        let mut new_planes = tile.planes;
        filter_frame(&info, &mut new_planes, &tile.grids, &[], 1);

        let mut packet = Vec::new();
        if is_key {
            self.write_sequence_header(&mut packet);
        }
        let tiles = [tile.data];
        set_size_bytes(&mut header.tiles, &tiles);
        let mut w = BitWriter::new();
        header.write(&mut w, &self.sequence, &headers);
        write_frame(w, &header.tiles, &tiles, &mut packet);
        self.rate.finish(is_key, packet.len());

        let mut cdfs = tile.cdfs;
        cdfs.reset_counts();
        if let Some(planes) = planes {
            self.spare = planes;
        }
        let header = Arc::new(header);
        self.last = Some(LastFrame {
            headers: std::array::from_fn(|_| Some(Arc::clone(&header))),
            planes: new_planes,
            cdfs,
            qualities: tile.qualities,
        });
        Ok(Packet { data: packet, is_key })
    }

    /// The planes of the last frame, as a decoder shows it.
    #[cfg(test)]
    fn last_planes(&self) -> &[Plane<u8>; 3] {
        &self.last.as_ref().expect("a frame is encoded").planes
    }
}

impl fmt::Debug for Encoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Encoder")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
#[path = "../../tests/screen/mod.rs"]
mod screen;

#[cfg(test)]
mod tests {
    use super::super::image::ImagePlane;
    use super::screen::{Scene, Screen};
    use super::*;
    use crate::Decoder;

    const FRAME: Duration = Duration::from_millis(100);

    fn image(data: &[u8], width: u32, height: u32) -> Image<'_> {
        let (columns, rows) = (width as usize, height as usize);
        let (y, chroma) = data.split_at(columns * rows);
        let stride = columns.div_ceil(2);
        let (u, v) = chroma.split_at(stride * rows.div_ceil(2));
        let planes = [(y, columns), (u, stride), (v, stride)].map(|(data, stride)| ImagePlane { data, stride });
        Image::new(width, height, planes).expect("the planes are large enough")
    }

    /// Encodes frames, and checks that the decoder gets the same samples as the encoder.
    fn check(name: &str, config: &EncoderConfig, frames: impl Iterator<Item = Vec<u8>>) {
        let mut encoder = Encoder::new(config.clone()).unwrap();
        let mut decoder = Decoder::default();
        for (index, data) in frames.enumerate() {
            let image = image(&data, config.width, config.height);
            let needs_key = index % 7 == 5;
            let packet = encoder.encode(&image, FRAME * index as u32, needs_key).unwrap();
            assert_eq!(packet.is_key, needs_key || index == 0);
            if let Err(error) = decoder.decode(&packet.data) {
                panic!("{name}, frame {index}: {error}");
            }
            let frame = decoder.next_frame().expect("the packet has a frame");
            let planes = frame.planes();
            for (plane, (decoded, own)) in planes.iter().zip(encoder.last_planes()).enumerate() {
                assert_eq!(
                    (decoded.width() as usize, decoded.height() as usize),
                    (own.width, own.height)
                );
                for (y, row) in decoded.rows().enumerate() {
                    assert!(row == own.row(y), "{name}, frame {index}, plane {plane}, row {y}");
                }
            }
        }
    }

    /// Tests that run at the same time: one for each scene.
    macro_rules! scenes {
        ($($name:ident: $scene:expr,)*) => {$(
            #[test]
            fn $name() {
                for bitrate in [100, 1000, 20_000] {
                    let (width, height) = (299, 187);
                    let mut config = EncoderConfig::new(width, height);
                    config.bitrate = bitrate;
                    let mut screen = Screen::new($scene, width as usize, height as usize);
                    let frames = std::iter::repeat_with(|| screen.next_frame()).take(9);
                    check(&format!("{} {bitrate}", $scene.name()), &config, frames);
                }
            }
        )*};
    }

    scenes! {
        typing_is_decoded: Scene::Typing,
        scrolling_is_decoded: Scene::Scrolling,
        dragging_is_decoded: Scene::Dragging,
        switching_is_decoded: Scene::Switching,
        film_is_decoded: Scene::Film,
    }

    /// Encodes noise with these widths and many heights.
    fn check_noise(widths: &[u32]) {
        let mut number = 0x1234_5678u32;
        let mut noise = |count: usize| -> Vec<u8> {
            let next = || {
                number ^= number << 13;
                number ^= number >> 17;
                number ^= number << 5;
                (number >> 9) as u8
            };
            std::iter::repeat_with(next).take(count).collect()
        };
        for &width in widths {
            for height in [1u32, 2, 7, 8, 17, 64, 66, 129] {
                let len = (width * height + 2 * width.div_ceil(2) * height.div_ceil(2)) as usize;
                let mut config = EncoderConfig::new(width, height);
                config.bitrate = 1 + 97 * (width * height % 50);
                let mut frames = Vec::new();
                for _ in 0..3 {
                    frames.push(noise(len));
                    // The same picture again, and one with small differences.
                    frames.push(frames[frames.len() - 1].clone());
                    frames.push(frames[frames.len() - 1].iter().map(|sample| sample | 3).collect());
                }
                check(&format!("{width}x{height}"), &config, frames.into_iter());
            }
        }
    }

    #[test]
    fn noise_can_be_narrow() {
        check_noise(&[1, 2, 3, 8, 9, 16]);
    }

    #[test]
    fn noise_can_have_a_superblock() {
        check_noise(&[63, 64, 65]);
    }

    #[test]
    fn noise_can_be_wide() {
        check_noise(&[130, 200]);
    }
}
