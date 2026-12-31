#ifndef XMF_DECODE_ERROR_H
#define XMF_DECODE_ERROR_H

/** Errors of the functions that decode video or sound. */
typedef enum
{
	/** An argument is not valid. */
	XMF_DECODE_ERROR_ARGUMENT = -1101,
	/** The packet is damaged, or it is of another codec. */
	XMF_DECODE_ERROR_DAMAGED = -1102,
	/** The stream uses something that the decoder does not have. */
	XMF_DECODE_ERROR_UNSUPPORTED = -1103,
	/** The picture needs others that were not decoded. Continue with the next key frame. */
	XMF_DECODE_ERROR_KEY_FRAME_NEEDED = -1104,
	/** The picture has more than 2^28 pixels, or the headers of the sound ask for too much memory. */
	XMF_DECODE_ERROR_TOO_LARGE = -1105,
	/** There is not enough memory. */
	XMF_DECODE_ERROR_NO_MEMORY = -1106,
	/** Internal error. */
	XMF_DECODE_ERROR_INTERNAL = -1107,
} XmfDecodeError;

#endif /* XMF_DECODE_ERROR_H */
