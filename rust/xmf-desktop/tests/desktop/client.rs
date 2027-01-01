//! A client that decodes and draws the packets, and checks that it could draw them in another way.

use xmf_desktop::{Colors, Encoder, Joiner, MainChroma, PacketInfo, Rect, Surface, View};
use xmf_h264::{Decoder, DecoderConfig, Frame};

use crate::scenes::{Desktop, PIXEL};

const BLOCK: usize = 16;

pub(crate) struct Client {
    size: [usize; 2],
    decoder: Decoder,
    /// Whether it starts at a refresh, and has no right picture yet.
    pub(crate) starts_late: bool,
    joiner: Joiner,
    pub(crate) pixels: Vec<u8>,
    /// The last main picture, and the one that the client drew: each area only has what its packet said.
    main: Option<Frame>,
    drawn: Vec<Vec<u8>>,
    /// What came with the last image.
    pub(crate) views: Vec<View>,
    pub(crate) areas: Vec<Rect>,
    pub(crate) bytes: usize,
    pub(crate) has_key_frame: bool,
}

impl Client {
    pub(crate) fn new(colors: Colors, size: [usize; 2]) -> Self {
        let config = DecoderConfig {
            low_delay: true,
            ..DecoderConfig::default()
        };
        Self {
            size,
            decoder: Decoder::new(config),
            starts_late: false,
            joiner: Joiner::new(colors, MainChroma::Detect),
            pixels: vec![0; size[0] * size[1] * PIXEL],
            main: None,
            drawn: Vec::new(),
            views: Vec::new(),
            areas: Vec::new(),
            bytes: 0,
            has_key_frame: false,
        }
    }

    /// Takes the packets of an image.
    pub(crate) fn update(&mut self, encoder: &mut Encoder) {
        self.views.clear();
        self.areas.clear();
        (self.bytes, self.has_key_frame) = (0, false);
        while let Some(packet) = encoder.next_packet() {
            self.decoder.decode(packet.data).expect("the packet is right");
            let Some(frame) = self.decoder.next_frame() else {
                assert!(self.starts_late, "each packet has a picture");
                continue;
            };
            assert!(self.decoder.next_frame().is_none());
            let info = PacketInfo::new(packet.data);
            assert!(info.has_picture && info.is_key_frame == packet.is_key_frame);
            if packet.is_key_frame {
                let [y, ..] = frame.coded_planes();
                let size = (y.width() as usize, y.height() as usize);
                assert_eq!(info.coded_size, Some(size));
            }
            let [width, height] = self.size;
            let whole = [Rect {
                x: 0,
                y: 0,
                width,
                height,
            }];
            let starts_late = std::mem::take(&mut self.starts_late);
            let areas = if starts_late { &whole } else { packet.areas };
            self.check_areas(packet.view, &frame, areas);
            self.joiner.take_frame(packet.view, &frame);
            let surface = Surface {
                data: &mut self.pixels,
                stride: self.size[0] * PIXEL,
                width: self.size[0],
                height: self.size[1],
            };
            self.joiner
                .draw(packet.view, surface, areas)
                .expect("the areas are right");
            self.views.push(packet.view);
            self.areas.extend(areas);
            self.bytes += packet.data.len();
            self.has_key_frame |= packet.is_key_frame;
        }
    }

    fn check_areas(&mut self, view: View, frame: &Frame, areas: &[Rect]) {
        let [width, height] = self.size;
        let mut covered = vec![false; width.div_ceil(BLOCK) * height.div_ceil(BLOCK)];
        for area in areas {
            assert!(area.x + area.width <= width && area.y + area.height <= height);
            assert!(area.width > 0 && area.height > 0);
            for y in (area.y..area.y + area.height).step_by(BLOCK) {
                for x in (area.x..area.x + area.width).step_by(BLOCK) {
                    let block = &mut covered[y / BLOCK * width.div_ceil(BLOCK) + x / BLOCK];
                    assert!(!*block, "the areas overlap");
                    *block = true;
                }
            }
        }
        // A client can keep what it drew instead of the picture. Both must be the same where it puts the views together.
        if view == View::Main {
            self.main = Some(frame.clone());
        }
        let planes = self.main.as_ref().expect("the main picture is first").coded_planes();
        if self.drawn.is_empty() {
            self.drawn = planes
                .iter()
                .map(|plane| vec![0; plane.rows().map(<[u8]>::len).sum()])
                .collect();
        }
        for (p, (plane, drawn)) in planes.iter().zip(&mut self.drawn).enumerate() {
            let half = usize::from(p > 0);
            let stride = plane.width() as usize;
            for area in areas {
                let end = |end: usize, len: u32| end.div_ceil(1 << half).min(len as usize);
                let columns = area.x >> half..end(area.x + area.width, plane.width());
                let rows = area.y >> half..end(area.y + area.height, plane.height());
                for (y, row) in plane.rows().enumerate().skip(rows.start).take(rows.len()) {
                    let drawn = &mut drawn[y * stride..][columns.clone()];
                    if view == View::Main {
                        drawn.copy_from_slice(&row[columns.clone()]);
                    } else {
                        assert!(*drawn == row[columns.clone()], "the client has another main picture");
                    }
                }
            }
        }
    }

    /// Peak signal-to-noise ratio of B, G and R, in decibels.
    pub(crate) fn quality(&self, desktop: &Desktop) -> f64 {
        let pixels = self.pixels.chunks_exact(PIXEL).zip(desktop.data.chunks_exact(PIXEL));
        let errors: u32 = pixels
            .flat_map(|(a, b)| a.iter().zip(b).take(3))
            .map(|(a, b)| u32::from(a.abs_diff(*b)).pow(2))
            .sum();
        let count = u32::try_from(desktop.width * desktop.height * 3).expect("the image is small");
        10.0 * (255.0f64.powi(2) * f64::from(count) / f64::from(errors.max(1))).log10()
    }
}
