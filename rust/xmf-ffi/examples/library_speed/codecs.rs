//! The codecs of pictures and of sound.

// Each object is used with the functions of its library, until it is dropped.
#![allow(clippy::undocumented_unsafe_blocks)]
#![allow(clippy::multiple_unsafe_ops_per_block)]

use core::ffi::{c_int, c_uint};
use core::mem::size_of;
use core::ptr;
use std::ffi::CString;

use xmf_ffi::*;

use crate::files::{self, Buffer, Packet, TempDir};
use crate::library::Functions;
use crate::measure::{Case, Work};
use crate::pictures::Content;

const WIDTH: u32 = 1280;
const HEIGHT: u32 = 720;
const PICTURES: usize = 16;
/// Milliseconds between two pictures.
const INTERVAL: usize = 100;
const CONTENTS: [Content; 2] = [Content::Desktop, Content::Film];

/// `XmfRecorderCodec`
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
enum Codec {
    Vp8 = 0,
    Vp9 = 1,
    Av1 = 2,
    H264 = 3,
}

impl Codec {
    fn name(self) -> &'static str {
        match self {
            Self::Vp8 => "VP8",
            Self::Vp9 => "VP9",
            Self::Av1 => "AV1",
            Self::H264 => "H.264",
        }
    }

    /// `XmfVideoCodec`
    fn decoder(self) -> u32 {
        match self {
            Self::Vp8 => 1,
            Self::Vp9 => 2,
            Self::Av1 => 3,
            Self::H264 => 10,
        }
    }

    /// `XmfVpxCodecType`
    fn vpx(self) -> c_int {
        c_int::from(self == Self::Vp9)
    }
}

/// A recording, whose content goes to a buffer or to a file.
struct Recorder {
    library: Functions,
    raw: *mut XmfRecorder,
    buffer: Option<Buffer>,
    is_ready: bool,
}

impl Recorder {
    fn new(library: &Functions, codec: Codec, size: (u32, u32), file: Option<&CString>) -> Option<Self> {
        let library = *library;
        let mut recorder = Self {
            library,
            raw: unsafe { library.new_recorder?() },
            buffer: None,
            is_ready: false,
        };
        let raw = recorder.raw;
        unsafe {
            library.set_frame_size?(raw, size.0, size.1);
            library.set_frame_rate?(raw, 10);
            library.set_quality?(raw, 8);
            library.set_time?(raw, 0);
        }
        // The original library only has VP8, and no function to choose.
        if codec != Codec::Vp8 && !unsafe { library.set_codec?(raw, codec as u32) } {
            return None;
        }
        if let Some(file) = file {
            unsafe { library.set_file_name?(raw, file.as_ptr()) };
        } else {
            let buffer = Buffer::new(&library)?;
            unsafe { library.set_buffer?(raw, buffer.raw) };
            recorder.buffer = Some(buffer);
        }
        Some(recorder)
    }

    fn start(mut self) -> Option<Self> {
        self.is_ready = unsafe { self.library.init_recorder?(self.raw) };
        self.is_ready.then_some(self)
    }

    fn update(&self, pixels: &[u8], (width, height): (u32, u32), time: usize) {
        if let Some((set_time, update)) = self.library.set_time.zip(self.library.update_frame) {
            unsafe {
                set_time(self.raw, time as u64);
                update(self.raw, pixels.as_ptr(), 0, 0, width, height, 4 * width);
            }
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        if let Some((uninit, free)) = self.library.uninit_recorder.zip(self.library.free_recorder) {
            unsafe {
                if self.is_ready {
                    uninit(self.raw);
                }
                free(self.raw);
            }
        }
    }
}

struct RecordPictures<'a> {
    recorder: Recorder,
    pictures: &'a [Vec<u8>],
}

