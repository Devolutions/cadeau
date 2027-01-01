//! What the functions of a missing feature return. With all the features, this only checks that they are there.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::undocumented_unsafe_blocks)] // The pointers all come from live variables of the same test.
#![allow(clippy::multiple_unsafe_ops_per_block)]

use core::ffi::c_int;
use core::mem::{size_of, zeroed};
use std::ffi::CString;
use std::{fs, ptr};

use recordings::{encode, recording, TempFile, HEIGHT, PICTURES, WIDTH};
use xmf_ffi::*;
use xmf_media::VideoCodec;

#[allow(dead_code)] // The tests of `xmf-media` use the rest.
#[path = "../../xmf-media/tests/recordings/mod.rs"]
mod recordings;

const ERROR_ARGUMENT: c_int = -1101;
const ERROR_UNSUPPORTED: c_int = -1103;
/// The same for the functions of WebM files.
const ERROR_WEBM_UNSUPPORTED: c_int = -1018;
const ERROR_WEBM_ARGUMENT: c_int = -1006;

/// The codec, its numbers for the recorder and for the decoder, and whether it is there.
const VIDEO: [(VideoCodec, u32, u32, bool); 4] = [
    (VideoCodec::Vp8, 0, 1, true),
    (VideoCodec::Vp9, 1, 2, true),
    (VideoCodec::Av1, 2, 3, cfg!(feature = "av1")),
    (VideoCodec::H264, 3, 10, cfg!(feature = "h264")),
];

fn text(file: &TempFile) -> CString {
    CString::new(file.0.to_str().unwrap()).unwrap()
}

#[test]
fn video_codecs_follow_the_features() {
    unsafe {
        let recorder = XmfRecorder_New();
        let source = TempFile::with("ffi-features-source", &recording(VideoCodec::Vp8));
        let converter = XmfConverter_Open(text(&source).as_ptr(), ptr::null_mut());
        assert!(!recorder.is_null() && !converter.is_null());
        for (codec, number, decoder_number, is_there) in VIDEO {
            assert_eq!(XmfRecorder_SetCodec(recorder, number), is_there, "{codec}");
            assert_eq!(XmfConverter_SetCodec(converter, number), is_there, "{codec}");
            let decoder = XmfVideoDecoder_New(decoder_number, 1);
            assert_eq!(decoder.is_null(), !is_there, "{codec}");
            XmfVideoDecoder_Free(decoder);
        }
        XmfConverter_Close(converter);
        XmfRecorder_Free(recorder);
    }
}

/// The codec of the recorder is still the one before, so it makes a right file.
#[test]
fn a_refused_codec_and_sound_change_nothing() {
    let file = TempFile::new("ffi-features-recorder.webm");
    unsafe {
        let recorder = XmfRecorder_New();
        XmfRecorder_SetFileName(recorder, text(&file).as_ptr());
        XmfRecorder_SetFrameSize(recorder, 32, 32);
        assert!(XmfRecorder_SetCodec(recorder, 1));
        for (_, number, ..) in VIDEO.into_iter().filter(|(.., is_there)| !is_there) {
            assert!(!XmfRecorder_SetCodec(recorder, number));
        }
        assert!(
            XmfRecorder_SetAudioFormat(recorder, 0, 0, 0),
            "no sound is always right"
        );
        let has_sound = XmfRecorder_SetAudioFormat(recorder, 1, 48_000, 2);
        assert_eq!(has_sound, cfg!(feature = "opus"));
        XmfRecorder_SetCurrentTime(recorder, 1);
        assert!(XmfRecorder_Init(recorder));
        let pixels = [90u8; 32 * 32 * 4];
        XmfRecorder_UpdateFrame(recorder, pixels.as_ptr(), 0, 0, 32, 32, 32 * 4);
        if !has_sound {
            assert!(!XmfRecorder_UpdateAudio(recorder, pixels.as_ptr().cast(), 480, 1));
        }
        XmfRecorder_SetCurrentTime(recorder, 500);
        XmfRecorder_Uninit(recorder);
        XmfRecorder_Free(recorder);
    }
    let reader = xmf_webm::Reader::new(fs::File::open(&file.0).unwrap()).unwrap();
    let codecs: Vec<_> = reader.header().tracks.iter().map(|track| &track.codec_id).collect();
    assert_eq!(codecs[0], &xmf_webm::CodecId::Vp9);
    assert_eq!(codecs.len(), 1 + usize::from(cfg!(feature = "opus")));
}

