#ifndef XMF_H264_H
#define XMF_H264_H

#include <xmf/xmf.h>
#include "XmfDecodeError.h"
#include "XmfVideoDecoder.h"

/**
 * H.264 pictures of remote desktops. XmfH264Encoder gets images of a screen, and gives packets with the areas that they change.
 * XmfVideoDecoder decodes the packets, and XmfH264Joiner draws the areas.
 *
 * How the packets travel is up to the application: nothing here reads or writes messages.
 *
 * All the functions return an XmfDecodeError when they fail, also those of the encoder.
 */

/** Colors of the pictures. The encoder and the joiner must have the same. */
typedef enum
{
	/** One picture, in which 2x2 pixels share a color. This blurs colored text. */
	XMF_H264_420 = 0,
	/**
	 * All the colors, for decoders that only support 4:2:0: a main picture as with XMF_H264_420, and a second one with the colors
	 * that it leaves out. Both use the same encoder and the same decoder. The second one has the colors of the odd rows in blocks of 8
	 * rows.
	 */
	XMF_H264_444 = 1,
	/** Same as XMF_H264_444, but the second picture has the colors of the odd columns side by side. It needs fewer bits. */
	XMF_H264_444_V2 = 2,
} XmfH264Colors;

/** Kinds of pictures. */
typedef enum
{
	XMF_H264_MAIN_PICTURE = 0,
	/** Only with 4:4:4. */
	XMF_H264_SECOND_PICTURE = 1,
} XmfH264Picture;

/** When the encoder makes the second picture of 4:4:4. */
typedef enum
{
	/** With each main picture that needs it. With a bitrate, the main picture comes first. */
	XMF_H264_SECOND_AT_ONCE = 0,
	/** After large changes, only for what stays the same for a tenth of a second: see late_colors of XmfH264EncoderConfig. */
	XMF_H264_SECOND_LATE = 1,
	/**
	 * Not at all: new parts of the image are as with XMF_H264_420, and need as few bits. What does not change keeps its colors, except next
	 * to a change.
	 */
	XMF_H264_SECOND_NEVER = 2,
} XmfH264SecondPictureTime;

/** What the main picture of 4:4:4 has as U and V of 2x2 pixels. */
typedef enum
{
	/** The joiner finds it from the pictures. */
	XMF_H264_MAIN_CHROMA_DETECT = 0,
	/** Their average. XmfH264Encoder does this. */
	XMF_H264_MAIN_CHROMA_AVERAGE = 1,
	/** The color of the first pixel. Some other encoders do this. */
	XMF_H264_MAIN_CHROMA_FIRST = 2,
} XmfH264MainChroma;

/** Flags of XmfH264FrameOptions. */
typedef enum
{
	/** Makes a key frame, for a decoder that is new or that lost a packet. */
	XMF_H264_KEY_FRAME = 1,
	/**
	 * Replaces the whole picture in parts, one in each of the next packets, so that none of them is large. A decoder can start there,
	 * and has the right picture after them. Many decoders give no picture before that: the client must then draw the whole image. With
	 * 4:4:4, this is the same as XMF_H264_KEY_FRAME.
	 */
	XMF_H264_REFRESH = 2,
} XmfH264FrameFlags;

/** Settings of an encoder. Set all the fields to 0 first, then struct_size, width and height. */
typedef struct
{
	/** sizeof(XmfH264EncoderConfig), so that fields can be added later. */
	uint32_t struct_size;
	/** Size of the images in pixels. Any size that H.264 supports is possible, also an odd one. */
	uint32_t width;
	uint32_t height;
	/** XmfH264Colors */
	uint32_t colors;
	/**
	 * If this is not 0, the stream says which columns and rows at the edges to hide. Otherwise the pictures have whole blocks of 16
	 * pixels, and repeat the last column and row. Only for XMF_H264_420, and images of at least 16x16 pixels.
	 */
	uint32_t cropping;
	/** Bits per second that the connection can carry, from 10000. 0: no limit. Everything then has the quality of min_quantizer. */
	uint32_t bitrate;
	/** Largest number of images per second, up to 60. It matters for the bitrate. 0 is the same as 30. */
	uint32_t frame_rate;
	/** Quantizer of the best quality, from 12 (best) to 51. 0 is the same as 22. */
	uint32_t min_quantizer;
	/** Quantizer of the lowest quality, from min_quantizer to 51. 0 is the same as 44, or min_quantizer if it is larger. */
	uint32_t max_quantizer;
	/** Largest size of a packet in bytes, from 1000. What does not fit is in the next ones. 0: it depends on the bitrate. */
	uint32_t max_frame_size;
	/** Largest size of a slice in bytes, from 1000. 0: no limit. */
	uint32_t max_slice_size;
	/** If this is not 0, the packets use CABAC. They are smaller, but not every decoder supports it. */
	uint32_t cabac;
	/** Largest number of threads that work on an image, the one of the caller included, up to 64. 0 is the same as 1. */
	uint32_t threads;
	/**
	 * For 4:4:4. If this is not 0, large changes have their colors only when they stay the same for a tenth of a second. Colored text
	 * that moves is blurred until then, as with 4:2:0, but it needs fewer bits and less time.
	 */
	uint32_t late_colors;
	/** Largest number of areas of a packet. They are then larger, or wait for the next packet. 0: no limit. */
	uint32_t max_areas;
} XmfH264EncoderConfig;