impl Work for RecordPictures<'_> {
    fn prepare(&mut self, _step: usize) {
        if let Some(buffer) = &mut self.recorder.buffer {
            buffer.empty();
        }
    }

    fn run(&mut self, step: usize) {
        self.recorder
            .update(&self.pictures[step], (WIDTH, HEIGHT), step * INTERVAL);
    }

    fn written(&self) -> usize {
        self.recorder.buffer.as_ref().map_or(0, Buffer::written)
    }
}

/// The decoder of VP8 and VP9 that the original library has too.
struct VpxDecoder {
    library: Functions,
    raw: *mut XmfVpxDecoder,
    image: *mut XmfVpxImage,
}

impl VpxDecoder {
    fn new(library: &Functions, codec: Codec, threads: u32) -> Option<Self> {
        let config = XmfVpxDecoderConfig {
            threads,
            w: WIDTH,
            h: HEIGHT,
            codec: codec.vpx(),
        };
        // The other functions come with it.
        library.next_vpx_image?;
        let raw = unsafe { library.create_vpx_decoder?(config) };
        assert!(!raw.is_null(), "no decoder");
        Some(Self {
            library: *library,
            raw,
            image: ptr::null_mut(),
        })
    }

    fn release_image(&mut self) {
        if let Some(destroy) = self.library.destroy_vpx_image.filter(|_| !self.image.is_null()) {
            unsafe { destroy(self.image) };
            self.image = ptr::null_mut();
        }
    }

    fn decode(&mut self, packet: &[u8]) {
        let size = c_uint::try_from(packet.len()).expect("a small packet");
        if let Some((decode, next)) = self.library.decode_vpx.zip(self.library.next_vpx_image) {
            unsafe {
                assert_eq!(decode(self.raw, packet.as_ptr(), size), 0);
                self.image = next(self.raw);
            }
        }
        assert!(!self.image.is_null(), "no picture");
    }
}

impl Drop for VpxDecoder {
    fn drop(&mut self) {
        self.release_image();
        if let Some(destroy) = self.library.destroy_vpx_decoder {
            unsafe { destroy(self.raw) };
        }
    }
}

struct DecodeVpx<'a> {
    decoder: VpxDecoder,
    packets: &'a [Packet],
}

impl Work for DecodeVpx<'_> {
    fn run(&mut self, step: usize) {
        self.decoder.release_image();
        self.decoder.decode(&self.packets[step].data);
    }
}

/// Encodes pictures of a decoder, since the interface has no other ones.
struct EncodeVpx<'a> {
    library: Functions,
    raw: *mut XmfVpxEncoder,
    pictures: VpxDecoder,
    packets: &'a [Packet],
    written: usize,
}

impl<'a> EncodeVpx<'a> {
    fn new(library: &Functions, codec: Codec, preset: c_int, threads: u32, packets: &'a [Packet]) -> Option<Self> {
        let config = XmfVpxEncoderConfig {
            codec: codec.vpx(),
            width: WIDTH,
            height: HEIGHT,
            bitrate: 2000,
            timebase_num: 1,
            timebase_den: 1000,
            threads,
            preset,
        };
        let raw = unsafe { library.create_encoder?(config) };
        assert!(!raw.is_null(), "no encoder");
        Some(Self {
            library: *library,
            raw,
            pictures: VpxDecoder::new(library, Codec::Vp8, 1)?,
            packets,
            written: 0,
        })
    }
}

impl Work for EncodeVpx<'_> {
    fn prepare(&mut self, step: usize) {
        self.pictures.release_image();
        self.pictures.decode(&self.packets[step].data);
    }

    fn run(&mut self, step: usize) {
        let functions = self.library.encode.zip(self.library.encoded);
        let ((encode, encoded), free) = functions
            .zip(self.library.free_encoded)
            .expect("functions of the encoder");
        let (mut data, mut size) = (ptr::null_mut(), 0);
        let time = i64::try_from(step * INTERVAL).expect("a short video");
        unsafe {
            assert_eq!(encode(self.raw, self.pictures.image, time, 100, 0), 0);
            encoded(self.raw, &mut data, &mut size);
            if !data.is_null() {
                self.written += size;
                free(data);
            }
        }
    }

    fn written(&self) -> usize {
        self.written
    }
}

