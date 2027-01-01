#ifndef XMF_WEBM_TYPES_H
#define XMF_WEBM_TYPES_H

#include <xmf/xmf.h>

/** Errors of the functions that read or write WebM files, or that read MP4 files. */
typedef enum
{
	/** The file cannot be opened. */
	XMF_WEBM_ERROR_OPEN = -1001,
	/** The file does not have the right format, or it is damaged. */
	XMF_WEBM_ERROR_INVALID_FILE = -1002,
	/** The file cannot be written. */
	XMF_WEBM_ERROR_WRITE = -1003,
	/** The file ends in the middle of its headers. If it is still being written, try again later. */
	XMF_WEBM_ERROR_INCOMPLETE_FILE = -1004,
	/** The file cannot be read. */
	XMF_WEBM_ERROR_READ = -1005,
	/** An argument is not valid. */
	XMF_WEBM_ERROR_ARGUMENT = -1006,
	/** Internal error. */
	XMF_WEBM_ERROR_INTERNAL = -1007,
	/** The frame is older than the previous one of its track, or than the last picture. */
	XMF_WEBM_ERROR_ORDER = -1008,
	/** There is nothing to write. */
	XMF_WEBM_ERROR_NO_FRAME = -1009,
	/** Too many frames wait for one of another track. */
	XMF_WEBM_ERROR_TOO_MUCH_WAITING = -1010,
	/** The frame is compressed or encrypted. See XmfWebMTrackInfo::encoding. */
	XMF_WEBM_ERROR_ENCODED = -1011,
	/** There is nothing to copy. */
	XMF_WEBM_ERROR_NOTHING = -1012,
	/** The video tracks are too different, to be joined for instance. */
	XMF_WEBM_ERROR_DIFFERENT_VIDEO = -1013,
	/** The audio tracks are too different, to be joined for instance. */
	XMF_WEBM_ERROR_DIFFERENT_AUDIO = -1014,
	/** The file has no video. */
	XMF_WEBM_ERROR_NO_VIDEO = -1015,
	/** The key is not the one of the file. */
	XMF_WEBM_ERROR_WRONG_KEY = -1016,
	/** The files do not have the same key, or only one of them is encrypted. */
	XMF_WEBM_ERROR_DIFFERENT_KEY = -1017,
	/** This library was built without this function. */
	XMF_WEBM_ERROR_UNSUPPORTED = -1018,
	/** The output cannot have one of the video or audio tracks. */
	XMF_WEBM_ERROR_TRACK = -1019,
	/** The application cancelled the work. */
	XMF_WEBM_ERROR_CANCELLED = -1020,
	/** An area is not black in the copy, some sound is not silent, or the list of the events has something else. The copy was removed. See XmfRedactor.h. */
	XMF_WEBM_ERROR_NOT_HIDDEN = -1021,
	/** The file is not signed, was changed or is damaged, or another key signed it. See XmfWebMSignature.h. */
	XMF_WEBM_ERROR_SIGNATURE = -1022,
	/** The file has no room for the changes, or was not finished. A copy of it can be changed. See XmfWebMChanges_Apply. */
	XMF_WEBM_ERROR_NO_ROOM = -1023,
} XmfWebMError;

typedef enum
{
	XMF_WEBM_VIDEO = 1,
	XMF_WEBM_AUDIO = 2,
	/** Text with times. See XmfWebMFrame::data. */
	XMF_WEBM_TEXT = 3,
} XmfWebMTrackType;

typedef enum
{
	/** Another codec, named by XmfWebMTrackInfo::codec_id. */
	XMF_WEBM_CODEC_OTHER = 0,
	XMF_WEBM_CODEC_VP8 = 1,
	XMF_WEBM_CODEC_VP9 = 2,
	XMF_WEBM_CODEC_AV1 = 3,
	XMF_WEBM_CODEC_OPUS = 4,
	XMF_WEBM_CODEC_VORBIS = 5,
	/** WebVTT text to show on the picture, for people who do not know the language. */
	XMF_WEBM_CODEC_SUBTITLES = 6,
	/** WebVTT text to show on the picture, for people who cannot hear the sound. */
	XMF_WEBM_CODEC_CAPTIONS = 7,
	/** WebVTT text that describes the picture, to be read aloud. */
	XMF_WEBM_CODEC_DESCRIPTIONS = 8,
	/** WebVTT text for programs, such as the events of a recording. Players do not show it. */
	XMF_WEBM_CODEC_METADATA = 9,
	/**
	 * Frames with start codes, and with their parameter sets before the key frames. XmfMp4Reader has them, and XmfWebMReader for
	 * Matroska files (.mkv). They cannot be written to WebM files.
	 */
	XMF_WEBM_CODEC_H264 = 10,
	/** Subtitles of Matroska files (.mkv), in the format of SRT files. They cannot be written to WebM files. */
	XMF_WEBM_CODEC_SRT = 11,
} XmfWebMCodec;

