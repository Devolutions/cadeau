#ifndef XMF_CONVERTER_H
#define XMF_CONVERTER_H

#include <xmf/xmf.h>
#include "XmfDecodeError.h"
#include "XmfWebMTypes.h"

/**
 * Encodes the video of a recording again with another codec, and copies the rest: for example VP8 in WebM to H.264 in MP4, or to
 * AV1 in WebM, MP4 or Matroska.
 *
 * It reads a WebM or Matroska file, or an MP4 file, with VP8, VP9, AV1 or H.264. Each picture loses some quality, as with any encoder. To change
 * a file without this loss, see XmfWebMEdit.h, XmfWebM_Remux and XmfMp4_Remux.
 *
 * All the pictures are kept, with their times. In MP4, the first one starts earlier if sound or an event comes before it. If the
 * size of the pictures changes, it changes in the new file too.
 *
 * Errors about the files are an XmfWebMError, from -1001 to -1099. Those about the pictures are an XmfDecodeError, from -1101 to
 * -1199.
 *
 * A converter can be used from any thread, but only by one at a time.
 */
typedef struct xmf_converter XmfConverter;

/** Format of the new file. More values can come later. */
typedef enum
{
	/**
	 * The name of the new file tells it: MP4 for ".mp4" and ".m4v", WebM for ".webm", and Matroska for ".mkv". With another name, it is
	 * MP4 for H.264, and WebM for the other codecs.
	 */
	XMF_CONVERTER_FORMAT_AUTO = 0,
	/** WebM cannot have H.264. */
	XMF_CONVERTER_FORMAT_WEBM = 1,
	/** Fewer players know VP8, VP9 and AV1 in MP4 than H.264. */
	XMF_CONVERTER_FORMAT_MP4 = 2,
	/**
	 * It can have all the codecs, and keeps everything that the recording has: several sounds in any codec, all kinds of texts, chapters,
	 * tags and attached files. Browsers and the players of phones often do not play it.
	 */
	XMF_CONVERTER_FORMAT_MATROSKA = 3,
} XmfConverterFormat;

/** What the new file cannot have. */
typedef enum
{
	XMF_CONVERTER_LOSS_SOUND = 1,
	/** Events, subtitles and other texts. */
	XMF_CONVERTER_LOSS_TEXT = 2,
	XMF_CONVERTER_LOSS_CHAPTERS = 4,
	XMF_CONVERTER_LOSS_TAGS = 8,
	/** All the video tracks except the first one. */
	XMF_CONVERTER_LOSS_OTHER_VIDEO = 16,
	XMF_CONVERTER_LOSS_TRANSPARENCY = 32,
	/** A part of the colors: the new video has 8 bits, and only VP9 can have the color of each pixel (4:4:4). */
	XMF_CONVERTER_LOSS_COLORS = 64,
	/**
	 * The files that are attached to a Matroska file, or the covers of an MP4 file. Another Matroska file keeps them all. An MP4 file keeps
	 * those that are pictures (JPEG, PNG or BMP), as covers, up to 16 MiB.
	 */
	XMF_CONVERTER_LOSS_ATTACHMENTS = 128,
} XmfConverterLoss;

/**
 * Tells the progress of XmfConverter_Run, several times per second. It is called on the same thread, and must not use the
 * converter.
 *
 * @param context  The one given to XmfConverter_Run.
 * @param done     From 0 to total. Only the ratio has a meaning.
 * @param total    It never changes, and is not 0.
 * @return True to go on, or false to cancel.
 */
typedef bool (*XmfConverterProgress)(void* context, uint64_t done, uint64_t total);