impl Drop for EncodeVpx<'_> {
    fn drop(&mut self) {
        if let Some(destroy) = self.library.destroy_encoder {
            unsafe { destroy(self.raw) };
        }
    }
}

struct Decode<'a> {
    library: Functions,
    raw: *mut XmfVideoDecoder,
    packets: &'a [Packet],
}

impl<'a> Decode<'a> {
    fn new(library: &Functions, codec: Codec, threads: u32, packets: &'a [Packet]) -> Option<Self> {
        let raw = unsafe { library.new_decoder?(codec.decoder(), threads) };
        (!raw.is_null()).then_some(Self {
            library: *library,
            raw,
            packets,
        })
    }
}

impl Work for Decode<'_> {
    fn run(&mut self, step: usize) {
        let (decode, next) = self
            .library
            .decode
            .zip(self.library.next_picture)
            .expect("functions of the decoder");
        let mut frame = XmfVideoFrame {
            struct_size: struct_size::<XmfVideoFrame>(),
            width: 0,
            height: 0,
            bit_depth: 0,
            chroma_format: 0,
            color_matrix: 0,
            color_range: 0,
            reserved: 0,
            time: 0,
            planes: [ptr::null(); 3],
            strides: [0; 3],
            alpha: ptr::null(),
            alpha_stride: 0,
        };
        let Packet { data, time } = &self.packets[step];
        unsafe {
            assert_eq!(decode(self.raw, data.as_ptr(), data.len(), *time), 0);
            while next(self.raw, &mut frame) > 0 {}
        }
    }
}

impl Drop for Decode<'_> {
    fn drop(&mut self) {
        if let Some(free) = self.library.free_decoder {
            unsafe { free(self.raw) };
        }
    }
}

pub(crate) fn struct_size<T>() -> u32 {
    u32::try_from(size_of::<T>()).expect("a small structure")
}

/// Pictures, and what the recorder made of them.
pub(crate) struct Videos {
    contents: Vec<Video>,
}

struct Video {
    content: Content,
    pictures: Vec<Vec<u8>>,
    packets: Vec<(Codec, Vec<Packet>)>,
}

impl Videos {
    pub(crate) fn new(folder: &TempDir) -> Self {
        let video = |content: Content| {
            let pictures: Vec<Vec<u8>> = (0..PICTURES)
                .map(|time| content.picture(WIDTH as usize, HEIGHT as usize, time))
                .collect();
            let codecs = [Codec::Vp8, Codec::Vp9, Codec::Av1, Codec::H264];
            Video {
                content,
                packets: codecs.map(|codec| (codec, record(folder, codec, &pictures))).into(),
                pictures,
            }
        };
        Self {
            contents: CONTENTS.map(video).into(),
        }
    }

