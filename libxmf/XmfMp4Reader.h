#ifndef XMF_MP4_READER_H
#define XMF_MP4_READER_H

#include <xmf/xmf.h>
#include "XmfWebMTypes.h"

/**
 * Reads the frames of an MP4 file, from the start or from any time.
 *
 * It is used like XmfWebMReader, with the same structures and errors. For now, it only has the first video track, which must
 * be H.264: this is what XmfRecorder writes. Later versions can have more tracks, so look at XmfWebMTrackInfo::type and at
 * XmfWebMFrame::track.
 *
 * The file may be cut short, or be a recording that is still being written. The reader then has what was there when it was
 * opened: open the file again to have more.
 *
 * A reader can be used from any thread, but only by one at a time.
 */
typedef struct xmf_mp4_reader XmfMp4Reader;

#ifdef __cplusplus
extern "C"
{
#endif

	/**
	 * Opens a file. Other programs can still write to it.
	 *
	 * @param path   Path in UTF-8. On Windows, it can also be in the ANSI code page.
	 * @param error  Receives 0 or an XmfWebMError. It can be NULL.
	 * @return The reader, to give to XmfMp4Reader_Close, or NULL after an error.
	 */
	XMF_EXPORT XmfMp4Reader* XmfMp4Reader_Open(const char* path, int* error);

	/** Closes the file and frees the reader, which can be NULL. */
	XMF_EXPORT void XmfMp4Reader_Close(XmfMp4Reader* reader);

	/** @return The number of tracks that can be read. */
	XMF_EXPORT uint32_t XmfMp4Reader_GetTrackCount(const XmfMp4Reader* reader);

	/**
	 * Gets the settings of a track.
	 *
	 * The codec is XMF_WEBM_CODEC_H264, which has the value of XMF_VIDEO_CODEC_H264. There is no private data, since the key
	 * frames have what the decoder needs.
	 *
	 * @param track  Number of the track, from 1 to XmfMp4Reader_GetTrackCount.
	 * @param info   Receives the settings. Set its struct_size first. What it points to is valid until the reader is closed.
	 * @return 0, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfMp4Reader_GetTrack(const XmfMp4Reader* reader, uint32_t track, XmfWebMTrackInfo* info);

	/** @return The time at which the last frame ends, in nanoseconds. */
	XMF_EXPORT uint64_t XmfMp4Reader_GetDuration(const XmfMp4Reader* reader);

	/**
	 * Reads the next frame. For H.264, it has start codes, as XmfVideoDecoder needs.
	 *
	 * After XMF_WEBM_ERROR_INVALID_FILE, the next call gives the frame after the damaged one.
	 *
	 * @param frame  Receives the frame. Set its struct_size first. Its data is valid until the next call with this reader.
	 * @return 1 if there is a frame, 0 at the end of the file, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfMp4Reader_NextFrame(XmfMp4Reader* reader, XmfWebMFrame* frame);

	/**
	 * Moves to the last key frame at or before a time, or to the first one if they are all later. The next frames are this one
	 * and those that follow it.
	 *
	 * @param time     In nanoseconds.
	 * @param keyTime  Receives the time of the key frame, in nanoseconds. It can be NULL.
	 * @return 1, or 0 if there is no key frame and the position did not change, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfMp4Reader_Seek(XmfMp4Reader* reader, uint64_t time, uint64_t* keyTime);

#ifdef __cplusplus
}
#endif

#endif /* XMF_MP4_READER_H */
