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

/**
 * Changes the title, tags, chapters and attached files of a finished WebM or Matroska file, without a copy. This takes the same short time
 * for any size.
 *
 * Choose what to change, then call XmfWebMChanges_Apply. The same changes can be made to several files. An object can be used from any
 * thread, but only by one at a time.
 */
typedef struct xmf_webm_changes XmfWebMChanges;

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

	/**
	 * Tells in which kind of file XmfWebM_ExtractTrack saves a track.
	 *
	 * @param track      Number of the track among all those of the file, from 1, as "cadeau info" shows it. It can be different from the one of
	 *                   XmfWebMReader, which does not have the tracks that it cannot read.
	 * @param extension  Receives the usual end of the name of such a file, such as "h264", "ivf" or "srt", or an empty text if the track cannot be
	 *                   saved alone: Opus and Vorbis sound, subtitles that are pictures, and encrypted tracks, for example.
	 * @param capacity   Bytes of extension, with the null character. 8 is enough.
	 * @return 0 or an XmfWebMError. XMF_WEBM_ERROR_NOTHING means that the file has fewer tracks, and XMF_WEBM_ERROR_ARGUMENT also that the
	 *         capacity is too small.
	 */
	XMF_EXPORT int XmfWebM_GetTrackExtension(const char* inputPath, uint32_t track, char* extension, uint32_t capacity);

	/**
	 * Saves one track alone, in the usual file format of its codec, without decoding it.
	 *
	 * Most of these formats have no times: pauses in the track, and its delay, are lost. IVF files and subtitles keep them. To save an
	 * attached file, see XmfWebMReader_ReadAttachment.
	 *
	 * @param track  The one of XmfWebM_GetTrackExtension.
	 * @return 0 or an XmfWebMError. XMF_WEBM_ERROR_TRACK means that there is no such track, or that it cannot be saved alone. The output is not
	 *         touched then.
	 */
	XMF_EXPORT int XmfWebM_ExtractTrack(const char* inputPath, uint32_t track, const char* outputPath);

	/** @return Changes to give to XmfWebMChanges_Free, or NULL after an error. */
	XMF_EXPORT XmfWebMChanges* XmfWebMChanges_New(void);

	/** @param changes  It can be NULL. */
	XMF_EXPORT void XmfWebMChanges_Free(XmfWebMChanges* changes);

	/**
	 * Replaces the title.
	 *
	 * @param title  In UTF-8. NULL or an empty one removes the title.
	 * @return 0 or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebMChanges_SetTitle(XmfWebMChanges* changes, const char* title);

	/**
	 * Removes tags that are in the file, and never those of XmfWebMChanges_AddTag. To replace a tag, call both.
	 *
	 * @param name  Name of the tags about the whole file to remove, or NULL for all the tags, also those about tracks.
	 * @return 0 or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebMChanges_RemoveTags(XmfWebMChanges* changes, const char* name);

	/**
	 * Adds a tag about the whole file.
	 *
	 * @param tag  Its texts are copied. The track must be 0.
	 * @return 0 or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebMChanges_AddTag(XmfWebMChanges* changes, const XmfWebMTag* tag);

	/**
	 * Removes all the chapters of the file, and none of XmfWebMChanges_AddChapter.
	 *
	 * @return 0 or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebMChanges_RemoveChapters(XmfWebMChanges* changes);

	/**
	 * Adds a chapter to a new list, which replaces all the chapters of the file. To keep them, add them too: see
	 * XmfWebMReader_GetChapter.
	 *
	 * @param chapter  Its texts are copied.
	 * @return 0 or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebMChanges_AddChapter(XmfWebMChanges* changes, const XmfWebMChapter* chapter);

	/**
	 * Removes an attached file.
	 *
	 * @param index  The one of XmfWebMReader_GetAttachment. It does not change when others are removed.
	 * @return 0 or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebMChanges_RemoveAttachment(XmfWebMChanges* changes, uint32_t index);

	/**
	 * Attaches a file after the other ones. Only Matroska files can have some.
	 *
	 * @param attachment  Its texts are copied. The name is necessary. Players look for a cover ("cover.jpg") and for fonts by their names and
	 *                    types. NULL as the type means any bytes. The size is not used.
	 * @param path        File that has the content. XmfWebMChanges_Apply reads it.
	 * @return 0 or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebMChanges_AddAttachment(XmfWebMChanges* changes, const XmfWebMAttachment* attachment, const char* path);

	/**
	 * Changes a file, which must not be in use elsewhere.
	 *
	 * The frames and their index do not move. What is removed is erased from the file, but not from its disk: an old copy can still be
	 * there.
	 *
	 * @return 0 or an XmfWebMError. The file is not changed after these:
	 *         - XMF_WEBM_ERROR_NO_ROOM: a title is too long for the free place at the start of a WebM file, or the recording was not
	 *           finished, for example. Change a copy that XmfWebMMuxer_RemuxEx made, with XMF_WEBM_REMUX_KEEP_ALL and
	 *           XMF_WEBM_REMUX_KEEP_MATROSKA;
	 *         - XMF_WEBM_ERROR_SIGNATURE: the file is signed, and the signature would not be right any more;
	 *         - XMF_WEBM_ERROR_ARGUMENT: a chapter or a tag is not valid, there is no such attached file, or it is a WebM file, which
	 *           cannot have some.
	 */
	XMF_EXPORT int XmfWebMChanges_Apply(XmfWebMChanges* changes, const char* path);

#ifdef __cplusplus
}
#endif

#endif /* XMF_WEBM_EDIT_H */
