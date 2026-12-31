#ifndef XMF_VPXENCODER_H
#define XMF_VPXENCODER_H

#include <stdint.h>
#include "xmf/xmf.h"
#include "XmfVpxTypes.h"
#include "XmfVpxImage.h"
#include "XmfVpxPacket.h"

typedef struct xmf_vpx_encoder XmfVpxEncoder;

typedef enum
{
    VP8,
    VP9
} XmfVpxCodecType;

typedef enum
{
    /**
     * Default profile: realtime-friendly but conservative.
     *
     * Intended for general-purpose use where stability is the priority.
     */
    XMF_VPX_PRESET_DEFAULT = 0,

    /**
     * Sane profile: realtime oriented.
     *
     * Trades quality for speed, but avoids the most aggressive settings.
     */
    XMF_VPX_PRESET_SANE = 1,

    /**
     * Best performance profile: maximum realtime throughput.
     *
     * Strongly prioritizes speed and low latency over quality/bitrate efficiency.
     */
    XMF_VPX_PRESET_BEST_PERFORMANCE = 2,
} XmfVpxEncoderPreset;

typedef struct
{
    XmfVpxCodecType codec;
    uint32_t width;
    uint32_t height;
    uint32_t bitrate;
    int32_t timebase_num;
    int32_t timebase_den;
    uint32_t threads;
    /**
     * Realtime preset selection.
     *
     * This is the supported way to tune encoder performance.
     * The library does not rely on environment variables for behavior changes.
     */
    XmfVpxEncoderPreset preset;
} XmfVpxEncoderConfig;

typedef enum
{
    /** The alpha of the images is ignored. */
    XMF_VPX_OPAQUE = 0,

    /** Encodes the alpha too, and leaves the colors as they are. */
    XMF_VPX_TRANSPARENT = 1,

    /**
     * Same as XMF_VPX_TRANSPARENT, but the colors of the areas where the alpha is 0 become black.
     *
     * This is for programs that have complex colors there, such as a part of a photo: the file can then be half as large, or the
     * visible colors get a better quality if the bitrate is the limit. If the hidden colors are already simple, this gains
     * nothing, and takes a little more time. Only blocks of 8x8 pixels that are fully transparent change, so the edges stay the
     * same.
     */
    XMF_VPX_TRANSPARENT_FLAT = 2,
} XmfVpxTransparency;

/** Marks an XmfVpxEncoderQuantizerRange field as "keep the libvpx default". */
#define XMF_VPX_UNSET ((int32_t)0x80000000)

/**
 * Optional quantizer range for XmfVpxEncoder_CreateEx, and the settings that were added later.
 *
 * Set struct_size to sizeof(XmfVpxEncoderQuantizerRange) and every field you do not override to XMF_VPX_UNSET.
 * 0 is a valid quantizer, so a zero-initialized struct is not the same as XmfVpxEncoder_Create.
 * With every field unset, the encoder is configured exactly like XmfVpxEncoder_Create.
 */
typedef struct
{
    /** sizeof(XmfVpxEncoderQuantizerRange), so fields can be appended later. */
    uint32_t struct_size;
    /** vpx_codec_enc_cfg_t::rc_min_quantizer (0..63). Must not exceed the effective max quantizer. */
    int32_t min_quantizer;
    /**
     * vpx_codec_enc_cfg_t::rc_max_quantizer (0..63, libvpx default 63).
     *
     * Lower values keep frames sharp when the bitrate budget is tight (e.g. sparse frames), at the cost of size.
     */
    int32_t max_quantizer;
    /**
     * Format of the images to encode: VPX_IMG_FMT_I420, or VPX_IMG_FMT_I444 with VP9. Unset is VPX_IMG_FMT_I420, and so is a
     * struct_size of 12, without this field.
     *
     * VPX_IMG_FMT_I444 keeps the colors of small text, which look dark or gray with VPX_IMG_FMT_I420. In exchange, encoding and
     * decoding take about half more time, and the output is larger. It gives VP9 streams of profile 1: players decode them
     * without the graphics card, and Safari probably does not play them.
     *
     * XmfVpxEncoder_EncodeFrame refuses the images of the other format.
     */
    int32_t image_format;
    /**
     * An XmfVpxTransparency. Unset is XMF_VPX_OPAQUE, and so is a struct_size that ends before this field.
     *
     * With transparency, only XmfVpxEncoder_EncodeBgra can be used. Each frame then has a second one, which
     * XmfVpxFrame_GetAlpha gives. XmfWebMWriter writes both in a track with the flag XMF_WEBM_TRACK_TRANSPARENT.
     *
     * The colors must not be multiplied by the alpha, which is also called "straight" alpha. The bitrate and the quantizers above
     * are for the colors only.
     *
     * This costs a second encoder. For images of 1280x720, each one takes 1 to 5 ms more, or up to 10 ms with
     * XMF_VPX_PRESET_DEFAULT. This is about twice the time for simple images, and a quarter to a half more for complex ones.
     * The memory increases by 10 bytes per pixel for VP8, and by 20 for VP9. The transparency has no limit of bitrate: it is
     * usually between a twentieth and three quarters of the size of the colors.
     *
     * Chrome, Edge and Firefox show the transparency. Safari shows the videos as opaque, with the hidden colors.
     * WebKit only got the transparency in November 2026.
     */
    int32_t transparency;
    /**
     * Quantizer of the transparency, from 0 for the best quality to 63. It is the same for all the frames. Unset is 12.
     *
     * With 12, no difference is visible at the edges, on light and on dark backgrounds. Higher values give a smaller file: from
     * about 30, some noise can be visible around the edges. 0 is lossless with VP9.
     */
    int32_t alpha_quantizer;
} XmfVpxEncoderQuantizerRange;

