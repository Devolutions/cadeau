#ifndef XMF_VPX_TYPES_H
#define XMF_VPX_TYPES_H

/**
 * Types and constants of the VP8 and VP9 functions.
 *
 * They have the names and the values of libvpx, which is not necessary to use this library.
 * A program that also uses the libvpx headers must include them before this one.
 */

#include <stdint.h>

#ifndef VPX_VPX_VPX_IMAGE_H_

#define VPX_IMG_FMT_PLANAR 0x100       /**< Image is a planar format. */
#define VPX_IMG_FMT_UV_FLIP 0x200      /**< V plane precedes U in memory. */
#define VPX_IMG_FMT_HAS_ALPHA 0x400    /**< Image has an alpha channel. */
#define VPX_IMG_FMT_HIGHBITDEPTH 0x800 /**< Samples have two bytes. */

/** Image formats. Decoded images are in I420, I422, I440 or I444, with 8 bits or more. */
typedef enum vpx_img_fmt
{
    VPX_IMG_FMT_NONE = 0,
    VPX_IMG_FMT_YV12 = 0x301,
    VPX_IMG_FMT_I420 = 0x102,
    VPX_IMG_FMT_I422 = 0x105,
    VPX_IMG_FMT_I444 = 0x106,
    VPX_IMG_FMT_I440 = 0x107,
    VPX_IMG_FMT_NV12 = 0x109,
    VPX_IMG_FMT_I42016 = 0x902,
    VPX_IMG_FMT_I42216 = 0x905,
    VPX_IMG_FMT_I44416 = 0x906,
    VPX_IMG_FMT_I44016 = 0x907,
} vpx_img_fmt_t;

typedef enum vpx_color_space
{
    VPX_CS_UNKNOWN = 0,
    VPX_CS_BT_601 = 1,
    VPX_CS_BT_709 = 2,
    VPX_CS_SMPTE_170 = 3,
    VPX_CS_SMPTE_240 = 4,
    VPX_CS_BT_2020 = 5,
    VPX_CS_RESERVED = 6,
    VPX_CS_SRGB = 7,
} vpx_color_space_t;

typedef enum vpx_color_range
{
    VPX_CR_STUDIO_RANGE = 0, /**< Y [16..235], UV [16..240] */
    VPX_CR_FULL_RANGE = 1,   /**< YUV/RGB [0..255] */
} vpx_color_range_t;

/* Plane indexes. */
#define VPX_PLANE_PACKED 0
#define VPX_PLANE_Y 0
#define VPX_PLANE_U 1
#define VPX_PLANE_V 2
#define VPX_PLANE_ALPHA 3

#endif /* VPX_VPX_VPX_IMAGE_H_ */

#ifndef VPX_VPX_VPX_CODEC_H_

/** Reason of an error of the codec. */
typedef enum
{
    VPX_CODEC_OK = 0,
    VPX_CODEC_ERROR = 1,           /**< Unspecified error */
    VPX_CODEC_MEM_ERROR = 2,       /**< Not enough memory */
    VPX_CODEC_ABI_MISMATCH = 3,
    VPX_CODEC_INCAPABLE = 4,
    VPX_CODEC_UNSUP_BITSTREAM = 5, /**< The stream is not supported */
    VPX_CODEC_UNSUP_FEATURE = 6,
    VPX_CODEC_CORRUPT_FRAME = 7,   /**< The stream is damaged */
    VPX_CODEC_INVALID_PARAM = 8,   /**< An argument is invalid */
    VPX_CODEC_LIST_END = 9,
} vpx_codec_err_t;

/** Position in the list of packets. NULL is the start. */
typedef const void *vpx_codec_iter_t;

#endif /* VPX_VPX_VPX_CODEC_H_ */

#ifndef VPX_VPX_VPX_ENCODER_H_

/** Timestamp, in units of the time base of the encoder. */
typedef int64_t vpx_codec_pts_t;

/** Combination of VPX_FRAME_IS_* flags. The upper 16 bits depend on the codec. */
typedef uint32_t vpx_codec_frame_flags_t;
#define VPX_FRAME_IS_KEY 0x1       /**< The frame does not need the previous ones. */
#define VPX_FRAME_IS_DROPPABLE 0x2 /**< No other frame needs this one. */
#define VPX_FRAME_IS_INVISIBLE 0x4 /**< The frame must be decoded, but not shown. */
#define VPX_FRAME_IS_FRAGMENT 0x8  /**< This is a part of the frame. */

enum vpx_codec_cx_pkt_kind
{
    VPX_CODEC_CX_FRAME_PKT = 0,
    VPX_CODEC_STATS_PKT = 1,
    VPX_CODEC_FPMB_STATS_PKT = 2,
    VPX_CODEC_PSNR_PKT = 3,
    VPX_CODEC_CUSTOM_PKT = 256,
};

/** Flag of XmfVpxEncoder_EncodeFrame that forces a key frame. */
#define VPX_EFLAG_FORCE_KF (1 << 0)

#endif /* VPX_VPX_VPX_ENCODER_H_ */

#endif /* XMF_VPX_TYPES_H */
