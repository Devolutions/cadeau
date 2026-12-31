//! Checksums of what the crates make from made-up pictures. They must be the same everywhere.

use core::fmt::Write as _;
use core::time::Duration;

use xmf_xpp::{Plane, PlaneMut, Size};

use crate::pictures::{hide_outside_of_disc, Content};
use crate::pixels::{PixelFormat, YuvPicture};
use crate::{Codec, EncoderOptions, Picture, Transparency, WebmDecoder, WebmEncoder};

const PICTURES: usize = 10;

/// FNV-1a.
struct Checksum(u64);

impl Checksum {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn add(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
        }
    }

    fn add_words(&mut self, words: &[i16]) {
        for word in words {
            self.add(&word.to_le_bytes());
        }
    }
}

/// The names of the groups of checks, for [`run`].
pub fn groups() -> Vec<String> {
    let mut groups = vec!["pixels".to_owned()];
    #[cfg(feature = "image")]
    groups.push("files".to_owned());
    for (codec, speeds) in [("vp8", &[4, 8, 16][..]), ("vp9", &[4, 6, 9])] {
        for speed in speeds {
            groups.push(format!("{codec} {speed}"));
        }
    }
    // The last ones, so that the others keep their lines.
    groups.extend(["vp8", "vp9"].map(|codec| format!("transparent {codec}")));
    groups
}

/// Returns a line for each check of a group, with its name and its checksum. A name that does not exist gives nothing.
pub fn run(group: &str) -> String {
    let mut lines = String::new();
    let mut add = |name: &str, checksum: &Checksum| {
        writeln!(lines, "{name}: {:016x}", checksum.0).expect("a string has no errors");
    };
    match group.split_once(' ') {
        None if group == "pixels" => check_pixels(&mut add),
        #[cfg(feature = "image")]
        None if group == "files" => check_files(&mut add),
        Some((first, second)) => {
            let is_transparent = first == "transparent";
            let codec = match if is_transparent { second } else { first } {
                "vp8" => Codec::Vp8,
                "vp9" => Codec::Vp9,
                _ => return lines,
            };
            if is_transparent {
                check_transparency(group, codec, &mut add);
            } else if let Ok(speed) = second.parse() {
                check_codec(group, codec, speed, &mut add);
            }
        }
        _ => {}
    }
    lines
}

fn check_codec(group: &str, codec: Codec, speed: u8, add: &mut dyn FnMut(&str, &Checksum)) {
    for content in Content::ALL {
        for (width, height, bitrate) in [(16u32, 16u32, None), (333, 201, None), (640, 368, Some(3000))] {
            let mut options = EncoderOptions::new(codec, width, height);
            options.speed = Some(speed);
            options.bitrate = bitrate;
            let mut encoder = WebmEncoder::new(&options, || Duration::ZERO).expect("the options are valid");
            for time in 0..PICTURES {
                let pixels = content.picture(width as usize, height as usize, time);
                encoder
                    .add_picture(&pixels, PixelFormat::Bgra, 40 * time as u64, 40)
                    .expect("the picture is valid");
            }
            let file = encoder.finish().expect("there are pictures");
            add_recording(&format!("{group} {} {width}x{height}", content.name()), file, add);
        }
    }
}

fn check_transparency(group: &str, codec: Codec, add: &mut dyn FnMut(&str, &Checksum)) {
    let (width, height) = (333, 201);
    for (transparency, name) in [(Transparency::KeepColors, "keep"), (Transparency::FlatColors, "flat")] {
        let mut options = EncoderOptions::new(codec, width, height);
        (options.speed, options.transparency) = (Some(4), Some(transparency));
        let mut encoder = WebmEncoder::new(&options, || Duration::ZERO).expect("the options are valid");
        for time in 0..PICTURES {
            let mut pixels = Content::Desktop.picture(width as usize, height as usize, time);
            hide_outside_of_disc(&mut pixels, width as usize, height as usize, time);
            encoder
                .add_picture(&pixels, PixelFormat::Bgra, 40 * time as u64, 40)
                .expect("the picture is valid");
        }
        let file = encoder.finish().expect("there are pictures");
        add_recording(&format!("{group} {name} {width}x{height}"), file, add);
    }
}

