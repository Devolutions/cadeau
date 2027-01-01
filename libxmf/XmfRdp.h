#ifndef XMF_RDP_H
#define XMF_RDP_H

#include <xmf/xmf.h>
#include "XmfDecodeError.h"

/**
 * H.264 for the Remote Desktop Protocol: the bitmap data of the graphics channel (MS-RDPEGFX), and the videos of the channels for
 * videos and cameras. The network and the other parts of these protocols are up to the caller.
 */

/** Codecs of the graphics channel. The values are those of the field codecId of RDPGFX_WIRE_TO_SURFACE_PDU_1. */
typedef enum
{
	/** 4:2:0. The edges of colored text are blurred. */
	XMF_RDP_CODEC_AVC420 = 0x000B,
	/** 4:4:4. */
	XMF_RDP_CODEC_AVC444 = 0x000E,
	/** 4:4:4, with smaller messages than XMF_RDP_CODEC_AVC444. */
	XMF_RDP_CODEC_AVC444V2 = 0x000F,
} XmfRdpCodec;

/** Part of a surface, in pixels. */
typedef struct
{
	uint32_t x;
	uint32_t y;
	uint32_t width;
	uint32_t height;
} XmfRdpRect;

/**
 * Draws the messages of a server in a surface:
 *
 *     XmfRdpClient* client = XmfRdpClient_New(0);
 *     // For each RDPGFX_WIRE_TO_SURFACE_PDU_1 with one of these codecs:
 *     XmfRdpClient_Decode(client, codec_id, bitmap_data, bitmap_size, pixels, width, height, stride);
 *     count = XmfRdpClient_GetRects(client, &rects);
 *
 * Each surface needs its own client. It can be used from any thread, but only by one at a time.
 */
typedef struct xmf_rdp_client XmfRdpClient;

typedef struct
{
	/** sizeof(XmfRdpServerConfig), so that fields can be added later. */
	uint32_t struct_size;
	/** XmfRdpCodec, which the client must accept. */
	uint32_t codec;
	/** Size of the surface in pixels. */
	uint32_t width;
	uint32_t height;
	/** Quality of all the pictures, from 1 (best) to 51, or 0 for 24. It is ignored if there is a bitrate. */
	uint32_t quantizer;
	/** Bits per second, or 0 to use the quantizer. Pictures are left out when they need too many. */
	uint32_t bitrate;
	/** Expected number of pictures per second, for the bitrate. 0 is the same as 30. */
	uint32_t frame_rate;
	/** Largest number of threads that encode a picture, the one of the caller included. 0 is the same as 1. */
	uint32_t threads;
	/**
	 * With 4:4:4, a message can have a second view for the details of the colors. If this is not 0, large changes are sent without
	 * it, and XmfRdpServer_Refine sends it later. Colored text is blurred until then, but what moves needs less time and fewer bits.
	 */
	uint32_t late_auxiliary_view;
} XmfRdpServerConfig;

typedef struct
{
	/** sizeof(XmfRdpMessage), so that fields can be added later. */
	uint32_t struct_size;
	/** 1 if a client can decode it without the messages before. It then has the whole surface. */
	uint32_t is_key_frame;
	/** The field bitmapData. It is valid until the next call with the same server. */
	const uint8_t* data;
	size_t size;
	/** The part of the surface that has all the changes, for the field destRect. */
	XmfRdpRect bounds;
} XmfRdpMessage;

/**
 * Encodes the changes of a surface:
 *
 *     XmfRdpServerConfig config = { sizeof(config), XMF_RDP_CODEC_AVC444V2, width, height };
 *     XmfRdpServer* server = XmfRdpServer_New(&config);
 *     XmfRdpMessage message = { sizeof(message) };
 *     // When the surface changed:
 *     if (XmfRdpServer_Encode(server, pixels, stride, changed, changed_count, time, &message) > 0)
 *         send(message.data, message.size);
 *
 * Each surface needs its own server. The client must get all the messages, in their order. When it is too slow, call
 * XmfRdpServer_Encode less often: a message has all the changes since the one before.
 *
 * A server can be used from any thread, but only by one at a time.
 */
