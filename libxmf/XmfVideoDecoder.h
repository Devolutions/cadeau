#ifndef XMF_VIDEO_DECODER_H
#define XMF_VIDEO_DECODER_H

#include <xmf/xmf.h>
#include "XmfDecodeError.h"

/** Codecs of XmfVideoDecoder. They have the same values in XmfWebMCodec. */
typedef enum
{
	XMF_VIDEO_CODEC_VP8 = 1,
	/** 8, 10 or 12 bits, with any size of U and V. */
	XMF_VIDEO_CODEC_VP9 = 2,
	/** 8 or 10 bits, with 4:2:0, 4:4:4 or without colors. */
	XMF_VIDEO_CODEC_AV1 = 3,
	/** 8 bits and 4:2:0, without interlaced pictures. */
	XMF_VIDEO_CODEC_H264 = 10,
} XmfVideoCodec;

/** Size of the planes U and V, rounded up. */
typedef enum
{
	/** There is no U or V. */
	XMF_CHROMA_MONOCHROME = 0,
	/** Half the width and half the height. */
	XMF_CHROMA_420 = 1,
	/** Half the width. */
	XMF_CHROMA_422 = 2,
	/** Half the height. */
	XMF_CHROMA_440 = 3,
	/** The size of Y. */
	XMF_CHROMA_444 = 4,
} XmfChromaFormat;

typedef struct
{
	/** sizeof(XmfVideoFrame), so that fields can be added later. */
	uint32_t struct_size;
	/** Size in pixels. It can change from one picture to the next. */
	uint32_t width;
	uint32_t height;
	/** 8, 10 or 12. Above 8, each sample is a uint16_t. */
	uint32_t bit_depth;
	/** XmfChromaFormat */
	uint32_t chroma_format;
	/** Colors, from the stream or from XmfVideoDecoder_SetColors. This is a code of ITU-T H.273, where 2 means unknown. */
	uint32_t color_matrix;
	/** 1 for the studio range, 2 for the full range, 0 if unknown. */
	uint32_t color_range;
	/** Always 0. */
	uint32_t reserved;
	/** The one given to XmfVideoDecoder_Decode. */
	uint64_t time;
	/** Y, U and V. The last two are NULL without colors. */
	const uint8_t* planes[3];
	/** Bytes between the starts of two rows, for each plane. */
	size_t strides[3];
	/**
	 * Alpha of each pixel, with the size and the bits of Y, or NULL if the picture is opaque. 0 is transparent, and the largest
	 * value is opaque. The colors are not multiplied by it.
	 */
	const uint8_t* alpha;
	/** Bytes between the starts of two rows of alpha. */
	size_t alpha_stride;
} XmfVideoFrame;

/**
 * Decodes the frames of a video track, such as those of XmfWebMReader:
 *
 *     XmfVideoDecoder* decoder = XmfVideoDecoder_New(track.codec, 2);
 *     XmfVideoDecoder_SetCodecPrivate(decoder, track.codec_private, track.codec_private_size);
 *     XmfVideoDecoder_SetColors(decoder, track.color_matrix, track.color_range);
 *     while (XmfWebMReader_NextFrame(reader, &packet) > 0)
 *     {
 *         XmfVideoDecoder_Decode(decoder, packet.data, packet.size, packet.time);
 *         while (XmfVideoDecoder_NextFrame(decoder, &frame) > 0)
 *             XmfVideoDecoder_ToBgra(decoder, pixels, frame.width, frame.height, stride);
 *     }
 *
 * The packets must not be encrypted. The decoder cannot recognize those that are: it returns an error, or gives noise.
 * XmfWebMReader never gives them: it returns XMF_WEBM_ERROR_ENCODED, or decrypts them after XmfWebMReader_AddKey.
 *
 * After an error, the decoder can still be used. The next pictures are usually wrong or missing until a key frame.
 *
 * A decoder can be used from any thread, but only by one at a time.
 */
typedef struct xmf_video_decoder XmfVideoDecoder;