#ifdef __cplusplus
extern "C"
{
#endif

	/**
	 * Opens a WebM, Matroska or MP4 file. Its content tells which one it is, and not its name.
	 *
	 * @param inputPath  Path in UTF-8. On Windows, it can also be in the ANSI code page.
	 * @param error      Receives 0 or an error. It can be NULL. XMF_DECODE_ERROR_UNSUPPORTED is for another codec, and
	 *                   XMF_WEBM_ERROR_NO_VIDEO for a file with only sound. XMF_WEBM_ERROR_ENCODED is for an encrypted one:
	 *                   XmfWebM_ChangeKey makes a copy without encryption.
	 * @return The converter, to give to XmfConverter_Close, or NULL after an error.
	 */
	XMF_EXPORT XmfConverter* XmfConverter_Open(const char* inputPath, int* error);

	/** Closes the file and frees the converter, which can be NULL. */
	XMF_EXPORT void XmfConverter_Close(XmfConverter* converter);

	/**
	 * Chooses the new codec.
	 *
	 * @param codec  An XmfRecorderCodec, see XmfRecorder.h. The default is VP8.
	 * @return False if the value is unknown, or if this library was built without this codec.
	 */
	XMF_EXPORT bool XmfConverter_SetCodec(XmfConverter* converter, uint32_t codec);

	/**
	 * Chooses the format of the new file, whatever its name is.
	 *
	 * @param format  An XmfConverterFormat. The default is XMF_CONVERTER_FORMAT_AUTO.
	 * @return False if the value is unknown.
	 */
	XMF_EXPORT bool XmfConverter_SetFormat(XmfConverter* converter, uint32_t format);

	/** @param quality  From 1 to 10. The default is 5. @return False for another value. */
	XMF_EXPORT bool XmfConverter_SetQuality(XmfConverter* converter, uint32_t quality);

	/**
	 * Tells how many pictures there are per second, at most. This only changes the bitrate: no picture is left out.
	 *
	 * @param frameRate  The default is 24. It has no more effect above 30.
	 * @return False for 0.
	 */
	XMF_EXPORT bool XmfConverter_SetFrameRate(XmfConverter* converter, uint32_t frameRate);

	/**
	 * Sets the longest time between two key frames, where players can seek to. A still screen can have longer times.
	 *
	 * @param interval  In milliseconds. The default is 10 seconds.
	 * @return False for 0.
	 */
	XMF_EXPORT bool XmfConverter_SetKeyFrameInterval(XmfConverter* converter, uint32_t interval);

	/**
	 * Sets the largest number of threads. The new file is the same with any number.
	 *
	 * Each thread converts a part of the recording, of at least one minute, which starts at a key frame. So a short recording, or one
	 * with few key frames, uses fewer threads. Each one needs memory: about 60 MB for pictures of 1920x1200, and 220 MB in 4K. The
	 * function that receives the progress is always called on the thread of the application.
	 *
	 * @param threads  From 1 to 8, or 0 to choose it: half of the processors, and fewer for very large pictures. This is the default.
	 * @return False for another value.
	 */
	XMF_EXPORT bool XmfConverter_SetThreads(XmfConverter* converter, uint32_t threads);

	/**
	 * Tells what the new file cannot have, for the codec and the format that are set.
	 *
	 * MP4 files can have one sound, which must be in Opus, the events, and the tags about the whole file. They cannot have the rest,
	 * such as chapters and subtitles. From an MP4 file, only the same can be copied, also to WebM. Old Apple devices do not play Opus in MP4 files: they show the video without sound, and this
	 * is not a loss here. WebM files cannot have attached files or covers, nor subtitles of another kind than WebVTT, such as SRT. Matroska files can
	 * have all this: they only lose the transparency, some of the colors, and the tracks of an MP4 file that have no place there. This only looks at the headers and at the first picture. So it does not tell that MP4 files cannot have events
	 * of more than 65,535 bytes with their kind: the end of the text is cut, and an event whose kind is too long is left out.
	 *
	 * @param outputPath  The one that XmfConverter_Run will get, since its name can tell the format. The file does not have to exist.
	 *                    NULL counts as a name without a known end.
	 * @return A combination of XmfConverterLoss, or 0 if nothing is lost.
	 */
	XMF_EXPORT uint32_t XmfConverter_GetLosses(const XmfConverter* converter, const char* outputPath);

	/**
	 * Writes the new file. This can take minutes for a long recording, so do not call it on the thread of a window.
	 *
	 * The new file appears when it is complete: until then, it is in the same folder with ".part" after its name. After an error, or
	 * when the application cancels, there is no new file, and one that was there before is the same.
	 *
	 * Pictures that are damaged are left out, with those that need them, and the one before stays on the screen.
	 *
	 * @param outputPath  Path in UTF-8. On Windows, it can also be in the ANSI code page. A file that is already there is replaced, but
	 *                    it cannot be the recording: this gives XMF_WEBM_ERROR_OPEN. The end of the name can tell the format, see
	 *                    XmfConverterFormat.
	 * @param progress    Can be NULL.
	 * @param context     Given to progress.
	 * @return 0, or an error. XMF_WEBM_ERROR_ARGUMENT means that the new file would be WebM with H.264, which is not possible: use a
	 *         name that ends with ".mp4" or ".mkv", or another codec. Nothing is written then. XMF_WEBM_ERROR_CANCELLED means that progress returned false, XMF_WEBM_ERROR_WRITE that the new file cannot
	 *         be written, XMF_WEBM_ERROR_INVALID_FILE that the recording has a damage that cannot be left out,
	 *         and XMF_DECODE_ERROR_UNSUPPORTED that the codec does not support the size of a picture.
	 */
	XMF_EXPORT int XmfConverter_Run(XmfConverter* converter, const char* outputPath, XmfConverterProgress progress, void* context);

	/** @return How many pictures of the recording the last XmfConverter_Run could not decode. */
	XMF_EXPORT uint64_t XmfConverter_GetLostPictures(const XmfConverter* converter);

#ifdef __cplusplus
}
#endif

#endif /* XMF_CONVERTER_H */