typedef struct xmf_rdp_server XmfRdpServer;

/**
 * Decodes the H.264 samples of MS-RDPEVOR (videos) and MS-RDPECAM (cameras). Each sample gives its picture at once.
 *
 * A decoder can be used from any thread, but only by one at a time.
 */
typedef struct xmf_rdp_video_decoder XmfRdpVideoDecoder;

#ifdef __cplusplus
extern "C"
{
#endif

	/**
	 * Creates a client.
	 *
	 * @param max_pixels  Largest number of pixels of a picture, rounded up to blocks of 16x16. Larger ones are refused, so that a
	 *                    server cannot take all the memory. 0 gives the limit of H.264, 8192x4352.
	 * @return The client, to give to XmfRdpClient_Free, or NULL without enough memory.
	 */
	XMF_EXPORT XmfRdpClient* XmfRdpClient_New(uint64_t max_pixels);

	/** Frees the client, which can be NULL. */
	XMF_EXPORT void XmfRdpClient_Free(XmfRdpClient* client);

	/**
	 * Decodes a message, and draws the parts that it changes. The other pixels stay as they are.
	 *
	 * @param codec   The field codecId of the message. It is an error if it is not in XmfRdpCodec.
	 * @param data    The field bitmapData.
	 * @param bgra    Pixels of the whole surface: blue, green, red, and alpha, which becomes 255.
	 * @param width   Width of the surface. What is outside is not drawn.
	 * @param height  Height of the surface.
	 * @param stride  Bytes between the starts of two rows, at least 4 times the width.
	 * @return 0, or an XmfDecodeError. After an error, nothing is drawn. After all of them except XMF_DECODE_ERROR_ARGUMENT, the next
	 *         messages fail too, until one with a key frame.
	 */
	XMF_EXPORT int XmfRdpClient_Decode(XmfRdpClient* client, uint32_t codec, const uint8_t* data, size_t size, uint8_t* bgra,
	                                   uint32_t width, uint32_t height, uint32_t stride);

	/**
	 * Gets the parts that the last message changed. They can overlap.
	 *
	 * @param rects  Receives a pointer that is valid until the next call with this client, or NULL if there are none. It can be NULL.
	 * @return The number of parts, which is 0 after an error.
	 */
	XMF_EXPORT size_t XmfRdpClient_GetRects(const XmfRdpClient* client, const XmfRdpRect** rects);

	/**
	 * Forgets all the pictures. The next message must have a key frame. This is for a new connection.
	 *
	 * @return 0, or an XmfDecodeError.
	 */
	XMF_EXPORT int XmfRdpClient_Reset(XmfRdpClient* client);

	/**
	 * Creates a server.
	 *
	 * @param config  Set all the fields to 0 first, then struct_size.
	 * @return The server, to give to XmfRdpServer_Free, or NULL if a setting is not valid or without enough memory.
	 */
	XMF_EXPORT XmfRdpServer* XmfRdpServer_New(const XmfRdpServerConfig* config);

	/** Frees the server, which can be NULL. */
	XMF_EXPORT void XmfRdpServer_Free(XmfRdpServer* server);

	/**
	 * Encodes the changes of the surface.
	 *
	 * @param bgra           Pixels of the whole surface: blue, green, red, and one that is ignored.
	 * @param stride         Bytes between the starts of two rows, at least 4 times the width.
	 * @param changed        Parts that can be different from the last call. They can overlap, or be larger than the changes, since they
	 *                       are compared with the last picture. The first call ignores them, and encodes the whole surface.
	 * @param changed_count  Number of parts. If it is 0, changed can be NULL.
	 * @param time           Time of the picture in nanoseconds. It must increase.
	 * @param message        Receives the message. Set its struct_size first.
	 * @return 1, or an XmfDecodeError. 0 if there is nothing to send: nothing changed, or the picture was left out for the bitrate.
	 *         Its changes are then in the next message.
	 */
	XMF_EXPORT int XmfRdpServer_Encode(XmfRdpServer* server, const uint8_t* bgra, uint32_t stride, const XmfRdpRect* changed,
	                                   size_t changed_count, uint64_t time, XmfRdpMessage* message);

	/**
	 * Encodes what the messages before left out. Call it when the surface did not change for a short time, and from time to time if it
	 * never stops.
	 *
	 * @param time     Same as for XmfRdpServer_Encode.
	 * @param message  Same as for XmfRdpServer_Encode.
	 * @return 1, 0 if there is nothing to send, or an XmfDecodeError.
	 */
	XMF_EXPORT int XmfRdpServer_Refine(XmfRdpServer* server, uint64_t time, XmfRdpMessage* message);

	/** Returns 1 if XmfRdpServer_Refine has something to send, or 0. */
	XMF_EXPORT int XmfRdpServer_CanRefine(const XmfRdpServer* server);

	/**
	 * Makes the next message a key frame with the whole surface, for a client that is new or that lost messages.
	 *
	 * @return 0, or an XmfDecodeError.
	 */
	XMF_EXPORT int XmfRdpServer_RequestKeyFrame(XmfRdpServer* server);

	/**
	 * Creates a decoder.
	 *
	 * @param max_pixels  Same as for XmfRdpClient_New. The videos of MS-RDPEVOR have at most 1920x1088.
	 * @return The decoder, to give to XmfRdpVideoDecoder_Free, or NULL without enough memory.
	 */
	XMF_EXPORT XmfRdpVideoDecoder* XmfRdpVideoDecoder_New(uint64_t max_pixels);

	/** Frees the decoder, which can be NULL. */
	XMF_EXPORT void XmfRdpVideoDecoder_Free(XmfRdpVideoDecoder* decoder);

	/**
	 * Decodes a sample. For MS-RDPEVOR, first give it the field pExtraData, which has no picture.
	 *
	 * @param data    The sample, with start codes. It cannot be empty.
	 * @param width   Receives the width of the picture, if there is one. It can be NULL.
	 * @param height  Receives the height of the picture, if there is one. It can be NULL.
	 * @return 1, 0 if the sample has no picture, or an XmfDecodeError. After XMF_DECODE_ERROR_KEY_FRAME_NEEDED and
	 *         XMF_DECODE_ERROR_DAMAGED, ask the server for a key frame.
	 */
	XMF_EXPORT int XmfRdpVideoDecoder_Decode(XmfRdpVideoDecoder* decoder, const uint8_t* data, size_t size, uint32_t* width,
	                                         uint32_t* height);

	/**
	 * Converts the last picture to 4 bytes per pixel: blue, green, red, and 255. If the stream does not tell its colors, they are those
	 * of BT.601, as MS-RDPEVOR requires.
	 *
	 * @param bgra    Receives the pixels.
	 * @param width   Width of the picture.
	 * @param height  Height of the picture.
	 * @param stride  Bytes between the starts of two rows, at least 4 times the width.
	 * @return 0, or XMF_DECODE_ERROR_ARGUMENT if there is no picture or if it has another size.
	 */
	XMF_EXPORT int XmfRdpVideoDecoder_ToBgra(XmfRdpVideoDecoder* decoder, uint8_t* bgra, uint32_t width, uint32_t height,
	                                         uint32_t stride);

	/**
	 * Copies the parameter sets of a key frame, which a server gives in the field pExtraData of MS-RDPEVOR.
	 *
	 * @param data      An H.264 key frame with start codes.
	 * @param sets      Receives them, with start codes. It can be NULL, to get the size.
	 * @param capacity  Size of sets. If it is too small, nothing is written.
	 * @return Their size, which is 0 if there are none.
	 */
	XMF_EXPORT size_t XmfRdp_GetParameterSets(const uint8_t* data, size_t size, uint8_t* sets, size_t capacity);

#ifdef __cplusplus
}
#endif

#endif /* XMF_RDP_H */
