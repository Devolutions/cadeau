#ifndef XMF_OPUS_DECODER_H
#define XMF_OPUS_DECODER_H

#include <xmf/xmf.h>
#include "XmfDecodeError.h"

/**
 * Decodes the frames of an Opus track, such as those of XmfWebMReader:
 *
 *     int16_t samples[5760 * 2];
 *     XmfOpusDecoder* decoder = XmfOpusDecoder_New(track.codec_private, track.codec_private_size, 48000, 2);
 *     while (XmfWebMReader_NextFrame(reader, &packet) > 0)
 *         count = XmfOpusDecoder_Decode(decoder, packet.data, packet.size, packet.time, packet.discard_padding, samples, 5760, &start);
 *
 * After an error, the decoder can still be used for the next packets.
 *
 * A decoder can be used from any thread, but only by one at a time.
 */
typedef struct xmf_opus_decoder XmfOpusDecoder;

#ifdef __cplusplus
extern "C"
{
#endif

	/**
	 * Creates a decoder. It converts the sound to any of these rates and channels.
	 *
	 * @param codecPrivate  Private data of the track, with its channels, its volume and the delay of its encoder. It can be NULL
	 *                      if the size is 0: the sound is then in stereo, without a delay.
	 * @param sampleRate    48000, 24000, 16000, 12000 or 8000. 0 is the same as 48000.
	 * @param channels      1 or 2, or 0 for those of the track.
	 * @return The decoder, to give to XmfOpusDecoder_Free. NULL if an argument is not valid, if the track has more than two
	 *         channels, or if this library was built without Opus.
	 */
	XMF_EXPORT XmfOpusDecoder* XmfOpusDecoder_New(const uint8_t* codecPrivate, size_t size, uint32_t sampleRate, uint32_t channels);

	/** Frees the decoder, which can be NULL. */
	XMF_EXPORT void XmfOpusDecoder_Free(XmfOpusDecoder* decoder);

	/**
	 * Decodes a packet. The packets must come in order.
	 *
	 * This removes the delay of the encoder, so that the sound has the right time: do not use XmfWebMTrackInfo::codec_delay.
	 *
	 * @param data            The packet, which is not needed after this call. It cannot be empty.
	 * @param time            XmfWebMFrame::time, in nanoseconds.
	 * @param discardPadding  XmfWebMFrame::discard_padding, in nanoseconds: what to remove from the end of the packet.
	 * @param samples         Receives the samples. With two channels, they alternate, and the left one is first.
	 * @param capacity        Room in samples, for each channel. It must be enough for the whole packet, even if some of it is
	 *                        removed. No packet has more than 5760 samples at 48000 Hz, which are 120 ms.
	 * @param start           Receives the time of the first sample, in nanoseconds. It can be NULL. It is exact when all packets
	 *                        since the time 0 were decoded, even if the file has rounded times.
	 * @return The number of samples of each channel, or an XmfDecodeError. This can be 0 at the start of a track.
	 */
	XMF_EXPORT int XmfOpusDecoder_Decode(XmfOpusDecoder* decoder, const uint8_t* data, size_t size, uint64_t time,
		int64_t discardPadding, int16_t* samples, uint32_t capacity, uint64_t* start);

	/**
	 * Forgets the previous packets. Call it after a seek.
	 *
	 * The first samples after this are not right, mostly too quiet or too loud, and each packet is nearer to the right sound. So
	 * seek to an earlier time, decode, and ignore the samples before the time that you want. The usual duration for this is
	 * 80 ms, see XmfWebMTrackInfo::seek_pre_roll. After 200 ms, the difference is usually less than 1 %.
	 *
	 * @return 0, or an XmfDecodeError.
	 */
	XMF_EXPORT int XmfOpusDecoder_Reset(XmfOpusDecoder* decoder);

#ifdef __cplusplus
}
#endif

#endif /* XMF_OPUS_DECODER_H */
