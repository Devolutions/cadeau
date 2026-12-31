#ifndef XMF_WEBM_READER_H
#define XMF_WEBM_READER_H

#include <xmf/xmf.h>
#include "XmfWebMTypes.h"

/**
 * Reads the frames of a WebM file, from the start or from any time. It also reads other Matroska files (.mkv).
 *
 * The file may be cut short, or be a recording that is still being written. It does not need an index: the reader then
 * looks through the file at the first seek, and remembers what it found.
 *
 * A reader can be used from any thread, but only by one at a time.
 */
typedef struct xmf_webm_reader XmfWebMReader;

#ifdef __cplusplus
extern "C"
{
#endif

	/**
	 * Opens a file. Other programs can still write to it.
	 *
	 * @param path   Path in UTF-8. On Windows, it can also be in the ANSI code page.
	 * @param error  Receives 0 or an XmfWebMError. It can be NULL.
	 * @return The reader, to give to XmfWebMReader_Close, or NULL after an error.
	 */
	XMF_EXPORT XmfWebMReader* XmfWebMReader_Open(const char* path, int* error);

	/** Closes the file and frees the reader, which can be NULL. */
	XMF_EXPORT void XmfWebMReader_Close(XmfWebMReader* reader);

	/** @return The number of video, audio, WebVTT and SRT tracks. Other tracks are ignored, and their frames too. */
	XMF_EXPORT uint32_t XmfWebMReader_GetTrackCount(const XmfWebMReader* reader);

	/**
	 * Gets the settings of a track.
	 *
	 * @param track  Number of the track, from 1 to XmfWebMReader_GetTrackCount. This is not always the number in the file.
	 * @param info   Receives the settings. Set its struct_size first. What it points to is valid until the reader is closed.
	 * @return 0, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebMReader_GetTrack(const XmfWebMReader* reader, uint32_t track, XmfWebMTrackInfo* info);

	/**
	 * Gets the ID of the key of a track, so that the application can find the key.
	 *
	 * @param keyId      Receives the ID, or nothing if it is NULL.
	 * @param keyIdSize  Room at keyId, in bytes. Receives the size of the ID, which is 0 if the track is not encrypted. IDs of the
	 *                   recorder have at most 64 bytes, and those of other programs can be longer.
	 * @return 0, or XMF_WEBM_ERROR_ARGUMENT, for instance if there is not enough room. keyIdSize then has the size, if the
	 *         track exists.
	 */
	XMF_EXPORT int XmfWebMReader_GetKeyId(const XmfWebMReader* reader, uint32_t track, uint8_t* keyId, uint32_t* keyIdSize);

	/**
	 * Gives a key, so that XmfWebMReader_NextFrame decrypts the frames of the tracks that have it. Call it once for each key, and
	 * before the first frame. A second key with the same ID replaces the first one.
	 *
	 * This does not tell whether the key is right. XmfWebMReader_NextFrame does, with XMF_WEBM_ERROR_WRONG_KEY. In a file without
	 * video, a wrong key gives noise instead.
	 *
	 * @param key        16 bytes, which are copied.
	 * @param keyId      From 1 to 64 bytes. See XmfWebMReader_GetKeyId.
	 * @param keyIdSize  Size of keyId in bytes.
	 * @return 0, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebMReader_AddKey(XmfWebMReader* reader, const uint8_t* key, const uint8_t* keyId, uint32_t keyIdSize);

	/**
	 * @return The duration in nanoseconds, or 0 if the file does not tell it, like a recording that is not finished.
	 *         XmfWebMReader_Seek to UINT64_MAX then gives the time of the last key frame.
	 */
	XMF_EXPORT uint64_t XmfWebMReader_GetDuration(const XmfWebMReader* reader);

	/** @return The number of chapters. */
	XMF_EXPORT uint32_t XmfWebMReader_GetChapterCount(const XmfWebMReader* reader);

	/**
	 * Gets a chapter. When a file has several lists of chapters, this only gives those of the first one.
	 *
	 * @param index    From 0 to XmfWebMReader_GetChapterCount, excluded.
	 * @param chapter  Receives the chapter. Set its struct_size first. Its texts are valid until XmfWebMReader_Refresh, or
	 *                 until the reader is closed.
	 * @return 0, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebMReader_GetChapter(const XmfWebMReader* reader, uint32_t index, XmfWebMChapter* chapter);

	/** @return The number of tags. One that is about several tracks counts for each of them. */
	XMF_EXPORT uint32_t XmfWebMReader_GetTagCount(const XmfWebMReader* reader);

	/**
	 * Gets a tag. Those about a chapter or about another tag are left out, and so are those without a value.
	 *
	 * @param index  From 0 to XmfWebMReader_GetTagCount, excluded.
	 * @param tag    Receives the tag. Set its struct_size first. Its texts are valid until XmfWebMReader_Refresh, or until the
	 *               reader is closed.
	 * @return 0, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebMReader_GetTag(const XmfWebMReader* reader, uint32_t index, XmfWebMTag* tag);

	/** @return The number of files that are inside this one. WebM files have none, but other Matroska files can. */
	XMF_EXPORT uint32_t XmfWebMReader_GetAttachmentCount(const XmfWebMReader* reader);

	/**
	 * Gets what a file tells about an attachment. Read the warning of XmfWebMAttachment.
	 *
	 * @param index       From 0 to XmfWebMReader_GetAttachmentCount, excluded.
	 * @param attachment  Receives the attachment. Set its struct_size first. Its texts are valid until XmfWebMReader_Refresh, or
	 *                    until the reader is closed.
	 * @return 0, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebMReader_GetAttachment(const XmfWebMReader* reader, uint32_t index, XmfWebMAttachment* attachment);

	/**
	 * Reads a part of the content of an attachment. The next frame stays the same.
	 *
	 * @param index   From 0 to XmfWebMReader_GetAttachmentCount, excluded.
	 * @param offset  Where to start, from the start of the content.
	 * @param buffer  Receives the bytes.
	 * @param size    Size of the buffer.
	 * @param read    Receives the number of bytes. It is less than the size at the end of the content only, and 0 after it.
	 * @return 0, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebMReader_ReadAttachment(XmfWebMReader* reader, uint32_t index, uint64_t offset, uint8_t* buffer, size_t size, size_t* read);

	/**
	 * Skips the frames of a track, or returns them again. All the tracks are enabled at first.
	 *
	 * The data of the skipped frames is not read. To look for a text in a file, disable the other tracks. XmfWebMReader_Seek
	 * still uses the key frames of a video track that is disabled.
	 *
	 * @return 0, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebMReader_SetTrackEnabled(XmfWebMReader* reader, uint32_t track, bool enabled);

	/**
	 * Reads the next frame. The frames of all the tracks are in the order of the file.
	 *
	 * After XMF_WEBM_ERROR_INVALID_FILE, the next call continues after the damaged part if it can be found, and otherwise
	 * returns 0. After XMF_WEBM_ERROR_ENCODED, it continues after the frame that is compressed or encrypted. To ignore
	 * such frames, disable the tracks whose encoding is not 0.
	 *
	 * After XMF_WEBM_ERROR_READ, the next call tries to read the same frame again, so stop after a few tries.
	 *
	 * @param frame  Receives the frame. Set its struct_size first. Its data is valid until the next call with this reader.
	 * @return 1 if there is a frame, 0 at the end of the file, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebMReader_NextFrame(XmfWebMReader* reader, XmfWebMFrame* frame);

	/**
	 * Moves to the last key frame at or before a time, or to the first one if they are all later.
	 *
	 * It is a key frame of the first video track, or of the first audio track when there is no video. The next frames are
	 * this one and those that follow it in the file, of all the tracks. A text that started before the key frame is not among
	 * them, even if it still lasts: to know it, read the text track from the start.
	 *
	 * @param time     In nanoseconds.
	 * @param keyTime  Receives the time of the key frame, in nanoseconds. It can be NULL.
	 * @return 1, or 0 if there is no key frame and the position is the start of the file, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebMReader_Seek(XmfWebMReader* reader, uint64_t time, uint64_t* keyTime);

	/**
	 * Looks for what was added to a file that is still being written. The position does not change.
	 *
	 * When XmfWebMReader_NextFrame returned 0, this allows it to return the frames written since then. The duration, the
	 * chapters, the tags and the attachments can also change.
	 *
	 * @return 0, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfWebMReader_Refresh(XmfWebMReader* reader);

#ifdef __cplusplus
}
#endif

#endif /* XMF_WEBM_READER_H */