/** A part of the image that was at another place in the previous one. */
typedef struct
{
	/** The column and the row where it was. */
	uint32_t from_x;
	uint32_t from_y;
	/** Where it is now. */
	XmfArea to;
} XmfMovedArea;

/** What the application knows about an image. Set all the fields to 0 first, then struct_size. */
typedef struct
{
	/** sizeof(XmfH264FrameOptions), so that fields can be added later. */
	uint32_t struct_size;
	/** XmfH264FrameFlags. Unknown ones are an error. */
	uint32_t flags;
	/**
	 * The areas that can be different from the previous image, or NULL if this is not known. The encoder compares them, so they can be
	 * too large. It does not look at the others. They can overlap, and what is outside of the image is ignored.
	 */
	const XmfArea* changed;
	/** If it is 0 and changed is not NULL, nothing changed. */
	size_t changed_count;
	/** Areas that moved since the previous image, or NULL. The encoder checks them, so they can be wrong. They also count as changed. */
	const XmfMovedArea* moved;
	size_t moved_count;
} XmfH264FrameOptions;

/** A packet for the decoder, and what it changes. */
typedef struct
{
	/** sizeof(XmfH264Packet), so that fields can be added later. */
	uint32_t struct_size;
	/** XmfH264Picture */
	uint32_t picture;
	/** 1 if a new decoder can start with it, otherwise 0. */
	uint32_t is_key_frame;
	/** Average quantizer of what changed. */
	uint32_t quantizer;
	/** The H.264 data, with start codes. It always has one picture. */
	const uint8_t* data;
	size_t size;
	/** The areas to draw, in pixels of the image, for both kinds of pictures. They do not overlap. NULL if there are none. */
	const XmfArea* areas;
	size_t area_count;
} XmfH264Packet;

/**
 * Encodes the images of a screen:
 *
 *     XmfH264EncoderConfig config = { sizeof(config), width, height, XMF_H264_444_V2 };
 *     XmfH264Encoder* encoder = XmfH264Encoder_New(&config);
 *     // For each image:
 *     XmfH264FrameOptions options = { sizeof(options), 0, changed, changed_count };
 *     XmfH264Encoder_EncodeBgra(encoder, pixels, stride, time, &options);
 *     XmfH264Packet packet = { sizeof(packet) };
 *     while (XmfH264Encoder_NextPacket(encoder, &packet) > 0)
 *         send(packet.picture, packet.data, packet.size, packet.areas, packet.area_count);
 *
 * Only what changed is encoded. The decoder must get all the packets, in their order. When the connection is too slow, encode fewer images:
 * a packet has all the changes since the one before.
 *
 * What does not fit in the bitrate comes later. While XmfH264Encoder_IsComplete returns 0, encode the same image again from time to time,
 * with no changed area. An image of another size needs a new encoder.
 *
 * An encoder can be used from any thread, but only by one at a time.
 */
typedef struct xmf_h264_encoder XmfH264Encoder;

/**
 * Draws the areas of packets, from the pictures of any decoder. For each packet, in their order:
 *
 *     XmfVideoDecoder_Decode(decoder, data, size, time);
 *     if (XmfVideoDecoder_NextFrame(decoder, &frame) > 0)
 *     {
 *         XmfH264Joiner_TakePicture(joiner, picture, decoder);
 *         XmfH264Joiner_ToBgra(joiner, picture, pixels, width, height, stride, areas, area_count);
 *     }
 *
 * One decoder gets the packets of both kinds. Call XmfVideoDecoder_SetLowDelay first, so that each packet gives its picture at once.
 *
 * The joiner keeps the last picture of each kind, since a packet has only one of them. A new stream needs a new joiner.
 *
 * A joiner can be used from any thread, but only by one at a time.
 */
typedef struct xmf_h264_joiner XmfH264Joiner;

