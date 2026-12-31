//! Calls the reader of WebM files as C code does.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::undocumented_unsafe_blocks)] // The pointers all come from live variables of the same test.
#![allow(clippy::multiple_unsafe_ops_per_block)]

use core::ffi::CStr;
use core::mem::{self, size_of_val};
use core::{ptr, slice};
use std::ffi::{c_char, c_int, CString};
use std::fs::{self, File};
use std::io::Write as _;
use std::path::PathBuf;
use std::{env, process};

use miniz_oxide::deflate::compress_to_vec_zlib;
use xmf_ffi::*;
use xmf_webm::{CodecId, Colour, Dimensions, Frame, Muxer, Packet, SegmentHeader, Track};

const MS: u64 = 1_000_000;

struct TempFile(PathBuf);

impl TempFile {
    fn new(name: &str) -> Self {
        Self(env::temp_dir().join(format!("xmf-ffi-reader-{}-{name}", process::id())))
    }

    fn text(&self) -> CString {
        CString::new(self.0.to_str().unwrap()).unwrap()
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn header() -> SegmentHeader {
    let mut header = SegmentHeader::new("tests");
    let mut video = Track::video(CodecId::Vp9, Dimensions::new(640, 480));
    video.codec_private = Some(vec![1, 1, 0]);
    video.name = Some("Écran".into());
    video.language = Some("fre".into());
    video.language_bcp47 = Some("fr-CA".into());
    video.default_duration_ns = Some(40 * MS);
    let settings = video.video_settings_mut().unwrap();
    settings.display_size = Some(Dimensions::new(800, 480));
    settings.colour = Some(Colour::full_range_bt709());
    header.add_track(video).unwrap();
    let mut audio = Track::audio(CodecId::Other(b"A_TEST".to_vec()), 48_000.0, 2);
    audio.codec_delay_ns = 5 * MS;
    audio.seek_pre_roll_ns = 80 * MS;
    header.add_track(audio).unwrap();
    header
}

/// One video frame every 40 ms with a keyframe every 400 ms, and one audio frame with each.
fn write_frames(muxer: &mut Muxer<File>, header: &mut SegmentHeader, frames: core::ops::Range<u64>) {
    // The numbers of the tracks.
    let extra: Vec<_> = {
        let mut copy = SegmentHeader::new("");
        header
            .tracks
            .iter()
            .map(|track| copy.add_track(track.clone()).unwrap())
            .collect()
    };
    for index in frames {
        for (track, data) in extra.iter().zip(["video", "audio"]) {
            let is_video = data == "video";
            muxer
                .write_frame(Frame {
                    track: *track,
                    timestamp_ns: index * 40 * MS,
                    is_keyframe: !is_video || index % 10 == 0,
                    discard_padding_ns: (!is_video && index == 49).then_some(-7),
                    data: format!("{data} {index}").as_bytes(),
                })
                .unwrap();
        }
    }
}

fn open(path: &CStr) -> (*mut XmfWebMReader, c_int) {
    let mut error = 1;
    let reader = unsafe { XmfWebMReader_Open(path.as_ptr(), &mut error) };
    assert_eq!(reader.is_null(), error != 0);
    (reader, error)
}

fn new_info() -> XmfWebMTrackInfo {
    let mut info: XmfWebMTrackInfo = unsafe { mem::zeroed() };
    info.struct_size = u32::try_from(size_of_val(&info)).unwrap();
    info
}

fn new_frame() -> XmfWebMFrame {
    let mut frame: XmfWebMFrame = unsafe { mem::zeroed() };
    frame.struct_size = u32::try_from(size_of_val(&frame)).unwrap();
    frame
}

/// Returns the track, the time in milliseconds and the data of the next frame.
fn next(reader: *mut XmfWebMReader) -> Option<(u32, u64, String)> {
    let mut frame = new_frame();
    match unsafe { XmfWebMReader_NextFrame(reader, &mut frame) } {
        0 => None,
        1 => {
            let data = unsafe { slice::from_raw_parts(frame.data, frame.size) };
            Some((frame.track, frame.time / MS, String::from_utf8(data.to_vec()).unwrap()))
        }
        error => panic!("error {error}"),
    }
}

fn text(text: *const c_char) -> Option<String> {
    (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) }.to_str().unwrap().to_owned())
}