#[test]
fn files_with_a_missing_codec_can_be_read_but_not_shown() {
    for (codec, _, _, is_there) in VIDEO {
        let input = TempFile::with(&format!("ffi-features-{codec}"), &recording(codec));
        let output = TempFile::new(&format!("ffi-features-{codec}-out"));
        let (input, output_text) = (text(&input), text(&output));
        let expected = if is_there { 0 } else { ERROR_UNSUPPORTED };
        unsafe {
            let mut error = 1;
            let preview = XmfPreview_Open(input.as_ptr(), &mut error);
            assert_eq!((preview.is_null(), error), (!is_there, expected), "{codec}");
            XmfPreview_Close(preview);

            let converter = XmfConverter_Open(input.as_ptr(), &mut error);
            if converter.is_null() {
                assert_eq!(error, expected, "{codec}");
            } else {
                error = XmfConverter_Run(converter, output_text.as_ptr(), None, ptr::null_mut());
                assert_eq!(error, expected, "{codec}");
                XmfConverter_Close(converter);
            }
            assert_eq!(output.0.exists(), is_there, "{codec}");

            // The packets are those that were written.
            let packets = encode(codec);
            assert_eq!(packets.len(), usize::from(PICTURES));
            let mut count = 0;
            if codec == VideoCodec::H264 {
                let reader = XmfMp4Reader_Open(input.as_ptr(), &mut error);
                assert_eq!(error, 0);
                let mut frame = zeroed::<XmfWebMFrame>();
                frame.struct_size = size_of::<XmfWebMFrame>().try_into().unwrap();
                while XmfMp4Reader_NextFrame(reader, &mut frame) > 0 {
                    count += 1;
                }
                XmfMp4Reader_Close(reader);
            } else {
                let problems = XmfWebM_CheckFile(input.as_ptr(), 1, ptr::null_mut(), 0);
                assert_eq!(problems, 0, "{codec} is not damaged");
                let reader = xmf_webm::Reader::new(fs::File::open(input.to_str().unwrap()).unwrap());
                let mut reader = reader.unwrap();
                while reader.next_frame().unwrap().is_some() {
                    count += 1;
                }
            }
            assert_eq!(count, packets.len(), "{codec}");
        }
    }
}

#[test]
fn sound_decoders_follow_the_features() {
    let head = b"OpusHead\x01\x02\x38\x01\x80\xbb\0\0\0\0\0";
    let has_opus = cfg!(feature = "opus");
    unsafe {
        let decoder = XmfOpusDecoder_New(head.as_ptr(), head.len(), 48_000, 2);
        assert_eq!(decoder.is_null(), !has_opus);
        XmfOpusDecoder_Free(decoder);
        // As after `XmfOpusDecoder_New` failed.
        let mut samples = [0i16; 16];
        let (data, out) = (head.as_ptr(), samples.as_mut_ptr());
        let result = XmfOpusDecoder_Decode(ptr::null_mut(), data, 1, 0, 0, out, 8, ptr::null_mut());
        assert_eq!(result, ERROR_ARGUMENT);
        assert_eq!(XmfOpusDecoder_Reset(ptr::null_mut()), ERROR_ARGUMENT);

        let mut error = 1;
        let decoder = XmfAudioDecoder_New(4, head.as_ptr(), head.len(), 0, &mut error);
        assert_eq!(decoder.is_null(), !has_opus);
        assert_eq!(error, if has_opus { 0 } else { ERROR_UNSUPPORTED });
        XmfAudioDecoder_Free(decoder);
        // The private data is wrong, so this fails in all cases, but not in the same way.
        assert!(XmfAudioDecoder_New(5, head.as_ptr(), head.len(), 0, &mut error).is_null());
        assert_eq!(error == ERROR_UNSUPPORTED, !cfg!(feature = "vorbis"));
    }
}

