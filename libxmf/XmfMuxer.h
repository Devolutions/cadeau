#include <xmf/xmf.h>
#ifndef XMF_MUXER_H
#define XMF_MUXER_H

typedef struct xmf_webm_muxer XmfWebMMuxer;

/** Options of XmfWebMMuxer_RemuxEx, which can be combined. */
typedef enum
{
	/**
	 * Puts the index of the key frames before the frames.
	 *
	 * Players can then seek as soon as they have the start of the file, for instance over HTTP.
	 */
	XMF_WEBM_REMUX_CUES_FIRST = 1,

	/**
	 * Copies all the video, audio and WebVTT tracks with all their settings, the chapters and the tags.
	 *
	 * Otherwise, the frames of all the tracks of a type go to the last one, and these are lost: display size, cropping,
	 * stereo mode, language, default duration, flags and IDs of the tracks, title and date of the file, text tracks,
	 * chapters, and the tags that are after the frames.
	 */
	XMF_WEBM_REMUX_KEEP_ALL = 2,

	/**
	 * Also copies what only Matroska files (.mkv) have, such as H.264 video, any subtitles and attached files.
	 *
	 * The copy of a Matroska file is then one too, so its name should end with ".mkv". This changes nothing for a WebM file.
	 */
	XMF_WEBM_REMUX_KEEP_MATROSKA = 4,
} XmfWebMRemuxFlags;

#ifdef __cplusplus
extern "C" {
#endif

	XMF_EXPORT XmfWebMMuxer* XmfWebMMuxer_New();

	/**
	 * Copies a WebM recording, which may not have been finished, to a new file that players can seek in.
	 *
	 * Encrypted frames stay encrypted, with the same key. A file whose frames are compressed, or encrypted in another way than
	 * WebM allows, is refused, and the output is not touched.
	 *
	 * @return The same values as XmfWebMMuxer_RemuxEx.
	 */
	XMF_EXPORT int XmfWebMMuxer_Remux(XmfWebMMuxer* muxer, const char* inputPath, const char* outputPath);

	/**
	 * Same as XmfWebMMuxer_Remux, with options.
	 *
	 * This is for a recording that was only interrupted. When something in the middle of the file is damaged or missing, this can
	 * return 0 although the copy stops there. XmfWebM_CheckFile finds this, and XmfWebM_RepairFile also copies the rest.
	 *
	 * @param flags  Values of XmfWebMRemuxFlags, or 0 for the same file as XmfWebMMuxer_Remux.
	 * @return 0, or -1001 if a file cannot be opened, -1002 if the input is invalid, -1003 if the output cannot be written,
	 *         -1011 if frames are compressed, or encrypted in another way than WebM allows, or 1 for another error,
	 *         such as an unknown flag.
	 */
	XMF_EXPORT int XmfWebMMuxer_RemuxEx(XmfWebMMuxer* muxer, const char* inputPath, const char* outputPath, uint32_t flags);

	XMF_EXPORT void XmfWebMMuxer_Free(XmfWebMMuxer *muxer);

	/**
	 * Copies an MP4 recording, which may not have been finished, to a new file with its index at the start. Players can then
	 * seek as soon as they have the start of the file, for instance over HTTP.
	 *
	 * This repairs a recording of XMF_RECORDER_CODEC_H264 that was interrupted, and gives a stream of a buffer an index. The
	 * copy of a file of another program has all its tracks, with any codec, and its chapters, tags and dates. The copy of an
	 * encrypted file needs the same keys.
	 *
	 * @return 0, or -1001 if a file cannot be opened, -1002 if the input is invalid or has no frame, -1003 if the output
	 *         cannot be written, or 1 for another error.
	 */
	XMF_EXPORT int XmfMp4_Remux(const char* inputPath, const char* outputPath);

#ifdef __cplusplus
}
#endif

#endif /* XMF_WEBMMUXER_H */
