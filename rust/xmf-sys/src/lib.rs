#![doc = include_str!("../README.md")]
#![allow(clippy::too_many_arguments)]
#![allow(non_snake_case)]
#![cfg_attr(docsrs, feature(doc_auto_cfg))]

mod converter;
mod decoder;
mod h264;
mod macros;
mod preview;
mod redactor;
mod vpx;
mod webm;

use std::ffi::{c_char, c_int, c_ulong, c_void};

pub type XmfBipBuffer = c_void;

pub type XmfWebM = c_void;

pub type XmfRecorder = c_void;

pub type XmfMp4Metadata = c_void;

pub type XmfMp4Reader = c_void;

pub type XmfLiveStream = c_void;

pub type XmfWebMMuxer = c_void;

/// VP8 in WebM, the default codec of the recorder.
pub const XMF_RECORDER_CODEC_VP8: u32 = 0;
/// VP9 in WebM.
pub const XMF_RECORDER_CODEC_VP9: u32 = 1;
/// AV1 in WebM.
pub const XMF_RECORDER_CODEC_AV1: u32 = 2;
/// H.264 in MP4.
pub const XMF_RECORDER_CODEC_H264: u32 = 3;

/// One color for 2x2 pixels. This is the default.
pub const XMF_RECORDER_CHROMA_420: u32 = 0;
/// One color for each pixel, only for VP9.
pub const XMF_RECORDER_CHROMA_444: u32 = 1;

/// The size of a recording stays the same. This is the default.
pub const XMF_RECORDER_RESIZE_KEEP: u32 = 0;
/// A recording takes the size of the frames.
pub const XMF_RECORDER_RESIZE_FOLLOW: u32 = 1;

/// The recording did not fail.
pub const XMF_RECORDER_ERROR_NONE: u32 = 0;
/// There is no space left on the disk, or for this user.
pub const XMF_RECORDER_ERROR_DISK_FULL: u32 = 1;
/// The file or the buffer cannot be written, for another reason.
pub const XMF_RECORDER_ERROR_WRITE: u32 = 2;
/// The file cannot be larger, or have more pictures.
pub const XMF_RECORDER_ERROR_FILE_LIMIT: u32 = 3;

/// No sound. This is the default.
pub const XMF_RECORDER_AUDIO_NONE: u32 = 0;
/// Signed integers of 16 bits.
pub const XMF_RECORDER_AUDIO_S16: u32 = 1;
/// Floating point numbers of 32 bits, from -1 to 1.
pub const XMF_RECORDER_AUDIO_F32: u32 = 2;

/// Puts the index of the key frames before the frames.
pub const XMF_WEBM_REMUX_CUES_FIRST: u32 = 1;
/// Copies all the video and audio tracks, and all their settings.
pub const XMF_WEBM_REMUX_KEEP_ALL: u32 = 2;
/// Also copies what only Matroska files have.
pub const XMF_WEBM_REMUX_KEEP_MATROSKA: u32 = 4;

/// The index is at the start of the file.
pub const XMF_MP4_LAYOUT_INDEX_FIRST: u32 = 1;
/// The index is at the end of the file.
pub const XMF_MP4_LAYOUT_INDEX_LAST: u32 = 2;
/// Each fragment has its own index.
pub const XMF_MP4_LAYOUT_FRAGMENTS: u32 = 3;
/// Starts at the exact time instead of the key frame before.
pub const XMF_MP4_CUT_EXACT: u32 = 1;

/// Counter mode, which almost all the programs have.
pub const XMF_MP4_SCHEME_CENC: u32 = 1;
/// Chained blocks, which the programs of Apple need.
pub const XMF_MP4_SCHEME_CBCS: u32 = 2;

pub const XMF_MP4_CONTAINER_WEBM: u32 = 1;
/// Matroska (.mkv).
pub const XMF_MP4_CONTAINER_MATROSKA: u32 = 2;
pub const XMF_MP4_CONTAINER_MP4: u32 = 3;
/// Leaves out the video and audio tracks that the output cannot have, instead of failing.
pub const XMF_MP4_CONVERT_LEAVE_OUT_TRACKS: u32 = 1;

pub const XMF_MUXER_FILE_OPEN_ERROR: c_int = -1001;
pub const XMF_MUXER_PARSER_ERROR: c_int = -1002;
pub const XMF_MUXER_MUXER_ERROR: c_int = -1003;

pub use converter::*;
pub use decoder::*;
pub use h264::*;
pub use preview::*;
#[doc(inline)]
pub use raw::global::*;
pub use redactor::*;
pub use vpx::*;
pub use webm::*;

pub mod raw {
    use super::*;

