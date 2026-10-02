#include "XmfVpxImage.h"
#include <stdlib.h>
#include <vpx/vpx_image.h>

struct xmf_vpx_image
{
    vpx_image_t *img;
};

XmfVpxImage *XmfVpxImage_Create(vpx_image_t *data)
{
    XmfVpxImage *image = (XmfVpxImage *)malloc(sizeof(XmfVpxImage));
    if (image)
    {
        image->img = data;
    }
    return image;
}

void XmfVpxImage_Destroy(XmfVpxImage *image)
{
    if (image)
    {
        free(image);
    }
}

void XmfVpxImage_SetData(XmfVpxImage *image, vpx_image_t *data)
{
    if (image)
    {
        image->img = data;
    }
}

vpx_image_t *XmfVpxImage_GetData(const XmfVpxImage *image)
{
    return image ? image->img : NULL;
}

unsigned int XmfVpxImage_GetWidth(const XmfVpxImage *image)
{
    return image && image->img ? image->img->d_w : 0;
}

unsigned int XmfVpxImage_GetHeight(const XmfVpxImage *image)
{
    return image && image->img ? image->img->d_h : 0;
}

static uint8_t XmfVpxImage_ClampByte(int value)
{
    if (value < 0)
    {
        return 0;
    }
    if (value > 255)
    {
        return 255;
    }
    return (uint8_t)value;
}

int XmfVpxImage_CopyToBgra(const XmfVpxImage *image, uint8_t *destination,
    unsigned int destination_stride, int color_space, int color_range)
{
    const vpx_image_t *data = image ? image->img : NULL;
    if (!data || !destination || data->fmt != VPX_IMG_FMT_I420 ||
        !data->planes[0] || !data->planes[1] || !data->planes[2] ||
        data->stride[0] <= 0 || data->stride[1] <= 0 || data->stride[2] <= 0 ||
        data->d_w > UINT32_MAX / 4 || destination_stride < data->d_w * 4)
    {
        return -1;
    }

    vpx_color_space_t effective_color_space =
        color_space >= 0 ? (vpx_color_space_t)color_space : data->cs;
    vpx_color_range_t effective_color_range =
        color_range >= 0 ? (vpx_color_range_t)color_range : data->range;

    int rv;
    int gu;
    int gv;
    int bu;
    switch (effective_color_space)
    {
        case VPX_CS_BT_709:
        case VPX_CS_SMPTE_240:
        case VPX_CS_SRGB:
            rv = effective_color_range == VPX_CR_FULL_RANGE ? 403 : 459;
            gu = effective_color_range == VPX_CR_FULL_RANGE ? 48 : 55;
            gv = effective_color_range == VPX_CR_FULL_RANGE ? 120 : 136;
            bu = effective_color_range == VPX_CR_FULL_RANGE ? 475 : 541;
            break;
        case VPX_CS_BT_2020:
            rv = effective_color_range == VPX_CR_FULL_RANGE ? 377 : 430;
            gu = effective_color_range == VPX_CR_FULL_RANGE ? 42 : 48;
            gv = effective_color_range == VPX_CR_FULL_RANGE ? 146 : 167;
            bu = effective_color_range == VPX_CR_FULL_RANGE ? 482 : 548;
            break;
        default:
            rv = effective_color_range == VPX_CR_FULL_RANGE ? 359 : 409;
            gu = effective_color_range == VPX_CR_FULL_RANGE ? 88 : 100;
            gv = effective_color_range == VPX_CR_FULL_RANGE ? 183 : 208;
            bu = effective_color_range == VPX_CR_FULL_RANGE ? 454 : 516;
            break;
    }

    for (unsigned int row = 0; row < data->d_h; row++)
    {
        const uint8_t *y_plane = data->planes[0] + row * data->stride[0];
        const uint8_t *u_plane = data->planes[1] + (row / 2) * data->stride[1];
        const uint8_t *v_plane = data->planes[2] + (row / 2) * data->stride[2];
        uint8_t *output = destination + row * destination_stride;

        for (unsigned int column = 0; column < data->d_w; column++)
        {
            int y = y_plane[column];
            int u = u_plane[column / 2] - 128;
            int v = v_plane[column / 2] - 128;
            int r;
            int g;
            int b;
            if (effective_color_range == VPX_CR_FULL_RANGE)
            {
                r = y + ((rv * v + 128) >> 8);
                g = y - ((gu * u + gv * v + 128) >> 8);
                b = y + ((bu * u + 128) >> 8);
            }
            else
            {
                int scaled_y = 298 * (y - 16);
                r = (scaled_y + rv * v + 128) >> 8;
                g = (scaled_y - gu * u - gv * v + 128) >> 8;
                b = (scaled_y + bu * u + 128) >> 8;
            }

            output[column * 4] = XmfVpxImage_ClampByte(b);
            output[column * 4 + 1] = XmfVpxImage_ClampByte(g);
            output[column * 4 + 2] = XmfVpxImage_ClampByte(r);
            output[column * 4 + 3] = 0xFF;
        }
    }

    return 0;
}
