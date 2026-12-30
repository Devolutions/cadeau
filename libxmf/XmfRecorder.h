#ifndef XMF_RECORDER_H
#define XMF_RECORDER_H

#include <xmf/xmf.h>

#define XMF_RECORDER_QUALITY_MIN 1
#define XMF_RECORDER_QUALITY_MAX 10

#define XMF_RECORDER_FRAME_RATE_MIN 1
#define XMF_RECORDER_FRAME_RATE_MAX 30

typedef struct xmf_recorder XmfRecorder;

/** Codec of a recording. It also chooses the format of the file. */
typedef enum
{
	/** VP8 in WebM. This is the default. */
	XMF_RECORDER_CODEC_VP8 = 0,

	/**
	 * VP9 in WebM.
	 *
	 * For the same quality setting, the picture is better than with VP8, and text stays readable when the whole screen
	 * changes. For this, the recorder can exceed the bitrate for a while. The file is smaller or larger than with VP8,
	 * depending on what the screen shows. VP9 takes more processor time and memory.
	 */
	XMF_RECORDER_CODEC_VP9 = 1,

	/** AV1 in WebM. Not available yet. */
	XMF_RECORDER_CODEC_AV1 = 2,

	/** H.264 in MP4. Not available yet. */
	XMF_RECORDER_CODEC_H264 = 3,
} XmfRecorderCodec;

#include "XmfBipBuffer.h"

#ifdef __cplusplus
extern "C" {
#endif

XMF_EXPORT uint32_t XmfRecorder_CalculateBitRate(uint32_t frameWidth, uint32_t frameHeight, uint32_t frameRate, uint32_t quality);

XMF_EXPORT void XMF_API XmfRecorder_UpdateFrame(XmfRecorder* ctx, const uint8_t* buffer, uint32_t updateX, uint32_t updateY,
                                 uint32_t updateWidth, uint32_t updateHeight, uint32_t surfaceStep);
XMF_EXPORT uint32_t XmfRecorder_GetTimeout(XmfRecorder* ctx);
XMF_EXPORT void XmfRecorder_Timeout(XmfRecorder* ctx);

/**
 * Changes the codec of the next recording. A recording in progress keeps its own.
 *
 * With VP9, prefer an even width and height: some hardware decoders refuse odd sizes, and players then use more processor
 * time, or cannot play the file.
 *
 * @param codec  A value of XmfRecorderCodec.
 * @return false if this library cannot record with this codec. The current one then stays.
 */
XMF_EXPORT bool XmfRecorder_SetCodec(XmfRecorder* ctx, uint32_t codec);

XMF_EXPORT void XmfRecorder_SetMinimumFrameRate(XmfRecorder* ctx, uint32_t frameRate);
XMF_EXPORT uint32_t XmfRecorder_GetFrameRate(XmfRecorder* ctx);
XMF_EXPORT void XmfRecorder_SetFrameRate(XmfRecorder* ctx, uint32_t frameRate);
XMF_EXPORT void XmfRecorder_SetFrameSize(XmfRecorder* ctx, uint32_t frameWidth, uint32_t frameHeight);
XMF_EXPORT void XmfRecorder_SetVideoQuality(XmfRecorder* ctx, uint32_t videoQuality);

/**
 * Changes the longest time between key frames, for the next recording.
 *
 * Players can only seek to a key frame, and decode all the frames from there. A shorter time makes seeking faster, and the
 * file larger.
 *
 * A frame that stays on the screen longer than this is a key frame itself, and so is the next one.
 *
 * @param interval  Time in milliseconds. 0 is the default: a number of frames, 15 times the frame rate or less. This can
 *                  be much longer than 15 seconds when the screen does not change often.
 */
XMF_EXPORT void XmfRecorder_SetKeyFrameInterval(XmfRecorder* ctx, uint32_t interval);

XMF_EXPORT void XmfRecorder_SetCurrentTime(XmfRecorder* ctx, uint64_t currentTime);
XMF_EXPORT uint64_t XmfRecorder_GetCurrentTime(XmfRecorder* ctx);

XMF_EXPORT void XmfRecorder_SetFileName(XmfRecorder* ctx, const char* filename);

XMF_EXPORT void XmfRecorder_SetBipBuffer(XmfRecorder* ctx, XmfBipBuffer* bb);

XMF_EXPORT bool XmfRecorder_Init(XmfRecorder* ctx);
XMF_EXPORT void XmfRecorder_Uninit(XmfRecorder* ctx);

XMF_EXPORT XmfRecorder* XmfRecorder_New();
XMF_EXPORT void XmfRecorder_Free(XmfRecorder* ctx);

#ifdef __cplusplus
}
#endif

#endif /* XMF_RECORDER_H */
