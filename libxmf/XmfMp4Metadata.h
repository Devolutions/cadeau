#ifndef XMF_MP4_METADATA_H
#define XMF_MP4_METADATA_H

#include <stddef.h>

#include <xmf/xmf.h>

#include "XmfWebMTypes.h"

/**
 * Reads and changes the tags, the chapters and the covers of MP4 files, and of QuickTime ones (.mov), from any program.
 *
 * XmfMp4Metadata_Read gives those of a file. Change them, then copy the file with XmfMp4Metadata_Write. All the tracks are copied, without
 * encoding them again. An encrypted file does not need its key, and stays encrypted, but anyone can read the tags, the chapters and the covers.
 *
 * Texts and paths are in UTF-8. Times are in nanoseconds. Indexes start at 0. What the functions return is valid until the same kind of
 * thing changes or until XmfMp4Metadata_Free. Only one thread at a time can use an XmfMp4Metadata.
 */

typedef struct xmf_mp4_metadata XmfMp4Metadata;

#ifdef __cplusplus
extern "C" {
#endif

	/**
	 * Reads the tags, the chapters and the covers of a file.
	 *
	 * @param error  Receives 0 or an XmfWebMError. It can be null.
	 * @return An object to free with XmfMp4Metadata_Free, or null after an error.
	 */
	XMF_EXPORT XmfMp4Metadata* XmfMp4Metadata_Read(const char* path, int* error);

	XMF_EXPORT void XmfMp4Metadata_Free(XmfMp4Metadata* metadata);

	/**
	 * Copies a file with these tags, chapters and covers instead of its own. They can come from another file.
	 *
	 * The index of the copy is at the start. Chapters that start after the end are left out.
	 *
	 * @param outputPath  It cannot be the input. It is not touched when the input is invalid. After another error, it can be incomplete.
	 * @return 0 or an XmfWebMError.
	 */
	XMF_EXPORT int XmfMp4Metadata_Write(const XmfMp4Metadata* metadata, const char* inputPath, const char* outputPath);

	XMF_EXPORT uint32_t XmfMp4Metadata_GetTagCount(const XmfMp4Metadata* metadata);

	/** Returns the name of a tag, or null if the index is too high. */
	XMF_EXPORT const char* XmfMp4Metadata_GetTagName(const XmfMp4Metadata* metadata, uint32_t index);

	/** Returns the value of a tag, or null if the index is too high. */
	XMF_EXPORT const char* XmfMp4Metadata_GetTagValue(const XmfMp4Metadata* metadata, uint32_t index);

	/**
	 * Adds a tag, or replaces the one with this name. Each name is there once, whatever the case of its letters.
	 *
	 * @param name   It can be anything. Most programs know TITLE, ARTIST, ALBUM, ALBUM_ARTIST, COMPOSER, GENRE, DATE, TRACK and DISC (such as
	 *               "3/12"), COMMENT, DESCRIPTION, COPYRIGHT, LYRICS and ENCODER.
	 * @param value  It cannot be empty.
	 * @return 0 or an XmfWebMError.
	 */
	XMF_EXPORT int XmfMp4Metadata_SetTag(XmfMp4Metadata* metadata, const char* name, const char* value);

	/**
	 * Removes the tags with a name, whatever the case of its letters.
	 *
	 * @param name  Null removes all the tags.
	 * @return The number of tags that it removed, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfMp4Metadata_RemoveTags(XmfMp4Metadata* metadata, const char* name);

	XMF_EXPORT uint32_t XmfMp4Metadata_GetChapterCount(const XmfMp4Metadata* metadata);

	/**
	 * Returns the title of a chapter, or null if the index is too high.
	 *
	 * @param start  Receives the time where it starts. It lasts until the next one. It can be null.
	 */
	XMF_EXPORT const char* XmfMp4Metadata_GetChapter(const XmfMp4Metadata* metadata, uint32_t index, uint64_t* start);

	/**
	 * Adds a chapter. They can come in any order.
	 *
	 * @return 0 or an XmfWebMError.
	 */
	XMF_EXPORT int XmfMp4Metadata_AddChapter(XmfMp4Metadata* metadata, uint64_t start, const char* title);

	/** Removes all the chapters. */
	XMF_EXPORT void XmfMp4Metadata_RemoveChapters(XmfMp4Metadata* metadata);

	XMF_EXPORT uint32_t XmfMp4Metadata_GetCoverCount(const XmfMp4Metadata* metadata);

	/**
	 * Returns a cover, which is a picture as in a JPEG, PNG or BMP file, or null if the index is too high.
	 *
	 * @param size  Receives its size in bytes. It can be null.
	 */
	XMF_EXPORT const uint8_t* XmfMp4Metadata_GetCover(const XmfMp4Metadata* metadata, uint32_t index, size_t* size);

	/**
	 * Adds a cover. Most programs only show the first one.
	 *
	 * @param data  A whole JPEG, PNG or BMP file, which is copied.
	 * @param size  Its size in bytes, up to 64 MB.
	 * @return 0 or an XmfWebMError. XMF_WEBM_ERROR_UNSUPPORTED means that the picture has another format.
	 */
	XMF_EXPORT int XmfMp4Metadata_AddCover(XmfMp4Metadata* metadata, const uint8_t* data, size_t size);

	/** Removes all the covers. */
	XMF_EXPORT void XmfMp4Metadata_RemoveCovers(XmfMp4Metadata* metadata);

#ifdef __cplusplus
}
#endif

#endif /* XMF_MP4_METADATA_H */
