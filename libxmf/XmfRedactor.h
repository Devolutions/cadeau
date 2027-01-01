#ifndef XMF_REDACTOR_H
#define XMF_REDACTOR_H

#include <xmf/xmf.h>
#include "XmfDecodeError.h"
#include "XmfWebMTypes.h"

/**
 * Hides parts of a finished recording in a copy: areas of the pictures, sound, texts and tags. This is for example for a password that
 * was on the screen.
 *
 * It reads a WebM, Matroska or MP4 file, and the copy has the same format. The areas become black before the pictures are encoded again, so the
 * copy does not have what was there. Only the parts of the recording around these times are encoded again, with a little loss: from the
 * key frame before to the next one. The rest is copied without a change. Only a copy without them can be made of MP4 files with sound in AAC,
 * subtitles, chapters or covers, and of Matroska files with attached files or SRT subtitles, see XmfRedactor_DropTracks.
 *
 * An area is hidden longer than asked, never shorter: for whole pictures, since a picture stays on the screen until the next one, and
 * from 100 ms before.
 *
 * During this time, pictures where nothing changes outside of the areas are left out, except key frames: when somebody types a password,
 * their number would tell its length. Faint changes, such as a highlight under the mouse, are only shown with the next picture.
 *
 * What this does not hide:
 *
 * - The original file, which does not change. Delete it if nobody must see it, with the thumbnails, clips and copies made before.
 * - The same content somewhere else: at another time or place on the screen, for example in the title of a window, and in the sound and
 *   the texts, unless they are removed.
 * - When something else changes on the screen at the same time. A few pictures can also stay on a still screen,
 *   and more in a VP8 recording of the lowest quality.
 * - What the hidden content changed around it. It used a part of the bitrate, so the rest of these pictures was encoded a little
 *   differently, in a way that cannot be seen. Somebody who has the exact screen could try passwords until everything is the same.
 *
 * Errors about the files are an XmfWebMError, from -1001 to -1099. Those about the pictures are an XmfDecodeError, from -1101 to -1199.
 *
 * A redactor can be used from any thread, but only by one at a time.
 */
typedef struct xmf_redactor XmfRedactor;

/** What replaces the content of an area. */
typedef enum
{
	/** Nothing of the content stays. This is the only one for a secret. */
	XMF_REDACT_BLACK = 0,
	/**
	 * The content is blurred. This is not safe: a simple program found the right one of 5000 passwords each time. It is for
	 * how the picture looks, where the content is no secret. No picture is left out for it.
	 */
	XMF_REDACT_BLUR_NOT_SAFE = 1,
	/** The content becomes squares of 16 pixels. This is not safe either. */
	XMF_REDACT_SQUARES_NOT_SAFE = 2,
} XmfRedactStyle;

/** Area to hide during a time. Set all of it to 0 first, then struct_size. */
typedef struct
{
	/** sizeof(XmfRedactArea), so that fields can be added later. */
	uint32_t struct_size;
	/** XmfRedactStyle. Where areas have a part in common, black wins. */
	uint32_t style;
	/** In pixels of the pictures, from the top left. The area grows to even positions, so it can be a little larger. */
	uint32_t x;
	uint32_t y;
	uint32_t width;
	uint32_t height;
	/**
	 * Size of the pictures that the area is for, for example the one that XmfPreview_GetPicture gives, or 0 for the size that the file
	 * tells, which is the first one.
	 *
	 * The size of the pictures can change during a recording. Those of another size become entirely black during this time, since the
	 * area has no meaning there. When the size changes in the middle, add an area for each part of the time.
	 */
	uint32_t picture_width;
	uint32_t picture_height;
	/** In nanoseconds. */
	uint64_t start;
	/** In nanoseconds. It can be UINT64_MAX, for all the rest. */
	uint64_t end;
} XmfRedactArea;

/**
 * Tells the progress of XmfRedactor_Run, several times per second. It is called on the same thread, and must not use the redactor.
 *
 * @param context  The one given to XmfRedactor_Run.
 * @param done     From 0 to total. The unit has no meaning.
 * @param total    It never changes, and is not 0.
 * @return True to go on, or false to cancel.
 */
typedef bool (*XmfRedactorProgress)(void* context, uint64_t done, uint64_t total);

