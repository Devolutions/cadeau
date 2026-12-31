#ifndef XMF_WEBM_ENCRYPTION_H
#define XMF_WEBM_ENCRYPTION_H

#include <xmf/xmf.h>

#include "XmfWebMTypes.h"

/**
 * Encrypted WebM files.
 *
 * The frames of video, sound and events are encrypted with AES-128 in counter mode, as WebM defines it. Browsers can play such
 * files with Clear Key, when the page gives them the key, from the src of a <video> element or through Media Source.
 *
 * - XmfRecorder_SetEncryptionKey makes such recordings.
 * - XmfWebMReader_AddKey reads them.
 * - XmfPreview_OpenWithKey makes pictures and clips of them.
 * - XmfWebM_ChangeKey encrypts, decrypts, or changes the key of a file that exists.
 *
 * What is not hidden: the times and sizes of the frames, the codecs, the tags, the chapters, the title and the ID of the key. Nor does
 * this tell whether somebody changed the file: see XmfWebMSignature.h.
 *
 * Files that the first versions encrypted can lose their sound, or half a second of pictures after an event, when a browser plays
 * them from src. Nothing is missing in them: XmfWebM_ChangeKey makes a right copy, also with the same key and the same ID.
 * Opus with more than two channels, or with packets of more than 2542 bytes, can still lose its sound there. XmfRecorder never makes
 * such sound.
 *
 * XMF never writes a key to a file, and erases its own copy from the memory when it is not needed any more. It cannot do this
 * for the copy of the application.
 */

#define XMF_WEBM_KEY_SIZE 16
#define XMF_WEBM_KEY_ID_MAX_SIZE 64

#ifdef __cplusplus
extern "C" {
#endif

	/**
	 * Copies a WebM file with another key, without encoding it again. The input does not change: delete it if it must not stay.
	 *
	 * With a key, the copy is encrypted even if the input was not. Without a new key, **anyone can read the copy**.
	 *
	 * Encryption can make packets of Opus one byte longer. They still give the same sound, also after they are decrypted.
	 *
	 * @param oldKey        16 bytes, or NULL if the input is not encrypted. All its encrypted tracks must have the same key.
	 * @param newKey        16 bytes, or NULL for a copy that is not encrypted.
	 * @param newKeyId      Tells which key it is, from 1 to 64 bytes. Anyone can read it in the file. It is not used without a new
	 *                      key.
	 * @param newKeyIdSize  Size of newKeyId in bytes.
	 * @return 0 or an XmfWebMError. XMF_WEBM_ERROR_ENCODED means that the input needs a key, or several ones, and
	 *         XMF_WEBM_ERROR_WRONG_KEY that the old key is wrong, or that the input is not encrypted. The output is not touched
	 *         then. In a file without video, a wrong key is not found, and gives noise.
	 */
	XMF_EXPORT int XmfWebM_ChangeKey(const char* inputPath, const char* outputPath, const uint8_t* oldKey, const uint8_t* newKey, const uint8_t* newKeyId, uint32_t newKeyIdSize);

#ifdef __cplusplus
}
#endif

#endif /* XMF_WEBM_ENCRYPTION_H */
