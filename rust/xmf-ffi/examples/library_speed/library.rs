//! The native libraries to compare.

#![allow(clippy::undocumented_unsafe_blocks)] // The types of the functions are those of the headers.
#![allow(clippy::fn_to_numeric_cast_any)] // Only to compare the addresses.

use core::ffi::{c_char, c_int, c_uint, c_ulong, c_void};
use std::env::consts::DLL_EXTENSION;
use std::fs;
use std::path::{Path, PathBuf};

use xmf_ffi::*;

use crate::files::TempDir;

/// Declares the functions to call. A library can lack any of them.
macro_rules! functions {
    ($($field:ident: $name:ident($($arg:ty),*) $(-> $result:ty)?;)*) => {
        #[derive(Clone, Copy)]
        pub(crate) struct Functions {
            $(pub(crate) $field: Option<unsafe extern "C" fn($($arg),*) $(-> $result)?>,)*
        }

        impl Functions {
            const NONE: Self = Self { $($field: None,)* };

            fn find(libraries: &[libloading::Library]) -> Self {
                Self {
                    $($field: libraries.iter().find_map(|library| {
                        unsafe { library.get(concat!(stringify!($name), "\0").as_bytes()) }.ok().map(|symbol| *symbol)
                    }),)*
                }
            }

            /// Where a function of each library is, to check that they are not the same.
            fn addresses(&self) -> Vec<Option<usize>> {
                vec![$(self.$field.map(|function| function as usize),)*]
            }
        }
    };
}

impl Functions {
    /// What makes the files and the packets for both libraries, since an old one cannot read files. This is the code of
    /// this crate, linked into this program.
    pub(crate) const LINKED: Self = Self {
        new_recorder: Some(XmfRecorder_New),
        free_recorder: Some(XmfRecorder_Free),
        init_recorder: Some(XmfRecorder_Init),
        uninit_recorder: Some(XmfRecorder_Uninit),
        set_frame_size: Some(XmfRecorder_SetFrameSize),
        set_frame_rate: Some(XmfRecorder_SetFrameRate),
        set_quality: Some(XmfRecorder_SetVideoQuality),
        set_time: Some(XmfRecorder_SetCurrentTime),
        set_file_name: Some(XmfRecorder_SetFileName),
        set_codec: Some(XmfRecorder_SetCodec),
        set_audio_format: Some(XmfRecorder_SetAudioFormat),
        update_frame: Some(XmfRecorder_UpdateFrame),
        update_audio: Some(XmfRecorder_UpdateAudio),
        open_webm: Some(XmfWebMReader_Open),
        close_webm: Some(XmfWebMReader_Close),
        next_webm_frame: Some(XmfWebMReader_NextFrame),
        open_mp4: Some(XmfMp4Reader_Open),
        close_mp4: Some(XmfMp4Reader_Close),
        next_mp4_frame: Some(XmfMp4Reader_NextFrame),
        new_writer: Some(XmfWebMWriter_New),
        free_writer: Some(XmfWebMWriter_Free),
        set_writer_file: Some(XmfWebMWriter_SetFileName),
        add_track: Some(XmfWebMWriter_AddTrack),
        write_frame: Some(XmfWebMWriter_WriteFrame),
        finish_writer: Some(XmfWebMWriter_Finish),
        ..Self::NONE
    };
}

pub(crate) type Status = c_int;
pub(crate) type Pack = [*mut u8; 3];
pub(crate) type Words = [*mut i16; 3];
pub(crate) type Steps = [u32; 3];

