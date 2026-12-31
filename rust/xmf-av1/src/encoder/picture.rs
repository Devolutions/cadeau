//! Single pictures, for AVIF files.

use super::analysis::{Analysis, Pictures};
use super::changes::Changes;
use super::coding::Results;
use super::config::EncoderConfig;
use super::error::{ConfigError, EncodeError};
use super::frame::{encode_tiles, filter_level, finish_picture, tile_cuts};
use super::headers::{picture_header, picture_sequence_header};
use super::image::{Image, Source};
use super::tile::FrameInput;
use super::units::{set_size_bytes, write_frame, write_unit, UnitKind};
use crate::bits::BitWriter;
use crate::block::FrameInfo;
use crate::entropy::Cdfs;
use crate::header::{REFS_PER_FRAME, REF_SLOTS};

/// Settings of [`encode_picture`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PictureConfig {
    /// From 0, for the smallest files, to 100, for the best pictures. These still have small differences.
    ///
    /// The differences are about those of a WebP file with the same quality.
    pub quality: u8,
    /// See [`EncoderConfig::matrix_coefficients`]. Gray pictures do not use it.
    pub matrix_coefficients: u8,
    /// See [`EncoderConfig::is_full_range`].
    pub is_full_range: bool,
    /// Number of threads, the calling thread included, from 1 to 64. See [`EncoderConfig::threads`].
    pub threads: usize,
}

impl PictureConfig {
    /// Settings with this quality: BT.601, full range and one thread.
    pub fn new(quality: u8) -> Self {
        Self {
            quality,
            matrix_coefficients: 6,
            is_full_range: true,
            threads: 1,
        }
    }

    /// Returns the quantizer: `base_q_idx` of the specification.
    fn quantizer(&self) -> Result<u8, ConfigError> {
        /// Quantizers of some qualities, with about the errors of WebP and JPEG on photos and screens. The other ones are
        /// on lines between them.
        const POINTS: [(u8, u8); 7] = [
            (0, 230),
            (10, 185),
            (30, 158),
            (50, 140),
            (75, 118),
            (90, 60),
            (100, 10),
        ];

        let after = POINTS.iter().position(|point| self.quality <= point.0);
        let after = after.ok_or(ConfigError::OutOfRange("quality"))?.max(1);
        let (from, to) = (POINTS[after - 1], POINTS[after]);
        let part = u32::from(self.quality - from.0) * u32::from(from.1 - to.1) / u32::from(to.0 - from.0);
        Ok(from.1 - part as u8)
    }
}

/// Encodes a single picture. The result is what an AVIF file stores: the sequence header, then the frame.
///
/// [`Image::gray`] is for the transparency, which is a gray picture of its own.
///
/// # Errors
///
/// Returns an error if a setting or the size is out of its range, or if there is not enough memory. The sides are at most
/// 16384 pixels.
pub fn encode_picture(image: &Image<'_>, config: &PictureConfig) -> Result<Vec<u8>, EncodeError> {
    encode(image, config, config.quantizer()?, None)
}

