#ifndef XMF_VPX_IMAGE_H
#define XMF_VPX_IMAGE_H

#include <vpx/vpx_image.h>
#include <xmf/xmf.h>

/// <div rustbindgen opaque></div>
typedef struct xmf_vpx_image XmfVpxImage;

#ifdef __cplusplus
extern "C"
{
#endif

    XmfVpxImage *XmfVpxImage_Create(vpx_image_t *data);
    void XmfVpxImage_SetData(XmfVpxImage *image, vpx_image_t *data);
    vpx_image_t *XmfVpxImage_GetData(const XmfVpxImage *image);

    XMF_EXPORT void XmfVpxImage_Destroy(XmfVpxImage *image);
    XMF_EXPORT unsigned int XmfVpxImage_GetWidth(const XmfVpxImage *image);
    XMF_EXPORT unsigned int XmfVpxImage_GetHeight(const XmfVpxImage *image);

    /**
     * Copies an 8-bit I420 image to a caller-owned BGRA buffer.
     *
     * The conversion respects the image color space and studio/full range metadata.
     * Non-negative color-space and color-range values override the image metadata.
     *
     * @return 0 on success, -1 for unsupported image formats or invalid buffers.
     */
    XMF_EXPORT int XmfVpxImage_CopyToBgra(const XmfVpxImage *image, uint8_t *destination,
        unsigned int destination_stride, int color_space, int color_range);

#ifdef __cplusplus
}
#endif
#endif // XMF_VPX_IMAGE_H