#ifdef __cplusplus
extern "C"
{
#endif

	/**
	 * Opens a WebM or MP4 file. Its content tells which one it is, and not its name.
	 *
	 * @param inputPath  Path in UTF-8. On Windows, it can also be in the ANSI code page.
	 * @param error      Receives 0 or an error. It can be NULL. XMF_DECODE_ERROR_UNSUPPORTED is for another codec, and for a
	 *                   file with several videos. XMF_WEBM_ERROR_NO_VIDEO is for a file with only sound, and
	 *                   XMF_WEBM_ERROR_ENCODED for an encrypted one: XmfWebM_ChangeKey makes a copy without encryption.
	 * @return The redactor, to give to XmfRedactor_Close, or NULL after an error.
	 */
	XMF_EXPORT XmfRedactor* XmfRedactor_Open(const char* inputPath, int* error);

	/** Closes the file and frees the redactor, which can be NULL. */
	XMF_EXPORT void XmfRedactor_Close(XmfRedactor* redactor);

	/**
	 * Hides an area during a time. There can be several ones, also at the same time.
	 *
	 * @return 0, or XMF_WEBM_ERROR_ARGUMENT if the area is empty or not entirely in the pictures, or if the time is empty or starts after
	 *         the end of the recording. This is an error since nothing would be hidden there.
	 */
	XMF_EXPORT int XmfRedactor_AddArea(XmfRedactor* redactor, const XmfRedactArea* area);

	/**
	 * Replaces the sound of a time by silence. The rest of the sound is copied without a change.
	 *
	 * It is silent for longer than asked, never shorter: usually up to 40 ms before and after. Nothing happens if there is no sound at that
	 * time.
	 *
	 * @param start  In nanoseconds.
	 * @param end    In nanoseconds. It can be UINT64_MAX, for all the rest.
	 * @return 0, XMF_WEBM_ERROR_ARGUMENT if the time is empty or starts after the end of the recording, or XMF_DECODE_ERROR_UNSUPPORTED if
	 *         the file has other sound than Opus with one or two channels, such as Vorbis, or if
	 *         this library was built without Opus. Nothing is then silent.
	 */
	XMF_EXPORT int XmfRedactor_SilenceSound(XmfRedactor* redactor, uint64_t start, uint64_t end);

	/**
	 * Removes the events, subtitles and chapters of a time, also those that only have a part in it, and from 100 ms before.
	 *
	 * Without this, they stay: see XmfRedactor_GetRemainingTexts. XmfWebMReader and XmfMp4Reader read them.
	 *
	 * @param start  In nanoseconds.
	 * @param end    In nanoseconds. It can be UINT64_MAX, for all the rest.
	 * @return 0, or XMF_WEBM_ERROR_ARGUMENT if the time is empty or starts after the end of the recording.
	 */
	XMF_EXPORT int XmfRedactor_RemoveTexts(XmfRedactor* redactor, uint64_t start, uint64_t end);

	/**
	 * Removes the title of the file and all its tags, which have no time. The names of the tracks stay.
	 *
	 * Without this, they stay. XmfWebMReader_GetTag reads them.
	 */
	XMF_EXPORT void XmfRedactor_RemoveTags(XmfRedactor* redactor);

	/**
	 * Accepts to lose the transparency of the pictures. Without this, XmfRedactor_Run gives XMF_DECODE_ERROR_UNSUPPORTED if there is an
	 * area and the pictures are transparent.
	 *
	 * This is not needed for a file that only says that it is transparent, as when a browser records a canvas: XmfRedactor_Run first
	 * looks at all the pictures.
	 *
	 * The colors of the transparent pixels can then be seen, if the recording has some.
	 */
	XMF_EXPORT void XmfRedactor_DropTransparency(XmfRedactor* redactor);

	/**
	 * Accepts that the copy of a file of another program does not have all its sound and texts. Without this, XmfRedactor_Run gives
	 * XMF_DECODE_ERROR_UNSUPPORTED when an MP4 file has sound in another codec than Opus, such as AAC, a second sound, subtitles,
	 * chapters or covers, which can show what has to be hidden. It also does when a Matroska file has attached files, or texts that WebM does not have, such as SRT.
	 */
	XMF_EXPORT void XmfRedactor_DropTracks(XmfRedactor* redactor);

	/**
	 * Writes the copy, then reads it again to check that the black areas are black, that the sound is silent, and that the list of the
	 * events at its end has no text that was removed.
	 *
	 * This can take minutes, so do not call it on the thread of a window. The copy appears when it is complete and right: until then, it
	 * is in the same folder with ".part" after its name. After an error, or when the application cancels, there is no copy, and a file
	 * that was there before is the same.
	 *
	 * @param outputPath  Path in UTF-8. On Windows, it can also be in the ANSI code page. A file that is already there is replaced, but
	 *                    it cannot be the recording: this gives XMF_WEBM_ERROR_OPEN.
	 * @param progress    Can be NULL.
	 * @param context     Given to progress.
	 * @return 0, or an error. XMF_WEBM_ERROR_NOTHING means that there is nothing to hide, XMF_WEBM_ERROR_CANCELLED that progress returned
	 *         false, XMF_WEBM_ERROR_NOT_HIDDEN that the check failed, XMF_WEBM_ERROR_INVALID_FILE that the recording is
	 *         damaged, for example when the check failed because pictures are lost, XMF_WEBM_ERROR_WRITE that the copy cannot be written,
	 *         XMF_WEBM_ERROR_ARGUMENT that an area is after the end of a recording that does not tell its duration, and
	 *         XMF_DECODE_ERROR_UNSUPPORTED that the pictures cannot be encoded again, for example if they have more than 8 bits, or are transparent,
	 *         or that an MP4 file has sound or texts that the copy cannot have.
	 */
	XMF_EXPORT int XmfRedactor_Run(XmfRedactor* redactor, const char* outputPath, XmfRedactorProgress progress, void* context);

	/**
	 * After XmfRedactor_Run, returns how many events, subtitles and chapters of the time of an area are still in the copy. They can tell
	 * what is hidden.
	 */
	XMF_EXPORT uint64_t XmfRedactor_GetRemainingTexts(const XmfRedactor* redactor);

	/**
	 * After XmfRedactor_Run, returns how many pictures could not be decoded. They are not in the copy, and the one before stays on the
	 * screen.
	 */
	XMF_EXPORT uint64_t XmfRedactor_GetLostPictures(const XmfRedactor* redactor);

#ifdef __cplusplus
}
#endif

#endif /* XMF_REDACTOR_H */
