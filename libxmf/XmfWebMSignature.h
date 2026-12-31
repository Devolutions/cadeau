#ifndef XMF_WEBM_SIGNATURE_H
#define XMF_WEBM_SIGNATURE_H

#include <xmf/xmf.h>

#include "XmfWebMTypes.h"

/**
 * Signed WebM files.
 *
 * XmfRecorder_SetSigningKey signs a recording with a private key (Ed25519), every 10 seconds and at the end. Anyone who has the
 * public key can then check that nobody changed the file, with XmfWebM_CheckSignature. An encrypted file is checked without its
 * key.
 *
 * What a right signature proves:
 *
 * - The one who recorded had the private key. Whoever has it can sign anything, so keep it where only the recorder can read it.
 * - The video, the sound, the events, their times, the settings of the tracks, the tags, the chapters, the title and the date are as
 *   they were when they were recorded. No frame was added, removed or moved.
 *
 * What it does not prove:
 *
 * - When the file was recorded. The date and the times are those that the recorder wrote, with the clock of its computer, and whoever
 *   has the private key can write any date. For a proof, let an independent service timestamp the file, for instance.
 * - That the file was not replaced by another one that the same key signed. Put what tells which recording it is in a tag, and
 *   compare it.
 * - What comes after the last signature, in a file without its end. XmfWebMSignatureInfo tells up to when the file is proven. The
 *   end is missing after a crash, up to about 10 seconds, or in a recording that is not finished. It is also missing when
 *   somebody removed it: this looks the same.
 * - The duration in the header of the file, the name of the program that wrote it, and the index. The index is only checked so that
 *   it cannot lead to something that is not signed.
 *
 * The list of the events at the end of a file is not signed either, but it is compared with the signed events. A file whose list has a
 * changed, added or missing event is refused. A file without its list is right.
 *
 * A file without any signature is refused, so an application that expects signed files must take this as a change: anyone can remove
 * them all. A recording that stops before 10 seconds without its end has none.
 *
 * The signatures are in a WebVTT track of metadata with the name "Cadeau signatures", which players ignore. It is never encrypted. It is
 * the last track. XmfWebMReader gives its texts as those of any other track, so look at the name if you look for events.
 *
 * XmfWebM_RepairFile keeps the signatures. They stay right up to the first damage, or everywhere if only the end of the file is missing.
 * All the other functions that copy a file, such as XmfWebM_CutFile and XmfWebM_ChangeKey, leave them out, since the copy
 * is not what was signed. Keep the original file.
 *
 * A live stream has the signatures too. A file from a client that joined late cannot be checked: its start is missing.
 *
 * XMF never writes a private key to a file. It cannot erase all the copies from the memory.
 */

/** Size of a private or public key in bytes. */
#define XMF_WEBM_SIGNING_KEY_SIZE 32

typedef struct
{
	/** Set it to sizeof(XmfWebMSignatureInfo) before the call. */
	uint32_t struct_size;
	/** 1 if the end of the recording is signed too: then the whole file is proven. 0 if the end is missing. */
	uint32_t has_end;
	/**
	 * Time up to which the file is proven, in nanoseconds. With has_end, this is the end of the recording.
	 *
	 * With XMF_WEBM_ERROR_SIGNATURE, this is the time of the last signature before the change. It is 0 if nothing is proven, for
	 * instance with another key. Do not show such a file as a right one: a player could show something else before this time.
	 */
	uint64_t time;
} XmfWebMSignatureInfo;

#ifdef __cplusplus
extern "C" {
#endif

	/**
	 * Computes the public key that goes with a private key. Give it to those who check the files.
	 *
	 * A private key has 32 bytes from a random generator that is made for keys, such as BCryptGenRandom or getrandom. It is the raw
	 * key of RFC 8032: the last 32 bytes of a file that "openssl genpkey -algorithm ed25519 -outform DER" makes.
	 *
	 * @param key        32 bytes.
	 * @param publicKey  Receives 32 bytes.
	 * @return 0, XMF_WEBM_ERROR_ARGUMENT if an argument is NULL, or XMF_WEBM_ERROR_UNSUPPORTED if this library was built without
	 *         signatures.
	 */
	XMF_EXPORT int XmfWebM_GetPublicKey(const uint8_t* key, uint8_t* publicKey);

	/**
	 * Checks that a file is as the owner of a key signed it. This reads the whole file.
	 *
	 * Look at has_end too: 0 is returned for a right file without its end.
	 *
	 * @param publicKey  32 bytes, which must come from someone you trust, not from the file or its sender.
	 * @param info       Receives what is proven, also after an error. It can be NULL.
	 * @return 0 or an XmfWebMError. XMF_WEBM_ERROR_SIGNATURE means that the file is not signed, was changed or is damaged, or that
	 *         another key signed it. XMF_WEBM_ERROR_UNSUPPORTED means that this library was built without signatures.
	 */
	XMF_EXPORT int XmfWebM_CheckSignature(const char* path, const uint8_t* publicKey, XmfWebMSignatureInfo* info);

#ifdef __cplusplus
}
#endif

#endif /* XMF_WEBM_SIGNATURE_H */