    crate::macros::external_library!(feature = "dlopen", Api, "xmf",
        functions:
            // BipBuffer
            fn XmfBipBuffer_Grow(ctx: *mut XmfBipBuffer, size: usize) -> bool,
            fn XmfBipBuffer_Clear(ctx: *mut XmfBipBuffer) -> (),
            fn XmfBipBuffer_UsedSize(ctx: *mut XmfBipBuffer) -> usize,
            fn XmfBipBuffer_BufferSize(ctx: *mut XmfBipBuffer) -> usize,
            fn XmfBipBuffer_Read(ctx: *mut XmfBipBuffer, data: *mut u8, size: usize) -> c_int,
            fn XmfBipBuffer_Write(ctx: *mut XmfBipBuffer, data: *const u8, size: usize) -> c_int,
            fn XmfBipBuffer_New(size: usize) -> *mut XmfBipBuffer,
            fn XmfBipBuffer_Free(ctx: *mut XmfBipBuffer) -> (),

            // Recorder
            fn XmfRecorder_UpdateFrame(ctx: *mut XmfRecorder, buffer: *const u8, updateX: u32, updateY: u32, updateWidth: u32, updateHeight: u32, surfaceStep: u32) -> (),
            fn XmfRecorder_GetTimeout(ctx: *mut XmfRecorder) -> u32,
            fn XmfRecorder_Timeout(ctx: *mut XmfRecorder) -> (),
            fn XmfRecorder_SetCodec(ctx: *mut XmfRecorder, codec: u32) -> bool,
            fn XmfRecorder_SetResizeMode(ctx: *mut XmfRecorder, mode: u32) -> bool,
            fn XmfRecorder_SetChromaFormat(ctx: *mut XmfRecorder, format: u32) -> bool,
            fn XmfRecorder_SetMinimumFrameRate(ctx: *mut XmfRecorder, frameRate: u32) -> (),
            fn XmfRecorder_GetFrameRate(ctx: *mut XmfRecorder) -> u32,
            fn XmfRecorder_SetFrameRate(ctx: *mut XmfRecorder, frameRate: u32) -> (),
            fn XmfRecorder_SetFrameSize(ctx: *mut XmfRecorder, frameWidth: u32, frameHeight: u32) -> (),
            fn XmfRecorder_SetVideoQuality(ctx: *mut XmfRecorder, videoQuality: u32) -> (),
            fn XmfRecorder_SetKeyFrameInterval(ctx: *mut XmfRecorder, interval: u32) -> (),
            fn XmfRecorder_SetMaxFrameInterval(ctx: *mut XmfRecorder, interval: u32) -> (),
            fn XmfRecorder_SetCuesFirst(ctx: *mut XmfRecorder, enabled: bool) -> (),
            fn XmfRecorder_SetAudioFormat(ctx: *mut XmfRecorder, format: u32, sampleRate: u32, channels: u32) -> bool,
            fn XmfRecorder_SetAudioBitRate(ctx: *mut XmfRecorder, bitRate: u32) -> (),
            fn XmfRecorder_UpdateAudio(ctx: *mut XmfRecorder, samples: *const c_void, frameCount: u32, time: u64) -> bool,
            fn XmfRecorder_SetEventsEnabled(ctx: *mut XmfRecorder, enabled: bool) -> (),
            fn XmfRecorder_AddEvent(ctx: *mut XmfRecorder, kind: *const c_char, text: *const c_char, time: u64) -> bool,
            fn XmfRecorder_SetTag(ctx: *mut XmfRecorder, name: *const c_char, value: *const c_char) -> bool,
            fn XmfRecorder_SetEncryptionKey(ctx: *mut XmfRecorder, key: *const u8, keyId: *const u8, keyIdSize: u32) -> bool,
            fn XmfRecorder_SetSigningKey(ctx: *mut XmfRecorder, key: *const u8) -> bool,
            fn XmfRecorder_SetCurrentTime(ctx: *mut XmfRecorder, currentTime: u64) -> (),
            fn XmfRecorder_GetCurrentTime(ctx: *mut XmfRecorder) -> u64,
            fn XmfRecorder_SetFileName(ctx: *mut XmfRecorder, filename: *const c_char) -> (),
            fn XmfRecorder_SetBipBuffer(ctx: *mut XmfRecorder, bb: *mut XmfBipBuffer) -> (),
            fn XmfRecorder_Init(ctx: *mut XmfRecorder) -> bool,
            fn XmfRecorder_Uninit(ctx: *mut XmfRecorder) -> (),
            fn XmfRecorder_GetError(ctx: *mut XmfRecorder) -> u32,
            fn XmfRecorder_New() -> *mut XmfRecorder,
            fn XmfRecorder_Free(ctx: *mut XmfRecorder) -> (),

            // Muxer
            fn XmfWebMMuxer_Remux(ctx: *mut XmfWebMMuxer, inputPath: *const c_char, outputPath: *const c_char) -> c_int,
            fn XmfWebMMuxer_RemuxEx(ctx: *mut XmfWebMMuxer, inputPath: *const c_char, outputPath: *const c_char, flags: u32) -> c_int,
            fn XmfWebMMuxer_New() -> *mut XmfWebMMuxer,
            fn XmfWebMMuxer_Free(ctx: *mut XmfWebMMuxer) -> (),
            fn XmfMp4_Remux(inputPath: *const c_char, outputPath: *const c_char) -> c_int,

            // Preview
            fn XmfPreview_Open(path: *const c_char, error: *mut c_int) -> *mut XmfPreview,
            fn XmfPreview_OpenWithKey(path: *const c_char, key: *const u8, error: *mut c_int) -> *mut XmfPreview,
            fn XmfPreview_Close(preview: *mut XmfPreview) -> (),
            fn XmfPreview_GetDuration(preview: *const XmfPreview) -> u64,
            fn XmfPreview_GetPicture(preview: *mut XmfPreview, time: u64, mode: u32, maxWidth: u32, maxHeight: u32, picture: *mut XmfPreviewPicture) -> c_int,
            fn XmfPreview_GetFirstPicture(preview: *mut XmfPreview, maxWidth: u32, maxHeight: u32, picture: *mut XmfPreviewPicture) -> c_int,
            fn XmfPreview_SaveClip(preview: *mut XmfPreview, path: *const c_char, count: u32, pictureDuration: u64, maxWidth: u32, maxHeight: u32) -> c_int,

            // Converter
            fn XmfConverter_Open(inputPath: *const c_char, error: *mut c_int) -> *mut XmfConverter,
            fn XmfConverter_Close(converter: *mut XmfConverter) -> (),
            fn XmfConverter_SetCodec(converter: *mut XmfConverter, codec: u32) -> bool,
            fn XmfConverter_SetFormat(converter: *mut XmfConverter, format: u32) -> bool,
            fn XmfConverter_SetQuality(converter: *mut XmfConverter, quality: u32) -> bool,
            fn XmfConverter_SetFrameRate(converter: *mut XmfConverter, frameRate: u32) -> bool,
            fn XmfConverter_SetKeyFrameInterval(converter: *mut XmfConverter, interval: u32) -> bool,
            fn XmfConverter_SetThreads(converter: *mut XmfConverter, threads: u32) -> bool,
            fn XmfConverter_GetLosses(converter: *const XmfConverter, outputPath: *const c_char) -> u32,
            fn XmfConverter_Run(converter: *mut XmfConverter, outputPath: *const c_char, progress: XmfConverterProgress, context: *mut c_void) -> c_int,
            fn XmfConverter_GetLostPictures(converter: *const XmfConverter) -> u64,

            // Redactor
            fn XmfRedactor_Open(inputPath: *const c_char, error: *mut c_int) -> *mut XmfRedactor,
            fn XmfRedactor_Close(redactor: *mut XmfRedactor) -> (),
            fn XmfRedactor_AddArea(redactor: *mut XmfRedactor, area: *const XmfRedactArea) -> c_int,
            fn XmfRedactor_SilenceSound(redactor: *mut XmfRedactor, start: u64, end: u64) -> c_int,
            fn XmfRedactor_RemoveTexts(redactor: *mut XmfRedactor, start: u64, end: u64) -> c_int,
            fn XmfRedactor_RemoveTags(redactor: *mut XmfRedactor) -> (),
            fn XmfRedactor_DropTransparency(redactor: *mut XmfRedactor) -> (),
            fn XmfRedactor_DropTracks(redactor: *mut XmfRedactor) -> (),
            fn XmfRedactor_Run(redactor: *mut XmfRedactor, outputPath: *const c_char, progress: XmfRedactorProgress, context: *mut c_void) -> c_int,
            fn XmfRedactor_GetRemainingTexts(redactor: *const XmfRedactor) -> u64,
            fn XmfRedactor_GetLostPictures(redactor: *const XmfRedactor) -> u64,

            // MP4 metadata
            fn XmfMp4Metadata_Read(path: *const c_char, error: *mut c_int) -> *mut XmfMp4Metadata,
            fn XmfMp4Metadata_Free(metadata: *mut XmfMp4Metadata) -> (),
            fn XmfMp4Metadata_Write(metadata: *const XmfMp4Metadata, inputPath: *const c_char, outputPath: *const c_char) -> c_int,
            fn XmfMp4Metadata_GetTagCount(metadata: *const XmfMp4Metadata) -> u32,
            fn XmfMp4Metadata_GetTagName(metadata: *const XmfMp4Metadata, index: u32) -> *const c_char,
            fn XmfMp4Metadata_GetTagValue(metadata: *const XmfMp4Metadata, index: u32) -> *const c_char,
            fn XmfMp4Metadata_SetTag(metadata: *mut XmfMp4Metadata, name: *const c_char, value: *const c_char) -> c_int,
            fn XmfMp4Metadata_RemoveTags(metadata: *mut XmfMp4Metadata, name: *const c_char) -> c_int,
            fn XmfMp4Metadata_GetChapterCount(metadata: *const XmfMp4Metadata) -> u32,
            fn XmfMp4Metadata_GetChapter(metadata: *const XmfMp4Metadata, index: u32, start: *mut u64) -> *const c_char,
            fn XmfMp4Metadata_AddChapter(metadata: *mut XmfMp4Metadata, start: u64, title: *const c_char) -> c_int,
            fn XmfMp4Metadata_RemoveChapters(metadata: *mut XmfMp4Metadata) -> (),
            fn XmfMp4Metadata_GetCoverCount(metadata: *const XmfMp4Metadata) -> u32,
            fn XmfMp4Metadata_GetCover(metadata: *const XmfMp4Metadata, index: u32, size: *mut usize) -> *const u8,
            fn XmfMp4Metadata_AddCover(metadata: *mut XmfMp4Metadata, data: *const u8, size: usize) -> c_int,
            fn XmfMp4Metadata_RemoveCovers(metadata: *mut XmfMp4Metadata) -> (),

            // MP4 reader
            fn XmfMp4Reader_Open(path: *const c_char, error: *mut c_int) -> *mut XmfMp4Reader,
            fn XmfMp4Reader_Close(reader: *mut XmfMp4Reader) -> (),
            fn XmfMp4Reader_GetTrackCount(reader: *const XmfMp4Reader) -> u32,
            fn XmfMp4Reader_GetTrack(reader: *const XmfMp4Reader, track: u32, info: *mut XmfWebMTrackInfo) -> c_int,
            fn XmfMp4Reader_GetDuration(reader: *const XmfMp4Reader) -> u64,
            fn XmfMp4Reader_GetTagCount(reader: *const XmfMp4Reader) -> u32,
            fn XmfMp4Reader_GetTag(reader: *const XmfMp4Reader, index: u32, tag: *mut XmfWebMTag) -> c_int,
            fn XmfMp4Reader_SetTrackEnabled(reader: *mut XmfMp4Reader, track: u32, enabled: bool) -> c_int,
            fn XmfMp4Reader_NextFrame(reader: *mut XmfMp4Reader, frame: *mut XmfWebMFrame) -> c_int,
            fn XmfMp4Reader_Seek(reader: *mut XmfMp4Reader, time: u64, keyTime: *mut u64) -> c_int,

            // Reader
            fn XmfWebMReader_Open(path: *const c_char, error: *mut c_int) -> *mut XmfWebMReader,
            fn XmfWebMReader_Close(reader: *mut XmfWebMReader) -> (),
            fn XmfWebMReader_GetTrackCount(reader: *const XmfWebMReader) -> u32,
            fn XmfWebMReader_GetTrack(reader: *const XmfWebMReader, track: u32, info: *mut XmfWebMTrackInfo) -> c_int,
            fn XmfWebMReader_GetKeyId(reader: *const XmfWebMReader, track: u32, keyId: *mut u8, keyIdSize: *mut u32) -> c_int,
            fn XmfWebMReader_AddKey(reader: *mut XmfWebMReader, key: *const u8, keyId: *const u8, keyIdSize: u32) -> c_int,
            fn XmfWebMReader_GetDuration(reader: *const XmfWebMReader) -> u64,
            fn XmfWebMReader_GetChapterCount(reader: *const XmfWebMReader) -> u32,
            fn XmfWebMReader_GetChapter(reader: *const XmfWebMReader, index: u32, chapter: *mut XmfWebMChapter) -> c_int,
            fn XmfWebMReader_GetTagCount(reader: *const XmfWebMReader) -> u32,
            fn XmfWebMReader_GetTag(reader: *const XmfWebMReader, index: u32, tag: *mut XmfWebMTag) -> c_int,
            fn XmfWebMReader_GetAttachmentCount(reader: *const XmfWebMReader) -> u32,
            fn XmfWebMReader_GetAttachment(reader: *const XmfWebMReader, index: u32, attachment: *mut XmfWebMAttachment) -> c_int,
            fn XmfWebMReader_ReadAttachment(reader: *mut XmfWebMReader, index: u32, offset: u64, buffer: *mut u8, size: usize, read: *mut usize) -> c_int,
            fn XmfWebMReader_SetTrackEnabled(reader: *mut XmfWebMReader, track: u32, enabled: bool) -> c_int,
            fn XmfWebMReader_NextFrame(reader: *mut XmfWebMReader, frame: *mut XmfWebMFrame) -> c_int,
            fn XmfWebMReader_Seek(reader: *mut XmfWebMReader, time: u64, keyTime: *mut u64) -> c_int,
            fn XmfWebMReader_Refresh(reader: *mut XmfWebMReader) -> c_int,

            // Writer
            fn XmfWebMWriter_New() -> *mut XmfWebMWriter,
            fn XmfWebMWriter_Free(writer: *mut XmfWebMWriter) -> (),
            fn XmfWebMWriter_SetFileName(writer: *mut XmfWebMWriter, path: *const c_char) -> c_int,
            fn XmfWebMWriter_SetBipBuffer(writer: *mut XmfWebMWriter, buffer: *mut XmfBipBuffer) -> c_int,
            fn XmfWebMWriter_SetCuesRoom(writer: *mut XmfWebMWriter, size: u32) -> c_int,
            fn XmfWebMWriter_AddTrack(writer: *mut XmfWebMWriter, info: *const XmfWebMTrackInfo) -> c_int,
            fn XmfWebMWriter_WriteFrame(writer: *mut XmfWebMWriter, frame: *const XmfWebMFrame) -> c_int,
            fn XmfWebMWriter_WriteText(writer: *mut XmfWebMWriter, track: u32, time: u64, duration: u64, text: *const c_char) -> c_int,
            fn XmfWebMWriter_AddChapter(writer: *mut XmfWebMWriter, chapter: *const XmfWebMChapter) -> c_int,
            fn XmfWebMWriter_AddTag(writer: *mut XmfWebMWriter, tag: *const XmfWebMTag) -> c_int,
            fn XmfWebMWriter_Finish(writer: *mut XmfWebMWriter) -> c_int,

            // Video decoder
            fn XmfVideoDecoder_New(codec: u32, threads: u32) -> *mut XmfVideoDecoder,
            fn XmfVideoDecoder_Free(decoder: *mut XmfVideoDecoder) -> (),
            fn XmfVideoDecoder_SetCodecPrivate(decoder: *mut XmfVideoDecoder, data: *const u8, size: usize) -> c_int,
            fn XmfVideoDecoder_SetColors(decoder: *mut XmfVideoDecoder, matrix: u32, range: u32) -> c_int,
            fn XmfVideoDecoder_Decode(decoder: *mut XmfVideoDecoder, data: *const u8, size: usize, time: u64) -> c_int,
            fn XmfVideoDecoder_DecodeWithAlpha(decoder: *mut XmfVideoDecoder, data: *const u8, size: usize, alpha: *const u8, alpha_size: usize, time: u64) -> c_int,
            fn XmfVideoDecoder_NextFrame(decoder: *mut XmfVideoDecoder, frame: *mut XmfVideoFrame) -> c_int,
            fn XmfVideoDecoder_Flush(decoder: *mut XmfVideoDecoder) -> c_int,
            fn XmfVideoDecoder_Reset(decoder: *mut XmfVideoDecoder) -> c_int,
            fn XmfVideoDecoder_ToBgra(decoder: *mut XmfVideoDecoder, bgra: *mut u8, width: u32, height: u32, stride: u32) -> c_int,
            fn XmfVideoDecoder_ToBgraAreas(decoder: *mut XmfVideoDecoder, bgra: *mut u8, width: u32, height: u32, stride: u32, areas: *const XmfArea, areaCount: usize) -> c_int,
            fn XmfVideoDecoder_SetLowDelay(decoder: *mut XmfVideoDecoder, enabled: u32) -> c_int,
            fn XmfVideoDecoder_GetCodedPlanes(decoder: *mut XmfVideoDecoder, planes: *mut XmfYuvPlanes) -> c_int,

            // H.264 of remote desktops
            fn XmfH264Encoder_New(config: *const XmfH264EncoderConfig) -> *mut XmfH264Encoder,
            fn XmfH264Encoder_Free(encoder: *mut XmfH264Encoder) -> (),
            fn XmfH264Encoder_SetRate(encoder: *mut XmfH264Encoder, bitrate: u32, frameRate: u32, maxFrameSize: u32) -> c_int,
            fn XmfH264Encoder_SetQuality(encoder: *mut XmfH264Encoder, minQuantizer: u32, maxQuantizer: u32) -> c_int,
            fn XmfH264Encoder_SetSecondPicture(encoder: *mut XmfH264Encoder, time: u32) -> c_int,
            fn XmfH264Encoder_EncodeBgra(encoder: *mut XmfH264Encoder, bgra: *const u8, stride: usize, time: u64, options: *const XmfH264FrameOptions) -> c_int,
            fn XmfH264Encoder_EncodeYuv(encoder: *mut XmfH264Encoder, picture: u32, planes: *const XmfYuvPlanes, time: u64, options: *const XmfH264FrameOptions) -> c_int,
            fn XmfH264Encoder_GetPictureSize(encoder: *const XmfH264Encoder, width: *mut u32, height: *mut u32) -> c_int,
            fn XmfH264Encoder_NextPacket(encoder: *mut XmfH264Encoder, packet: *mut XmfH264Packet) -> c_int,
            fn XmfH264Encoder_IsComplete(encoder: *const XmfH264Encoder) -> c_int,
            fn XmfH264Joiner_New(colors: u32, mainChroma: u32) -> *mut XmfH264Joiner,
            fn XmfH264Joiner_Free(joiner: *mut XmfH264Joiner) -> (),
            fn XmfH264Joiner_SetThreads(joiner: *mut XmfH264Joiner, threads: u32) -> c_int,
            fn XmfH264Joiner_TakePicture(joiner: *mut XmfH264Joiner, picture: u32, decoder: *const XmfVideoDecoder) -> c_int,
            fn XmfH264Joiner_SetPicture(joiner: *mut XmfH264Joiner, picture: u32, planes: *const XmfYuvPlanes) -> c_int,
            fn XmfH264Joiner_ToBgra(joiner: *mut XmfH264Joiner, picture: u32, bgra: *mut u8, width: u32, height: u32, stride: usize, areas: *const XmfArea, areaCount: usize) -> c_int,

            // Editing
            fn XmfWebM_ConvertContainer(inputPath: *const c_char, outputPath: *const c_char, container: u32, flags: u32, leftOut: *mut u32) -> c_int,
            fn XmfWebM_CutFile(inputPath: *const c_char, outputPath: *const c_char, start: u64, end: u64, realStart: *mut u64) -> c_int,
            fn XmfWebM_GetLosses(inputPath: *const c_char, outputPath: *const c_char, losses: *mut u32) -> c_int,
            fn XmfWebM_GetTrackExtension(inputPath: *const c_char, track: u32, extension: *mut c_char, capacity: u32) -> c_int,
            fn XmfWebM_ExtractTrack(inputPath: *const c_char, track: u32, outputPath: *const c_char) -> c_int,
            fn XmfWebMChanges_New() -> *mut XmfWebMChanges,
            fn XmfWebMChanges_Free(changes: *mut XmfWebMChanges) -> (),
            fn XmfWebMChanges_SetTitle(changes: *mut XmfWebMChanges, title: *const c_char) -> c_int,
            fn XmfWebMChanges_RemoveTags(changes: *mut XmfWebMChanges, name: *const c_char) -> c_int,
            fn XmfWebMChanges_AddTag(changes: *mut XmfWebMChanges, tag: *const XmfWebMTag) -> c_int,
            fn XmfWebMChanges_RemoveChapters(changes: *mut XmfWebMChanges) -> c_int,
            fn XmfWebMChanges_AddChapter(changes: *mut XmfWebMChanges, chapter: *const XmfWebMChapter) -> c_int,
            fn XmfWebMChanges_RemoveAttachment(changes: *mut XmfWebMChanges, index: u32) -> c_int,
            fn XmfWebMChanges_AddAttachment(changes: *mut XmfWebMChanges, attachment: *const XmfWebMAttachment, path: *const c_char) -> c_int,
            fn XmfWebMChanges_Apply(changes: *mut XmfWebMChanges, path: *const c_char) -> c_int,
            fn XmfWebM_JoinFiles(inputPaths: *const *const c_char, count: u32, outputPath: *const c_char, starts: *mut u64, failedInput: *mut u32) -> c_int,
            fn XmfWebM_SplitFile(inputPath: *const c_char, outputPath: *const c_char, maxDuration: u64, maxSize: u64) -> c_int,
            fn XmfWebM_ShortenFile(inputPath: *const c_char, outputPath: *const c_char, maxPause: u64, flags: u32, removed: *mut XmfWebMPart, capacity: u32) -> c_int,

            fn XmfMp4_CopyFile(inputPath: *const c_char, outputPath: *const c_char, layout: u32, fragmentDuration: u64, tracks: *const u32, trackCount: u32) -> c_int,
            fn XmfMp4_CutFile(inputPath: *const c_char, outputPath: *const c_char, start: u64, end: u64, flags: u32, realStart: *mut u64) -> c_int,
            fn XmfMp4_JoinFiles(inputPaths: *const *const c_char, count: u32, outputPath: *const c_char, starts: *mut u64, failedInput: *mut u32) -> c_int,
            fn XmfMp4_SplitFile(inputPath: *const c_char, outputPath: *const c_char, maxDuration: u64, maxSize: u64) -> c_int,
            fn XmfMp4_ConvertContainer(inputPath: *const c_char, outputPath: *const c_char, container: u32, flags: u32, leftOut: *mut u32) -> c_int,
            fn XmfMp4_WriteSegments(inputPath: *const c_char, folderPath: *const c_char, minDuration: u64, flags: u32, leftOut: *mut u32) -> c_int,

            // Encryption
            fn XmfMp4_ChangeKey(inputPath: *const c_char, outputPath: *const c_char, oldKeys: *const XmfMp4Key, oldKeyCount: u32, newKey: *const XmfMp4Key, scheme: u32) -> c_int,
            fn XmfMp4_GetKeyIds(path: *const c_char, ids: *mut u8, capacity: u32) -> c_int,
            fn XmfWebM_ChangeKey(inputPath: *const c_char, outputPath: *const c_char, oldKey: *const u8, newKey: *const u8, newKeyId: *const u8, newKeyIdSize: u32) -> c_int,

            // Signatures
            fn XmfWebM_GetPublicKey(key: *const u8, publicKey: *mut u8) -> c_int,
            fn XmfWebM_CheckSignature(path: *const c_char, publicKey: *const u8, info: *mut XmfWebMSignatureInfo) -> c_int,

            // Repair
            fn XmfWebM_CheckFile(path: *const c_char, flags: u32, problems: *mut XmfWebMProblem, capacity: u32) -> c_int,
            fn XmfWebM_RepairFile(inputPath: *const c_char, outputPath: *const c_char, headerPath: *const c_char, flags: u32, problems: *mut XmfWebMProblem, capacity: u32) -> c_int,

            // Live stream
            fn XmfLiveStream_New(maxSize: usize) -> *mut XmfLiveStream,
            fn XmfLiveStream_Free(stream: *mut XmfLiveStream) -> (),
            fn XmfLiveStream_Write(stream: *mut XmfLiveStream, data: *const u8, size: usize) -> c_int,
            fn XmfLiveStream_GetStart(stream: *const XmfLiveStream, data: *mut *const u8, size: *mut usize, time: *mut u64) -> c_int,

            // Audio decoder
            fn XmfAudioDecoder_New(codec: u32, codecPrivate: *const u8, size: usize, codecDelay: u64, error: *mut c_int) -> *mut XmfAudioDecoder,
            fn XmfAudioDecoder_Free(decoder: *mut XmfAudioDecoder) -> (),
            fn XmfAudioDecoder_GetFormat(decoder: *mut XmfAudioDecoder, sampleRate: *mut u32, channels: *mut u32, maxPacketLength: *mut u32) -> c_int,
            fn XmfAudioDecoder_Decode(decoder: *mut XmfAudioDecoder, data: *const u8, size: usize, time: u64, discardPadding: i64, samples: *mut i16, capacity: u32, start: *mut u64) -> c_int,
            fn XmfAudioDecoder_DecodeFloat(decoder: *mut XmfAudioDecoder, data: *const u8, size: usize, time: u64, discardPadding: i64, samples: *mut f32, capacity: u32, start: *mut u64) -> c_int,
            fn XmfAudioDecoder_Reset(decoder: *mut XmfAudioDecoder) -> c_int,

            // Opus decoder
            fn XmfOpusDecoder_New(codecPrivate: *const u8, size: usize, sampleRate: u32, channels: u32) -> *mut XmfOpusDecoder,
            fn XmfOpusDecoder_Free(decoder: *mut XmfOpusDecoder) -> (),
            fn XmfOpusDecoder_Decode(decoder: *mut XmfOpusDecoder, data: *const u8, size: usize, time: u64, discardPadding: i64, samples: *mut i16, capacity: u32, start: *mut u64) -> c_int,
            fn XmfOpusDecoder_Reset(decoder: *mut XmfOpusDecoder) -> c_int,

            // Image
            fn XmfImage_LoadFile(filename: *const c_char, data: *mut *mut u8, width: *mut u32, height: *mut u32, step: *mut u32) -> bool,
            fn XmfImage_SaveFile(filename: *const c_char, data: *const u8, width: u32, height: u32, step: u32) -> bool,
            fn XmfImage_FreeData(data: *mut u8) -> (),
            fn XmfAvif_LoadFile(filename: *const c_char, data: *mut *mut u8, width: *mut u32, height: *mut u32, step: *mut u32) -> bool,
            fn XmfAvif_SaveFile(filename: *const c_char, data: *const u8, width: u32, height: u32, step: u32, quality: u32) -> bool,
            fn XmfAvif_SaveMemory(data: *const u8, width: u32, height: u32, step: u32, quality: u32, file: *mut *mut u8, fileSize: *mut usize) -> bool,
            fn XmfJpeg_LoadFile(filename: *const c_char, data: *mut *mut u8, width: *mut u32, height: *mut u32, step: *mut u32) -> bool,
            fn XmfJpeg_SaveFile(filename: *const c_char, data: *const u8, width: u32, height: u32, step: u32, quality: u32) -> bool,
            fn XmfJpeg_SaveMemory(data: *const u8, width: u32, height: u32, step: u32, quality: u32, file: *mut *mut u8, fileSize: *mut usize) -> bool,
            fn XmfWebP_LoadFile(filename: *const c_char, data: *mut *mut u8, width: *mut u32, height: *mut u32, step: *mut u32) -> bool,
            fn XmfWebP_SaveFile(filename: *const c_char, data: *const u8, width: u32, height: u32, step: u32, quality: u32) -> bool,
            fn XmfWebP_SaveLosslessFile(filename: *const c_char, data: *const u8, width: u32, height: u32, step: u32, level: u32) -> bool,
            fn XmfWebP_SaveMemory(data: *const u8, width: u32, height: u32, step: u32, quality: u32, file: *mut *mut u8, fileSize: *mut usize) -> bool,

            // VPX Encoder
            fn XmfVpxEncoder_Create(config: XmfVpxEncoderConfig) -> *mut XmfVpxEncoder,
            fn XmfVpxEncoder_CreateEx(config: XmfVpxEncoderConfig, quantizer_range: *const XmfVpxEncoderQuantizerRange) -> *mut XmfVpxEncoder,
            fn XmfVpxEncoder_EncodeFrame(ctx: *mut XmfVpxEncoder, image: *const XmfVpxImage, pts: i64, duration: c_ulong, flags: u32) -> c_int,
            fn XmfVpxEncoder_EncodeBgra(ctx: *mut XmfVpxEncoder, bgra: *const u8, stride: u32, pts: i64, duration: c_ulong, flags: u32) -> c_int,
            fn XmfVpxEncoder_GetEncodedFrame(ctx: *mut XmfVpxEncoder, output: *mut *mut u8, output_size: *mut usize) -> c_int,
            fn XmfVpxEncoder_Flush(ctx: *mut XmfVpxEncoder) -> c_int,
            fn XmfVpxEncoder_Destroy(ctx: *mut XmfVpxEncoder) -> c_int,
            fn XmfVpxEncoder_GetLastError(ctx: *const XmfVpxEncoder) -> XmfVpxEncoderError,
            fn XmfVpxEncoder_GetLastCreateError() -> XmfVpxEncoderError,
            fn XmfVpxEncoder_FreeEncodedFrame(input :*mut u8) -> (),
            fn XmfVpxEncoder_GetPacket(ctx: *mut XmfVpxEncoder, itr:*mut VpxIterator) -> *mut XmfVpxPacket,

            // VPX Decoder
            fn XmfVpxDecoder_Create(cfg: XmfVpxDecoderConfig) -> *mut XmfVpxDecoder,
            fn XmfVpxDecoder_Decode(ctx: *mut XmfVpxDecoder, data: *const u8, size: u32) -> c_int,
            fn XmfVpxDecoder_GetNextFrame(ctx: *mut XmfVpxDecoder) -> *mut XmfVpxImage,
            fn XmfVpxDecoder_GetLastError(ctx: *mut XmfVpxDecoder) -> XmfVpxDecoderError,
            fn XmfVpxDecoder_Destroy(ctx: *mut XmfVpxDecoder) -> (),

            // VPX Image
            fn XmfVpxImage_Destroy(ctx: *mut XmfVpxImage) -> (),
            fn XmfVpxImage_GetWidth(image: *const XmfVpxImage) -> u32,
            fn XmfVpxImage_GetHeight(image: *const XmfVpxImage) -> u32,
            fn XmfVpxImage_GetFormat(image: *const XmfVpxImage) -> c_int,
            fn XmfVpxImage_GetPlane(image: *const XmfVpxImage, plane: c_int) -> *const u8,
            fn XmfVpxImage_GetStride(image: *const XmfVpxImage, plane: c_int) -> c_int,
            fn XmfVpxImage_GetColorSpace(image: *const XmfVpxImage) -> c_int,
            fn XmfVpxImage_GetColorRange(image: *const XmfVpxImage) -> c_int,

            // VPX Packet
            fn XmfVpxPacket_Destroy(packet: *mut XmfVpxPacket) -> (),
            fn XmfVpxPacket_GetKind(packet: *mut XmfVpxPacket) -> XmfVpxPacketKind,
            fn XmfVpxPacket_GetFrame(packet: *const XmfVpxPacket) -> *mut XmfVpxFrame,
            fn XmfVpxPacket_IsEmpty(packet: *const XmfVpxPacket) -> bool,

            // VPX Frame
            fn XmfVpxFrame_Destroy(frame: *mut XmfVpxFrame) -> (),
            fn XmfVpxFrame_GetSize(frame: *const XmfVpxFrame) -> usize,
            fn XmfVpxFrame_GetPts(frame: *const XmfVpxFrame) -> i64,
            fn XmfVpxFrame_GetDuration(frame: *const XmfVpxFrame) -> c_ulong,
            fn XmfVpxFrame_GetFlags(frame: *const XmfVpxFrame) -> u32,
            fn XmfVpxFrame_GetPartitionId(frame: *const XmfVpxFrame) -> c_int,
            fn XmfVpxFrame_GetWidth(frame: *const XmfVpxFrame, layer: c_int) -> u32,
            fn XmfVpxFrame_GetHeight(frame: *const XmfVpxFrame, layer: c_int) -> u32,
            fn XmfVpxFrame_GetSpatialLayerEncoded(frame: *const XmfVpxFrame, layer: c_int) -> u8,
            fn XmfVpxFrame_GetBuffer(frame: *const XmfVpxFrame, buffer: *mut *const u8, size: *mut usize) -> c_int,
            fn XmfVpxFrame_GetAlpha(frame: *const XmfVpxFrame, buffer: *mut *const u8, size: *mut usize) -> c_int,

    );
}