    pub(crate) fn cases(&self, limit: f64) -> Vec<Case<'_>> {
        let mut cases = Vec::new();
        for video in &self.contents {
            let name = video.content.name();
            let packets_of = |codec| video.packets.iter().find(|(other, _)| *other == codec);
            if let Some((_, packets)) = packets_of(Codec::Vp8) {
                for codec in [Codec::Vp8, Codec::Vp9] {
                    for (preset, preset_name) in [(0, "default"), (1, "sane"), (2, "fastest")] {
                        cases.push(Case {
                            name: format!("{} encoder, {preset_name}, {name}", codec.name()),
                            limit: Some(limit),
                            steps: packets.len(),
                            is_repeatable: false,
                            start: Box::new(move |library| {
                                Some(Box::new(EncodeVpx::new(library, codec, preset, 1, packets)?))
                            }),
                        });
                    }
                }
                cases.push(Case {
                    name: format!("VP9 encoder, sane, {name}, 4 threads"),
                    limit: None,
                    steps: packets.len(),
                    is_repeatable: false,
                    start: Box::new(move |library| Some(Box::new(EncodeVpx::new(library, Codec::Vp9, 1, 4, packets)?))),
                });
            }
            for codec in [Codec::Vp8, Codec::Av1, Codec::H264] {
                cases.push(Case {
                    name: format!("{} recorder, {name}", codec.name()),
                    limit: Some(limit),
                    steps: PICTURES,
                    is_repeatable: false,
                    start: Box::new(move |library| {
                        let recorder = Recorder::new(library, codec, (WIDTH, HEIGHT), None)?.start()?;
                        Some(Box::new(RecordPictures {
                            recorder,
                            pictures: &video.pictures,
                        }))
                    }),
                });
            }
            for (codec, packets) in &video.packets {
                let codec = *codec;
                for threads in [1, 4] {
                    // The other ones never use several.
                    let has_threads = matches!(codec, Codec::Vp9 | Codec::Av1);
                    if threads > 1 && !has_threads {
                        continue;
                    }
                    let suffix = if threads > 1 { ", 4 threads" } else { "" };
                    cases.push(Case {
                        name: format!("{} decoder, {name}{suffix}", codec.name()),
                        limit: (threads == 1).then_some(limit),
                        steps: packets.len(),
                        is_repeatable: false,
                        start: Box::new(move |library| {
                            Some(if matches!(codec, Codec::Vp8 | Codec::Vp9) {
                                let decoder = VpxDecoder::new(library, codec, threads)?;
                                Box::new(DecodeVpx { decoder, packets })
                            } else {
                                Box::new(Decode::new(library, codec, threads, packets)?)
                            })
                        }),
                    });
                }
            }
        }
        cases
    }
}

/// Records pictures to a file, and reads its packets.
fn record(folder: &TempDir, codec: Codec, pictures: &[Vec<u8>]) -> Vec<Packet> {
    let library = &Functions::LINKED;
    let path = folder.path("video");
    let recorder = Recorder::new(library, codec, (WIDTH, HEIGHT), Some(&path)).and_then(Recorder::start);
    let recorder = recorder.expect("start a recording");
    for (index, picture) in pictures.iter().enumerate() {
        recorder.update(picture, (WIDTH, HEIGHT), index * INTERVAL);
    }
    drop(recorder);
    let packets = if codec == Codec::H264 {
        files::mp4_packets(library, &path)
    } else {
        files::webm_packets(library, &path, 1)
    };
    packets.expect("functions of the readers")
}

/// Samples of 100 ms, in stereo.
const SOUND_STEP: usize = 4800;
const SOUND_STEPS: usize = 50;
/// The longest packet of Opus.
const MAX_PACKET: u32 = 5760;
const SMALL_SIZE: (u32, u32) = (64, 64);
/// Packets of 20 ms to decode at once: a single one is short for the clock.
const PACKETS_PER_STEP: usize = 5;

/// Two notes that change slowly, one after the other, with some noise.
fn sound() -> Vec<i16> {
    let mut noise = 1u32;
    let mut samples = Vec::with_capacity(2 * SOUND_STEP * SOUND_STEPS);
    for index in 0..SOUND_STEP * SOUND_STEPS {
        let time = index as f64 / 48000.0;
        noise = noise.wrapping_mul(0x2c1b_3c6d).wrapping_add(0x3039);
        let hiss = f64::from(noise >> 16) / 65536.0 - 0.5;
        let is_second = time % 0.5 > 0.25;
        let note = if is_second { 330.0 } else { 220.0 } * (1.0 + 0.01 * (time * 5.0).sin());
        let volume = 1.0 - (time % 0.25) * 3.0;
        for channel in [1.0, 2.0] {
            let value: f64 = (1..6)
                .map(|harmonic| {
                    (time * note * f64::from(harmonic) * core::f64::consts::TAU).sin() / f64::from(harmonic)
                })
                .sum();
            #[allow(clippy::cast_possible_truncation)] // The sum is far below the limit.
            samples.push(((value * volume / channel + hiss * 0.05) * 8000.0) as i16);
        }
    }
    samples
}

