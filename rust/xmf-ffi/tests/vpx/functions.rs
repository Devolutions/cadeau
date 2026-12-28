//! The functions of the codecs, from the crate or from a build of the native library.

use core::ffi::{c_int, c_ulong, c_void};
use std::env;
use std::path::PathBuf;

use libloading::Library;
use xmf_ffi::*;

macro_rules! functions {
    ($($field:ident: $function:ident($($argument:ty),*) $(-> $result:ty)?;)*) => {
        pub(crate) struct Functions {
            $(pub(crate) $field: unsafe extern "C" fn($($argument),*) $(-> $result)?,)*
            /// Keeps the functions loaded.
            _library: Option<Library>,
        }

        impl Functions {
            /// The functions of the crate.
            pub(crate) fn linked() -> Self {
                Self {
                    $($field: $function,)*
                    _library: None,
                }
            }

            fn load(path: PathBuf) -> Self {
                let library = unsafe { Library::new(path) }.unwrap();
                Self {
                    // The types are those of the headers of libxmf.
                    $($field: *unsafe { library.get(concat!(stringify!($function), "\0").as_bytes()) }.unwrap(),)*
                    _library: Some(library),
                }
            }
        }
    };
}

functions! {
    decoder_create: XmfVpxDecoder_Create(XmfVpxDecoderConfig) -> *mut XmfVpxDecoder;
    decode: XmfVpxDecoder_Decode(*mut XmfVpxDecoder, *const u8, u32) -> c_int;
    next_frame: XmfVpxDecoder_GetNextFrame(*mut XmfVpxDecoder) -> *mut XmfVpxImage;
    decoder_error: XmfVpxDecoder_GetLastError(*mut XmfVpxDecoder) -> XmfVpxDecoderError;
    decoder_destroy: XmfVpxDecoder_Destroy(*mut XmfVpxDecoder);

    image_destroy: XmfVpxImage_Destroy(*mut XmfVpxImage);
    image_width: XmfVpxImage_GetWidth(*const XmfVpxImage) -> u32;
    image_height: XmfVpxImage_GetHeight(*const XmfVpxImage) -> u32;
    image_format: XmfVpxImage_GetFormat(*const XmfVpxImage) -> c_int;
    image_plane: XmfVpxImage_GetPlane(*const XmfVpxImage, c_int) -> *const u8;
    image_stride: XmfVpxImage_GetStride(*const XmfVpxImage, c_int) -> c_int;
    image_color_space: XmfVpxImage_GetColorSpace(*const XmfVpxImage) -> c_int;
    image_color_range: XmfVpxImage_GetColorRange(*const XmfVpxImage) -> c_int;

    encoder_create: XmfVpxEncoder_Create(XmfVpxEncoderConfig) -> *mut XmfVpxEncoder;
    encoder_create_ex: XmfVpxEncoder_CreateEx(XmfVpxEncoderConfig, *const XmfVpxEncoderQuantizerRange) -> *mut XmfVpxEncoder;
    encode: XmfVpxEncoder_EncodeFrame(*mut XmfVpxEncoder, *const XmfVpxImage, i64, c_ulong, u32) -> c_int;
    encoded_frame: XmfVpxEncoder_GetEncodedFrame(*mut XmfVpxEncoder, *mut *mut u8, *mut usize) -> c_int;
    free_encoded_frame: XmfVpxEncoder_FreeEncodedFrame(*mut u8);
    flush: XmfVpxEncoder_Flush(*mut XmfVpxEncoder) -> c_int;
    encoder_destroy: XmfVpxEncoder_Destroy(*mut XmfVpxEncoder) -> c_int;
    encoder_error: XmfVpxEncoder_GetLastError(*const XmfVpxEncoder) -> XmfVpxEncoderError;
    create_error: XmfVpxEncoder_GetLastCreateError() -> XmfVpxEncoderError;
    packet: XmfVpxEncoder_GetPacket(*mut XmfVpxEncoder, *mut *const c_void) -> *mut XmfVpxPacket;

    packet_destroy: XmfVpxPacket_Destroy(*mut XmfVpxPacket);
    packet_kind: XmfVpxPacket_GetKind(*const XmfVpxPacket) -> c_int;
    packet_frame: XmfVpxPacket_GetFrame(*const XmfVpxPacket) -> *mut XmfVpxFrame;
    packet_is_empty: XmfVpxPacket_IsEmpty(*const XmfVpxPacket) -> bool;

    frame_destroy: XmfVpxFrame_Destroy(*mut XmfVpxFrame);
    frame_size: XmfVpxFrame_GetSize(*const XmfVpxFrame) -> usize;
    frame_pts: XmfVpxFrame_GetPts(*const XmfVpxFrame) -> i64;
    frame_duration: XmfVpxFrame_GetDuration(*const XmfVpxFrame) -> c_ulong;
    frame_flags: XmfVpxFrame_GetFlags(*const XmfVpxFrame) -> u32;
    frame_partition: XmfVpxFrame_GetPartitionId(*const XmfVpxFrame) -> c_int;
    frame_width: XmfVpxFrame_GetWidth(*const XmfVpxFrame, c_int) -> u32;
    frame_height: XmfVpxFrame_GetHeight(*const XmfVpxFrame, c_int) -> u32;
    frame_layer: XmfVpxFrame_GetSpatialLayerEncoded(*const XmfVpxFrame, c_int) -> u8;
    frame_buffer: XmfVpxFrame_GetBuffer(*const XmfVpxFrame, *mut *const u8, *mut usize) -> c_int;
}

impl Functions {
    /// The library with the original C code.
    pub(crate) fn reference() -> Self {
        Self::load(env::var_os("XMF_REFERENCE_LIBRARY").unwrap().into())
    }

    /// The functions to test: those of the library in `XMF_LIBRARY`, or those of the crate.
    pub(crate) fn tested() -> Self {
        env::var_os("XMF_LIBRARY").map_or_else(Self::linked, |path| Self::load(path.into()))
    }
}
