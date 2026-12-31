#ifndef XMF_WEBM_REPAIR_H
#define XMF_WEBM_REPAIR_H

#include <xmf/xmf.h>

#include "XmfWebMTypes.h"

/**
 * Checks recordings, and repairs them.
 *
 * XmfWebMMuxer_RemuxEx is enough for a recording that was only interrupted. These functions also go on after a part that is
 * damaged or missing in the middle of the file.
 */

/** What is wrong in a file. More values can come later. */
typedef enum
{
	/** There is no duration and no index. This is normal for a live recording, and for one that was interrupted. */
	XMF_WEBM_PROBLEM_UNFINISHED = 1,
	/** The end is missing. */
	XMF_WEBM_PROBLEM_TRUNCATED = 2,
	/** There is no index. Players can be slow to seek. */
	XMF_WEBM_PROBLEM_NO_INDEX = 3,
	/** The index does not lead to the right frames. */
	XMF_WEBM_PROBLEM_WRONG_INDEX = 4,
	/** The header cannot be read, or not completely. If XmfWebM_RepairFile needs another one, the other problems are not known yet. */
	XMF_WEBM_PROBLEM_DAMAGED_HEADER = 5,
	/** A part cannot be read. When its size is 0, only a size in the file is wrong, and nothing is lost. */
	XMF_WEBM_PROBLEM_DAMAGED_DATA = 6,
	/** Pictures cannot be decoded, since what they need is lost. */
	XMF_WEBM_PROBLEM_MISSING_KEY_FRAME = 7,
	/** Times go back, or are wrong. The duration tells by how much. */
	XMF_WEBM_PROBLEM_WRONG_TIME = 8,
	/** Another recording starts, or the time starts again. The rest is not read. */
	XMF_WEBM_PROBLEM_ANOTHER_RECORDING = 9,
	/** There is no sound for more than half a second. Some players stop there. */
	XMF_WEBM_PROBLEM_SOUND_GAP = 10,
	/** Pictures are damaged. This needs XMF_WEBM_CHECK_PICTURES. */
	XMF_WEBM_PROBLEM_INVALID_PICTURE = 11,
	/** There is something after the end. Players ignore it. */
	XMF_WEBM_PROBLEM_EXTRA_BYTES = 12,
} XmfWebMProblemKind;

typedef struct
{
	/** XmfWebMProblemKind. */
	uint32_t kind;
	uint32_t reserved;
	/** Position in the file. */
	uint64_t offset;
	/** How many bytes it is about, or 0 if it is only a place. */
	uint64_t size;
	/** Time in the recording, in nanoseconds. */
	uint64_t time;
	/** How long it lasts, in nanoseconds, or 0 if this is not known. */
	uint64_t duration;
} XmfWebMProblem;

/** Options that can be combined. */
typedef enum
{
	/**
	 * Also decodes the pictures. This takes much longer.
	 *
	 * With VP9 and AV1, almost any change in a picture is found. With VP8, most are not: a picture can look wrong without an
	 * error. Pictures that are encrypted are not decoded.
	 */
	XMF_WEBM_CHECK_PICTURES = 1,
	/**
	 * Only for XmfWebM_RepairFile, with XMF_WEBM_CHECK_PICTURES: leaves out the pictures that are damaged, and those after
	 * them, up to the next key frame.
	 *
	 * The previous picture stays during that time, which is the duration of XMF_WEBM_PROBLEM_INVALID_PICTURE. This can be long:
	 * XmfRecorder makes a key frame each 5 seconds at most, and later when the screen is still. With VP8, most damaged pictures
	 * are not found, so the copy can still have some that look wrong.
	 */
	XMF_WEBM_LEAVE_OUT_DAMAGED_PICTURES = 2,
} XmfWebMCheckFlags;

#ifdef __cplusplus
extern "C" {
#endif

	/**
	 * Finds what is wrong in a file, without changing it.
	 *
	 * A long time between two pictures is not a problem: it is how a still screen is recorded. The frames of a track that is
	 * compressed are not checked. An encrypted file does not need its key: everything but the frames themselves is checked.
	 *
	 * @param flags     Values of XmfWebMCheckFlags, or 0.
	 * @param problems  Receives the first problems, in the order of the file. It can be null when "capacity" is 0.
	 * @param capacity  How many problems there is room for.
	 * @return Number of problems, which can be more than "capacity". 0 means that nothing is wrong. An XmfWebMError is always
	 *         negative: XMF_WEBM_ERROR_INVALID_FILE means that nothing in the file looks like a recording.
	 */
	XMF_EXPORT int XmfWebM_CheckFile(const char* path, uint32_t flags, XmfWebMProblem* problems, uint32_t capacity);

	/**
	 * Copies what can be read to a new file, which has an index.
	 *
	 * After a damaged part, the copy goes on at the next place that makes sense, which is usually the next key frame. The frame
	 * before that part is left out, since it can be damaged too, and so are the pictures that cannot be decoded. The previous
	 * picture stays during that time, and there is no sound. Times do not change, except those that are wrong. Pictures that are
	 * damaged are copied, since the next ones need them, unless XMF_WEBM_LEAVE_OUT_DAMAGED_PICTURES is used. The input is never changed.
	 *
	 * Frames that are encrypted are copied as they are, without the key.
	 *
	 * Matroska files (.mkv) can have pictures that come after later ones, such as the B-frames of H.264. This is not a problem
	 * for XmfWebM_CheckFile, but they cannot be copied: they are refused with XMF_WEBM_ERROR_INVALID_FILE.
	 *
	 * @param outputPath  It cannot be one of the other files. After an error, it can be incomplete.
	 * @param headerPath  Another recording, made with the same settings, in case the header of this one is lost. It can be null.
	 *                    Only its tracks are used, not its title, date, tags and chapters. The codec and the size of the
	 *                    picture are checked, but not everything can be: with other settings, the copy can be wrong. For an
	 *                    encrypted file, this recording must have the same key. This cannot be checked, nor the codec.
	 * @param flags       Values of XmfWebMCheckFlags, or 0.
	 * @param problems    Same as for XmfWebM_CheckFile.
	 * @param capacity    Same as for XmfWebM_CheckFile.
	 * @return Number of problems of the input, which can be more than "capacity". An XmfWebMError is always negative:
	 *         - XMF_WEBM_ERROR_INVALID_FILE: nothing in the file looks like a recording, or its header cannot be read and there is
	 *           no "headerPath";
	 *         - XMF_WEBM_ERROR_NOTHING: there is no frame that can be saved;
	 *         - XMF_WEBM_ERROR_DIFFERENT_VIDEO or XMF_WEBM_ERROR_DIFFERENT_AUDIO: the file at "headerPath" has other settings;
	 *         - XMF_WEBM_ERROR_DIFFERENT_KEY: only one of them is encrypted, or they do not have the same key;
	 *         - XMF_WEBM_ERROR_ENCODED: a track is compressed.
	 */
	XMF_EXPORT int XmfWebM_RepairFile(const char* inputPath, const char* outputPath, const char* headerPath, uint32_t flags, XmfWebMProblem* problems, uint32_t capacity);

#ifdef __cplusplus
}
#endif

#endif /* XMF_WEBM_REPAIR_H */