/// Adds the checksums of a file and of its pictures.
fn add_recording(name: &str, file: Vec<u8>, add: &mut dyn FnMut(&str, &Checksum)) {
    let mut checksum = Checksum::new();
    checksum.add(&file);
    add(&format!("{name} file of {} bytes", file.len()), &checksum);

    let mut decoder = WebmDecoder::new(file).expect("the file is valid");
    let (mut checksum, mut count) = (Checksum::new(), 0);
    let mut picture = Picture::default();
    while decoder
        .next_picture(PixelFormat::Rgba, &mut picture)
        .expect("the file is valid")
    {
        checksum.add(&picture.pixels);
        checksum.add(&picture.timestamp.to_le_bytes());
        count += 1;
    }
    add(&format!("{name} {count} pictures"), &checksum);
}

/// Noise with all values of alpha, so that the vectors and the ends of the rows are checked with all colors.
fn random_pixels(size: Size) -> Vec<u8> {
    let mut state = 0x1234_5678u32;
    let random = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state.to_le_bytes()
    };
    core::iter::repeat_with(random)
        .take(size.width * size.height)
        .flatten()
        .collect()
}

fn check_pixels(add: &mut dyn FnMut(&str, &Checksum)) {
    for (width, height) in [(1, 1), (7, 3), (64, 64), (333, 201), (1280, 720)] {
        let size = Size { width, height };
        let mut functions = Functions::new(size, random_pixels(size));
        for name in Functions::NAMES {
            functions.run(name);
            let mut checksum = Checksum::new();
            functions.add_results(&mut checksum);
            add(&format!("{name} {width}x{height}"), &checksum);
        }
    }
}

#[cfg(feature = "image")]
fn check_files(add: &mut dyn FnMut(&str, &Checksum)) {
    use xmf_image::{Image, ImageFormat, ImageView};

    for content in Content::ALL {
        let pixels = content.picture(333, 201, 0);
        let view = ImageView::new(&pixels, 333, 201, 4 * 333).expect("the picture is valid");
        for (format, name) in [(ImageFormat::Png, "png"), (ImageFormat::Bmp, "bmp")] {
            let file = view.encode(format).expect("the picture is small");
            let mut checksum = Checksum::new();
            checksum.add(&file);
            add(
                &format!("{name} {} file of {} bytes", content.name(), file.len()),
                &checksum,
            );
            let image = Image::decode(&file, format).expect("the file is valid");
            assert!(image.data() == pixels, "{name} files do not lose anything");
        }
    }
}

/// The functions on pixels, with memory for their results. The measurements use them too.
pub(crate) struct Functions {
    size: Size,
    stride: isize,
    /// `source` with the rows of the bottom half changed.
    changed: Vec<u8>,
    source: Vec<u8>,
    /// Another copy of `source`.
    same: Vec<u8>,
    pixels: Vec<u8>,
    bytes: [Vec<u8>; 3],
    words: [Vec<i16>; 3],
    yuv: YuvPicture,
    area: Option<xmf_xpp::Rect>,
}

impl Functions {
    pub(crate) const NAMES: [&'static str; 16] = [
        "copy",
        "move",
        "compare equal",
        "compare changed",
        "bgra to ycbcr420",
        "ycbcr420 to bgra",
        "bgra to ycocg420",
        "ycocg420 to bgra",
        "bgra to ycocg",
        "ycocg to bgra",
        "bgra to a710",
        "a710 to bgra",
        "multiply alpha",
        "unmultiply alpha",
        "swap red and blue",
        "rgba to ycbcr420",
    ];

    pub(crate) fn new(size: Size, source: Vec<u8>) -> Self {
        let samples = size.width * size.height;
        let [width, height] = [size.width, size.height].map(|size| u32::try_from(size).expect("the picture is small"));
        let mut changed = source.clone();
        for byte in &mut changed[4 * size.width * (size.height / 2)..] {
            *byte ^= 1;
        }
        Self {
            size,
            stride: isize::try_from(4 * size.width).expect("a row fits in memory"),
            changed,
            pixels: source.clone(),
            same: source.clone(),
            source,
            bytes: [samples; 3].map(|len| vec![0; len]),
            words: [samples; 3].map(|len| vec![0; len]),
            yuv: YuvPicture::new(width, height).expect("the picture is small"),
            area: None,
        }
    }