functions! {
    new_buffer: XmfBipBuffer_New(usize) -> *mut XmfBipBuffer;
    free_buffer: XmfBipBuffer_Free(*mut XmfBipBuffer);
    used_size: XmfBipBuffer_UsedSize(*mut XmfBipBuffer) -> usize;
    read_buffer: XmfBipBuffer_Read(*mut XmfBipBuffer, *mut u8, usize) -> c_int;

    new_recorder: XmfRecorder_New() -> *mut XmfRecorder;
    free_recorder: XmfRecorder_Free(*mut XmfRecorder);
    init_recorder: XmfRecorder_Init(*mut XmfRecorder) -> bool;
    uninit_recorder: XmfRecorder_Uninit(*mut XmfRecorder);
    set_frame_size: XmfRecorder_SetFrameSize(*mut XmfRecorder, u32, u32);
    set_frame_rate: XmfRecorder_SetFrameRate(*mut XmfRecorder, u32);
    set_quality: XmfRecorder_SetVideoQuality(*mut XmfRecorder, u32);
    set_time: XmfRecorder_SetCurrentTime(*mut XmfRecorder, u64);
    set_file_name: XmfRecorder_SetFileName(*mut XmfRecorder, *const c_char);
    set_buffer: XmfRecorder_SetBipBuffer(*mut XmfRecorder, *mut XmfBipBuffer);
    set_codec: XmfRecorder_SetCodec(*mut XmfRecorder, u32) -> bool;
    set_audio_format: XmfRecorder_SetAudioFormat(*mut XmfRecorder, u32, u32, u32) -> bool;
    update_frame: XmfRecorder_UpdateFrame(*mut XmfRecorder, *const u8, u32, u32, u32, u32, u32);
    update_audio: XmfRecorder_UpdateAudio(*mut XmfRecorder, *const c_void, u32, u64) -> bool;

    create_encoder: XmfVpxEncoder_Create(XmfVpxEncoderConfig) -> *mut XmfVpxEncoder;
    destroy_encoder: XmfVpxEncoder_Destroy(*mut XmfVpxEncoder) -> c_int;
    encode: XmfVpxEncoder_EncodeFrame(*mut XmfVpxEncoder, *const XmfVpxImage, i64, c_ulong, c_uint) -> c_int;
    encoded: XmfVpxEncoder_GetEncodedFrame(*mut XmfVpxEncoder, *mut *mut u8, *mut usize) -> c_int;
    free_encoded: XmfVpxEncoder_FreeEncodedFrame(*mut u8);
    create_vpx_decoder: XmfVpxDecoder_Create(XmfVpxDecoderConfig) -> *mut XmfVpxDecoder;
    destroy_vpx_decoder: XmfVpxDecoder_Destroy(*mut XmfVpxDecoder);
    decode_vpx: XmfVpxDecoder_Decode(*mut XmfVpxDecoder, *const u8, c_uint) -> c_int;
    next_vpx_image: XmfVpxDecoder_GetNextFrame(*mut XmfVpxDecoder) -> *mut XmfVpxImage;
    destroy_vpx_image: XmfVpxImage_Destroy(*mut XmfVpxImage);

    new_decoder: XmfVideoDecoder_New(u32, u32) -> *mut XmfVideoDecoder;
    free_decoder: XmfVideoDecoder_Free(*mut XmfVideoDecoder);
    decode: XmfVideoDecoder_Decode(*mut XmfVideoDecoder, *const u8, usize, u64) -> c_int;
    next_picture: XmfVideoDecoder_NextFrame(*mut XmfVideoDecoder, *mut XmfVideoFrame) -> c_int;
    new_opus_decoder: XmfOpusDecoder_New(*const u8, usize, u32, u32) -> *mut XmfOpusDecoder;
    free_opus_decoder: XmfOpusDecoder_Free(*mut XmfOpusDecoder);
    decode_opus: XmfOpusDecoder_Decode(*mut XmfOpusDecoder, *const u8, usize, u64, i64, *mut i16, u32, *mut u64)
        -> c_int;

    open_webm: XmfWebMReader_Open(*const c_char, *mut c_int) -> *mut XmfWebMReader;
    close_webm: XmfWebMReader_Close(*mut XmfWebMReader);
    next_webm_frame: XmfWebMReader_NextFrame(*mut XmfWebMReader, *mut XmfWebMFrame) -> c_int;
    open_mp4: XmfMp4Reader_Open(*const c_char, *mut c_int) -> *mut XmfMp4Reader;
    close_mp4: XmfMp4Reader_Close(*mut XmfMp4Reader);
    next_mp4_frame: XmfMp4Reader_NextFrame(*mut XmfMp4Reader, *mut XmfWebMFrame) -> c_int;
    new_writer: XmfWebMWriter_New() -> *mut XmfWebMWriter;
    free_writer: XmfWebMWriter_Free(*mut XmfWebMWriter);
    set_writer_file: XmfWebMWriter_SetFileName(*mut XmfWebMWriter, *const c_char) -> c_int;
    set_writer_buffer: XmfWebMWriter_SetBipBuffer(*mut XmfWebMWriter, *mut XmfBipBuffer) -> c_int;
    add_track: XmfWebMWriter_AddTrack(*mut XmfWebMWriter, *const XmfWebMTrackInfo) -> c_int;
    write_frame: XmfWebMWriter_WriteFrame(*mut XmfWebMWriter, *const XmfWebMFrame) -> c_int;
    finish_writer: XmfWebMWriter_Finish(*mut XmfWebMWriter) -> c_int;
    new_muxer: XmfWebMMuxer_New() -> *mut XmfWebMMuxer;
    free_muxer: XmfWebMMuxer_Free(*mut XmfWebMMuxer);
    remux: XmfWebMMuxer_Remux(*mut XmfWebMMuxer, *const c_char, *const c_char) -> c_int;

    set_threads: Xpp_ThreadsSet(u32) -> u32;
    copy: Xpp_Copy(*mut u8, i32, i32, i32, i32, i32, *const u8, i32, i32, i32) -> Status;
    move_rect: Xpp_Move(*mut u8, i32, i32, i32, i32, i32, i32, i32) -> Status;
    compare32: Xpp_Compare32(*const u8, i32, *const u8, i32, i32, i32, *mut [i16; 4]) -> Status;
    compare8: Xpp_Compare8(*const u8, i32, *const u8, i32, i32, i32, *mut [i16; 4]) -> Status;
    multiply_alpha: Xpp_MultiplyAlpha(*const u8, u32, *mut u8, u32, u32, u32) -> Status;
    unmultiply_alpha: Xpp_UnmultiplyAlpha(*const u8, u32, *mut u8, u32, u32, u32) -> Status;
    bgra_to_a710: Xpp_RGBToA710_16s_P3AC4R(*const u8, u32, *const Words, *const Steps, u32, u32) -> Status;
    a710_to_bgra: Xpp_A710ToRGB_16s_P3AC4R(*const Words, *const Steps, *mut u8, u32, u32, u32) -> Status;
    bgra_to_ycocg: Xpp_RGBToYCoCgR_16s_P3AC4R(*const u8, u32, *const Words, *const Steps, u32, u32) -> Status;
    ycocg_to_bgra: Xpp_YCoCgRToRGB_16s_P3AC4R(*const Words, *const Steps, *mut u8, u32, u32, u32) -> Status;
    bgra_to_ycocg420: Xpp_RGBToYCoCgR420_8u_P3AC4R(*const u8, u32, *const Pack, *const Steps, u32, u32) -> Status;
    ycocg420_to_bgra: Xpp_YCoCgR420ToRGB_8u_P3AC4R(*const Pack, *const Steps, *mut u8, u32, u32, u32) -> Status;
    bgra_to_ycbcr420: Xpp_RGBToYCbCr420_8u_P3AC4R(*const u8, u32, *const Pack, *const Steps, u32, u32) -> Status;
    ycbcr420_to_bgra: Xpp_YCbCr420ToRGB_8u_P3AC4R(*const Pack, *const Steps, *mut u8, u32, u32, u32) -> Status;
    bgra_to_ycbcr444: Xpp_RGBToYCbCr444_8u_P3AC4R(*const u8, u32, *const Pack, *const Steps, u32, u32) -> Status;
    ycbcr444_to_bgra: Xpp_YCbCr444ToRGB_8u_P3AC4R(*const Pack, *const Steps, *mut u8, u32, u32, u32) -> Status;
    multiply: Xpp_MulC_16s_I(i16, *mut i16, i32) -> Status;
    divide: Xpp_DivC_16s_I(i16, *mut i16, i32) -> Status;
}

