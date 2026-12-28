
#include "XmfWebM.h"

#include <xpp/color.h>

#include <vpx/vp8cx.h>
#include <vpx/vpx_encoder.h>

#include "XmfMath.h"
#include "XmfTime.h"
#include "XmfWebMWriter.h"

struct xmf_webm
{
    uint32_t frame_rate;
    uint64_t frame_count;
    uint64_t first_encode_time;
    uint64_t last_encode_time;
    vpx_codec_pts_t pts;
    vpx_image_t* img;
    vpx_codec_ctx_t codec;
    vpx_codec_enc_cfg_t cfg;
    XmfTimeSource ts;
    int64_t last_pts_ns;
    bool pending_frame;
    XmfWebMWriter* writer;
};

static const int kKeyFrameInterval = 15;

static void XmfWebM_WriteBlock(XmfWebM* ctx, const vpx_codec_cx_pkt_t* pkt)
{
    int64_t pts_ns = pkt->data.frame.pts * 1000000;

    if (pts_ns <= ctx->last_pts_ns) 
    {
        pts_ns = ctx->last_pts_ns + 1000000;
    }

    ctx->last_pts_ns = pts_ns;

    XmfWebMWriter_WriteFrame(ctx->writer, (const uint8_t*) pkt->data.frame.buf, pkt->data.frame.sz,
        (uint64_t) pts_ns, (pkt->data.frame.flags & VPX_FRAME_IS_KEY) != 0);
}

int XmfWebM_EncodeImage(XmfWebM* ctx, vpx_image_t* img, vpx_codec_pts_t start, uint64_t duration)
{
    vpx_codec_pts_t keyframe_every;
    vpx_codec_err_t res;
    vpx_codec_iter_t iter = NULL;
    const vpx_codec_cx_pkt_t* pkt = NULL;
    int flags = 0;
    int got_pkts = 0;

    keyframe_every = kKeyFrameInterval * ctx->frame_rate;

    if (ctx->frame_count % keyframe_every == 0)
        flags |= VPX_EFLAG_FORCE_KF;

    res = vpx_codec_encode(&ctx->codec, img, start, duration, flags, VPX_DL_REALTIME);

    if (res != VPX_CODEC_OK)
        return -1;

    while ((pkt = vpx_codec_get_cx_data(&ctx->codec, &iter)) != NULL)
    {
        got_pkts = 1;

        if (pkt->kind == VPX_CODEC_CX_FRAME_PKT)
            XmfWebM_WriteBlock(ctx, pkt);
    }

    ctx->pts += duration;
    ctx->frame_count++;

    return got_pkts;
}

int XmfWebM_EncodePendingFrame(XmfWebM* ctx, bool force)
{
    uint32_t ms_per_frame;
    uint64_t now;
    uint64_t ms_since_last_encode;

    ms_per_frame = 1000 / ctx->frame_rate;
    now = XmfTimeSource_Get(&ctx->ts);

    /* No wall time has passed (stalled or backward clock) and libvpx rejects zero durations,
     * so keep the frame pending until a later flush can give it a real one. */
    if (now <= ctx->last_encode_time)
        return 0;

    ms_since_last_encode = now - ctx->last_encode_time;

    if (!force && ms_since_last_encode < ms_per_frame)
        return 0;

    if (XmfWebM_EncodeImage(ctx, ctx->img, ctx->pts, ms_since_last_encode) < 0)
        return -1;

    ctx->last_encode_time = now;
    ctx->pending_frame = false;

    return 1;
}

int XMF_API XmfWebM_Encode(XmfWebM* ctx, const uint8_t* srcData, uint16_t x, uint16_t y, uint16_t width, uint16_t height)
{
    return XmfWebM_EncodeXRGB(ctx, srcData, width * 4, x, y, width, height);
}

int XMF_API XmfWebM_EncodeXRGB(XmfWebM* ctx, const uint8_t* srcData, uint32_t srcStep, uint16_t x, uint16_t y, uint16_t width, uint16_t height)
{
    uint32_t step[3];

    if (ctx->pending_frame)
    {
        XmfWebM_EncodePendingFrame(ctx, !srcData);
    }

    if (!srcData)
        return 0;

    step[0] = (uint32_t) ctx->img->stride[0];
    step[1] = (uint32_t) ctx->img->stride[1];
    step[2] = (uint32_t) ctx->img->stride[2];

    /* the frame size of the recorder can be changed after its initialization */
    if (width > ctx->img->d_w || height > ctx->img->d_h)
        return -1;

    if (Xpp_RGBToYCbCr420_8u_P3AC4R(srcData, srcStep, ctx->img->planes, step, width, height) != 0)
        return -1;

    if (ctx->frame_count == 0)
    {
        /* Eagerly emit the first frame so the Gateway receives a frame even on a static recording, preventing a recording policy violation. */
        uint64_t now = XmfTimeSource_Get(&ctx->ts);
        if (XmfWebM_EncodeImage(ctx, ctx->img, ctx->pts, 1000 / ctx->frame_rate) >= 0)
        {
            ctx->first_encode_time = now;
            ctx->last_encode_time = now;
        }

        ctx->pending_frame = false;
    }
    else
    {
        ctx->pending_frame = true;
    }

    return 1;
}