/** Why the frames of a track cannot be read. */
typedef enum
{
	/** They can be read. */
	XMF_WEBM_ENCODING_NONE = 0,
	/**
	 * They are compressed, or stored in an unknown way. This is only possible in Matroska files. XmfWebMReader reads those that
	 * are compressed with zlib, so they do not count.
	 */
	XMF_WEBM_ENCODING_COMPRESSED = 1,
	/** They are encrypted. XmfWebMReader_AddKey can give their key, and the encoding is then XMF_WEBM_ENCODING_NONE. */
	XMF_WEBM_ENCODING_ENCRYPTED = 2,
} XmfWebMEncoding;

/** Flags of XmfWebMTrackInfo. */
typedef enum
{
	/** The track is not meant to be used. */
	XMF_WEBM_TRACK_DISABLED = 1,
	/** Players do not choose this track by themselves. */
	XMF_WEBM_TRACK_NOT_DEFAULT = 2,
	/** Subtitles to show even when the user did not ask for them, such as those of a foreign sentence. */
	XMF_WEBM_TRACK_FORCED = 4,
	/** The pictures of a video track are interlaced. */
	XMF_WEBM_TRACK_INTERLACED = 8,
	/**
	 * The pictures of a video track have transparency: see the alpha of XmfWebMFrame. Only VP8 and VP9 have it.
	 */
	XMF_WEBM_TRACK_TRANSPARENT = 16,
} XmfWebMTrackFlags;

/** Settings of a track. Those that do not apply to it are 0 or NULL. */
typedef struct
{
	/** sizeof(XmfWebMTrackInfo), so that fields can be added later. */
	uint32_t struct_size;
	/** XmfWebMTrackType */
	uint32_t type;
	/** XmfWebMCodec */
	uint32_t codec;
	/** Size of the encoded pictures. */
	uint32_t width;
	uint32_t height;
	/** Size at which players show the pictures, or 0 if it is the same. Its unit is usually the pixel. */
	uint32_t display_width;
	uint32_t display_height;
	/**
	 * Colors, as codes of ITU-T H.273 where 2 means unknown. They are unknown too when all four values are 0.
	 *
	 * Set all four, or none. Without the primaries and the transfer function, Chrome and Edge can stop after the first picture of
	 * a VP9 video with BT.709 and the full range, without an error.
	 *
	 * The recordings of XmfRecorder have 1, 13, 1 and the full range.
	 */
	uint32_t color_primaries;
	uint32_t color_transfer;
	uint32_t color_matrix;
	/** 1 for the studio range, 2 for the full range, 0 if unknown. */
	uint32_t color_range;
	uint32_t channels;
	/** In Hz. */
	double sampling_frequency;
	/** Nanoseconds to remove from the start of the decoded sound. */
	uint64_t codec_delay;
	/** Nanoseconds to decode before the sound is right, after a seek. */
	uint64_t seek_pre_roll;
	/** Nanoseconds between two frames, or 0 if this is not constant or unknown. */
	uint64_t default_duration;
	/** Data that the decoder needs before the first frame. The WebVTT text of a Matroska file (.mkv) can have its styles there. */
	const uint8_t* codec_private;
	size_t codec_private_size;
	/** Name of the codec in the file, such as "V_VP8". */
	const char* codec_id;
	/** Name of the track in UTF-8. */
	const char* name;
	/** Language, such as "fr-CA" or "fre". NULL usually means English. */
	const char* language;
	/** XmfWebMEncoding. When it is not 0, reading a frame of this track gives XMF_WEBM_ERROR_ENCODED. */
	uint32_t encoding;
	/** Values of XmfWebMTrackFlags. */
	uint32_t flags;
} XmfWebMTrackInfo;

