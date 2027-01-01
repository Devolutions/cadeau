//! Joins live recordings late, as a server written in C does.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::multiple_unsafe_ops_per_block)]
#![allow(clippy::undocumented_unsafe_blocks)] // The pointers all come from live variables of the same test.

use core::{ptr, slice};
use std::ffi::CString;
use std::io::Cursor;

use xmf_ffi::*;
use xmf_webm::Reader;

const ERROR_INVALID_FILE: i32 = -1002;
const ERROR_ARGUMENT: i32 = -1006;

const H264: u32 = 3;
const FOLLOW: u32 = 1;

/// Track, time in milliseconds, whether it is a keyframe, and data.
fn frames(stream: &[u8]) -> Vec<(u8, u64, bool, Vec<u8>)> {
    let mut reader = Reader::new(Cursor::new(stream)).unwrap();
    let mut frames = Vec::new();
    while let Some(packet) = reader.next_frame().unwrap() {
        let frame = packet.frame;
        let time = frame.timestamp_ns / 1_000_000;
        frames.push((frame.track.get(), time, frame.is_keyframe, frame.data.to_vec()));
    }
    frames
}

/// Records 6 seconds with sound, events and two sizes, and calls `on_piece` with what is in the buffer after each picture.
fn record(codec: u32, mut on_piece: impl FnMut(&[u8])) {
    let has_sound = codec != H264;
    unsafe {
        let buffer = XmfBipBuffer_New(1 << 22);
        let mut read = || {
            let mut piece = vec![0; XmfBipBuffer_UsedSize(buffer)];
            XmfBipBuffer_Read(buffer, piece.as_mut_ptr(), piece.len());
            on_piece(&piece);
        };
        let recorder = XmfRecorder_New();
        XmfRecorder_SetFrameSize(recorder, 64, 48);
        XmfRecorder_SetFrameRate(recorder, 10);
        assert!(XmfRecorder_SetCodec(recorder, codec));
        XmfRecorder_SetCurrentTime(recorder, 5000);
        XmfRecorder_SetKeyFrameInterval(recorder, 1000);
        if has_sound {
            assert!(XmfRecorder_SetResizeMode(recorder, FOLLOW));
            assert!(XmfRecorder_SetAudioFormat(recorder, 1, 48_000, 1));
            XmfRecorder_SetEventsEnabled(recorder, true);
        }
        XmfRecorder_SetBipBuffer(recorder, buffer);
        assert!(XmfRecorder_Init(recorder));

        let (kind, text) = (CString::new("window").unwrap(), CString::new("title").unwrap());
        for index in 0..60u8 {
            let time = 5000 + u64::from(index) * 100;
            XmfRecorder_SetCurrentTime(recorder, time);
            let (width, height) = if index < 35 || !has_sound { (64, 48) } else { (80, 64) };
            if index == 35 && has_sound {
                XmfRecorder_SetFrameSize(recorder, width, height);
            }
            let pixels = vec![index; (width * height * 4) as usize];
            XmfRecorder_UpdateFrame(recorder, pixels.as_ptr(), 0, 0, width, height, width * 4);
            if has_sound {
                let samples = [i16::from(index); 4800];
                XmfRecorder_UpdateAudio(recorder, samples.as_ptr().cast(), 4800, time);
                if index % 25 == 5 {
                    assert!(XmfRecorder_AddEvent(recorder, kind.as_ptr(), text.as_ptr(), time));
                }
            }
            read();
        }
        XmfRecorder_Uninit(recorder);
        XmfRecorder_Free(recorder);
        read();
        XmfBipBuffer_Free(buffer);
    }
}

/// Returns the result, the bytes and the time.
fn start(stream: *const XmfLiveStream) -> (i32, Vec<u8>, u64) {
    let (mut data, mut size, mut time) = (ptr::null(), 1, 1);
    let result = unsafe { XmfLiveStream_GetStart(stream, &mut data, &mut size, &mut time) };
    let bytes = if data.is_null() {
        assert_eq!((size, time), (0, 0));
        Vec::new()
    } else {
        unsafe { slice::from_raw_parts(data, size) }.to_vec()
    };
    (result, bytes, time)
}

