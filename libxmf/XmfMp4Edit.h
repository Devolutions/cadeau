#ifndef XMF_MP4_EDIT_H
#define XMF_MP4_EDIT_H

#include <xmf/xmf.h>

#include "XmfWebMTypes.h"

/**
 * Copies, cuts, joins and splits MP4 files, and QuickTime ones (.mov).
 *
 * The files can come from any program. All their tracks are copied with any codec, and with their names, languages, chapters and
 * tags. The frames are not encoded again: this is fast, and loses no quality. Encrypted files are refused with
 * XMF_WEBM_ERROR_ENCODED.
 *
 * Times are in nanoseconds. Paths are in UTF-8. An output cannot be one of the inputs. It is not touched when an input is
 * invalid. After another error, it can be incomplete.
 */

#ifdef __cplusplus
extern "C" {
#endif

	/** How XmfMp4_CopyFile organizes a file. */
	typedef enum
	{
		/** The index is at the start: players can begin before they have the whole file. */
		XMF_MP4_LAYOUT_INDEX_FIRST = 1,
		/** The index is at the end. */
		XMF_MP4_LAYOUT_INDEX_LAST = 2,
		/** Each fragment has its own index, as in a live stream. This is for Media Source Extensions in a browser. */
		XMF_MP4_LAYOUT_FRAGMENTS = 3,
	} XmfMp4Layout;

	/** Flags of XmfMp4_CutFile. */
	typedef enum
	{
		/** Starts at the exact time instead of the key frame before. See XmfMp4_CutFile. */
		XMF_MP4_CUT_EXACT = 1,
	} XmfMp4CutFlags;

	/**
	 * Copies a file, or some of its tracks.
	 *
	 * @param layout            XmfMp4Layout.
	 * @param fragmentDuration  Shortest duration of a fragment, for XMF_MP4_LAYOUT_FRAGMENTS. They start with a key frame, so they can
	 *                          last longer. With 0, each key frame starts one.
	 * @param tracks            Numbers of the tracks to copy, as "cadeau info" shows them. It can be null.
	 * @param trackCount        How many there are, or 0 for all the tracks.
	 * @return 0 or an XmfWebMError. XMF_WEBM_ERROR_NOTHING means that there is nothing in these tracks.
	 */
	XMF_EXPORT int XmfMp4_CopyFile(const char* inputPath, const char* outputPath, uint32_t layout, uint64_t fragmentDuration, const uint32_t* tracks, uint32_t trackCount);

	/**
	 * Copies what is between two times.
	 *
	 * The copy starts at the key frame of the video at or before the start. With XMF_MP4_CUT_EXACT, it starts at the time that is
	 * asked. It then still has the frames from the key frame on, which are needed to show the next ones, and tells
	 * players not to show them. FFmpeg and Chromium follow this. Media Foundation, in Windows, does not, and starts at the key frame.
	 *
	 * Do not use this function to hide something. The copy has more than what is between the times: these frames, and up to
	 * 100 ms of sound before the start, which the decoder needs.
	 *
	 * @param end        0 for the end of the file.
	 * @param flags      XmfMp4CutFlags, or 0.
	 * @param realStart  Time of the input at which the copy starts. It can be null.
	 * @return 0 or an XmfWebMError. XMF_WEBM_ERROR_NOTHING means that there is nothing between the times.
	 */
	XMF_EXPORT int XmfMp4_CutFile(const char* inputPath, const char* outputPath, uint64_t start, uint64_t end, uint32_t flags, uint64_t* realStart);

	/**
	 * Copies several files to one, one after the other.
	 *
	 * Tracks of the same kind follow each other, first those that have the same language. The others are added, and start later. The
	 * video must have the same codec everywhere, and the sound the same codec and settings. The size of the video can change, but
	 * not all players support this. Tags and covers are those of the first file.
	 *
	 * @param starts       Time of the output at which each file starts: there must be room for "count" values. It can be null.
	 * @param failedInput  After an error, index of the file that has it, from 0, or "count" if it is not about one of them.
	 *                     It can be null.
	 * @return 0 or an XmfWebMError. XMF_WEBM_ERROR_DIFFERENT_VIDEO and XMF_WEBM_ERROR_DIFFERENT_AUDIO mean that a file cannot
	 *         follow the previous ones. The output is then not touched.
	 */
	XMF_EXPORT int XmfMp4_JoinFiles(const char* const* inputPaths, uint32_t count, const char* outputPath, uint64_t* starts, uint32_t* failedInput);

	/**
	 * Copies a file to several ones, which start at key frames of the video.
	 *
	 * They are as long as the limits allow. One only goes over a limit when there is no key frame before.
	 *
	 * @param outputPath   Name of the files, where a number is added: "a.mp4" gives "a-1.mp4", "a-2.mp4" and so on. Files
	 *                     that exist are replaced.
	 * @param maxDuration  Longest duration, or 0 for no limit.
	 * @param maxSize      Largest size in bytes, or 0 for no limit. One of the limits is necessary.
	 * @return Number of files, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfMp4_SplitFile(const char* inputPath, const char* outputPath, uint64_t maxDuration, uint64_t maxSize);

#ifdef __cplusplus
}
#endif

#endif /* XMF_MP4_EDIT_H */
