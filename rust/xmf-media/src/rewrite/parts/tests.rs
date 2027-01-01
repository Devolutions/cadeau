use core::ops::ControlFlow;
use std::fs::{self, File};
use std::io::BufWriter;
use std::{env, process};

use xmf_webm::{Frame, Muxer, SegmentHeader};

use super::*;
use crate::rewrite::AttachedFiles;
use crate::source::OutputFile;
use crate::{CopyEncoder, EncoderSettings, FileHeader, FileSource, Progress};

const SECOND: u64 = 1_000_000_000;

struct Encoders;

impl PartEncoders for Encoders {
    fn create_encoder(&self, _: &Part, format: &PictureFormat) -> Result<Box<dyn PictureEncoder>, EncodeError> {
        let settings = EncoderSettings::for_copy(VideoCodec::Vp8, format, 1000, 5)?;
        Ok(Box::new(CopyEncoder::new(VideoCodec::Vp8, settings, None)?))
    }
}

struct Copy(usize);

impl Rewrite for Copy {
    fn needs_encoding(&mut self, _: &Group) -> bool {
        true
    }

    fn create_encoder(&mut self, _: &Group, _: &PictureFormat) -> Result<Box<dyn PictureEncoder>, EncodeError> {
        Err(EncodeError::Failed)
    }

    fn header(&mut self, header: FileHeader, _: &[u8]) -> Result<FileHeader, RewriteError> {
        Ok(header)
    }

    fn progress(&mut self, _: Progress) -> ControlFlow<()> {
        self.0 += 1;
        ControlFlow::Continue(())
    }
}

/// Makes a recording with sound. Each minute is a part.
#[allow(clippy::unwrap_used)]
fn recording(minutes: u64) -> Vec<u8> {
    let mut header = SegmentHeader::new("test");
    let size = xmf_webm::Dimensions::new(64, 48);
    let video = header.add_track(Track::video(xmf_webm::CodecId::Vp8, size)).unwrap();
    let sound = Track::audio(xmf_webm::CodecId::Opus, 48000.0, 1);
    let sound = header.add_track(sound).unwrap();
    let mut muxer = Muxer::new_seekable(std::io::Cursor::new(Vec::new()), header).unwrap();
    let mut encoder = xmf_vp8::Encoder::new(xmf_vp8::EncoderConfig::new(64, 48)).unwrap();
    for index in 0..minutes * 6 {
        let luma: Vec<u8> = (0..64 * 48).map(|at: u64| (at * index % 251) as u8).collect();
        let chroma = [128; 32 * 24];
        let plane = |data, stride| xmf_vp8::ImagePlane { data, stride };
        let planes = [plane(&luma[..], 64), plane(&chroma[..], 32), plane(&chroma[..], 32)];
        let image = xmf_vp8::Image::new(64, 48, planes).unwrap();
        let mut flags = xmf_vp8::FrameFlags::default();
        flags.force_key_frame = index % 6 == 0;
        let packet = encoder
            .encode(&image, i64::try_from(index).unwrap(), 1, flags)
            .unwrap()
            .unwrap();
        let frames = [
            (video, packet.is_key_frame, packet.data),
            (sound, true, &[0xF8, 0xFF][..]),
        ];
        for (track, is_keyframe, data) in frames {
            let frame = Frame {
                track,
                timestamp_ns: index * 10 * SECOND,
                is_keyframe,
                discard_padding_ns: None,
                data,
            };
            muxer.write_frame(frame).unwrap();
        }
    }
    muxer.finalize().unwrap().into_inner()
}

#[test]
#[allow(clippy::unwrap_used)]
fn the_limits_do_not_change_the_copy() {
    let paths = ["in", "out"].map(|name| env::temp_dir().join(format!("xmf-parts-{}-{name}", process::id())));
    fs::write(&paths[0], recording(12)).unwrap();
    let mut copies = Vec::new();
    let limits = [
        (1, usize::MAX, usize::MAX),
        (4, usize::MAX, usize::MAX),
        (4, 0, 0),
        (8, 0, 3000),
        (2, 5000, 0),
    ];
    for (threads, input_limit, output_limit) in limits {
        let mut copy = Copy(0);
        let mut input = Input::open(&FileSource::from(&paths[0])).unwrap();
        let plan = Plan::new(&mut input, &mut copy).unwrap();
        assert_eq!(plan.parts().len(), 12);
        let header = input.header().unwrap();
        let file = OutputFile::File(File::create(&paths[1]).unwrap());
        let output = Output::new(BufWriter::new(file), header, input.extra_tracks(), AttachedFiles::None);
        let parts = Parts {
            encoders: Arc::new(Encoders),
            threads: NonZeroUsize::new(threads),
        };
        let limits = Limits {
            input: input_limit,
            output: output_limit,
        };
        let summary = run_with(&parts, &mut copy, &plan, &mut input, output, limits).unwrap();
        assert_eq!((summary.encoded_pictures, summary.lost_pictures), (72, 0));
        assert!(copy.0 > 20);
        copies.push(fs::read(&paths[1]).unwrap());
    }
    assert!(copies.windows(2).all(|pair| pair[0] == pair[1]));
    for path in paths {
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn large_pictures_use_fewer_threads() {
    const GIB: u64 = 1 << 30;
    let (hd, uhd) = (1920 * 1200, 3840 * 2160);
    // With 64 bits, then with 32.
    let threads = |processors, pixels| [2 * GIB, 500 << 20].map(|memory| automatic_threads(processors, pixels, memory));
    assert_eq!(threads(24, hd), [8, 7]);
    assert_eq!(threads(24, uhd), [8, 2]);
    assert_eq!(threads(24, 4 * uhd), [2, 1]);
    assert_eq!(threads(24, u64::MAX), [1, 1]);
    assert_eq!(threads(24, 0), [8, 8]);
    // Half of the processors stay free.
    assert_eq!(
        [1, 2, 4, 6, 100].map(|processors| threads(processors, hd)[0]),
        [1, 1, 2, 3, 8]
    );
    assert!([2 * GIB, 500 << 20].contains(&CODEC_MEMORY));
}