#[test]
fn tracks_and_frames_are_read() {
    let path = TempFile::new("frames é.webm");
    let mut header = header();
    let mut muxer = Muxer::new_seekable(File::create(&path.0).unwrap(), header.clone()).unwrap();
    write_frames(&mut muxer, &mut header, 0..50);
    muxer.finalize().unwrap();

    let (reader, error) = open(&path.text());
    assert_eq!(error, 0);
    unsafe {
        assert_eq!(XmfWebMReader_GetTrackCount(reader), 2);
        assert_eq!(XmfWebMReader_GetDuration(reader), 49 * 40 * MS);

        let mut video = new_info();
        assert_eq!(XmfWebMReader_GetTrack(reader, 1, &mut video), 0);
        assert_eq!((video.kind, video.codec), (1, 2));
        assert_eq!((video.width, video.height), (640, 480));
        assert_eq!((video.display_width, video.display_height), (800, 480));
        let colors = [
            video.color_primaries,
            video.color_transfer,
            video.color_matrix,
            video.color_range,
        ];
        assert_eq!(colors, [1, 13, 1, 2]);
        assert_eq!(video.default_duration, 40 * MS);
        let private = slice::from_raw_parts(video.codec_private, video.codec_private_size);
        assert_eq!(private, [1, 1, 0]);
        assert_eq!(text(video.codec_id).as_deref(), Some("V_VP9"));
        assert_eq!(text(video.name).as_deref(), Some("Écran"));
        assert_eq!(text(video.language).as_deref(), Some("fr-CA"));

        let mut audio = new_info();
        assert_eq!(XmfWebMReader_GetTrack(reader, 2, &mut audio), 0);
        assert_eq!((audio.kind, audio.codec, audio.channels, audio.width), (2, 0, 2, 0));
        assert!((audio.sampling_frequency - 48_000.0).abs() < 0.1);
        assert_eq!((audio.codec_delay, audio.seek_pre_roll), (5 * MS, 80 * MS));
        assert_eq!(text(audio.codec_id).as_deref(), Some("A_TEST"));
        assert_eq!(text(audio.name), None);
        assert!(audio.codec_private.is_null() && audio.codec_private_size == 0);
    }

    for index in 0..50 {
        assert_eq!(next(reader), Some((1, index * 40, format!("video {index}"))));
        let mut frame = new_frame();
        assert_eq!(unsafe { XmfWebMReader_NextFrame(reader, &mut frame) }, 1);
        assert_eq!((frame.track, frame.flags, frame.duration), (2, 1, 0));
        assert_eq!(frame.discard_padding, if index == 49 { -7 } else { 0 });
    }
    assert_eq!(next(reader), None);
    assert_eq!(next(reader), None);

    let mut key_time = 0;
    assert_eq!(unsafe { XmfWebMReader_Seek(reader, 1_000 * MS, &mut key_time) }, 1);
    assert_eq!(key_time, 800 * MS);
    let mut frame = new_frame();
    assert_eq!(unsafe { XmfWebMReader_NextFrame(reader, &mut frame) }, 1);
    assert_eq!(
        (frame.track, frame.flags, frame.time, frame.duration),
        (1, 1, 800 * MS, 40 * MS)
    );
    assert_eq!(unsafe { XmfWebMReader_Seek(reader, u64::MAX, ptr::null_mut()) }, 1);
    assert_eq!(next(reader), Some((1, 1600, "video 40".to_owned())));
    unsafe { XmfWebMReader_Close(reader) };
}