#[test]
fn image_formats_follow_the_features() {
    let pixels = vec![200u8; (WIDTH * HEIGHT * 4) as usize];
    let data = pixels.as_ptr();
    let step = WIDTH * 4;
    for (extension, is_there) in [
        ("png", true),
        ("bmp", true),
        ("webp", cfg!(feature = "webp")),
        ("jpg", cfg!(feature = "jpeg")),
        ("avif", cfg!(feature = "av1")),
    ] {
        let file = TempFile::new(&format!("ffi-features.{extension}"));
        let path = text(&file);
        let is_saved = unsafe { XmfImage_SaveFile(path.as_ptr(), data, WIDTH, HEIGHT, step) };
        assert_eq!((is_saved, file.0.exists()), (is_there, is_there), "{extension}");
        let mut loaded = ptr::null_mut();
        let (mut width, mut height, mut step) = (0, 0, 0);
        let is_loaded = unsafe { XmfImage_LoadFile(path.as_ptr(), &mut loaded, &mut width, &mut height, &mut step) };
        assert_eq!((is_loaded, !loaded.is_null()), (is_there, is_there), "{extension}");
        unsafe { XmfImage_FreeData(loaded) };
    }
    let check = |name: &str, is_there: bool, save: &dyn Fn(*mut *mut u8, *mut usize) -> bool| {
        let (mut file, mut size) = (ptr::null_mut(), 0);
        let is_saved = save(&mut file, &mut size);
        assert_eq!((is_saved, !file.is_null()), (is_there, is_there), "{name}");
        unsafe { XmfImage_FreeData(file) };
    };
    check("WebP", cfg!(feature = "webp"), &|file, size| unsafe {
        XmfWebP_SaveMemory(data, WIDTH, HEIGHT, step, 75, file, size)
    });
    check("JPEG", cfg!(feature = "jpeg"), &|file, size| unsafe {
        XmfJpeg_SaveMemory(data, WIDTH, HEIGHT, step, 75, file, size)
    });
    check("AVIF", cfg!(feature = "av1"), &|file, size| unsafe {
        XmfAvif_SaveMemory(data, WIDTH, HEIGHT, step, 75, file, size)
    });
}

/// An application that ignores the result must not get a recording in clear, or one without signatures.
#[test]
fn nothing_is_recorded_after_a_refused_key() {
    type SetKey = unsafe fn(*mut XmfRecorder, *const u8) -> bool;
    let encrypt: SetKey = |recorder, key| unsafe { XmfRecorder_SetEncryptionKey(recorder, key, b"id".as_ptr(), 2) };
    let sign: SetKey = |recorder, key| unsafe { XmfRecorder_SetSigningKey(recorder, key) };
    for (name, set_key, is_there) in [
        ("encryption", encrypt, cfg!(feature = "encryption")),
        ("signatures", sign, cfg!(feature = "signatures")),
    ] {
        let file = TempFile::new(&format!("ffi-features-{name}.webm"));
        unsafe {
            let recorder = XmfRecorder_New();
            XmfRecorder_SetFileName(recorder, text(&file).as_ptr());
            XmfRecorder_SetFrameSize(recorder, 32, 32);
            XmfRecorder_SetCurrentTime(recorder, 1);
            assert_eq!(set_key(recorder, [7; 32].as_ptr()), is_there, "{name}");
            assert_eq!(XmfRecorder_Init(recorder), is_there, "{name}");
            let pixels = [90u8; 32 * 32 * 4];
            XmfRecorder_UpdateFrame(recorder, pixels.as_ptr(), 0, 0, 32, 32, 32 * 4);
            XmfRecorder_SetCurrentTime(recorder, 500);
            XmfRecorder_Uninit(recorder);
            assert_eq!(file.0.exists(), is_there, "{name}");

            // Until the application says that it wants none.
            assert!(set_key(recorder, ptr::null()));
            assert!(XmfRecorder_Init(recorder), "{name}");
            XmfRecorder_Free(recorder);
        }
    }
}