#[test]
#[cfg_attr(not(all(feature = "av1", feature = "opus")), ignore = "needs AV1 and Opus")]
fn recordings_can_be_joined_after_each_picture() {
    for codec in 0..3 {
        let stream = XmfLiveStream_New(0);
        let mut viewers: Vec<(u64, Vec<u8>)> = Vec::new();
        record(codec, |piece| {
            assert_eq!(unsafe { XmfLiveStream_Write(stream, piece.as_ptr(), piece.len()) }, 0);
            for (_, received) in &mut viewers {
                received.extend_from_slice(piece);
            }
            let (result, bytes, time) = start(stream);
            assert_eq!(result, i32::from(!bytes.is_empty()));
            if result == 1 {
                viewers.push((time / 1_000_000, bytes));
            }
        });
        unsafe { XmfLiveStream_Free(stream) };

        let first = frames(&viewers[0].1);
        assert!(viewers.len() > 50, "{}", viewers.len());
        for (time, received) in viewers.iter().step_by(7) {
            let actual = frames(received);
            assert_eq!(actual, first[first.len() - actual.len()..], "codec {codec} from {time}");
            assert_eq!((actual[0].0, actual[0].1, actual[0].2), (1, *time, true));
        }
        let mut times: Vec<u64> = viewers.iter().map(|viewer| viewer.0).collect();
        times.dedup();
        assert!(times.len() >= 6, "{times:?}");
        assert!(times.windows(2).all(|times| times[1] - times[0] <= 1100), "{times:?}");
    }
}

#[test]
#[cfg_attr(not(feature = "h264"), ignore = "needs H.264")]
fn other_streams_are_refused() {
    let stream = XmfLiveStream_New(0);
    let mut results = Vec::new();
    record(H264, |piece| {
        results.push(unsafe { XmfLiveStream_Write(stream, piece.as_ptr(), piece.len()) });
    });
    results.retain(|result| *result != 0);
    assert!(results.len() > 50, "the error must stay");
    assert!(results.iter().all(|result| *result == ERROR_INVALID_FILE));
    assert_eq!(start(stream), (ERROR_INVALID_FILE, Vec::new(), 0));
    unsafe { XmfLiveStream_Free(stream) };
}

#[test]
#[cfg_attr(not(feature = "opus"), ignore = "needs Opus")]
fn size_has_a_limit() {
    let stream = XmfLiveStream_New(1000);
    let mut results = Vec::new();
    record(0, |piece| {
        assert_eq!(unsafe { XmfLiveStream_Write(stream, piece.as_ptr(), piece.len()) }, 0);
        let (result, bytes, _) = start(stream);
        assert!(bytes.len() <= 1000);
        results.push(result);
    });
    results.dedup();
    assert!(
        results.starts_with(&[1, 0, 1, 0]) || results.starts_with(&[0, 1, 0, 1]),
        "{results:?}"
    );
    unsafe { XmfLiveStream_Free(stream) };
}

#[test]
fn null_pointers_are_refused() {
    unsafe {
        let (mut data, mut size, mut time) = (ptr::null(), 0, 0);
        XmfLiveStream_Free(ptr::null_mut());
        assert_eq!(XmfLiveStream_Write(ptr::null_mut(), [1].as_ptr(), 1), ERROR_ARGUMENT);
        assert_eq!(
            XmfLiveStream_GetStart(ptr::null(), &mut data, &mut size, &mut time),
            ERROR_ARGUMENT
        );

        let stream = XmfLiveStream_New(0);
        assert_eq!(XmfLiveStream_Write(stream, ptr::null(), 1), ERROR_ARGUMENT);
        assert_eq!(XmfLiveStream_Write(stream, ptr::null(), 0), 0);
        assert_eq!(
            XmfLiveStream_GetStart(stream, ptr::null_mut(), &mut size, &mut time),
            ERROR_ARGUMENT
        );
        assert_eq!(
            XmfLiveStream_GetStart(stream, &mut data, ptr::null_mut(), &mut time),
            ERROR_ARGUMENT
        );
        assert_eq!(XmfLiveStream_GetStart(stream, &mut data, &mut size, ptr::null_mut()), 0);
        XmfLiveStream_Free(stream);
    }
}