#[test]
fn a_file_is_read_while_it_is_written() {
    let path = TempFile::new("growing.webm");
    let mut file = File::create(&path.0).unwrap();
    assert_eq!(open(&path.text()).1, -1004);
    let mut header = header();
    let mut muxer = Muxer::new_live(file.try_clone().unwrap(), header.clone()).unwrap();
    write_frames(&mut muxer, &mut header, 0..20);

    let (reader, error) = open(&path.text());
    assert_eq!(error, 0);
    assert_eq!(unsafe { XmfWebMReader_GetDuration(reader) }, 0);
    let mut count = 0;
    while next(reader).is_some() {
        count += 1;
    }
    write_frames(&mut muxer, &mut header, 20..50);
    muxer.finalize().unwrap();
    // Nothing is known about it yet.
    assert_eq!(next(reader), None);
    assert_eq!(unsafe { XmfWebMReader_Refresh(reader) }, 0);
    while next(reader).is_some() {
        count += 1;
    }
    assert_eq!(count, 100);

    // An element that overlaps everything.
    file.write_all(&[0xEC, 0, 0]).unwrap();
    assert_eq!(unsafe { XmfWebMReader_Refresh(reader) }, 0);
    let mut frame = new_frame();
    assert_eq!(unsafe { XmfWebMReader_NextFrame(reader, &mut frame) }, -1002);
    assert_eq!(next(reader), None);
    unsafe { XmfWebMReader_Close(reader) };
}

#[test]
fn wrong_arguments_give_errors() {
    let path = TempFile::new("arguments.webm");
    assert_eq!(open(&path.text()).1, -1001);
    for data in [vec![0; 5000], b"A text.".to_vec()] {
        fs::write(&path.0, data).unwrap();
        assert_eq!(open(&path.text()).1, -1002);
    }

    let mut header = header();
    let mut muxer = Muxer::new_live(File::create(&path.0).unwrap(), header.clone()).unwrap();
    write_frames(&mut muxer, &mut header, 0..1);
    muxer.finalize().unwrap();
    let (reader, _) = open(&path.text());
    let null = ptr::null_mut();
    unsafe {
        let mut error = 0;
        assert!(XmfWebMReader_Open(ptr::null(), &mut error).is_null());
        assert_eq!(error, -1006);
        assert!(XmfWebMReader_Open(ptr::null(), ptr::null_mut()).is_null());

        let mut info = new_info();
        for track in [0, 3, u32::MAX] {
            assert_eq!(XmfWebMReader_GetTrack(reader, track, &mut info), -1006);
        }
        info.struct_size -= 1;
        assert_eq!(XmfWebMReader_GetTrack(reader, 1, &mut info), -1006);
        assert_eq!(XmfWebMReader_GetTrack(reader, 1, ptr::null_mut()), -1006);
        assert_eq!(XmfWebMReader_GetTrack(null, 1, &mut new_info()), -1006);

        let mut frame = new_frame();
        frame.struct_size = 0;
        assert_eq!(XmfWebMReader_NextFrame(reader, &mut frame), -1006);
        assert_eq!(XmfWebMReader_NextFrame(reader, ptr::null_mut()), -1006);
        // No frame was lost.
        assert_eq!(next(reader), Some((1, 0, "video 0".to_owned())));

        assert_eq!(XmfWebMReader_NextFrame(null, &mut new_frame()), -1006);
        assert_eq!(XmfWebMReader_Seek(null, 0, ptr::null_mut()), -1006);
        assert_eq!(XmfWebMReader_Refresh(null), -1006);
        assert_eq!(XmfWebMReader_GetTrackCount(null), 0);
        assert_eq!(XmfWebMReader_GetDuration(null), 0);
        XmfWebMReader_Close(null);
        XmfWebMReader_Close(reader);
    }
}

