#ifndef XMF_WEBM_EDIT_H
#define XMF_WEBM_EDIT_H

#include <xmf/xmf.h>

#include "XmfWebMTypes.h"

/**
 * Cuts, joins, splits and converts WebM files.
 *
 * The frames are copied, and not encoded again: this is fast, and loses no quality. Video, sound, text tracks, chapters
 * and tags are kept. Files whose frames are compressed are refused. Times are in nanoseconds. Paths are in UTF-8. An
 * output cannot be one of the inputs. After an error, it can be incomplete.
 *
 * When the name of the output ends with ".mkv", ".mka", ".mks" or ".mk3d", the copy of a Matroska file is one too, with all its
 * tracks, attached files and lists of chapters. Otherwise it only has what WebM allows, and XmfWebM_GetLosses tells
 * what is left out. This is also true for the functions of XmfWebMRepair.h and XmfWebMShorten.h.
 *
 * Matroska files can have pictures that come after later ones, such as the B-frames of H.264. When the last pictures of a
 * cut need some from after its end, the copy has these too, marked as invisible. Not all players know this mark, and these can
 * show them for a fraction of a second.
 *
 * Encrypted files do not need their key: the copy has the same frames, which need the same key. The time from one packet of
 * sound to the next then tells how long they last. If they do not all last the same, the sound can end a little too early or
 * too late.
 */

#ifdef __cplusplus
extern "C" {
#endif

	/** Kinds of files that XmfWebM_ConvertContainer makes. */
	typedef enum
	{
		XMF_WEBM_CONTAINER_WEBM = 1,
	} XmfWebMContainer;

	/** Flags of XmfWebM_ConvertContainer. */
	typedef enum
	{
		/** Leaves out the video and audio tracks that the output cannot have, instead of failing. */
		XMF_WEBM_CONVERT_LEAVE_OUT_TRACKS = 1,
	} XmfWebMConvertFlags;

	/**
	 * Copies what is between two times.
	 *
	 * The copy starts at the key frame at or before the start, or at the start of the file if there is none. This can be long
	 * before when the screen is still. If nothing changes for more than 10 seconds before the start, the copy starts less than a
	 * second before it instead: the pictures from the key frame on are very close together, and the time after them is left out.
	 *
	 * Do not use this function to hide something. The copy has more than what is between the times: the pictures from the
	 * key frame to the start, which players show, and about 100 ms of sound before the copy starts. The decoder needs this
	 * sound, and players do not play it, but anyone can take it out of the file.
	 *
	 * @param end        0 for the end of the file.
	 * @param realStart  Time of the input at which the copy starts. It can be null.
	 * @return 0 or an XmfWebMError. XMF_WEBM_ERROR_NOTHING means that there is nothing between the times.
	 */
	XMF_EXPORT int XmfWebM_CutFile(const char* inputPath, const char* outputPath, uint64_t start, uint64_t end, uint64_t* realStart);

	/**
	 * Copies several files to one, one after the other.
	 *
	 * They must have the same video codec, depth, format and colors. The size can change, unless there is a display size.
	 * Opus sound can be mono or stereo, and silence fills what is missing. Other sound codecs must be the same everywhere.
	 *
	 * Encrypted files must all have the same key ID. There is no silence for them, since it would not be encrypted: the sound
	 * can have holes, where some players stop, and either all the files must have sound, or none. Two files that were encrypted
	 * with the same key must not have the same IVs, or what they have can be read without the key. Joining them does not change
	 * this.
	 *
	 * When nothing comes for more than a second at the start of a file, as in a part of a live stream, this time is left out, except
	 * in the first file.
	 *
	 * @param starts       Time of the output at which each file starts: there must be room for "count" values. It can be null.
	 * @param failedInput  After an error, index of the file that has it, from 0, or "count" if it is not about one of them.
	 *                     It can be null.
	 * @return 0 or an XmfWebMError. XMF_WEBM_ERROR_DIFFERENT_VIDEO, XMF_WEBM_ERROR_DIFFERENT_AUDIO and
	 *         XMF_WEBM_ERROR_DIFFERENT_KEY mean that a file cannot follow the previous ones. The output is then not touched.
	 */
	XMF_EXPORT int XmfWebM_JoinFiles(const char* const* inputPaths, uint32_t count, const char* outputPath, uint64_t* starts, uint32_t* failedInput);

	/**
	 * Copies a file to several ones, which start at key frames.
	 *
	 * They are as long as the limits allow. One only goes over a limit when it has a single key frame.
	 *
	 * @param outputPath   Name of the files, where a number is added: "a.webm" gives "a-1.webm", "a-2.webm" and so on. Files
	 *                     that exist are replaced.
	 * @param maxDuration  Longest duration, or 0 for no limit.
	 * @param maxSize      Largest size in bytes, or 0 for no limit. One of the limits is necessary.
	 * @return Number of files, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebM_SplitFile(const char* inputPath, const char* outputPath, uint64_t maxDuration, uint64_t maxSize);

	/**
	 * Copies a Matroska file (.mkv) to a WebM file, without encoding it again.
	 *
	 * The video must be in VP8, VP9 or AV1, and the sound in Opus or Vorbis. SRT subtitles become WebVTT ones: they keep their
	 * times, and bold, italic and underlined text, but not their colors and positions. WebVTT subtitles only lose their
	 * styles. Other subtitles and attachments are left out. Unlike with the other functions, the frames can be compressed with zlib.
	 *
	 * @param container  XMF_WEBM_CONTAINER_WEBM.
	 * @param flags      XmfWebMConvertFlags, or 0.
	 * @param leftOut    Number of tracks that are not in the output, or that would not be when the error is XMF_WEBM_ERROR_TRACK.
	 *                   It is 0 after other errors. It can be null.
	 * @return 0 or an XmfWebMError. After XMF_WEBM_ERROR_TRACK and XMF_WEBM_ERROR_NOTHING, which means that no video or sound is
	 *         left, the output was not touched.
	 */
	XMF_EXPORT int XmfWebM_ConvertContainer(const char* inputPath, const char* outputPath, uint32_t container, uint32_t flags, uint32_t* leftOut);

	/**
	 * Tells what a copy of this file would not have, before making it with one of the functions above, XmfWebM_RepairFile or
	 * XmfWebM_ShortenFile.
	 *
	 * It is always 0 when the name of the output ends with ".mkv", ".mka", ".mks" or ".mk3d". Otherwise, WebM cannot have sound in other
	 * codecs than Opus and Vorbis, video in other ones than VP8, VP9 and AV1, other texts than WebVTT, some of the chapters, and
	 * attached files. For the copies of a part of the file, this is about the whole file.
	 *
	 * XmfWebM_ConvertContainer does better: it keeps SRT subtitles, which count as a loss here.
	 *
	 * @param outputPath  Only its name is used. The file does not have to exist, and is not touched.
	 * @param losses      Values of XmfConverterLoss, as for XmfConverter_GetLosses: XMF_CONVERTER_LOSS_SOUND, XMF_CONVERTER_LOSS_TEXT,
	 *                    XMF_CONVERTER_LOSS_CHAPTERS, XMF_CONVERTER_LOSS_OTHER_VIDEO, which is here any video that is left out, and
	 *                    XMF_CONVERTER_LOSS_ATTACHMENTS. It is 0 after an error.
	 * @return 0 or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebM_GetLosses(const char* inputPath, const char* outputPath, uint32_t* losses);

#ifdef __cplusplus
}
#endif

#endif /* XMF_WEBM_EDIT_H */