#ifdef __cplusplus
extern "C"
{
#endif

	/**
	 * Creates an encoder.
	 *
	 * @return The encoder, to give to XmfH264Encoder_Free. NULL if the config is NULL, if its struct_size is too small, if a setting is not
	 *         valid, such as a size of 0, or if this library has no H.264.
	 */
	XMF_EXPORT XmfH264Encoder* XmfH264Encoder_New(const XmfH264EncoderConfig* config);

	/** Frees the encoder, which can be NULL. */
	XMF_EXPORT void XmfH264Encoder_Free(XmfH264Encoder* encoder);

	/**
	 * Changes the fields of XmfH264EncoderConfig with these names, for the next images. This makes no key frame.
	 *
	 * @return 0, or an XmfDecodeError. After an error, nothing changed.
	 */
	XMF_EXPORT int XmfH264Encoder_SetRate(XmfH264Encoder* encoder, uint32_t bitrate, uint32_t frame_rate, uint32_t max_frame_size);

	/** Same as XmfH264Encoder_SetRate, for the quality. */
	XMF_EXPORT int XmfH264Encoder_SetQuality(XmfH264Encoder* encoder, uint32_t min_quantizer, uint32_t max_quantizer);

	/**
	 * Changes when the second picture of 4:4:4 is made, for the next images of XmfH264Encoder_EncodeBgra. This makes no key frame, and the
	 * client does not need to know it. late_colors of XmfH264EncoderConfig chooses the first value.
	 *
	 * With XMF_H264_SECOND_NEVER, a stream goes on without the second picture while the connection is slow. XmfH264Encoder_IsComplete is
	 * then only about the main picture. After another value, what changed in the meantime gets its colors. Encode the last image again for
	 * that, as for what did not fit in the bitrate.
	 *
	 * @param time  XmfH264SecondPictureTime. With XMF_H264_420, it has no effect.
	 * @return 0, or XMF_DECODE_ERROR_ARGUMENT if the encoder is NULL or the value is unknown. Nothing changed then.
	 */
	XMF_EXPORT int XmfH264Encoder_SetSecondPicture(XmfH264Encoder* encoder, uint32_t time);

	/**
	 * Encodes the changes of an image. Then call XmfH264Encoder_NextPacket until it returns 0: there can be no packet, or up to two with
	 * 4:4:4. If one was not taken before the next image, it is lost, and a key frame follows.
	 *
	 * @param bgra     Pixels of the whole image: blue, green, red, and one that is ignored.
	 * @param stride   Bytes between the starts of two rows, at least 4 times the width. The last row can end before the stride does.
	 * @param time     Time of the image in nanoseconds. It must not decrease.
	 * @param options  NULL if nothing is known about the image.
	 * @return 0, or an XmfDecodeError. After XMF_DECODE_ERROR_ARGUMENT, nothing changed: an argument is NULL, the stride is too small, or the
	 *         options are not valid. After another error, the next packet is a key frame.
	 */
	XMF_EXPORT int XmfH264Encoder_EncodeBgra(XmfH264Encoder* encoder, const uint8_t* bgra, size_t stride, uint64_t time,
	                                         const XmfH264FrameOptions* options);

	/**
	 * Encodes a picture that the application made, in the same way. Its colors must be BT.709 with the full range.
	 *
	 * With 4:4:4, the application makes both pictures. Each main picture must be followed by the second one, unless it shows the right
	 * colors alone. The packet of the main picture can be taken before or after the second call.
	 *
	 * @param picture  XmfH264Picture
	 * @param planes   Its size must be the one of XmfH264Encoder_GetPictureSize. With XMF_H264_420, it can also be the one of the images.
	 * @param options  Same as for XmfH264Encoder_EncodeBgra, but the areas are in pixels of this picture. Those of the packets are in pixels
	 *                 of the image, as always.
	 * @return Same as XmfH264Encoder_EncodeBgra. XMF_DECODE_ERROR_ARGUMENT also means that picture is not valid, that this is a second
	 *         picture with XMF_H264_420 or before a main one, or that the planes are not valid: see XmfYuvPlanes.
	 */
	XMF_EXPORT int XmfH264Encoder_EncodeYuv(XmfH264Encoder* encoder, uint32_t picture, const XmfYuvPlanes* planes, uint64_t time,
	                                        const XmfH264FrameOptions* options);

	/**
	 * Gets the size of the pictures for XmfH264Encoder_EncodeYuv: the one of the images in whole blocks.
	 *
	 * @param width   Receives the width. It can be NULL.
	 * @param height  Receives the height. It can be NULL.
	 * @return 0, or XMF_DECODE_ERROR_ARGUMENT if the encoder is NULL.
	 */
	XMF_EXPORT int XmfH264Encoder_GetPictureSize(const XmfH264Encoder* encoder, uint32_t* width, uint32_t* height);

	/**
	 * Gets the next packet of the last image.
	 *
	 * @param packet  Receives the packet. Set its struct_size first. Its data and its areas are valid until the next call with this encoder,
	 *                except XmfH264Encoder_IsComplete and XmfH264Encoder_GetPictureSize.
	 * @return 1, 0 if there is no other packet, or an XmfDecodeError.
	 */
	XMF_EXPORT int XmfH264Encoder_NextPacket(XmfH264Encoder* encoder, XmfH264Packet* packet);

	/**
	 * Tells whether the decoder has the last image with all its colors and the best quality.
	 *
	 * @return 1, or 0 if encoding the same image again makes it better. XMF_DECODE_ERROR_ARGUMENT if the encoder is NULL.
	 */
	XMF_EXPORT int XmfH264Encoder_IsComplete(const XmfH264Encoder* encoder);

	/**
	 * Creates a joiner.
	 *
	 * @param colors       XmfH264Colors
	 * @param main_chroma  XmfH264MainChroma. It is not used with XMF_H264_420.
	 * @return The joiner, to give to XmfH264Joiner_Free. NULL if an argument is not valid, or if this library has no H.264.
	 */
	XMF_EXPORT XmfH264Joiner* XmfH264Joiner_New(uint32_t colors, uint32_t main_chroma);

	/** Frees the joiner, which can be NULL. */
	XMF_EXPORT void XmfH264Joiner_Free(XmfH264Joiner* joiner);

	/**
	 * Sets the largest number of threads that draw an image, the one of the caller included. The pixels are the same. The other threads start
	 * with the first large area, and end with XmfH264Joiner_Free or the next call of this function.
	 *
	 * @param threads  1, which is the value of a new joiner, or 0: no other threads. More than 64 is the same as 64.
	 * @return 0, or XMF_DECODE_ERROR_ARGUMENT if the joiner is NULL.
	 */
	XMF_EXPORT int XmfH264Joiner_SetThreads(XmfH264Joiner* joiner, uint32_t threads);

	/**
	 * Keeps the picture that XmfVideoDecoder_NextFrame gave last, without copying it. It stays valid in the joiner whatever happens to the
	 * decoder.
	 *
	 * @param picture  XmfH264Picture of the packet.
	 * @return 0, or XMF_DECODE_ERROR_ARGUMENT: an argument is NULL or not valid, or the decoder has no picture or another codec. The joiner
	 *         then keeps the picture that it had.
	 */
	XMF_EXPORT int XmfH264Joiner_TakePicture(XmfH264Joiner* joiner, uint32_t picture, const XmfVideoDecoder* decoder);

	/**
	 * Copies a picture of another decoder, such as one of a graphics card.
	 *
	 * @param picture  XmfH264Picture of the packet.
	 * @param planes   With 4:4:4, the picture must have all its blocks, without the cropping that the stream can ask for, and both kinds must
	 *                 have the same format.
	 * @return 0, or an XmfDecodeError: XMF_DECODE_ERROR_ARGUMENT if an argument is NULL or not valid. After an error, the joiner keeps the
	 *         picture that it had.
	 */
	XMF_EXPORT int XmfH264Joiner_SetPicture(XmfH264Joiner* joiner, uint32_t picture, const XmfYuvPlanes* planes);

	/**
	 * Draws the areas of a packet, after XmfH264Joiner_TakePicture or XmfH264Joiner_SetPicture. The other pixels stay as they are.
	 *
	 * @param picture  XmfH264Picture of the packet. XMF_H264_MAIN_PICTURE draws the last main picture alone, and XMF_H264_SECOND_PICTURE the
	 *                 last ones of both kinds, with all the colors.
	 * @param bgra     Pixels of the whole image: blue, green, red, and alpha, which becomes 255.
	 * @param width    Width of the image. It can be smaller or larger than the picture.
	 * @param height   Height of the image.
	 * @param stride   Bytes between the starts of two rows, at least 4 times the width. The last row can end before the stride does.
	 * @param areas    In pixels of the image. Parts that are outside of it or of the picture are ignored. It can be NULL if the count is 0.
	 * @return 0, or an XmfDecodeError. After an error, nothing was drawn:
	 *         - XMF_DECODE_ERROR_ARGUMENT: an argument is NULL or not valid, such as a size of 0 or a stride that is too small.
	 *         - XMF_DECODE_ERROR_KEY_FRAME_NEEDED: there is no such picture yet.
	 *         - XMF_DECODE_ERROR_DAMAGED: the two pictures do not fit together, or the areas cover its blocks of 16x16 pixels more than 4 times.
	 */
	XMF_EXPORT int XmfH264Joiner_ToBgra(XmfH264Joiner* joiner, uint32_t picture, uint8_t* bgra, uint32_t width, uint32_t height,
	                                    size_t stride, const XmfArea* areas, size_t area_count);

#ifdef __cplusplus
}
#endif

#endif /* XMF_H264_H */