#[test]
fn encrypted_tracks_are_reported() {
    // An encrypted video track, then sound.
    const FILE: &[u8] = b"\x1A\x45\xDF\xA3\x87\x42\x82\x84\x77\x65\x62\x6D\
        \x18\x53\x80\x67\xD1\
        \x15\x49\xA9\x66\x82\xEC\x80\
        \x16\x54\xAE\x6B\xAD\
        \xAE\x98\xD7\x81\x01\x83\x81\x01\xE0\x86\xB0\x81\x40\xBA\x81\x30\x6D\x80\x87\x62\x40\x84\x50\x33\x81\x01\
        \xAE\x91\xD7\x81\x02\x83\x81\x02\xE1\x89\xB5\x84\x47\x3B\x80\x00\x9F\x81\x01\
        \x1F\x43\xB6\x75\x93\xE7\x81\x00\xA3\x86\x81\x00\x00\x80\x3F\x3F\xA3\x86\x82\x00\x00\x80\x6F\x6B";
    let path = TempFile::new("encrypted.webm");
    fs::write(&path.0, FILE).unwrap();
    let (reader, error) = open(&path.text());
    assert_eq!(error, 0);
    let mut frame = new_frame();
    unsafe {
        for (track, encoding) in [(1, 2), (2, 0)] {
            let mut info = new_info();
            assert_eq!(XmfWebMReader_GetTrack(reader, track, &mut info), 0);
            assert_eq!(info.encoding, encoding);
        }
        assert_eq!(XmfWebMReader_NextFrame(reader, &mut frame), -1011);
        assert_eq!(next(reader), Some((2, 0, "ok".to_owned())));
        assert_eq!(next(reader), None);

        assert_eq!(XmfWebMReader_Seek(reader, 0, ptr::null_mut()), 1);
        assert_eq!(XmfWebMReader_SetTrackEnabled(reader, 1, false), 0);
        assert_eq!(next(reader), Some((2, 0, "ok".to_owned())));
        XmfWebMReader_Close(reader);

        let copy = TempFile::new("encrypted-copy.webm");
        let remux = |flags| XmfWebMMuxer_RemuxEx(ptr::null_mut(), path.text().as_ptr(), copy.text().as_ptr(), flags);
        for flags in 0..4 {
            assert_eq!(remux(flags), -1011);
            assert!(!copy.0.exists());
        }
    }
}

/// Settings of an H.264 stream with sizes of 4 bytes, the content of an `avcC` box.
const AVCC: &[u8] = b"\x01\x42\xC0\x0A\xFF\xE1\0\x06\x67\x42\xC0\x0A\xDA\x71\x01\0\x04\x68\xCE\x3C\x80";

fn write_h264(path: &TempFile, codec_private: &[u8], frames: &[&[u8]]) {
    let mut header = SegmentHeader::new("tests");
    let mut track = Track::video(CodecId::Other(b"V_MPEG4/ISO/AVC".to_vec()), Dimensions::new(16, 16));
    track.codec_private = Some(codec_private.to_vec());
    track.name = Some("0123456789".into());
    let track = header.add_track(track).unwrap();
    let mut muxer = Muxer::new_seekable(File::create(&path.0).unwrap(), header).unwrap();
    for (index, data) in (0..).zip(frames) {
        let frame = Frame {
            track,
            timestamp_ns: index * 40 * MS,
            is_keyframe: index % 2 == 0,
            discard_padding_ns: None,
            data,
        };
        muxer.write_frame(frame).unwrap();
    }
    muxer.finalize().unwrap();
}

/// Returns the code and the data of all the frames.
fn read_all(reader: *mut XmfWebMReader) -> Vec<Result<Vec<u8>, c_int>> {
    let mut frames = Vec::new();
    loop {
        let mut frame = new_frame();
        match unsafe { XmfWebMReader_NextFrame(reader, &mut frame) } {
            0 => return frames,
            1 => frames.push(Ok(unsafe { slice::from_raw_parts(frame.data, frame.size) }.to_vec())),
            error => frames.push(Err(error)),
        }
    }
}

#[test]
fn h264_frames_have_start_codes() {
    let path = TempFile::new("h264.mkv");
    let frames: [&[u8]; 4] = [
        b"\0\0\0\x03\x65\x88\x84",
        b"\0\0\0\x03\x41\x9A\x02\0\0\0\x01\x06",
        // The size is too large.
        b"\0\0\0\x04\x65\x88\x84",
        b"\0\0\0\x03\x41\x9A\x04",
    ];
    write_h264(&path, AVCC, &frames);
    let (reader, error) = open(&path.text());
    assert_eq!(error, 0);
    let mut info = new_info();
    assert_eq!(unsafe { XmfWebMReader_GetTrack(reader, 1, &mut info) }, 0);
    assert_eq!((info.kind, info.codec, info.width, info.height), (1, 10, 16, 16));
    assert_eq!(text(info.codec_id).as_deref(), Some("V_MPEG4/ISO/AVC"));
    assert!(info.codec_private.is_null() && info.codec_private_size == 0);
    let expected = [
        Ok(b"\0\0\0\x01\x67\x42\xC0\x0A\xDA\x71\0\0\0\x01\x68\xCE\x3C\x80\0\0\0\x01\x65\x88\x84".to_vec()),
        Ok(b"\0\0\0\x01\x41\x9A\x02\0\0\0\x01\x06".to_vec()),
        Err(-1002),
        Ok(b"\0\0\0\x01\x41\x9A\x04".to_vec()),
    ];
    assert_eq!(read_all(reader), expected);
    unsafe { XmfWebMReader_Close(reader) };

    // Without valid settings, nothing tells how to convert the frames.
    write_h264(&path, &AVCC[..10], &frames);
    let (reader, error) = open(&path.text());
    assert_eq!(error, 0);
    assert_eq!(unsafe { XmfWebMReader_GetTrack(reader, 1, &mut info) }, 0);
    assert_eq!((info.codec, info.codec_private_size), (0, 10));
    assert_eq!(read_all(reader), frames.map(|frame| Ok(frame.to_vec())));
    unsafe { XmfWebMReader_Close(reader) };
}

