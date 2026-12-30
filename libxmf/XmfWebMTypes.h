#ifndef XMF_WEBM_TYPES_H
#define XMF_WEBM_TYPES_H

#include <xmf/xmf.h>

/** Errors of the functions that read or write WebM files. */
typedef enum
{
	/** The file cannot be opened. */
	XMF_WEBM_ERROR_OPEN = -1001,
	/** The file is not a WebM file, or it is damaged. */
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
} XmfWebMError;

typedef enum
{
	XMF_WEBM_VIDEO = 1,
	XMF_WEBM_AUDIO = 2,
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
} XmfWebMCodec;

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
	/** Data that the decoder needs before the first frame. */
	const uint8_t* codec_private;
	size_t codec_private_size;
	/** Name of the codec in the file, such as "V_VP8". */
	const char* codec_id;
	/** Name of the track in UTF-8. */
	const char* name;
	/** Language, such as "fr-CA" or "fre". NULL usually means English. */
	const char* language;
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
	/** In nanoseconds, or 0 if it is unknown. */
	uint64_t duration;
	/** Nanoseconds to remove from the end of the decoded sound, or from its start if negative. */
	int64_t discard_padding;
	const uint8_t* data;
	size_t size;
} XmfWebMFrame;

#endif /* XMF_WEBM_TYPES_H */