#ifdef __cplusplus
extern "C"
{
#endif

	/**
	 * Creates a decoder.
	 *
	 * @param codec    XmfVideoCodec, or the codec of an XmfWebMTrackInfo.
	 * @param threads  Largest number of threads, the one of the caller included. 0 is the same as 1. 2 is a good value for
	 *                 AV1. VP8 and VP9 only use more than one for large pictures, and H.264 never does.
	 * @return The decoder, to give to XmfVideoDecoder_Free, or NULL if it does not have this codec.
	 */
	XMF_EXPORT XmfVideoDecoder* XmfVideoDecoder_New(uint32_t codec, uint32_t threads);

	/** Frees the decoder, which can be NULL. */
	XMF_EXPORT void XmfVideoDecoder_Free(XmfVideoDecoder* decoder);

	/**
	 * Gives the private data of the track. It can always be called before the first packet, although only H.264 needs it: this
	 * is then the content of the "avcC" box, and the packets have sizes instead of start codes. Without it, they have start
	 * codes. For H.264, this also does the same as XmfVideoDecoder_Reset.
	 *
	 * @param data  The data is copied. It can be NULL if the size is 0.
	 * @return 0, or an XmfDecodeError. After an error, nothing changed.
	 */
	XMF_EXPORT int XmfVideoDecoder_SetCodecPrivate(XmfVideoDecoder* decoder, const uint8_t* data, size_t size);

	/**
	 * Gives the colors that the file tells. They are only used when the matrix is unknown in the stream, which is always so
	 * for VP8.
	 *
	 * When neither tells the matrix, XmfVideoDecoder_ToBgra uses BT.709. When neither tells the range, it uses the full one.
	 * This is right for the recordings of XmfRecorder. VP8 files of other programs often have the matrix of BT.601 and the
	 * studio range: call this function with 6 and 1 for them.
	 *
	 * @param matrix  Code of ITU-T H.273, as in XmfWebMTrackInfo. 2 means unknown, and so does 0 when the range is 0.
	 * @param range   1 for the studio range, 2 for the full range, 0 if unknown.
	 * @return 0, or an XmfDecodeError.
	 */
	XMF_EXPORT int XmfVideoDecoder_SetColors(XmfVideoDecoder* decoder, uint32_t matrix, uint32_t range);

	/**
	 * Decodes a packet, which has the data of one picture. Then call XmfVideoDecoder_NextFrame until it returns 0: pictures
	 * that were not taken are lost at the next packet.
	 *
	 * @param data  The packet, which is not needed after this call. It cannot be empty.
	 * @param time  Any number for the picture, usually its time in nanoseconds. With H.264, pictures can come in another
	 *              order than the packets, and then have their times in increasing order.
	 * @return 0, or an XmfDecodeError. With H.264, there can also be earlier pictures to take after an error.
	 */
	XMF_EXPORT int XmfVideoDecoder_Decode(XmfVideoDecoder* decoder, const uint8_t* data, size_t size, uint64_t time);

	/**
	 * Same as XmfVideoDecoder_Decode, with the transparency of the picture. Only VP8 and VP9 have it. To use it,
	 * give the alpha of XmfWebMFrame, for each frame.
	 *
	 * @param alpha       Another packet of the same codec, whose Y plane is the alpha. NULL gives an opaque picture.
	 * @param alpha_size  Size of alpha, or 0.
	 * @return 0, or an XmfDecodeError. There is no picture after an error, even if only the transparency is damaged. It is also an
	 *         error if the transparency has another size than the picture.
	 */
	XMF_EXPORT int XmfVideoDecoder_DecodeWithAlpha(XmfVideoDecoder* decoder, const uint8_t* data, size_t size,
	                                               const uint8_t* alpha, size_t alpha_size, uint64_t time);

	/**
	 * Gets the next picture. A packet usually gives one, but it can also give none, or several with H.264.
	 *
	 * @param frame  Receives the picture. Set its struct_size first. Its samples are valid until the next call with this
	 *               decoder, except XmfVideoDecoder_ToBgra.
	 * @return 1, 0 if there is no picture, or an XmfDecodeError.
	 */
	XMF_EXPORT int XmfVideoDecoder_NextFrame(XmfVideoDecoder* decoder, XmfVideoFrame* frame);

	/**
	 * Tells that there are no more packets. Then call XmfVideoDecoder_NextFrame until it returns 0. With H.264, the last
	 * pictures can wait for this. Call XmfVideoDecoder_Reset before decoding again.
	 *
	 * @return 0, or an XmfDecodeError.
	 */
	XMF_EXPORT int XmfVideoDecoder_Flush(XmfVideoDecoder* decoder);

	/**
	 * Forgets all the pictures. Call it after a seek. The next packet must be a key frame. The private data and the colors
	 * stay.
	 *
	 * @return 0, or an XmfDecodeError.
	 */
	XMF_EXPORT int XmfVideoDecoder_Reset(XmfVideoDecoder* decoder);

	/**
	 * Converts the picture that XmfVideoDecoder_NextFrame gave last to 4 bytes per pixel: blue, green, red, and alpha, which is
	 * 255 for an opaque picture. The colors are not multiplied by the alpha.
	 *
	 * For the recordings of XmfRecorder, the result is the same as with Xpp_YCbCr420ToRGB_8u_P3AC4R. Videos with a high
	 * dynamic range look pale, since nothing adapts them to a usual screen.
	 *
	 * @param bgra    Receives the pixels.
	 * @param width   Width of the picture.
	 * @param height  Height of the picture.
	 * @param stride  Bytes between the starts of two rows, at least 4 times the width.
	 * @return 0, or an XmfDecodeError: XMF_DECODE_ERROR_ARGUMENT if there is no picture or if it has another size, and
	 *         XMF_DECODE_ERROR_UNSUPPORTED if it has an uncommon matrix.
	 */
	XMF_EXPORT int XmfVideoDecoder_ToBgra(XmfVideoDecoder* decoder, uint8_t* bgra, uint32_t width, uint32_t height, uint32_t stride);

#ifdef __cplusplus
}
#endif

#endif /* XMF_VIDEO_DECODER_H */