#[test]
fn frames_compressed_with_zlib_are_read() {
    let text = "the same text ".repeat(100);
    let compressed = compress_to_vec_zlib(text.as_bytes(), 6);
    assert!(compressed.len() < 100);
    // Far more than the limit.
    let too_large = compress_to_vec_zlib(&vec![0; 300 << 20], 1);
    let mut damaged = compressed.clone();
    damaged[20] ^= 0x55;

    let path = TempFile::new("zlib.mkv");
    write_h264(&path, b"", &[&compressed, &damaged, &too_large, &compressed]);
    // Replaces the name of the track with an element of the same size, which tells that the frames are compressed.
    let mut file = fs::read(&path.0).unwrap();
    let name = b"\x53\x6E\x8A0123456789";
    let start = file.windows(name.len()).position(|bytes| bytes == name).unwrap();
    file[start..start + name.len()].copy_from_slice(b"\x6D\x80\x8A\x62\x40\x87\x50\x34\x84\x42\x54\x81\0");
    fs::write(&path.0, &file).unwrap();

    let (reader, error) = open(&path.text());
    assert_eq!(error, 0);
    let mut info = new_info();
    assert_eq!(unsafe { XmfWebMReader_GetTrack(reader, 1, &mut info) }, 0);
    assert_eq!(info.encoding, 0);
    let expected = Ok(text.into_bytes());
    assert_eq!(read_all(reader), [expected.clone(), Err(-1002), Err(-1002), expected]);
    unsafe { XmfWebMReader_Close(reader) };
}

fn new_attachment() -> XmfWebMAttachment {
    let mut attachment: XmfWebMAttachment = unsafe { mem::zeroed() };
    attachment.struct_size = u32::try_from(size_of_val(&attachment)).unwrap();
    attachment
}