    /// Runs a function. The conversions to BGRA use the results of the last conversion in the other direction.
    pub(crate) fn run(&mut self, name: &str) {
        let (size, stride) = (self.size, self.stride);
        let width = isize::try_from(size.width).expect("a row fits in memory");
        let half = (width + 1) / 2;
        let source = Plane::new(&self.source, stride);
        let mut pixels = PlaneMut::new(&mut self.pixels, stride);
        let [a, b, c] = &mut self.words;
        let mut words = [a, b, c].map(|plane| PlaneMut::new(plane, width));
        let [y, u, v] = &mut self.bytes;
        let valid = "the planes have this size";
        match name {
            "copy" => xmf_xpp::copy_rect(source, &mut pixels, size).expect(valid),
            // Scrolls up by a row.
            "move" => {
                let size = Size {
                    height: size.height - 1,
                    ..size
                };
                let below = 4 * size.width;
                xmf_xpp::move_rect(&mut self.pixels, stride, below, 0, size).expect(valid);
            }
            "compare equal" => {
                self.area = xmf_xpp::compare32(source, Plane::new(&self.same, stride), size).expect(valid);
            }
            "compare changed" => {
                self.area = xmf_xpp::compare32(source, Plane::new(&self.changed, stride), size).expect(valid);
            }
            "bgra to ycbcr420" | "ycbcr420 to bgra" => {
                use xmf_color::{Plane, PlaneMut, Yuv420, Yuv420Mut};
                let (stride, half) = (4 * size.width, size.width.div_ceil(2));
                if name == "bgra to ycbcr420" {
                    let plane = |data, stride| PlaneMut { data, stride };
                    let mut planes = Yuv420Mut {
                        y: plane(y, size.width),
                        u: plane(u, half),
                        v: plane(v, half),
                    };
                    let source = Plane {
                        data: &self.source,
                        stride,
                    };
                    xmf_color::bgra_to_yuv420(source, &mut planes, size).expect(valid);
                } else {
                    let plane = |data, stride| Plane { data, stride };
                    let planes = Yuv420 {
                        y: plane(y, size.width),
                        u: plane(u, half),
                        v: plane(v, half),
                    };
                    let mut pixels = PlaneMut {
                        data: &mut self.pixels,
                        stride,
                    };
                    xmf_color::yuv420_to_bgra(planes, &mut pixels, size).expect(valid);
                }
            }
            "rgba to ycbcr420" => {
                self.yuv.set(&self.source, PixelFormat::Rgba).expect(valid);
            }
            "bgra to ycocg420" => {
                let mut planes = [PlaneMut::new(y, width), PlaneMut::new(u, half), PlaneMut::new(v, half)];
                xmf_xpp::bgra_to_ycocg420(source, &mut planes, size).expect(valid);
            }
            "ycocg420 to bgra" => {
                let planes = [Plane::new(y, width), Plane::new(u, half), Plane::new(v, half)];
                xmf_xpp::ycocg420_to_bgra(planes, &mut pixels, size).expect(valid);
            }
            "bgra to ycocg" => xmf_xpp::bgra_to_ycocg(source, &mut words, size).expect(valid),
            "bgra to a710" => xmf_xpp::bgra_to_a710(source, &mut words, size).expect(valid),
            "ycocg to bgra" | "a710 to bgra" => {
                let [a, b, c] = &self.words;
                let planes = [a, b, c].map(|plane| Plane::new(&plane[..], width));
                if name == "ycocg to bgra" {
                    xmf_xpp::ycocg_to_bgra(planes, &mut pixels, size).expect(valid);
                } else {
                    xmf_xpp::a710_to_bgra(planes, &mut pixels, size).expect(valid);
                }
            }
            "multiply alpha" => xmf_xpp::multiply_alpha(source, &mut pixels, size).expect(valid),
            "unmultiply alpha" => xmf_xpp::unmultiply_alpha(source, &mut pixels, size).expect(valid),
            "swap red and blue" => crate::pixels::swap_red_blue(&mut self.pixels),
            _ => unreachable!("no function has the name {name}"),
        }
    }

    fn add_results(&self, checksum: &mut Checksum) {
        checksum.add(&self.pixels);
        self.bytes.iter().for_each(|plane| checksum.add(plane));
        self.yuv.planes().iter().for_each(|(plane, _)| checksum.add(plane));
        self.words.iter().for_each(|plane| checksum.add_words(plane));
        if let Some(area) = self.area {
            for value in [area.x, area.y, area.width, area.height] {
                checksum.add(&(value as u64).to_le_bytes());
            }
        }
    }
}
