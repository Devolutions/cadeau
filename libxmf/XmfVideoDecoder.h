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

/** Part of an image, in pixels. */
typedef struct
{
	uint32_t x;
	uint32_t y;
	uint32_t width;
	uint32_t height;
} XmfArea;

/** Formats of XmfYuvPlanes. Both have 8 bits for each sample, and a sample of U and V for 2x2 pixels. */
typedef enum
{
	/** Y, U and V. */
	XMF_YUV_I420 = 1,
	/** Y, then a plane with U and V that alternate. Decoders of graphics cards usually give this. */
	XMF_YUV_NV12 = 2,
} XmfYuvFormat;

/**
 * Samples of a picture. Where a function gets one, a size of 0, more than 2^28 pixels, a plane that is NULL, a stride that is smaller than a
 * row or an unknown format is XMF_DECODE_ERROR_ARGUMENT.
 */
typedef struct
{
	/** sizeof(XmfYuvPlanes), so that fields can be added later. */
	uint32_t struct_size;
	/** XmfYuvFormat */
	uint32_t format;
	/** Size in pixels. That of U and V is half of it, rounded up. */
	uint32_t width;
	uint32_t height;
	/** The third one is not used with XMF_YUV_NV12. */
	const uint8_t* planes[3];
	/** Bytes between the starts of two rows, for each plane. The last row can end before the stride does. */
	size_t strides[3];
} XmfYuvPlanes;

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
	 *               decoder, except XmfVideoDecoder_ToBgra, XmfVideoDecoder_ToBgraAreas and XmfVideoDecoder_GetCodedPlanes.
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

	/**
	 * Same as XmfVideoDecoder_ToBgra, only for some areas. The other pixels stay as they are.
	 *
	 * @param bgra        Pixels of the whole image.
	 * @param width       Width of the image. Unlike for XmfVideoDecoder_ToBgra, it can be smaller or larger than the picture.
	 * @param height      Height of the image.
	 * @param stride      Bytes between the starts of two rows, at least 4 times the width.
	 * @param areas       Parts that are outside of the image or of the picture are ignored. It can be NULL if the count is 0.
	 * @return 0, or an XmfDecodeError. After an error, nothing was drawn. XMF_DECODE_ERROR_ARGUMENT also means a size of 0, or areas that
	 *         cover the blocks of 16x16 pixels of the image more than 4 times.
	 */
	XMF_EXPORT int XmfVideoDecoder_ToBgraAreas(XmfVideoDecoder* decoder, uint8_t* bgra, uint32_t width, uint32_t height, uint32_t stride,
	                                           const XmfArea* areas, size_t area_count);

	/**
	 * Makes H.264 give each picture right after its packet, as remote desktops and calls need. Without this, a stream that does not say that
	 * its pictures are in order makes the decoder wait for up to 16 others. If they are not in order, they now come in the order of the
	 * packets.
	 *
	 * For H.264, this also does the same as XmfVideoDecoder_Reset, so call it before the first packet. The other codecs never wait, and
	 * nothing changes for them.
	 *
	 * @param enabled  0 for the usual order, which is the default.
	 * @return 0, or an XmfDecodeError.
	 */
	XMF_EXPORT int XmfVideoDecoder_SetLowDelay(XmfVideoDecoder* decoder, uint32_t enabled);

	/**
	 * Gets the samples of the picture that XmfVideoDecoder_NextFrame gave last, with the columns and the rows at the edges that the stream
	 * hides. Two pictures that have the colors of 4:4:4 together can have samples there: see XmfH264.h. Only for H.264.
	 *
	 * @param planes  Receives them as XMF_YUV_I420. Set its struct_size first. They are valid as long as those of XmfVideoFrame: until the next
	 *                call with this decoder, except XmfVideoDecoder_ToBgra, XmfVideoDecoder_ToBgraAreas, this function and
	 *                XmfH264Joiner_TakePicture.
	 * @return 0, or an XmfDecodeError: XMF_DECODE_ERROR_ARGUMENT if there is no picture, and XMF_DECODE_ERROR_UNSUPPORTED for the other
	 *         codecs. After an error, planes does not change.
	 */
	XMF_EXPORT int XmfVideoDecoder_GetCodedPlanes(XmfVideoDecoder* decoder, XmfYuvPlanes* planes);

#ifdef __cplusplus
}
#endif

#endif /* XMF_VIDEO_DECODER_H */