#[test]
fn subtitles_and_attachments_of_matroska_files_are_read() {
    let mut header = SegmentHeader::new("tests");
    let track = header.add_track(Track::srt()).unwrap();
    let mut muxer = Muxer::new_live(Vec::new(), header).unwrap();
    let mut packet = Packet::new(Frame {
        track,
        timestamp_ns: 0,
        is_keyframe: true,
        discard_padding_ns: None,
        data: b"<i>one</i>",
    });
    packet.duration_ns = Some(300 * MS);
    muxer.write_packet(packet).unwrap();
    let mut file = muxer.finalize().unwrap();
    // Two files: the first one has a name, a type and 5 bytes, and the second one has 1 byte.
    let attachments = b"\x19\x41\xA4\x69\x9E\
        \x61\xA7\x94\x46\x6E\x83a\\b\x46\x60\x83t/x\x46\x5C\x85hello\
        \x61\xA7\x84\x46\x5C\x81z";
    let clusters = file.windows(4).position(|id| id == b"\x1F\x43\xB6\x75").unwrap();
    file.splice(clusters..clusters, attachments.iter().copied());
    let path = TempFile::new("attachments.mkv");
    fs::write(&path.0, file).unwrap();

    let (reader, error) = open(&path.text());
    assert_eq!(error, 0);
    let mut info = new_info();
    let mut attachment = new_attachment();
    let mut buffer = [0xFF; 4];
    let mut count = 9;
    unsafe {
        assert_eq!(XmfWebMReader_GetTrack(reader, 1, &mut info), 0);
        assert_eq!((info.kind, info.codec), (3, 11));

        assert_eq!(XmfWebMReader_GetAttachmentCount(reader), 2);
        assert_eq!(XmfWebMReader_GetAttachment(reader, 0, &mut attachment), 0);
        assert_eq!(text(attachment.name).as_deref(), Some("a\\b"));
        assert_eq!(text(attachment.media_type).as_deref(), Some("t/x"));
        assert_eq!((attachment.description, attachment.size), (ptr::null(), 5));

        let mut read = |index, offset, size| {
            let code = XmfWebMReader_ReadAttachment(reader, index, offset, buffer.as_mut_ptr(), size, &mut count);
            (code, buffer[..count].to_vec())
        };
        assert_eq!(read(0, 0, 4), (0, b"hell".to_vec()));
        assert_eq!(read(0, 4, 4), (0, b"o".to_vec()));
        assert_eq!(read(0, 5, 4), (0, Vec::new()));
        assert_eq!(read(1, 0, 4), (0, b"z".to_vec()));
        assert_eq!(read(2, 0, 4), (-1006, Vec::new()));
        assert_eq!(read(0, 0, 0), (0, Vec::new()));

        assert_eq!(XmfWebMReader_GetAttachment(reader, 1, &mut attachment), 0);
        assert_eq!((attachment.name, attachment.media_type), (ptr::null(), ptr::null()));
        assert_eq!(XmfWebMReader_GetAttachment(reader, 2, &mut attachment), -1006);
        assert_eq!(XmfWebMReader_GetAttachment(ptr::null(), 0, &mut attachment), -1006);
        assert_eq!(XmfWebMReader_GetAttachment(reader, 0, ptr::null_mut()), -1006);
        attachment.struct_size -= 1;
        assert_eq!(XmfWebMReader_GetAttachment(reader, 0, &mut attachment), -1006);
        assert_eq!(XmfWebMReader_GetAttachmentCount(ptr::null()), 0);
        let null = ptr::null_mut();
        assert_eq!(
            XmfWebMReader_ReadAttachment(ptr::null_mut(), 0, 0, buffer.as_mut_ptr(), 4, &mut count),
            -1006
        );
        assert_eq!(XmfWebMReader_ReadAttachment(reader, 0, 0, null, 4, &mut count), -1006);
        assert_eq!(
            XmfWebMReader_ReadAttachment(reader, 0, 0, buffer.as_mut_ptr(), 4, ptr::null_mut()),
            -1006
        );

        let mut frame = new_frame();
        assert_eq!(XmfWebMReader_NextFrame(reader, &mut frame), 1);
        assert_eq!(frame.duration, 300 * MS);
        assert_eq!(slice::from_raw_parts(frame.data, frame.size), b"<i>one</i>");
        XmfWebMReader_Close(reader);
    }
}

/// The bindings and the headers count on it.
#[test]
#[cfg(target_pointer_width = "64")]
fn layout_of_the_structures() {
    let (info, frame) = (new_info(), new_frame());
    assert_eq!((info.struct_size, frame.struct_size), (128, 72));
    let offset = |field: *const u8, start: *const u8| field as usize - start as usize;
    let start = ptr::addr_of!(info).cast();
    assert_eq!(offset(ptr::addr_of!(info.sampling_frequency).cast(), start), 48);
    assert_eq!(offset(ptr::addr_of!(info.language).cast(), start), 112);
    assert_eq!(offset(ptr::addr_of!(info.encoding).cast(), start), 120);
    assert_eq!(offset(ptr::addr_of!(info.flags).cast(), start), 124);
    assert_eq!(
        offset(ptr::addr_of!(frame.data).cast(), ptr::addr_of!(frame).cast()),
        40
    );
    assert_eq!(
        offset(ptr::addr_of!(frame.alpha).cast(), ptr::addr_of!(frame).cast()),
        56
    );
    let attachment = new_attachment();
    assert_eq!(size_of_val(&attachment), 40);
    let start = ptr::addr_of!(attachment).cast();
    assert_eq!(offset(ptr::addr_of!(attachment.size).cast(), start), 32);
}
