#ifndef XMF_VPX_FRAME_H
#define XMF_VPX_FRAME_H

#include <xmf/xmf.h>
#include "XmfVpxTypes.h"

typedef struct xmf_vpx_frame XmfVpxFrame;

#ifdef __cplusplus
extern "C"
{
#endif

    XMF_EXPORT void XmfVpxFrame_Destroy(XmfVpxFrame *frame);

    XMF_EXPORT size_t XmfVpxFrame_GetSize(const XmfVpxFrame *frame);
    XMF_EXPORT vpx_codec_pts_t XmfVpxFrame_GetPts(const XmfVpxFrame *frame);
    XMF_EXPORT unsigned long XmfVpxFrame_GetDuration(const XmfVpxFrame *frame);
    XMF_EXPORT vpx_codec_frame_flags_t XmfVpxFrame_GetFlags(const XmfVpxFrame *frame);
    XMF_EXPORT int XmfVpxFrame_GetPartitionId(const XmfVpxFrame *frame);
    XMF_EXPORT unsigned int XmfVpxFrame_GetWidth(const XmfVpxFrame *frame, int layer);
    XMF_EXPORT unsigned int XmfVpxFrame_GetHeight(const XmfVpxFrame *frame, int layer);
    XMF_EXPORT uint8_t XmfVpxFrame_GetSpatialLayerEncoded(const XmfVpxFrame *frame, int layer);

    /**
     * Copies the compressed data.
     *
     * @param frame  Pointer to the frame instance.
     * @param buffer Receives the copy. It must be freed with XmfVpxEncoder_FreeEncodedFrame.
     * @param size   Receives the size of the copy, in bytes.
     * @return 0 on success, non-zero on failure.
     */
    XMF_EXPORT int XmfVpxFrame_GetBuffer(const XmfVpxFrame *frame, const uint8_t **buffer, size_t *size);

    /**
     * Copies the compressed transparency, for the alpha of XmfWebMFrame or of XmfVideoDecoder_DecodeWithAlpha.
     *
     * @param frame  Pointer to the frame instance.
     * @param buffer Receives the copy, or NULL if the encoder has no XmfVpxTransparency. It must be freed with
     *               XmfVpxEncoder_FreeEncodedFrame.
     * @param size   Receives the size of the copy, in bytes, or 0.
     * @return 0 on success, non-zero on failure.
     */
    XMF_EXPORT int XmfVpxFrame_GetAlpha(const XmfVpxFrame *frame, const uint8_t **buffer, size_t *size);

#ifdef __cplusplus
}
#endif
#endif // XMF_VPX_FRAME_H