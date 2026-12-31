use xmf_webm::{BlockAddition, Track};

use crate::rewrite::LAYER_ID;
use crate::{Picture, VideoCodec, VideoDecoder};

/// Removes the transparency from the description of a video.
pub(super) fn remove_layer(track: &mut Track) {
    if let Some(video) = track.video_settings_mut() {
        video.has_alpha = false;
    }
    if track.max_block_addition_id <= LAYER_ID {
        track.max_block_addition_id = 0;
    }
    track
        .block_addition_mappings
        .retain(|mapping| mapping.id != Some(LAYER_ID));
}

/// Looks for transparent pixels in the layers of a video, one after the other. They are a video of their own, whose luma is 255 where
/// the pictures are opaque.
pub(super) struct LayerReader {
    decoder: VideoDecoder,
}

impl LayerReader {
    pub(super) fn new(codec: VideoCodec) -> Self {
        Self {
            decoder: VideoDecoder::new(codec, 1),
        }
    }

    /// Reads the layer of the next picture. Returns whether it is opaque: this is not known if it cannot be decoded.
    pub(super) fn is_opaque(&mut self, layer: &BlockAddition, time_ns: u64) -> bool {
        self.decoder.decode(&layer.data, time_ns).is_ok() && self.are_next_opaque()
    }

    /// Reads what the decoder still has.
    pub(super) fn is_end_opaque(&mut self) -> bool {
        self.decoder.flush();
        self.are_next_opaque()
    }

    fn are_next_opaque(&mut self) -> bool {
        let mut are_opaque = true;
        while let Some(picture) = self.decoder.next_picture() {
            are_opaque &= is_opaque(&picture);
        }
        are_opaque
    }
}

/// Tells whether nobody can see that a picture is transparent.
///
/// Encoders do not keep 255 everywhere: in recordings of an opaque canvas by Chromium, samples go down to 246, and the averages of the
/// blocks to 252.
fn is_opaque(layer: &Picture<'_>) -> bool {
    const BLOCK: usize = 8;
    const MIN_SAMPLE: u8 = 239;
    const MIN_AVERAGE: usize = 250;

    let (width, height) = (layer.width as usize, layer.height as usize);
    let plane = &layer.planes[0];
    let rows: Vec<&[u8]> = plane
        .data
        .chunks(plane.stride.max(1))
        .take(height)
        .filter_map(|row| row.get(..width))
        .collect();
    layer.bit_depth == 8
        && rows.len() == height
        && rows.iter().all(|row| row.iter().all(|sample| *sample >= MIN_SAMPLE))
        && rows.chunks(BLOCK).all(|rows| {
            (0..width).step_by(BLOCK).all(|left| {
                let columns = left..width.min(left + BLOCK);
                let samples = rows.iter().flat_map(|row| &row[columns.clone()]);
                let sum: usize = samples.map(|sample| usize::from(*sample)).sum();
                sum >= MIN_AVERAGE * rows.len() * columns.len()
            })
        })
}

#[cfg(test)]
mod tests {
    use xmf_color::{ChromaFormat, Plane};

    use super::*;
    use crate::Colors;

    #[test]
    fn faint_noise_is_opaque() {
        const SIZE: (u32, u32) = (61, 47);
        const STRIDE: usize = 64;
        let is_opaque = |change: &dyn Fn(&mut [u8])| {
            let mut luma = vec![255; STRIDE * SIZE.1 as usize];
            change(&mut luma);
            let chroma = vec![128; STRIDE * SIZE.1 as usize];
            is_opaque(&Picture {
                width: SIZE.0,
                height: SIZE.1,
                bit_depth: 8,
                chroma: ChromaFormat::I420,
                colors: Colors::SCREEN,
                time_ns: 0,
                planes: [&luma, &chroma, &chroma].map(|data| Plane { data, stride: STRIDE }),
                alpha: None,
            })
        };
        assert!(is_opaque(&|_| {}));
        assert!(is_opaque(&|luma| luma.fill(251)));
        assert!(is_opaque(&|luma| luma[STRIDE * 20 + 30] = 246));
        // What is beside the picture does not matter.
        assert!(is_opaque(&|luma| luma[STRIDE * 20 + 62] = 0));
        assert!(!is_opaque(&|luma| luma[STRIDE * 20 + 30] = 230));
        assert!(!is_opaque(&|luma| luma.fill(248)));
        // The last block is smaller.
        assert!(!is_opaque(&|luma| luma[STRIDE * 46 + 60] = 0));
        assert!(!is_opaque(&|luma| {
            for row in luma.chunks_mut(STRIDE).skip(40) {
                row[56..61].fill(245);
            }
        }));
    }
}
