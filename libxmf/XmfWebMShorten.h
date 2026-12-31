#ifndef XMF_WEBM_SHORTEN_H
#define XMF_WEBM_SHORTEN_H

#include <xmf/xmf.h>

#include "XmfWebMTypes.h"

/** Part of a recording, in nanoseconds. */
typedef struct
{
	uint64_t start;
	uint64_t end;
} XmfWebMPart;

/** Options that can be combined. */
typedef enum
{
	/**
	 * Also counts sound below -60 dBFS as silence.
	 *
	 * This is for microphones with a noise below about -70 dBFS: with more noise, nothing is silent. A voice whose loudest
	 * parts are below -45 dBFS can lose words.
	 */
	XMF_WEBM_SHORTEN_QUIET_SOUND = 1,
} XmfWebMShortenFlags;

#ifdef __cplusplus
extern "C" {
#endif

	/**
	 * Copies a file without the time where nothing happens. The frames are copied, and not encoded again.
	 *
	 * A part is still when the picture does not change, there is no sound, no event happens and no text starts or ends. When it
	 * is longer than "maxPause", only that much of it stays. What changes is never left out, and the sound stays together with
	 * the picture. Texts and chapters move too.
	 *
	 * Without XMF_WEBM_SHORTEN_QUIET_SOUND, only digital silence counts as silence, which is what the recorder writes when it
	 * gets no sound. A microphone always has some noise, so its recordings hardly get shorter.
	 *
	 * The pictures of the silent parts are decoded and compared, which takes time. Very faint changes, of about 6 levels of 255,
	 * are not seen. This is also true for a slow fade: it stays, but each step of about 6 levels takes "maxPause" at most.
	 * Pictures that cannot be decoded count as changes. Matroska files (.mkv) whose pictures come after later ones, such as the
	 * B-frames of H.264, are refused with XMF_WEBM_ERROR_INVALID_FILE.
	 *
	 * The list of the removed parts gives the time in the original file. For a time of the copy:
	 *
	 *     for (int i = 0; i < count && time >= removed[i].start; i++)
	 *         time += removed[i].end - removed[i].start;
	 *
	 * @param outputPath  It cannot be the input. After an error, it can be incomplete.
	 * @param maxPause    Longest still part of the copy, in nanoseconds. Less than 100 ms is the same as 100 ms, and 0 is not
	 *                    valid. A part can stay a little longer when the next pictures need many repeated ones of it.
	 * @param flags       Values of XmfWebMShortenFlags, or 0.
	 * @param removed     Receives the first parts that were removed, in order, with their times in the input. It can be null when
	 *                    "capacity" is 0.
	 * @param capacity    How many parts there is room for. There are never more than the duration of the input divided by
	 *                    "maxPause".
	 * @return Number of parts that were removed, which can be more than "capacity", or a negative XmfWebMError.
	 *         XMF_WEBM_ERROR_NOTHING means that there is no frame, and XMF_WEBM_ERROR_ENCODED that a track is compressed or
	 *         encrypted.
	 */
	XMF_EXPORT int XmfWebM_ShortenFile(const char* inputPath, const char* outputPath, uint64_t maxPause, uint32_t flags, XmfWebMPart* removed, uint32_t capacity);

#ifdef __cplusplus
}
#endif

#endif /* XMF_WEBM_SHORTEN_H */