typedef enum
{
    NO_ERROR,
    MEMORY_ERROR,
    VPX_ERROR,
    INVALID_PARAM,
} XmfVpxEncoderErrorCode;

typedef struct
{
    XmfVpxEncoderErrorCode code;
    union
    {
        struct
        {
            vpx_codec_err_t error_code;
        } vpx_error;
    } detail;
} XmfVpxEncoderError;

#ifdef __cplusplus
extern "C"
{
#endif

    /**
     * Initializes the VPX encoder with the specified configuration.
     *
     * This allocates all the memory for the size of the frames, about 10 bytes per pixel. XmfVpxDecoder refuses frames of
     * more than 2^28 pixels.
     *
     * @param config  Pointer to the encoder configuration.
     * @return Pointer to the encoder instance, or NULL on failure.
     */
    XMF_EXPORT XmfVpxEncoder *XmfVpxEncoder_Create(XmfVpxEncoderConfig config);

    /**
     * Same as XmfVpxEncoder_Create, with an optional quantizer range, image format and transparency.
     *
     * @param config          Encoder configuration.
     * @param quantizer_range Optional quantizer range, or NULL for XmfVpxEncoder_Create's behavior.
     * @return Pointer to the encoder instance, or NULL on failure.
     *         An invalid value in quantizer_range fails with INVALID_PARAM (see XmfVpxEncoder_GetLastCreateError).
     */
    XMF_EXPORT XmfVpxEncoder *XmfVpxEncoder_CreateEx(XmfVpxEncoderConfig config, const XmfVpxEncoderQuantizerRange *quantizer_range);

    /**
     * Encodes a frame and returns the compressed data.
     *
     * @param encoder  Pointer to the encoder instance.
     * @param image    Pointer to the image to encode.
     * @param pts      Presentation timestamp of the frame.
     * @param duration Duration to show the frame.
     * @param flags    Flags for encoding (e.g., keyframe).
     * @return 0 on success, non-zero on failure.
     */
    XMF_EXPORT int XmfVpxEncoder_EncodeFrame(XmfVpxEncoder *encoder, const XmfVpxImage *image, vpx_codec_pts_t pts, unsigned long duration, unsigned int flags);

    /**
     * Same as XmfVpxEncoder_EncodeFrame, with an image in BGRA. The alpha is ignored, unless the encoder has an
     * XmfVpxTransparency.
     *
     * The image has the size of the encoder. It is converted to the image format of the encoder, with the colors of XmfRecorder:
     * BT.709 and the full range. The stream does not tell this. In a WebM file, set color_primaries, color_transfer and color_matrix
     * to 1, and color_range to 2. For XmfVideoDecoder_SetColors, the matrix is 1 and the range is 2.
     *
     * @param encoder  Pointer to the encoder instance.
     * @param bgra     Pointer to the first row, with 4 bytes per pixel.
     * @param stride   Bytes between the starts of two rows, at least 4 times the width.
     * @param pts      Presentation timestamp of the frame.
     * @param duration Duration to show the frame.
     * @param flags    Flags for encoding (e.g., keyframe).
     * @return 0 on success, non-zero on failure.
     */
    XMF_EXPORT int XmfVpxEncoder_EncodeBgra(XmfVpxEncoder *encoder, const uint8_t *bgra, uint32_t stride, vpx_codec_pts_t pts, unsigned long duration, unsigned int flags);

    /**
     * Retrieves the compressed frame data.
     *
     * @param encoder      Pointer to the encoder instance.
     * @param output       Pointer to the output buffer, Must be freed by the caller.
     * @param output_size  Pointer to the output buffer size, in bytes.
     * @return 0 on success, non-zero on failure.
     */
    XMF_EXPORT int XmfVpxEncoder_GetEncodedFrame(XmfVpxEncoder *encoder, uint8_t **output, size_t *output_size);

    /**
     * Frees the encoded frame data.
     *
     * @param output Pointer to the output buffer.
     * @return 0 on success, non-zero on failure.
     */
    XMF_EXPORT void XmfVpxEncoder_FreeEncodedFrame(uint8_t *output);
    /**
     * Flushes the encoder, ensuring all frames are encoded.
     *
     * @param encoder Pointer to the encoder instance.
     * @return 0 on success, non-zero on failure.
     */
    XMF_EXPORT int XmfVpxEncoder_Flush(XmfVpxEncoder *encoder);

    /**
     * Releases resources associated with the encoder.
     *
     * @param encoder Pointer to the encoder instance.
     * @return 0 on success, non-zero on failure.
     */
    XMF_EXPORT int XmfVpxEncoder_Destroy(XmfVpxEncoder *encoder);

    /**
     * Retrieves the last error that occurred in the encoder.
     *
     * @param encoder Pointer to the encoder instance.
     * @return The last error code and details.
     */
    XMF_EXPORT XmfVpxEncoderError XmfVpxEncoder_GetLastError(const XmfVpxEncoder *encoder);

    /**
     * Retrieves the last error that occurred during encoder creation.
     *
     * @return The last create error code and details.
     */
    XMF_EXPORT XmfVpxEncoderError XmfVpxEncoder_GetLastCreateError(void);

    /**
     * Retrieves the next packet from the encoder.
     * @param encoder Pointer to the encoder instance.
     *
     * @return 0 on success, non-zero on failure.
     */
    XMF_EXPORT XmfVpxPacket *XmfVpxEncoder_GetPacket(XmfVpxEncoder *encoder, vpx_codec_iter_t *iter);

#ifdef __cplusplus
}
#endif

#endif /* XMF_VPXENCODER_H */
