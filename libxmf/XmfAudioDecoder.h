#ifndef XMF_AUDIO_DECODER_H
#define XMF_AUDIO_DECODER_H

#include <xmf/xmf.h>
#include "XmfDecodeError.h"

/** Codecs of XmfAudioDecoder. They have the same values in XmfWebMCodec. */
typedef enum
{
	/** With one or two channels. */
	XMF_AUDIO_CODEC_OPUS = 4,
	/** With up to 8 channels. */
	XMF_AUDIO_CODEC_VORBIS = 5,
} XmfAudioCodec;

/**
 * Decodes the frames of a sound track, such as those of XmfWebMReader:
 *
 *     XmfAudioDecoder* decoder = XmfAudioDecoder_New(track.codec, track.codec_private, track.codec_private_size, track.codec_delay, &error);
 *     XmfAudioDecoder_GetFormat(decoder, &sampleRate, &channels, &capacity);
 *     int16_t* samples = malloc(capacity * channels * sizeof(int16_t));
 *     while (XmfWebMReader_NextFrame(reader, &packet) > 0)
 *         count = XmfAudioDecoder_Decode(decoder, packet.data, packet.size, packet.time, packet.discard_padding, samples, capacity, &start);
 *
 * The sound keeps its rate and its channels. XmfOpusDecoder can convert Opus to other ones.
 *
 * The packets must not be encrypted. The decoder cannot recognize those that are: it returns an error, or gives noise.
 * XmfWebMReader never gives them: it returns XMF_WEBM_ERROR_ENCODED, or decrypts them after XmfWebMReader_AddKey.
 *
 * After an error, the decoder can still be used for the next packets.
 *
 * A decoder can be used from any thread, but only by one at a time.
 */
typedef struct xmf_audio_decoder XmfAudioDecoder;

#ifdef __cplusplus
extern "C"
{
#endif

	/**
	 * Creates a decoder.
	 *
	 * @param codec         XmfAudioCodec, or the codec of an XmfWebMTrackInfo.
	 * @param codecPrivate  Private data of the track. It is copied, and cannot be empty.
	 * @param codecDelay    XmfWebMTrackInfo::codec_delay, in nanoseconds. Opus uses the one of the private data instead.
	 * @param error         Receives 0 or an XmfDecodeError: XMF_DECODE_ERROR_UNSUPPORTED for another codec or too many channels,
	 *                      XMF_DECODE_ERROR_DAMAGED for damaged private data, or XMF_DECODE_ERROR_TOO_LARGE if it asks for too much
	 *                      memory, which no usual file does. It can be NULL.
	 * @return The decoder, to give to XmfAudioDecoder_Free, or NULL after an error.
	 */
	XMF_EXPORT XmfAudioDecoder* XmfAudioDecoder_New(uint32_t codec, const uint8_t* codecPrivate, size_t size, uint64_t codecDelay,
		int* error);

	/** Frees the decoder, which can be NULL. */
	XMF_EXPORT void XmfAudioDecoder_Free(XmfAudioDecoder* decoder);

	/**
	 * Gets the format of the sound, which never changes. Any of the pointers can be NULL.
	 *
	 * @param sampleRate       Receives the samples per second. This is always 48000 for Opus.
	 * @param channels         Receives the number of channels.
	 * @param maxPacketLength  Receives the most samples that a packet can have, for each channel. This is at most 5760.
	 * @return 0, or an XmfDecodeError.
	 */
	XMF_EXPORT int XmfAudioDecoder_GetFormat(XmfAudioDecoder* decoder, uint32_t* sampleRate, uint32_t* channels, uint32_t* maxPacketLength);

	/**
	 * Decodes a packet to 16-bit samples. The packets must come in order.
	 *
	 * This removes the delay of the encoder, so that the sound has the right time.
	 *
	 * With several channels, the samples alternate, in this order:
	 *
	 *     2  left, right
	 *     3  left, center, right
	 *     4  front left, front right, back left, back right
	 *     5  front left, center, front right, back left, back right
	 *     6  front left, center, front right, back left, back right, low frequencies
	 *     7  front left, center, front right, side left, side right, back center, low frequencies
	 *     8  front left, center, front right, side left, side right, back left, back right, low frequencies
	 *
	 * @param data            The packet, which is not needed after this call. It cannot be empty.
	 * @param time            XmfWebMFrame::time, in nanoseconds.
	 * @param discardPadding  XmfWebMFrame::discard_padding, in nanoseconds: what to remove from the end of the packet.
	 * @param samples         Receives the samples.
	 * @param capacity        Room in samples, for each channel. It must be enough for the whole packet, even if some of it is
	 *                        removed. See maxPacketLength of XmfAudioDecoder_GetFormat.
	 * @param start           Receives the time of the first sample, in nanoseconds. It can be NULL. It is exact when all packets
	 *                        since the time 0 were decoded, even if the file has rounded times.
	 * @return The number of samples of each channel, or an XmfDecodeError. This can be 0 at the start of a track. With Vorbis, it
	 *         is always 0 for the first packet, and for the first one after a seek or a damaged packet.
	 */
	XMF_EXPORT int XmfAudioDecoder_Decode(XmfAudioDecoder* decoder, const uint8_t* data, size_t size, uint64_t time,
		int64_t discardPadding, int16_t* samples, uint32_t capacity, uint64_t* start);

	/**
	 * Same as XmfAudioDecoder_Decode, with floating-point samples. Their range is from -1 to 1, but loud sounds can be a little
	 * over it.
	 */
	XMF_EXPORT int XmfAudioDecoder_DecodeFloat(XmfAudioDecoder* decoder, const uint8_t* data, size_t size, uint64_t time,
		int64_t discardPadding, float* samples, uint32_t capacity, uint64_t* start);

	/**
	 * Forgets the previous packets. Call it after a seek.
	 *
	 * Seek to an earlier time, decode, and ignore the samples before the time that you want. With Opus, this should be 80 ms
	 * earlier, see XmfOpusDecoder_Reset. With Vorbis, the sound is right from the second packet, so one packet earlier is enough.
	 *
	 * @return 0, or an XmfDecodeError.
	 */
	XMF_EXPORT int XmfAudioDecoder_Reset(XmfAudioDecoder* decoder);

#ifdef __cplusplus
}
#endif

#endif /* XMF_AUDIO_DECODER_H */
