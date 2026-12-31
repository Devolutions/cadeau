#ifndef XMF_PREVIEW_H
#define XMF_PREVIEW_H

#include <xmf/xmf.h>
#include "XmfDecodeError.h"
#include "XmfWebMTypes.h"

/**
 * Makes small pictures of a recording: a thumbnail, several pictures spread over its duration, or a short video of them.
 *
 * It reads the first video track of a WebM file (VP8, VP9 or AV1) or of an MP4 file (H.264). The file can be a recording that is
 * still being written: the preview then has what was there when it was opened.
 *
 * XmfImage_SaveFile saves a picture as a PNG, WebP, JPEG, AVIF or BMP file.
 *
 * Errors about the file are an XmfWebMError, from -1001 to -1099. Those about its pictures are an XmfDecodeError, from -1101 to
 * -1199. An argument that is not valid is always XMF_WEBM_ERROR_ARGUMENT, and an internal error XMF_WEBM_ERROR_INTERNAL. After
 * any error, the preview can still be used for other times.
 *
 * A preview can be used from any thread, but only by one at a time.
 */
typedef struct xmf_preview XmfPreview;

typedef enum
{
	/** The last key frame at or before the time. This is fast, but it can be some seconds earlier. */
	XMF_PREVIEW_KEY_FRAME = 0,
	/** What the screen shows at this time. All the pictures since the key frame are decoded, which can take much longer. */
	XMF_PREVIEW_EXACT = 1,
} XmfPreviewMode;

typedef struct
{
	/** Size of this structure, to set before the call. */
	uint32_t struct_size;
	uint32_t width;
	uint32_t height;
	/** Bytes between the starts of two rows. */
	uint32_t step;
	/** Time at which the recording starts to show this picture, in nanoseconds. */
	uint64_t time;
	/** Pixels of 4 bytes: blue, green, red and 255. They are valid until the next call with this preview. */
	const uint8_t* data;
} XmfPreviewPicture;

#ifdef __cplusplus
extern "C"
{
#endif

	/**
	 * Opens a WebM or MP4 file. Its content tells which one it is, and not its name. Other programs can still write to it.
	 *
	 * @param path   Path in UTF-8. On Windows, it can also be in the ANSI code page.
	 * @param error  Receives 0 or an error. It can be NULL. XMF_DECODE_ERROR_UNSUPPORTED is for another codec, and
	 *               XMF_WEBM_ERROR_NO_VIDEO for a file with only sound, and XMF_WEBM_ERROR_ENCODED for an encrypted file: see
	 *               XmfPreview_OpenWithKey.
	 * @return The preview, to give to XmfPreview_Close, or NULL after an error.
	 */
	XMF_EXPORT XmfPreview* XmfPreview_Open(const char* path, int* error);

	/**
	 * Opens an encrypted WebM file, as XmfPreview_Open does. XmfWebMReader_GetKeyId tells which key it needs.
	 *
	 * The pictures are not encrypted, nor are the images that the application saves: do not put them where others can see them.
	 * XmfPreview_SaveClip encrypts the clip with the key of the recording, and gives it the same ID.
	 *
	 * This does not tell whether the key is right. The first picture or clip does, with XMF_WEBM_ERROR_WRONG_KEY.
	 *
	 * @param key    16 bytes, which are copied. The key is not used if the video is not encrypted: clips are then not encrypted.
	 * @param error  Receives 0 or an error, as with XmfPreview_Open. XMF_WEBM_ERROR_UNSUPPORTED means that this library was built
	 *               without encryption.
	 */
	XMF_EXPORT XmfPreview* XmfPreview_OpenWithKey(const char* path, const uint8_t* key, int* error);

	/** Closes the file and frees the preview, which can be NULL. */
	XMF_EXPORT void XmfPreview_Close(XmfPreview* preview);

	/** @return The duration in nanoseconds, or 0 if the file does not tell it, such as a WebM recording that is not finished. */
	XMF_EXPORT uint64_t XmfPreview_GetDuration(const XmfPreview* preview);

	/**
	 * Makes the picture of a time.
	 *
	 * It keeps its shape, and is never larger than in the recording. The size of the pictures can change during a recording, and
	 * their shape too.
	 *
	 * To make several ones, call this with increasing times: pictures with the same key frame are then decoded only once.
	 *
	 * @param time       In nanoseconds. Before the first picture, this gives the first one, and after the end the last one.
	 * @param mode       An XmfPreviewMode.
	 * @param maxWidth   Largest width, or 0 for no limit.
	 * @param maxHeight  Largest height, or 0 for no limit.
	 * @param picture    Receives the picture. Set its struct_size first.
	 * @return 0, or an error. XMF_WEBM_ERROR_NO_VIDEO means that the file has no picture yet.
	 */
	XMF_EXPORT int XmfPreview_GetPicture(XmfPreview* preview, uint64_t time, uint32_t mode, uint32_t maxWidth, uint32_t maxHeight, XmfPreviewPicture* picture);

	/**
	 * Makes the first picture that is not empty, for example for a list of recordings.
	 *
	 * A picture is empty when 99 % of it has the same color, or nearly: it is black, for instance, or only has a mouse pointer.
	 *
	 * This looks at the first picture, then at key frames of the first 2 minutes, 20 at most. If there is no key frame but the first
	 * one, it looks at the 50 pictures after it instead. If all of them are empty, or damaged, this gives the first good one.
	 *
	 * The other arguments and the result are those of XmfPreview_GetPicture.
	 */
	XMF_EXPORT int XmfPreview_GetFirstPicture(XmfPreview* preview, uint32_t maxWidth, uint32_t maxHeight, XmfPreviewPicture* picture);

	/**
	 * Makes a short silent video of pictures that are spread over the recording, for example to show when the mouse is over an
	 * item of a list. It is a WebM file with VP9.
	 *
	 * It starts with the picture of XmfPreview_GetFirstPicture. The others are key frames, or exact pictures where there are not
	 * enough key frames. They all have the size of the first one, rounded down to an even one: those of another shape are in the
	 * middle, on black. Where a picture is damaged, the one before stays.
	 *
	 * With the preview of an encrypted recording, the clip is encrypted with the same key. XmfWebM_ChangeKey can decrypt it.
	 *
	 * This takes about as long as making the pictures.
	 *
	 * @param path             Path of the clip, in UTF-8. On Windows, it can also be in the ANSI code page. A file that is already
	 *                         there is replaced, but it cannot be the recording, or a file that is in use: this gives
	 *                         XMF_WEBM_ERROR_OPEN. After an error in the middle, there is no file.
	 * @param count            Number of pictures, from 1 to 1000.
	 * @param pictureDuration  How long each one is shown, in nanoseconds: from 20 milliseconds to 1 minute.
	 * @param maxWidth         Largest width, or 0 for no limit.
	 * @param maxHeight        Largest height, or 0 for no limit.
	 * @return 0, or an error. XMF_WEBM_ERROR_WRITE means that the clip cannot be written.
	 */
	XMF_EXPORT int XmfPreview_SaveClip(XmfPreview* preview, const char* path, uint32_t count, uint64_t pictureDuration, uint32_t maxWidth, uint32_t maxHeight);

#ifdef __cplusplus
}
#endif

#endif /* XMF_PREVIEW_H */
