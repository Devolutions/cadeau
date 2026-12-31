#ifndef XMF_LIVE_STREAM_H
#define XMF_LIVE_STREAM_H

#include <xmf/xmf.h>

#include "XmfWebMTypes.h"

/**
 * Lets a viewer join a live recording after its start, without the bytes from before.
 *
 * It receives the bytes that the application reads from the XmfBipBuffer of a recorder or of an XmfWebMWriter, and keeps the
 * header and what comes since the last key frame. The stream must be WebM: H.264 recordings are not supported yet. They
 * give XMF_WEBM_ERROR_INVALID_FILE.
 *
 * A server does this, with one lock around both steps of each case:
 * - for each piece of the stream: XmfLiveStream_Write, then add the piece to what each viewer has to receive;
 * - for a new viewer: XmfLiveStream_GetStart, then make this the first thing that the viewer receives.
 *
 * Without the lock, a piece can come between the two steps: the viewer then misses it, or gets it twice, and cannot decode what
 * follows. Only copy the bytes under the lock, and send them outside of it, so that a slow viewer does not stop the others.
 *
 * What to know:
 * - Use XmfRecorder_SetKeyFrameInterval with 2 to 5 seconds. A viewer starts that much in the past at most, and this is
 *   also how much is in memory: about 1.25 MB for 5 seconds at 2 Mbit/s, whatever the number of viewers.
 * - Use XmfRecorder_SetMaxFrameInterval with one second, so that the viewers also receive something while the screen does not
 *   change, and a web page with Media Source has no holes.
 * - The time does not start at 0: who joins after an hour sees 1:00:00, like the other viewers. A web page with Media Source
 *   can set "timestampOffset" to change this, and must seek to the start of what is buffered.
 * - Never skip a part of the stream for a viewer that is too slow. Close the connection, or forget what waits for this viewer and
 *   make a new start the next thing to send. A web page with Media Source must know where this new start is, call "abort" on
 *   its SourceBuffer before it, and then seek over the hole.
 * - Events from before the key frame are not in the start, even if they still last.
 * - The index at the end of the stream is only right for who has the stream from the beginning. XmfWebMMuxer_Remux makes a new
 *   one for a file that a late viewer saves.
 *
 * It can be used from any thread, but only by one at a time.
 */

typedef struct xmf_live_stream XmfLiveStream;

#ifdef __cplusplus
extern "C" {
#endif

	/**
	 * Waits for a stream.
	 *
	 * @param maxSize  Largest size of a start, in bytes, or 0 for 64 MB. Above it, there is no start until the next key frame.
	 */
	XMF_EXPORT XmfLiveStream* XmfLiveStream_New(size_t maxSize);

	XMF_EXPORT void XmfLiveStream_Free(XmfLiveStream* stream);

	/**
	 * Adds the next bytes of the stream, from the first one. They can end anywhere.
	 *
	 * An error means that some bytes are missing or damaged, that another recording starts, or that the header is larger than
	 * the limit. It is final: all the next calls give it too. To continue with a new recording, make a new XmfLiveStream. The
	 * same recording cannot be joined any more, since its header is only at the start, but the viewers who are there can go on.
	 *
	 * @return 0 or an XmfWebMError.
	 */
	XMF_EXPORT int XmfLiveStream_Write(XmfLiveStream* stream, const uint8_t* data, size_t size);

	/**
	 * Gives what a new viewer must receive first. The next thing to send is what is written after this call.
	 *
	 * @param data  The bytes, until the next call to XmfLiveStream_Write or XmfLiveStream_Free. They can end in the middle of a
	 *              frame.
	 * @param time  Time of the key frame, in nanoseconds. It can be null.
	 * @return 1, or 0 if there is no key frame yet, or an XmfWebMError. Without a start, the data is null and the size is 0.
	 */
	XMF_EXPORT int XmfLiveStream_GetStart(const XmfLiveStream* stream, const uint8_t** data, size_t* size, uint64_t* time);

#ifdef __cplusplus
}
#endif

#endif /* XMF_LIVE_STREAM_H */
