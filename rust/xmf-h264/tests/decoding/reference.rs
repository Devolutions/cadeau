//! Compares the decoder with openh264, on all its streams.
//!
//! The library of `OPENH264_REFERENCE_LIBRARY` has C functions that call an `ISVCDecoder`:
//!
//! ```c
//! // Creates a decoder. The argument is its `eEcActiveIdc`.
//! void* ref_dec_new(int concealment);
//! void ref_dec_free(void* decoder);
//! // `DecodeFrameNoDelay` and `FlushFrame`. `info` gets `iBufferStatus`, the width, the height and the two strides.
//! int ref_dec_nodelay(void* decoder, const unsigned char* data, int size, unsigned char* planes[3], int info[5]);
//! int ref_dec_flush(void* decoder, unsigned char* planes[3], int info[5]);
//! // Sets `DECODER_OPTION_END_OF_STREAM`.
//! int ref_dec_eos(void* decoder);
//! // `DECODER_OPTION_NUM_OF_FRAMES_REMAINING_IN_BUFFER`.
//! int ref_dec_pending(void* decoder);
//! ```

use core::ffi::{c_int, c_void};
use core::{ptr, slice};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{env, fs, thread};

use libloading::Library;

use crate::media::{decode, read, streams_folder, Decoded, FramesMd5, TEMPORAL_DIRECT, WITHOUT_BASE_LAYER};

/// What a function gives for a frame: `info` of the module documentation.
type Info = [c_int; 5];
type Planes = [*const u8; 3];

/// The functions of the library.
struct Reference {
    create: unsafe extern "C" fn(c_int) -> *mut c_void,
    destroy: unsafe extern "C" fn(*mut c_void),
    decode: unsafe extern "C" fn(*mut c_void, *const u8, c_int, *mut Planes, *mut Info) -> c_int,
    flush: unsafe extern "C" fn(*mut c_void, *mut Planes, *mut Info) -> c_int,
    end: unsafe extern "C" fn(*mut c_void) -> c_int,
    pending: unsafe extern "C" fn(*mut c_void) -> c_int,
    /// Keeps the functions loaded.
    _library: Library,
}

impl Reference {
    fn load(path: PathBuf) -> Self {
        // SAFETY: The variable gives a library made for this test, whose initialization has no precondition.
        let library = unsafe { Library::new(path) }.expect("OPENH264_REFERENCE_LIBRARY is a library");
        macro_rules! function {
            ($name:literal) => {
                // SAFETY: The types of the fields are those of the declarations in the documentation of the module.
                *unsafe { library.get($name) }.expect("the library has the functions of the decoder")
            };
        }
        Self {
            create: function!(b"ref_dec_new\0"),
            destroy: function!(b"ref_dec_free\0"),
            decode: function!(b"ref_dec_nodelay\0"),
            flush: function!(b"ref_dec_flush\0"),
            end: function!(b"ref_dec_eos\0"),
            pending: function!(b"ref_dec_pending\0"),
            _library: library,
        }
    }

    /// Decodes a stream with start codes, without error concealment.
    fn decode(&self, data: &[u8]) -> Decoded {
        let mut md5 = FramesMd5::default();
        let mut add = |planes: &Planes, info: &Info| {
            if info[0] == 1 {
                // SAFETY: The function that gave the frame says that it is ready, and no other one was called since.
                unsafe { add_frame(&mut md5, planes, info) };
            }
        };
        // SAFETY: No precondition.
        let decoder = unsafe { (self.create)(0) };
        assert!(!decoder.is_null(), "the reference decoder is not created");
        // Each NAL unit alone, as openh264 asks for.
        let mut starts: Vec<usize> = (0..data.len().saturating_sub(2))
            .filter(|&i| data[i..i + 3] == [0, 0, 1])
            .map(|i| if i > 0 && data[i - 1] == 0 { i - 1 } else { i })
            .collect();
        starts.push(data.len());
        for unit in starts.windows(2).map(|range| &data[range[0]..range[1]]) {
            let (mut planes, mut info) = ([ptr::null(); 3], [0; 5]);
            let len = c_int::try_from(unit.len()).expect("small unit");
            // SAFETY: The decoder is not destroyed yet. The unit is valid for `len` bytes.
            unsafe { (self.decode)(decoder, unit.as_ptr(), len, &mut planes, &mut info) };
            add(&planes, &info);
        }
        // SAFETY: The decoder is not destroyed yet.
        unsafe { (self.end)(decoder) };
        // SAFETY: Same.
        while unsafe { (self.pending)(decoder) } > 0 {
            let (mut planes, mut info) = ([ptr::null(); 3], [0; 5]);
            // SAFETY: Same.
            unsafe { (self.flush)(decoder, &mut planes, &mut info) };
            add(&planes, &info);
        }
        // SAFETY: Same, and it is not used anymore.
        unsafe { (self.destroy)(decoder) };
        md5.finish(Ok(()))
    }
}

/// # Safety
///
/// The planes must be valid for the sizes in `info`.
unsafe fn add_frame(md5: &mut FramesMd5, planes: &Planes, info: &Info) {
    let [_, width, height, luma_stride, chroma_stride] =
        info.map(|value| usize::try_from(value).expect("sizes are positive"));
    let sizes = [
        (width, height, luma_stride),
        (width / 2, height / 2, chroma_stride),
        (width / 2, height / 2, chroma_stride),
    ];
    let rows = planes.iter().zip(sizes).flat_map(|(&plane, (width, height, stride))| {
        (0..height).map(move |y| {
            // SAFETY: The plane has `height` rows, `stride` bytes apart.
            let row = unsafe { plane.add(y * stride) };
            // SAFETY: A row has `width` samples, valid per precondition.
            unsafe { slice::from_raw_parts(row, width) }
        })
    });
    md5.add_rows(rows);
}

/// The streams with errors also have the same frames: those that do not depend on the missing ones.
#[test]
fn streams_decode_like_the_reference() {
    let (Some(library), Some(folder)) = (env::var_os("OPENH264_REFERENCE_LIBRARY"), streams_folder()) else {
        return;
    };
    let reference = Reference::load(library.into());
    let is_compared = |path: &PathBuf| {
        let has_extension = |extension| path.extension().is_some_and(|other| other == extension);
        let is_different =
            path.ends_with(WITHOUT_BASE_LAYER) || TEMPORAL_DIRECT.iter().any(|it| path.ends_with(it.name));
        ["264", "h264", "jsv"].into_iter().any(has_extension) && !is_different
    };
    let paths: Vec<PathBuf> = fs::read_dir(folder)
        .expect("OPENH264_STREAMS is a folder")
        .map(|entry| entry.expect("the folder is readable").path())
        .filter(is_compared)
        .collect();
    assert!(!paths.is_empty(), "no stream in OPENH264_STREAMS");

    let next = AtomicUsize::new(0);
    thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                while let Some(path) = paths.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let data = read(path);
                    let expected = reference.decode(&data);
                    let decoded = decode(&data);
                    assert_eq!(decoded.md5, expected.md5, "{}", path.display());
                    assert_eq!(decoded.frames, expected.frames, "{}", path.display());
                }
            });
        }
    });
}
