#ifndef XMF_MP4_READER_H
#define XMF_MP4_READER_H

#include <xmf/xmf.h>
#include "XmfWebMTypes.h"

/**
 * Reads the frames of an MP4 file, from the start or from any time.
 *
 * It is used like XmfWebMReader, with the same structures and errors. The first track is the first video of the file, which must
 * be H.264. If the file has them, these tracks follow: its first sound in Opus, and the events of XmfRecorder. Sound in AAC and
 * subtitles are not read. Look at XmfWebMTrackInfo::type and at XmfWebMFrame::track, since files differ.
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
	 * The codec of the video is XMF_WEBM_CODEC_H264, which has the value of XMF_VIDEO_CODEC_H264. It has no private data, since
	 * the key frames have what the decoder needs. The one of the sound is XMF_WEBM_CODEC_OPUS, with the private data that
	 * XmfAudioDecoder needs. The one of the events is XMF_WEBM_CODEC_METADATA.
	 *
	 * @param track  Number of the track, from 1 to XmfMp4Reader_GetTrackCount.
	 * @param info   Receives the settings. Set its struct_size first. What it points to is valid until the reader is closed.
	 * @return 0, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfMp4Reader_GetTrack(const XmfMp4Reader* reader, uint32_t track, XmfWebMTrackInfo* info);

	/** @return The time at which the last frame ends, in nanoseconds. */
	XMF_EXPORT uint64_t XmfMp4Reader_GetDuration(const XmfMp4Reader* reader);

	/** @return The number of tags. */
	XMF_EXPORT uint32_t XmfMp4Reader_GetTagCount(const XmfMp4Reader* reader);

	/**
	 * Gets a tag, which is about the whole file.
	 *
	 * @param index  From 0 to XmfMp4Reader_GetTagCount, excluded.
	 * @param tag    Receives the tag. Set its struct_size first. Its texts are valid until the reader is closed.
	 * @return 0, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfMp4Reader_GetTag(const XmfMp4Reader* reader, uint32_t index, XmfWebMTag* tag);

	/**
	 * Skips the frames of a track, or returns them again. All the tracks are enabled at first.
	 *
	 * XmfMp4Reader_Seek still uses the key frames of the video when it is disabled.
	 *
	 * @return 0, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfMp4Reader_SetTrackEnabled(XmfMp4Reader* reader, uint32_t track, bool enabled);

	/**
	 * Reads the next frame. The frames of all the tracks are in the order of their times.
	 *
	 * For H.264, it has start codes, as XmfVideoDecoder needs. An event has the form of a WebVTT cue, as in WebM: see
	 * XmfWebMFrame::data. Its kind is the identifier, and it always lasts one second.
	 *
	 * After XMF_WEBM_ERROR_INVALID_FILE, the next call gives the frame after the damaged one. After XMF_WEBM_ERROR_READ, it
	 * tries to read the same frame again, so stop after a few tries.
	 *
	 * @param frame  Receives the frame. Set its struct_size first. Its data is valid until the next call with this reader.
	 * @return 1 if there is a frame, 0 at the end of the file, or an XmfWebMError.
	 */
	XMF_EXPORT int XmfMp4Reader_NextFrame(XmfMp4Reader* reader, XmfWebMFrame* frame);

	/**
	 * Moves to the last key frame at or before a time, or to the first one if they are all later. The next frames are this one
	 * and those that follow it, of all the tracks.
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
