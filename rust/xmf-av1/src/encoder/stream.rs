//! The encoder.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use super::analysis::{Analysis, Pictures, SQUARE};
use super::changes::Changes;
use super::coding::{Results, TileMemory};
use super::config::EncoderConfig;
use super::error::{ConfigError, EncodeError};
use super::frame::{encode_tiles, filter_level, finish_picture, tile_cuts};
use super::headers::{frame_header, sequence_header, FrameSettings};
use super::history::{History, Placement, StoredPicture, MAX_OLDER};
use super::image::{Image, Source};
use super::memory::OutOfMemory;
use super::moves::MoveFinder;
use super::rate::RateControl;
use super::samples::Samples;
use super::tile::FrameInput;
use super::units::{set_size_bytes, write_frame, write_unit, UnitKind};
use crate::bits::BitWriter;
use crate::block::FrameInfo;
use crate::entropy::Cdfs;
use crate::header::{SequenceHeader, REFS_PER_FRAME};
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
    /// The pictures of the decoder.
    history: History,
    /// The probabilities after the last frame.
    cdfs: Option<Cdfs>,
    changes: Changes,
    move_finder: MoveFinder,
    analysis: Analysis,
    /// Memory for the next image and its picture.
    source: Option<Source>,
    spare: Results,
    /// Memory for the tiles.
    tile_memory: Vec<TileMemory>,
}