/** Flags of XmfWebMFrame. */
typedef enum
{
	/** Decoding can start at this frame. */
	XMF_WEBM_KEY_FRAME = 1,
} XmfWebMFrameFlags;

typedef struct
{
	/** sizeof(XmfWebMFrame), so that fields can be added later. */
	uint32_t struct_size;
	/** Number of the track: 1 for the first one. */
	uint32_t track;
	/** Values of XmfWebMFrameFlags. */
	uint32_t flags;
	/** Always 0. */
	uint32_t reserved;
	/** In nanoseconds. */
	uint64_t time;
	/** In nanoseconds, or 0 if it is unknown. Most files only have it for text. */
	uint64_t duration;
	/** Nanoseconds to remove from the end of the decoded sound, or from its start if negative. */
	int64_t discard_padding;
	/**
	 * Encoded data. For WebVTT text, this is UTF-8 without a null character at the end, made of these parts:
	 * - an identifier, usually empty, and a line feed;
	 * - WebVTT settings such as "line:0", usually empty, and a line feed;
	 * - the text, which can have several lines.
	 *
	 * With XMF_WEBM_CODEC_SRT, there is only the text. It can have tags, such as "<i>".
	 */
	const uint8_t* data;
	size_t size;
	/**
	 * Transparency of a VP8 or VP9 picture, for XmfVideoDecoder_DecodeWithAlpha, or NULL if there is none. This is another
	 * packet of the same codec, whose Y plane is the alpha. The track has the flag XMF_WEBM_TRACK_TRANSPARENT.
	 */
	const uint8_t* alpha;
	size_t alpha_size;
} XmfWebMFrame;

/** Named moment, that players show as a mark to seek to. */
typedef struct
{
	/** sizeof(XmfWebMChapter), so that fields can be added later. */
	uint32_t struct_size;
	/** Always 0. */
	uint32_t reserved;
	/** In nanoseconds. */
	uint64_t start;
	/** In nanoseconds, or 0 if the chapter ends where the next one starts. */
	uint64_t end;
	/** Title in UTF-8, or NULL. */
	const char* title;
	/** Language of the title, such as "fr-CA" or "fre". NULL means English. */
	const char* language;
	/** Name for programs in UTF-8, such as the identifier of a WebVTT cue, or NULL. */
	const char* id;
} XmfWebMChapter;

/** Flags of XmfWebMTag. */
typedef enum
{
	/** Another tag with the same name is the original one. This one is a translation, for example. */
	XMF_WEBM_TAG_NOT_DEFAULT = 1,
} XmfWebMTagFlags;

/** Name and value about a file or a track. */
typedef struct
{
	/** sizeof(XmfWebMTag), so that fields can be added later. */
	uint32_t struct_size;
	/** Number of the track, or 0 for the whole file. */
	uint32_t track;
	/** Name in UTF-8, usually in capitals. Matroska defines some of them, such as "TITLE", "COMMENT" and "DATE_RECORDED". */
	const char* name;
	/** Value in UTF-8, or NULL if it is not a text. */
	const char* value;
	/** Language of the value, such as "fr-CA" or "fre", or NULL if it is unknown. */
	const char* language;
	/** Value that is not a text, or NULL. A tag has either a value or data, and neither can be empty. */
	const uint8_t* data;
	size_t data_size;
	/** Values of XmfWebMTagFlags. */
	uint32_t flags;
} XmfWebMTag;

/**
 * File that is inside a Matroska file (.mkv), such as a cover or a font.
 *
 * Do not trust what is here, since it comes from the file. The name can be a path, such as "..\..\program.exe": do not write to
 * the path that it gives, choose a name instead.
 */
typedef struct
{
	/** sizeof(XmfWebMAttachment), so that fields can be added later. */
	uint32_t struct_size;
	/** Always 0. */
	uint32_t reserved;
	/** Name of the file in UTF-8, or NULL. */
	const char* name;
	/** Type of the content, such as "image/png", or NULL. The content can be something else. */
	const char* media_type;
	/** Text about the file in UTF-8, or NULL. */
	const char* description;
	/** Bytes of the content. */
	uint64_t size;
} XmfWebMAttachment;

#endif /* XMF_WEBM_TYPES_H */