/// The libraries `xmf` and `xpp` of a path, which is a file, or a folder with one or both.
fn files(path: &Path) -> Vec<PathBuf> {
    if path.is_file() {
        return vec![path.to_owned()];
    }
    let folder = fs::read_dir(path).unwrap_or_else(|error| panic!("open {}: {error}", path.display()));
    let mut files: Vec<PathBuf> = folder
        .map(|entry| entry.expect("read the folder").path())
        .filter(|file| {
            let name = file.file_stem().unwrap_or_default().to_string_lossy();
            file.extension() == Some(DLL_EXTENSION.as_ref()) && (name.contains("xmf") || name.contains("xpp"))
        })
        .collect();
    files.sort(); // The functions that both have come from the same one on each side.
    assert!(!files.is_empty(), "no library in {}", path.display());
    files
}

fn load(files: &[PathBuf]) -> Functions {
    let libraries = files.iter().map(|file| {
        let file = file
            .canonicalize()
            .unwrap_or_else(|error| panic!("find {}: {error}", file.display()));
        // SAFETY: These libraries have no initialization to worry about.
        unsafe { libloading::Library::new(&file) }.unwrap_or_else(|error| panic!("load {}: {error}", file.display()))
    });
    let functions = Functions::find(Vec::leak(libraries.collect()));
    if let Some(set_threads) = functions.set_threads {
        unsafe { set_threads(1) };
    }
    functions
}

/// Checks that the sides are not the same by accident: a comparison without a difference looks like a good result.
pub(crate) fn check_differ(old: &Path, new: &Path) {
    let [old, new] = [old, new].map(|side| -> Vec<Vec<u8>> {
        let files = files(side);
        files
            .iter()
            .map(|file| fs::read(file).expect("read a library"))
            .collect()
    });
    assert!(
        old != new,
        "both sides are the same. To measure the noise, give only one."
    );
}

/// Loads a copy of the libraries of each side.
///
/// The system does not load the same file twice, and keeps a file at the same place in memory. A new copy is somewhere
/// else, so that no side has the better place in all takes.
pub(crate) fn load_copies(sides: [&Path; 2], folder: &TempDir) -> [Functions; 2] {
    let mut names = ["first", "second"].into_iter();
    let sides = sides.map(|side| {
        let folder = folder.create(names.next().expect("two sides"));
        let copy = |file: &PathBuf| {
            let copy = folder.join(file.file_name().expect("a file"));
            fs::copy(file, &copy).expect("copy a library");
            copy
        };
        load(&files(side).iter().map(copy).collect::<Vec<_>>())
    });
    let [old, new] = sides.map(|side| side.addresses());
    assert!(
        old.iter().zip(&new).all(|(old, new)| old.is_none() || old != new),
        "the system loaded the same library for both sides"
    );
    sides
}