#[test]
fn files_keep_their_keys_without_the_features() {
    let input = TempFile::with("ffi-features-keys", &recording(VideoCodec::Vp8));
    let output = TempFile::new("ffi-features-keys-out");
    let (key, mut public_key) = ([7; 32], [0; 32]);
    let id = b"id";
    unsafe {
        let (input, output_text) = (text(&input), text(&output));
        let change = |old: *const u8, new: *const u8| {
            XmfWebM_ChangeKey(input.as_ptr(), output_text.as_ptr(), old, new, id.as_ptr(), 2)
        };
        let has_encryption = cfg!(feature = "encryption");
        assert_eq!(change(ptr::null(), ptr::null()), ERROR_WEBM_ARGUMENT);
        if !has_encryption {
            assert_eq!(change(key.as_ptr(), ptr::null()), ERROR_WEBM_UNSUPPORTED);
            assert_eq!(change(key.as_ptr(), key.as_ptr()), ERROR_WEBM_UNSUPPORTED);
        }
        let expected = if has_encryption { 0 } else { ERROR_WEBM_UNSUPPORTED };
        assert_eq!(change(ptr::null(), key.as_ptr()), expected);
        assert_eq!(output.0.exists(), has_encryption);

        let has_signatures = cfg!(feature = "signatures");
        let result = XmfWebM_GetPublicKey(key.as_ptr(), public_key.as_mut_ptr());
        assert_eq!(result, if has_signatures { 0 } else { ERROR_WEBM_UNSUPPORTED });
        assert_eq!(public_key != [0; 32], has_signatures);
        // A file without signatures is never right.
        let mut info = zeroed::<XmfWebMSignatureInfo>();
        info.struct_size = size_of::<XmfWebMSignatureInfo>().try_into().unwrap();
        (info.has_end, info.time) = (1, 5);
        let result = XmfWebM_CheckSignature(input.as_ptr(), public_key.as_ptr(), &mut info);
        assert_ne!(result, 0);
        assert_eq!(result == ERROR_WEBM_UNSUPPORTED, !has_signatures);
        assert_eq!((info.has_end, info.time), (0, 0));
    }
}

#[test]
fn keys_follow_the_feature() {
    unsafe {
        let recorder = XmfRecorder_New();
        let key = [7u8; 16];
        let is_set = XmfRecorder_SetEncryptionKey(recorder, key.as_ptr(), b"id".as_ptr(), 2);
        assert_eq!(is_set, cfg!(feature = "encryption"));
        XmfRecorder_Free(recorder);
    }
}

#[test]
fn remote_desktops_follow_the_feature() {
    let is_there = cfg!(feature = "h264");
    unsafe {
        let mut config: XmfH264EncoderConfig = zeroed();
        #[allow(clippy::cast_possible_truncation)] // It is small.
        let struct_size = size_of::<XmfH264EncoderConfig>() as u32;
        (config.struct_size, config.width, config.height) = (struct_size, WIDTH, HEIGHT);
        let encoder = XmfH264Encoder_New(&config);
        assert_eq!(!encoder.is_null(), is_there);
        let expected = if is_there { 0 } else { ERROR_ARGUMENT };
        assert_eq!(XmfH264Encoder_IsComplete(encoder), expected);
        XmfH264Encoder_Free(encoder);
        let joiner = XmfH264Joiner_New(0, 0);
        assert_eq!(!joiner.is_null(), is_there);
        XmfH264Joiner_Free(joiner);
    }
}