/// Encodes with a quantizer. Also makes the picture of the decoder, when there is a place for it.
fn encode(
    image: &Image<'_>,
    config: &PictureConfig,
    quantizer: u8,
    decoded: Option<&mut Results>,
) -> Result<Vec<u8>, EncodeError> {
    let config = EncoderConfig {
        bitrate: 1,
        matrix_coefficients: config.matrix_coefficients,
        is_full_range: config.is_full_range,
        threads: config.threads,
        ..EncoderConfig::new(image.width(), image.height())
    };
    config.check()?;
    let sequence = picture_sequence_header(&config, image.is_gray());
    let size = (config.width as usize, config.height as usize);
    let mut source = Source::new(size.0, size.1, sequence.colour.plane_count())?;
    source.copy_from(image);
    let source = source.view();
    let mut changes = Changes::default();
    changes.set_all(source.width, source.height)?;
    let pictures = Pictures {
        source,
        previous: None,
        changes: &changes,
        moves: &[],
        older: &[],
    };
    let mut analysis = Analysis::default();
    let residuals = analysis.run(&pictures, config.threads)?;

    let filter_level = filter_level(quantizer, &analysis, &residuals);
    let cuts = tile_cuts(config.threads, changes.count());
    let mut header = picture_header(&config, quantizer, filter_level, cuts);
    let info = FrameInfo::new(&sequence, &header, None, None, [false; REFS_PER_FRAME]);
    let input = FrameInput {
        pictures,
        analysis: &analysis,
        qualities: Default::default(),
        is_single: true,
    };
    let cdfs = Cdfs::new(quantizer);
    let mut memory = Vec::new();
    let mut tiles = encode_tiles(&info, &Default::default(), &input, &cdfs, config.threads, &mut memory)?;
    if let Some(results) = decoded {
        finish_picture(&info, &mut tiles, results, config.threads)?;
    }

    let mut data = Vec::new();
    let mut w = BitWriter::new();
    sequence.write(&mut w);
    write_unit(UnitKind::SequenceHeader, &w.finish_with_trailing_bits(), &mut data);
    let tiles: Vec<_> = tiles.iter().map(|tile| &tile.memory.data[..]).collect();
    set_size_bytes(&mut header.tiles, &tiles);
    let mut w = BitWriter::new();
    let references: [_; REF_SLOTS] = Default::default();
    header.write(&mut w, &sequence, &references);
    write_frame(w, &header.tiles, &tiles, &mut data)?;
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::super::image::ImagePlane;
    use super::super::screen::{Scene, Screen};
    use super::*;
    use crate::{ChromaFormat, ColorRange, Decoder, DecoderConfig};

    /// An image from the planes of an I420 picture, which follow each other.
    fn image(data: &[u8], width: u32, height: u32, is_gray: bool) -> Image<'_> {
        let (columns, rows) = (width as usize, height as usize);
        let (y, chroma) = data.split_at(columns * rows);
        let stride = columns.div_ceil(2);
        let (u, v) = chroma.split_at(stride * rows.div_ceil(2));
        let [y, u, v] = [(y, columns), (u, stride), (v, stride)].map(|(data, stride)| ImagePlane { data, stride });
        if is_gray {
            Image::gray(width, height, y).unwrap()
        } else {
            Image::new(width, height, [y, u, v]).unwrap()
        }
    }

    /// Checks that the decoder gets the same samples as the encoder. Returns the size of the file, and the squared error
    /// of luma.
    fn check(name: &str, image: &Image<'_>, config: &PictureConfig, quantizer: u8) -> (usize, u64) {
        let mut own = Results::default();
        let data = encode(image, config, quantizer, Some(&mut own)).unwrap();
        assert_eq!(encode(image, config, quantizer, None).as_ref(), Ok(&data), "{name}");
        let mut decoder = Decoder::new(DecoderConfig {
            max_frame_pixels: 1 << 28,
            ..DecoderConfig::default()
        });
        if let Err(error) = decoder.decode(&data) {
            panic!("{name}: {error}");
        }
        let frame = decoder.next_frame().expect("there is a frame");
        assert_eq!(frame.chroma_format() == ChromaFormat::Monochrome, image.is_gray());
        assert_eq!(frame.color_range() == ColorRange::Full, config.is_full_range);
        for (plane, (decoded, own)) in frame.planes().iter().zip(&own.planes).enumerate() {
            if plane > 0 && image.is_gray() {
                assert_eq!(decoded.height(), 0, "{name}");
                continue;
            }
            for (y, row) in decoded.rows().enumerate() {
                assert!(row == own.row(y), "{name}, plane {plane}, row {y}");
            }
        }
        assert!(decoder.next_frame().is_none());

        let source = Source::new(image.width() as usize, image.height() as usize, 1).map(|mut source| {
            source.copy_from(image);
            source
        });
        let (source, width) = (source.unwrap(), image.width() as usize);
        let error = (0..image.height() as usize).map(|y| {
            let pairs = source.plane(0).row(y, width).iter().zip(own.planes[0].row(y));
            pairs.map(|(a, b)| u64::from(a.abs_diff(*b)).pow(2)).sum::<u64>()
        });
        (data.len(), error.sum())
    }

    #[test]
    fn pictures_are_decoded() {
        for (width, height, threads) in [
            (1, 1, 1),
            (2, 3, 1),
            (65, 17, 1),
            (299, 187, 1),
            (500, 420, 4),
            (4200, 40, 1),
        ] {
            for scene in [Scene::Typing, Scene::Film] {
                let data = Screen::new(scene, width as usize, height as usize).next_frame();
                for (quantizer, is_gray) in [1, 8, 60, 130, 255].into_iter().flat_map(|q| [(q, false), (q, true)]) {
                    let mut config = PictureConfig::new(50);
                    (config.threads, config.is_full_range) = (threads, quantizer != 60);
                    let name = format!("{} {width}x{height} {quantizer} {is_gray}", scene.name());
                    check(&name, &image(&data, width, height, is_gray), &config, quantizer);
                }
            }
        }
    }

    #[test]
    fn higher_qualities_are_larger_and_better() {
        const SIZE: (u32, u32) = (320, 200);

        for scene in [Scene::Film, Scene::Dragging] {
            let data = Screen::new(scene, SIZE.0 as usize, SIZE.1 as usize).next_frame();
            for is_gray in [false, true] {
                let image = image(&data, SIZE.0, SIZE.1, is_gray);
                let results = [0, 50, 90, 100].map(|quality| {
                    let config = PictureConfig::new(quality);
                    check(scene.name(), &image, &config, config.quantizer().unwrap())
                });
                assert!(results.is_sorted_by(|a, b| a.0 < b.0 && a.1 >= b.1), "{results:?}");
            }
        }
    }

    #[test]
    fn each_quality_has_its_quantizer() {
        let quantizers: Vec<_> = (0..=100)
            .map(|quality| PictureConfig::new(quality).quantizer().unwrap())
            .collect();
        assert!(quantizers.is_sorted_by(|a, b| a >= b), "{quantizers:?}");
        assert!(quantizers[100] > 0);
    }

    #[test]
    fn wrong_settings_are_errors() {
        let data = vec![0; 1 << 17];
        let plane = ImagePlane {
            data: &data,
            stride: 1 << 16,
        };
        let image = |width| Image::gray(width, 2, plane).unwrap();
        let encode = |width, config: PictureConfig| encode_picture(&image(width), &config).err();
        let error = |setting| Some(EncodeError::OutOfRange(setting));
        let config = PictureConfig::new(75);
        assert_eq!(encode(20, config.clone()), None);
        assert_eq!(encode(20, PictureConfig::new(101)), error("quality"));
        assert_eq!(encode(16385, config.clone()), error("size"));
        let threads = 0;
        assert_eq!(encode(20, PictureConfig { threads, ..config }), error("threads"));
        let matrix_coefficients = 0;
        let config = PictureConfig {
            matrix_coefficients,
            ..config
        };
        assert_eq!(encode(20, config), error("matrix coefficients"));
    }

    #[test]
    #[ignore = "slow without optimizations, and needs 1 GB"]
    fn huge_pictures_are_decoded() {
        for (width, height, threads) in [(8192u32, 8191u32, 8), (16384, 65, 1), (33, 16384, 4), (16384, 8000, 4)] {
            let samples = (0..(width * height) as usize).map(|index| {
                let (x, y) = (index % width as usize, index / width as usize);
                (x / 64 + y / 32 + if x * y % 101 == 3 { 90 } else { 0 }) as u8
            });
            let mut data: Vec<u8> = samples.collect();
            data.resize(data.len() + 2 * (width.div_ceil(2) * height.div_ceil(2)) as usize, 100);
            for is_gray in [false, true] {
                let mut config = PictureConfig::new(75);
                config.threads = threads;
                let image = image(&data, width, height, is_gray);
                check(&format!("{width}x{height}"), &image, &config, 112);
            }
        }
    }
}