struct RecordSound<'a> {
    recorder: Recorder,
    samples: &'a [i16],
}

impl<'a> RecordSound<'a> {
    fn new(library: &Functions, samples: &'a [i16], file: Option<&CString>) -> Option<Self> {
        let recorder = Recorder::new(library, Codec::Vp8, SMALL_SIZE, file)?;
        library.update_audio?;
        if !unsafe { library.set_audio_format?(recorder.raw, 1, 48000, 2) } {
            return None;
        }
        let recorder = recorder.start()?;
        recorder.update(&[128; 64 * 64 * 4], SMALL_SIZE, 0);
        Some(Self { recorder, samples })
    }
}

impl Work for RecordSound<'_> {
    fn prepare(&mut self, _step: usize) {
        if let Some(buffer) = &mut self.recorder.buffer {
            buffer.empty();
        }
    }

    fn run(&mut self, step: usize) {
        let library = &self.recorder.library;
        let (set_time, update) = library
            .set_time
            .zip(library.update_audio)
            .expect("functions of the recorder");
        let samples = &self.samples[2 * SOUND_STEP * step..][..2 * SOUND_STEP];
        let time = (step * 100) as u64;
        unsafe {
            set_time(self.recorder.raw, time + 100);
            assert!(update(self.recorder.raw, samples.as_ptr().cast(), 4800, time));
        }
    }

    fn written(&self) -> usize {
        self.recorder.buffer.as_ref().map_or(0, Buffer::written)
    }
}

struct DecodeSound<'a> {
    library: Functions,
    raw: *mut XmfOpusDecoder,
    packets: &'a [Packet],
    samples: Vec<i16>,
}

impl Work for DecodeSound<'_> {
    fn run(&mut self, step: usize) {
        let decode = self.library.decode_opus.expect("a function of the decoder");
        for Packet { data, time } in &self.packets[step * PACKETS_PER_STEP..][..PACKETS_PER_STEP] {
            let samples = self.samples.as_mut_ptr();
            let (data, size) = (data.as_ptr(), data.len());
            let count = unsafe { decode(self.raw, data, size, *time, 0, samples, MAX_PACKET, ptr::null_mut()) };
            assert!(count >= 0, "error {count}");
        }
    }
}

impl Drop for DecodeSound<'_> {
    fn drop(&mut self) {
        if let Some(free) = self.library.free_opus_decoder {
            unsafe { free(self.raw) };
        }
    }
}

pub(crate) struct Sound {
    samples: Vec<i16>,
    packets: Vec<Packet>,
}

impl Sound {
    pub(crate) fn new(folder: &TempDir) -> Self {
        let library = &Functions::LINKED;
        let samples = sound();
        let path = folder.path("sound");
        let packets = RecordSound::new(library, &samples, Some(&path)).and_then(|mut work| {
            (0..SOUND_STEPS).for_each(|step| work.run(step));
            drop(work);
            files::webm_packets(library, &path, 2)
        });
        Self {
            samples,
            packets: packets.expect("record the sound and read it"),
        }
    }

    pub(crate) fn cases(&self, limit: f64) -> Vec<Case<'_>> {
        let recorder = Case {
            name: "Opus recorder".to_owned(),
            limit: Some(limit),
            steps: SOUND_STEPS,
            is_repeatable: false,
            start: Box::new(|library| Some(Box::new(RecordSound::new(library, &self.samples, None)?))),
        };
        let decoder = Case {
            name: "Opus decoder".to_owned(),
            limit: Some(limit),
            steps: self.packets.len() / PACKETS_PER_STEP,
            is_repeatable: false,
            start: Box::new(|library| {
                let raw = unsafe { library.new_opus_decoder?(ptr::null(), 0, 48000, 2) };
                Some(Box::new(DecodeSound {
                    library: *library,
                    raw,
                    packets: &self.packets,
                    samples: vec![0; 2 * MAX_PACKET as usize],
                }))
            }),
        };
        vec![recorder, decoder]
    }
}
