#ifndef XMF_WEBM_WRITER_H
#define XMF_WEBM_WRITER_H

#include <xmf/xmf.h>
#include "XmfBipBuffer.h"
#include "XmfWebMTypes.h"

/**
 * Writes encoded frames to a WebM file or stream, such as those of XmfVpxEncoder.
 *
 * Choose the output, add the tracks, write the frames, then call XmfWebMWriter_Finish.
 *
 * A writer can be used from any thread, but only by one at a time. When a thread gives the pictures and another one the
 * sound, use a lock, and see the order of the frames in XmfWebMWriter_WriteFrame.
 */
typedef struct xmf_webm_writer XmfWebMWriter;

#ifdef __cplusplus
extern "C"
{
#endif

	/** @return A writer to give to XmfWebMWriter_Free, or NULL after an error. */
	XMF_EXPORT XmfWebMWriter* XmfWebMWriter_New(void);

	/**
	 * Frees the writer, which can be NULL.
	 *
	 * Without XmfWebMWriter_Finish, the last frames can be missing from the file, and so are its duration and its index.
	 * XmfWebMMuxer_Remux can add these.
	 */
	XMF_EXPORT void XmfWebMWriter_Free(XmfWebMWriter* writer);

	/**
	 * Writes to a file. It is created with the first frame, and replaces an existing one.
	 *
	 * @param path  Path in UTF-8. On Windows, it can also be in the ANSI code page.
	 * @return 0, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebMWriter_SetFileName(XmfWebMWriter* writer, const char* path);

	/**
	 * Writes a live stream to a buffer, instead of a file. It has no duration.
	 *
	 * @param buffer  It can be freed at any time: the writer then goes on alone.
	 * @return 0, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebMWriter_SetBipBuffer(XmfWebMWriter* writer, XmfBipBuffer* buffer);

	/**
	 * Keeps room at the start of the file for the index of the key frames. Without this, the index is at the end.
	 *
	 * Players can then seek as soon as they have the start of the file, for instance over HTTP. A key frame of the first video
	 * track takes about 20 bytes. When there are too many of them, some are left out, and seeking is a little slower.
	 *
	 * @param size  In bytes, up to 16 MiB. 65536 is a good value: this is enough for 4 hours with a key frame every 5 seconds.
	 * @return 0, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebMWriter_SetCuesRoom(XmfWebMWriter* writer, uint32_t size);

	/**
	 * Adds a track. This is only possible before the first frame.
	 *
	 * Opus and Vorbis need codec_private. VP9 and AV1 do not: it is made from the first frame of the track. For this, the
	 * frames of other tracks that come before it wait in memory, for a second at most with VP9, and without limit with AV1.
	 *
	 * @param info  Settings, such as those from XmfWebMReader_GetTrack. Set the whole structure to 0 first, then struct_size,
	 *              type, codec, and width and height, or sampling_frequency and channels. Text needs nothing else.
	 *              Set all four colors or none: with only some of them, Chrome and Edge can stop after the first picture.
	 *              A track whose encoding is not 0 is refused.
	 * @return The number of the track, from 1, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebMWriter_AddTrack(XmfWebMWriter* writer, const XmfWebMTrackInfo* info);

	/**
	 * Writes a frame. Its data is copied.
	 *
	 * The frames of a track must come in the order of their times, or with the same time. A frame must not be older than the
	 * last picture either, whatever its track, or than the last frame when there is no video. Such a frame gives
	 * XMF_WEBM_ERROR_ORDER. A picture can thus come after sound that is up to 30 seconds later, but not the reverse. The
	 * writer puts them in order.
	 *
	 * A time of 2^63 ns or more, with the duration, gives XMF_WEBM_ERROR_ARGUMENT, since nothing could read the file.
	 *
	 * After XMF_WEBM_ERROR_OPEN, XMF_WEBM_ERROR_ARGUMENT, XMF_WEBM_ERROR_ORDER and XMF_WEBM_ERROR_TOO_MUCH_WAITING, only this
	 * frame is lost, and the next ones can be written. After XMF_WEBM_ERROR_WRITE, all the next calls fail too.
	 *
	 * In a file with video, sound and text wait in memory for the next picture. They are not in the file before that.
	 *
	 * @param frame  Frame to write. Set the whole structure to 0 first, then the fields:
	 *               - time: it is rounded down to the millisecond;
	 *               - duration: optional. It is stored for text. For the other frames, it is only used for the duration of the
	 *                 file. Without it, the file ends when its last frame starts;
	 *               - flags: XMF_WEBM_KEY_FRAME for the key frames of video. It is not needed for sound. The first frame of
	 *                 a VP9 or AV1 track without codec_private must be a key frame;
	 *               - alpha: optional, and only for a track with the flag XMF_WEBM_TRACK_TRANSPARENT. A key frame must have the
	 *                 transparency of a key frame.
	 * @return 0, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebMWriter_WriteFrame(XmfWebMWriter* writer, const XmfWebMFrame* frame);

	/**
	 * Writes a text of a text track. This is simpler than XmfWebMWriter_WriteFrame, and has the same rules for the order.
	 *
	 * In subtitles and captions, write "&amp;" for "&" and "&lt;" for "<": players take these characters as WebVTT markup.
	 * Programs that convert the track to a WebVTT file cut the text at an empty line, and at "-->".
	 *
	 * For the events of a recording, use a track with XMF_WEBM_CODEC_METADATA. They are in the file soon after they are
	 * written, unlike chapters. A finished file also has a list of them at its end, for players: a program that changes the text
	 * of an event without making another file must change both.
	 *
	 * @param time      In nanoseconds. It is rounded down to the millisecond.
	 * @param duration  In nanoseconds, or 0 if it is unknown. Players may not show a text without a duration.
	 * @param text      Text in UTF-8.
	 * @return 0, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebMWriter_WriteText(XmfWebMWriter* writer, uint32_t track, uint64_t time, uint64_t duration, const char* text);

	/**
	 * Adds a chapter. This is possible at any time before XmfWebMWriter_Finish, in any order.
	 *
	 * The chapters are written by XmfWebMWriter_Finish: they are lost without it. Do not use them for a live stream, where
	 * nothing tells where they are.
	 *
	 * @param chapter  Chapter to add. Its texts are copied.
	 * @return 0, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebMWriter_AddChapter(XmfWebMWriter* writer, const XmfWebMChapter* chapter);

	/**
	 * Adds a tag. This is possible at any time before XmfWebMWriter_Finish.
	 *
	 * Those that come before the first frame are at the start of the file. The other ones are written by XmfWebMWriter_Finish,
	 * like the chapters.
	 *
	 * @param tag  Tag to add. Its texts are copied. The track must exist.
	 * @return 0, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebMWriter_AddTag(XmfWebMWriter* writer, const XmfWebMTag* tag);

	/**
	 * Completes and closes the output. The writer can only be freed after this, even if it fails.
	 *
	 * @return 0, or an XmfWebMError. It is XMF_WEBM_ERROR_NO_FRAME if no frame was written, or no picture when there is a
	 *         video track.
	 */
	XMF_EXPORT int XmfWebMWriter_Finish(XmfWebMWriter* writer);

#ifdef __cplusplus
}
#endif

#endif /* XMF_WEBM_WRITER_H */