void XMF_API XmfWebM_Finalize(XmfWebM* ctx)
{
    vpx_ref_frame_t ref;

    /* The flush is skipped when no wall time has passed since the last encode; emit the
     * final frame with a token 1ms duration rather than dropping its content. */
    if (ctx->pending_frame && XmfWebM_EncodePendingFrame(ctx, true) == 0)
    {
        if (XmfWebM_EncodeImage(ctx, ctx->img, ctx->pts, 1) >= 0)
        {
            ctx->last_encode_time++;
            ctx->pending_frame = false;
        }
    }

    ref.frame_type = VP8_LAST_FRAME;
    ref.img = *ctx->img;
    vpx_codec_control(&ctx->codec, VP8_SET_REFERENCE, &ref);

    while (true)
    {
        if (XmfWebM_EncodeImage(ctx, NULL, -1, 1) != 1)
            break;
    }
}

bool XMF_API XmfWebM_Init(XmfWebM* ctx, uint32_t frameWidth, uint32_t frameHeight, uint32_t frameRate,
               uint32_t targetBitRate, const char* filename, XmfBipBuffer* bb, XmfTimeSource* ts)
{
    vpx_codec_err_t res;

    ctx->img = vpx_img_alloc(NULL, VPX_IMG_FMT_I420, frameWidth, frameHeight, 16);

    if (!ctx->img)
        goto error;

    res = vpx_codec_enc_config_default(vpx_codec_vp8_cx(), &ctx->cfg, 0);

    if (res)
        goto error;

    ctx->frame_rate = frameRate;

    ctx->cfg.g_w = frameWidth;
    ctx->cfg.g_h = frameHeight;
    ctx->cfg.g_timebase.num = 1;
    ctx->cfg.g_timebase.den = 1000;
    ctx->cfg.rc_target_bitrate = targetBitRate;
    ctx->cfg.g_error_resilient = (vpx_codec_er_flags_t) VPX_ERROR_RESILIENT_DEFAULT;
    
    if (ts) {
        ctx->ts.func = ts->func;
        ctx->ts.param = ts->param;
    }

    ctx->writer = XmfWebMWriter_New(frameWidth, frameHeight, filename, bb);

    if (!ctx->writer)
        goto error;

    if (vpx_codec_enc_init(&ctx->codec, vpx_codec_vp8_cx(), &ctx->cfg, 0))
        goto error;

    return true;

error:
    XmfWebM_Uninit(ctx);
    return false;
}

uint64_t XMF_API XmfWebM_FrameCount(XmfWebM* ctx)
{
    if (!ctx)
        return 0;

    return ctx->frame_count;
}

uint64_t XMF_API XmfWebM_Duration(XmfWebM* ctx)
{
    if (!ctx)
        return 0;

    return ctx->last_encode_time - ctx->first_encode_time;
}

void XMF_API XmfWebM_Uninit(XmfWebM* ctx)
{
    if (!ctx)
        return;

    if (ctx->img) 
    {
        vpx_img_free(ctx->img);
        ctx->img = NULL;
    }

    vpx_codec_destroy(&ctx->codec);

    if (ctx->writer)
    {
        /* do not leave a file without any frame */
        XmfWebMWriter_Close(ctx->writer, ctx->last_pts_ns == 0);
        ctx->writer = NULL;
    }
}

XmfWebM* XMF_API XmfWebM_New()
{
    XmfWebM* ctx;

    ctx = (XmfWebM*) calloc(1, sizeof(XmfWebM));

    if (!ctx)
        return NULL;

    ctx->ts.func = XmfTimeSource_System;
    ctx->ts.param = NULL;

    return ctx;
}

void XMF_API XmfWebM_Free(XmfWebM* ctx)
{
    if (!ctx)
        return;

    XmfWebM_Uninit(ctx);
    free(ctx);
}