impl Encoder {
    /// Creates an encoder.
    ///
    /// # Errors
    ///
    /// Returns an error if a setting is out of its range, or if there is not enough memory.
    pub fn new(config: EncoderConfig) -> Result<Self, ConfigError> {
        config.check()?;
        Ok(Self {
            sequence: sequence_header(&config),
            rate: RateControl::new(config.bitrate, config.max_quantizer),
            history: History::new(config.width, config.height),
            cdfs: None,
            changes: Changes::default(),
            move_finder: MoveFinder::new()?,
            analysis: Analysis::default(),
            source: None,
            spare: Default::default(),
            tile_memory: Vec::new(),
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
    /// Returns an error if the image does not have the size of the configuration, or if there is not enough memory. The
    /// encoder can go on: after the second one, its next frame is a key frame.
    pub fn encode(&mut self, image: &Image<'_>, time: Duration, needs_key: bool) -> Result<Packet, EncodeError> {
        if (image.width(), image.height()) != (self.config.width, self.config.height) {
            return Err(EncodeError::WrongSize);
        }
        let result = self.encode_image(image, time, needs_key);
        if result.is_err() {
            // The state is not complete. Without the last picture, the next frame is a key frame.
            self.history = History::new(self.config.width, self.config.height);
            (self.source, self.spare) = (None, Default::default());
            self.tile_memory = Vec::new();
        }
        Ok(result?)
    }

    fn encode_image(&mut self, image: &Image<'_>, time: Duration, needs_key: bool) -> Result<Packet, OutOfMemory> {
        let mut image_copy = match self.source.take() {
            Some(source) => source,
            None => Source::new(self.config.width as usize, self.config.height as usize, 3)?,
        };
        let last = self.history.last().filter(|_| !needs_key);
        if let Some(last) = last {
            // Both use the samples while they are in the cache.
            let previous = last.source.view();
            self.changes.start(previous.width, previous.height)?;
            for row in 0..previous.height / SQUARE {
                image_copy.copy_row(image, row);
                self.changes.compare_row(&previous, &image_copy.view(), row);
            }
        } else {
            image_copy.copy_from(image);
        }
        let source = image_copy.view();
        let is_key = last.is_none();

        let mut moves = Vec::new();
        let mut older_slots = Vec::new();
        if let Some(last) = last {
            let previous = last.source.view();
            let size = (source.width, source.height);
            let analysis = &self.analysis;
            moves = self.move_finder.find(
                previous.planes[0],
                source.planes[0],
                size,
                &self.changes,
                |row, column| analysis.is_film_superblock(row, column),
            )?;
            older_slots = self.history.find_older(&source, &self.changes);
        } else {
            self.changes.set_all(source.width, source.height)?;
            self.move_finder.forget();
        }
        let older: Vec<_> = older_slots.iter().filter_map(|slot| self.history.get(*slot)).collect();
        let older_sources: Vec<_> = older.iter().map(|picture| picture.source.view()).collect();
        let mut qualities = [&[][..]; 1 + MAX_OLDER];
        for (qualities, picture) in qualities.iter_mut().zip(last.into_iter().chain(older)) {
            *qualities = &picture.qualities;
        }
        let pictures = Pictures {
            source,
            previous: last.map(|last| {
                let luma = &last.planes[0];
                (last.source.view(), Samples::new(&luma.samples, luma.stride))
            }),
            changes: &self.changes,
            moves: &moves,
            older: &older_sources,
        };
        self.rate.start(time);
        let mut residuals = self.analysis.run(&pictures, self.config.threads)?;
        self.analysis
            .refine(&pictures, qualities[0], &self.rate, &mut residuals);
        let shown = self.history.last().filter(|_| is_key).map(StoredPicture::quality);
        let quantizer = self.rate.quantizer(&residuals, self.analysis.has_new_film(), shown);

        let placement = if is_key {
            Placement::default()
        } else {
            self.history.choose_slot(&self.analysis.frame_changes(), &older_slots)
        };
        let mut ref_slots = [self.history.last_slot(); REFS_PER_FRAME];
        for (ref_slot, slot) in ref_slots[1..].iter_mut().zip(&older_slots) {
            *ref_slot = *slot;
        }
        let settings = FrameSettings {
            is_key,
            quantizer,
            slot: placement.slot,
            ref_slots: if is_key { [0; REFS_PER_FRAME] } else { ref_slots },
            filter_level: filter_level(quantizer, &self.analysis, &residuals),
            has_whole_motions: !self.analysis.has_film(),
            cuts: tile_cuts(
                self.config.tile_threads.unwrap_or(self.config.threads),
                self.changes.count(),
            ),
        };
        let mut header = frame_header(&self.config, settings);
        let last_cdfs = self.cdfs.take().filter(|_| !is_key);
        let cdfs = last_cdfs.unwrap_or_else(|| Cdfs::new(quantizer));
        let references: ReferenceList<'_, u8> = ref_slots.map(|slot| {
            let picture = self.history.get(slot).filter(|_| !is_key)?;
            Some(Reference {
                planes: picture.planes.each_ref().map(Plane::as_reference),
                scale: None,
            })
        });

        let info = FrameInfo::new(&self.sequence, &header, None, None, [false; REFS_PER_FRAME]);
        let input = FrameInput {
            pictures,
            analysis: &self.analysis,
            qualities,
            is_single: false,
        };
        let threads = self.config.threads;
        let mut tiles = encode_tiles(&info, &references, &input, &cdfs, threads, &mut self.tile_memory)?;
        let context_tile = (0..tiles.len())
            .max_by_key(|index| tiles[*index].memory.data.len())
            .unwrap_or(0);
        let mut new_cdfs = tiles[context_tile].cdfs.clone();
        new_cdfs.reset_counts();
        let mut results = std::mem::take(&mut self.spare);
        finish_picture(&info, &mut tiles, &mut results, threads)?;
        let data: Vec<_> = tiles.iter().map(|tile| &tile.memory.data[..]).collect();

        let mut packet = Vec::new();
        if is_key {
            self.write_sequence_header(&mut packet);
        }
        header.tiles.context_tile = context_tile;
        set_size_bytes(&mut header.tiles, &data);
        let mut w = BitWriter::new();
        header.write(&mut w, &self.sequence, &self.history.headers());
        write_frame(w, &header.tiles, &data, &mut packet)?;
        self.rate.finish(packet.len());
        for (memory, tile) in self.tile_memory.iter_mut().zip(tiles) {
            *memory = tile.memory;
        }

        self.cdfs = Some(new_cdfs);
        let picture = StoredPicture {
            source: image_copy,
            planes: std::mem::take(&mut results.planes),
            qualities: std::mem::take(&mut results.qualities),
            header: Arc::new(header),
        };
        if let Some(old) = self.history.store(placement, picture) {
            self.source = Some(old.source);
            (results.planes, results.qualities) = (old.planes, old.qualities);
        }
        self.spare = results;
        Ok(Packet { data: packet, is_key })
    }

    /// The planes of the last frame, as a decoder shows it.
    #[cfg(test)]
    fn last_planes(&self) -> &[Plane<u8>; 3] {
        &self.history.last().expect("a frame is encoded").planes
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
mod tests {
    use super::super::image::ImagePlane;
    use super::super::screen::{Scene, Screen};
    use super::*;
    use crate::{Decoder, DecoderConfig};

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
        let mut decoder = Decoder::new(DecoderConfig {
            max_frame_pixels: 1 << 28,
            ..DecoderConfig::default()
        });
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
        terminal_is_decoded: Scene::Terminal,
    }

    #[test]
    fn small_quantizers_are_decoded() {
        const SIZE: (usize, usize) = (150, 90);

        for max_quantizer in [1, 2, 20, 60] {
            let mut config = EncoderConfig::new(SIZE.0 as u32, SIZE.1 as u32);
            (config.bitrate, config.max_quantizer) = (100, max_quantizer);
            for scene in [Scene::Typing, Scene::Film, Scene::Scrolling] {
                let mut screen = Screen::new(scene, SIZE.0, SIZE.1);
                let frames = std::iter::repeat_with(|| screen.next_frame()).take(7);
                check(&format!("{} {max_quantizer}", scene.name()), &config, frames);
            }
            // Noise with the largest differences, for the largest coefficients.
            let mut state = 1u32;
            let mut noise = || {
                state = state.wrapping_mul(0x915_F77F).wrapping_add(1);
                if state >> 31 == 0 {
                    0
                } else {
                    255
                }
            };
            let length = SIZE.0 * SIZE.1 * 3 / 2;
            let frames = (0..4).map(|_| (0..length).map(|_| noise()).collect());
            check(&format!("noise {max_quantizer}"), &config, frames);
        }
    }

    /// When only the chroma of a square changes, the rest of its block must stay as good, also in a block of 64x64 that
    /// goes over the edge of the picture.
    #[test]
    fn small_changes_keep_the_quality_at_the_edges() {
        const SIZE: (usize, usize) = (232, 168);
        const LUMA: usize = SIZE.0 * SIZE.1;

        // Noise, which a transform of 64x64 cannot code.
        let mut state = 1u32;
        let mut noise = || {
            state = state.wrapping_mul(0x915_F77F).wrapping_add(1);
            64 + (state >> 25) as u8
        };
        let mut frame: Vec<u8> = (0..LUMA).map(|_| noise()).collect();
        frame.resize(LUMA * 3 / 2, 128);
        let mut config = EncoderConfig::new(SIZE.0 as u32, SIZE.1 as u32);
        config.max_quantizer = 60;
        let mut encoder = Encoder::new(config).unwrap();
        for index in 0..3 {
            for (row, column) in [(70, 40), (40, 110)] {
                frame[LUMA + row * SIZE.0 / 2 + column] = 128 + 60 * index as u8;
            }
            encoder
                .encode(&image(&frame, SIZE.0 as u32, SIZE.1 as u32), FRAME * index, false)
                .unwrap();
            let plane = &encoder.last_planes()[0];
            let rows = frame[..LUMA].chunks_exact(SIZE.0).enumerate();
            let errors = rows.flat_map(|(y, row)| row.iter().zip(plane.row(y)).map(|(a, b)| a.abs_diff(*b)));
            assert!(errors.max() <= Some(16), "frame {index}");
        }
    }

    /// The last picture of a recording is often a key frame, which then stays on the screen.
    #[test]
    fn key_frames_are_as_good_as_the_pictures_before() {
        for (scene, bitrate) in [(Scene::Film, 30), (Scene::Scrolling, 30), (Scene::Dragging, 10)] {
            let (width, height) = (320, 192);
            let mut config = EncoderConfig::new(width, height);
            config.bitrate = bitrate;
            let mut encoder = Encoder::new(config).unwrap();
            let mut screen = Screen::new(scene, width as usize, height as usize);
            let mut last_error = f64::MAX;
            for index in 0..40 {
                let needs_key = index % 10 == 9;
                let data = screen.next_frame();
                encoder
                    .encode(&image(&data, width, height), FRAME * index, needs_key)
                    .unwrap();
                let error = encoder.history.last().unwrap().quality().squared_error;
                // 2 dB.
                let is_good = error < last_error * 1.6;
                assert!(!needs_key || is_good, "{} {index}: {error} {last_error}", scene.name());
                last_error = error;
            }
        }
    }

    /// Colours that follow the brightness take few bytes, in key frames and in the others.
    #[test]
    fn colours_come_from_the_brightness() {
        const SIZE: (usize, usize) = (192, 128);

        // Two pictures of blocks of 2x2 with random values.
        let mut state = 1u32;
        let mut noise = |_| {
            state = state.wrapping_mul(0x915_F77F).wrapping_add(1);
            64 + (state >> 25) as u8
        };
        let blocks = [0, 1].map(|_| (0..SIZE.0 * SIZE.1 / 4).map(&mut noise).collect::<Vec<u8>>());
        let sizes = |colour: fn(u8) -> u8| {
            let mut config = EncoderConfig::new(SIZE.0 as u32, SIZE.1 as u32);
            (config.bitrate, config.max_quantizer) = (100, 60);
            let mut encoder = Encoder::new(config).unwrap();
            [0, 1].map(|index| {
                let blocks = &blocks[index];
                let luma = (0..SIZE.0 * SIZE.1).map(|i| blocks[i / SIZE.0 / 2 * (SIZE.0 / 2) + i % SIZE.0 / 2]);
                let chroma = blocks.iter().chain(blocks).map(|luma| colour(*luma));
                let frame: Vec<u8> = luma.chain(chroma).collect();
                let time = FRAME * index as u32;
                let packet = encoder.encode(&image(&frame, SIZE.0 as u32, SIZE.1 as u32), time, false);
                packet.unwrap().data.len()
            })
        };
        let (gray, coloured) = (sizes(|_| 128), sizes(|luma| luma / 2 + 64));
        for (gray, coloured) in gray.into_iter().zip(coloured) {
            assert!(
                coloured < gray + gray / 4,
                "{coloured} bytes with colours, {gray} without"
            );
        }
    }

    #[test]
    fn tiles_are_decoded() {
        // The second size needs several tiles, also with one thread.
        for (width, height, threads) in [(700, 420, 3), (4200, 40, 1)] {
            let mut config = EncoderConfig::new(width, height);
            config.threads = threads;
            let mut screen = Screen::new(Scene::Dragging, width as usize, height as usize);
            let frames: Vec<_> = std::iter::repeat_with(|| screen.next_frame()).take(4).collect();
            // Large changes, which use the tiles, then small ones.
            let order = [0, 3, 3, 1, 2].map(|index: usize| frames[index].clone());
            check(&format!("{width}x{height}"), &config, order.into_iter());
        }
    }

    #[test]
    fn packets_only_depend_on_the_number_of_tiles() {
        const SIZE: (u32, u32) = (700, 420);

        let packets = |(threads, tile_threads): (usize, Option<usize>)| -> Vec<_> {
            let mut config = EncoderConfig::new(SIZE.0, SIZE.1);
            (config.threads, config.tile_threads) = (threads, tile_threads);
            let mut encoder = Encoder::new(config).unwrap();
            let mut screen = Screen::new(Scene::Dragging, SIZE.0 as usize, SIZE.1 as usize);
            let packet = |index| {
                let time = Duration::from_millis(100 * index as u64);
                let frame = screen.next_frame();
                encoder
                    .encode(&image(&frame, SIZE.0, SIZE.1), time, index == 2)
                    .unwrap()
                    .data
            };
            (0..4).map(packet).collect()
        };
        let [one, two, four] = [1, 2, 4].map(|threads| packets((threads, None)));
        assert!(one != two && two != four);
        assert!(packets((3, None)) == two);
        assert!(packets((16, None)) == four);
        assert!([1, 2, 3, 8].map(|threads| packets((threads, Some(4)))) == [(); 4].map(|()| four.clone()));
        assert!(packets((4, Some(1))) == one);
    }

    #[test]
    #[ignore = "slow without optimizations, and needs 1 GB"]
    fn huge_pictures_are_decoded() {
        let sizes = [(8192u32, 8192u32, 8), (8191, 8189, 1), (16384, 65, 1), (33, 16384, 4)];
        // Real screens, with one thread: some need several tiles because of their width, or of their area.
        let screens = [(4098, 1200, 1), (5120, 1440, 1), (3840, 4320, 1), (7680, 2160, 1)];
        for (width, height, threads) in sizes.into_iter().chain(screens) {
            let mut config = EncoderConfig::new(width, height);
            (config.threads, config.bitrate) = (threads, 20_000);
            // A gradient with marks, then the same one that moves, then flat areas.
            let picture = |motion: usize| -> Vec<u8> {
                let plane = |width: u32, height: u32| {
                    let samples = move |index: usize| {
                        let (x, y) = (index % width as usize + motion, index / width as usize);
                        (x / 64 + y / 32 + if x * y % 101 == 3 { 90 } else { 0 }) as u8
                    };
                    (0..(width * height) as usize).map(samples)
                };
                let chroma = (width.div_ceil(2), height.div_ceil(2));
                let planes = plane(width, height).chain(plane(chroma.0, chroma.1));
                planes.chain(plane(chroma.0, chroma.1)).collect()
            };
            let flat = vec![90; picture(0).len()];
            let frames = [picture(0), picture(0), picture(24), flat];
            check(&format!("{width}x{height}"), &config, frames.into_iter());
        }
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
