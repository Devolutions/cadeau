#ifndef XMF_RECORDER_H
#define XMF_RECORDER_H

#include <xmf/xmf.h>

#define XMF_RECORDER_QUALITY_MIN 1
#define XMF_RECORDER_QUALITY_MAX 10

#define XMF_RECORDER_FRAME_RATE_MIN 1
#define XMF_RECORDER_FRAME_RATE_MAX 30

typedef struct xmf_recorder XmfRecorder;

/** Codec of a recording. It also chooses the format of the file. */
typedef enum
{
	/** VP8 in WebM. This is the default. */
	XMF_RECORDER_CODEC_VP8 = 0,

	/**
	 * VP9 in WebM.
	 *
	 * For the same quality setting, the picture is better than with VP8, and text stays readable when the whole screen
	 * changes. For this, the recorder can exceed the bitrate for a while. The file is smaller or larger than with VP8,
	 * depending on what the screen shows. VP9 takes more processor time and memory.
	 */
	XMF_RECORDER_CODEC_VP9 = 1,

	/**
	 * AV1 in WebM.
	 *
	 * It is made for screens: text stays sharp at a low bitrate. It takes more processor time than VP8, mostly when the whole
	 * screen changes, and old devices cannot play it.
	 */
	XMF_RECORDER_CODEC_AV1 = 2,

	/**
	 * H.264 in MP4, which nearly all devices and programs can play. The file name should end with ".mp4".
	 *
	 * - The size is at least 16x16, and at most 36864 blocks of 16x16 pixels, for example 4096x2304. An odd width or height
	 *   is rounded up: the last column or row is there twice.
	 * - The sound is in Opus, as in WebM. Old Apple devices play the pictures without it.
	 * - In a live stream with sound or events, a picture is only there with the next one. A still one comes again after 200 ms,
	 *   and then every 200 ms with sound, when the application calls XmfRecorder_Timeout or gives sound.
	 * - XmfRecorder_Init returns false if XmfRecorder_SetEncryptionKey gave a key.
	 * - With XMF_RECORDER_RESIZE_FOLLOW, a file whose size changes may not play on Apple devices.
	 * - XmfRecorder_SetCuesFirst has no effect.
	 * - A file has at most 67 million pictures: 25 days at 30 per second, or 77 days at 10. The next ones are not recorded, and
	 *   XmfRecorder_GetError tells it. WebM has no such limit.
	 */
	XMF_RECORDER_CODEC_H264 = 3,
} XmfRecorderCodec;

/** How many samples the colors of a recording have. */
typedef enum
{
	/** 4:2:0, which has one color for 2x2 pixels. All players support it. This is the default. */
	XMF_RECORDER_CHROMA_420 = 0,

	/**
	 * 4:4:4, which has one color for each pixel: small colored text stays sharp and keeps its color. Only for VP9.
	 *
	 * Players decode it in software, since hardware decoders do not support it. Chromium and FFmpeg can play it, but Safari
	 * probably cannot. Recording takes about 35 to 70 % more processor time, and the file is often 15 to 25 % larger.
	 */
	XMF_RECORDER_CHROMA_444 = 1,
} XmfRecorderChroma;

/** What a recording does when the size of the frames changes. */
typedef enum
{
	/**
	 * The size of the recording stays the same. Larger frames are ignored, and smaller ones replace the top left corner of
	 * the picture. This is the default.
	 */
	XMF_RECORDER_RESIZE_KEEP = 0,

	/**
	 * The recording takes the size of the frames.
	 *
	 * Each change adds a key frame. Odd sizes are rounded up, and the last column or row is repeated, because some hardware
	 * decoders refuse them. The file has the size of its first frame in its header. Chromium and FFmpeg can play such files,
	 * but a conversion can scale the whole video to the size of the first frame.
	 */
	XMF_RECORDER_RESIZE_FOLLOW = 1,
} XmfRecorderResizeMode;

/** Why nothing more is recorded. More values can come later. */
typedef enum
{
	XMF_RECORDER_ERROR_NONE = 0,

	/** There is no space left on the disk, or for this user. */
	XMF_RECORDER_ERROR_DISK_FULL = 1,

	/** The file or the buffer cannot be written, for another reason. */
	XMF_RECORDER_ERROR_WRITE = 2,

	/** The file has the largest size of its disk, or the highest number of pictures of MP4. Another file can go on. */
	XMF_RECORDER_ERROR_FILE_LIMIT = 3,
} XmfRecorderError;

/** Format of the samples of sound. The channels are interleaved, and the samples have the byte order of the processor. */
typedef enum
{
	/** No sound. This is the default. */
	XMF_RECORDER_AUDIO_NONE = 0,

	/** Signed integers of 16 bits. */
	XMF_RECORDER_AUDIO_S16 = 1,

	/** Floating point numbers of 32 bits, from -1 to 1. */
	XMF_RECORDER_AUDIO_F32 = 2,
} XmfRecorderAudioFormat;

#include "XmfBipBuffer.h"

#ifdef __cplusplus
extern "C" {
#endif

XMF_EXPORT uint32_t XmfRecorder_CalculateBitRate(uint32_t frameWidth, uint32_t frameHeight, uint32_t frameRate, uint32_t quality);

XMF_EXPORT void XMF_API XmfRecorder_UpdateFrame(XmfRecorder* ctx, const uint8_t* buffer, uint32_t updateX, uint32_t updateY,
                                 uint32_t updateWidth, uint32_t updateHeight, uint32_t surfaceStep);
XMF_EXPORT uint32_t XmfRecorder_GetTimeout(XmfRecorder* ctx);
XMF_EXPORT void XmfRecorder_Timeout(XmfRecorder* ctx);

/**
 * Changes the codec of the next recording. A recording in progress keeps its own.
 *
 * With VP9, prefer an even width and height: some hardware decoders refuse odd sizes, and players then use more processor
 * time, or cannot play the file.
 *
 * With AV1, frames with many changes use up to 4 threads, but at most half of the processors. They only live while a
 * frame is encoded. The other codecs use the calling thread.
 *
 * @param codec  A value of XmfRecorderCodec.
 * @return false if this library cannot record with this codec. The current one then stays.
 */
XMF_EXPORT bool XmfRecorder_SetCodec(XmfRecorder* ctx, uint32_t codec);

/**
 * Changes how many samples the colors of the next recording have. A recording in progress keeps its own format.
 *
 * XmfRecorder_Init returns false if the codec does not support the format: only XMF_RECORDER_CODEC_VP9 supports
 * XMF_RECORDER_CHROMA_444. The codec and the format can be set in any order.
 *
 * @param format  A value of XmfRecorderChroma.
 * @return false if this format does not exist. The current one then stays.
 */
XMF_EXPORT bool XmfRecorder_SetChromaFormat(XmfRecorder* ctx, uint32_t format);

XMF_EXPORT void XmfRecorder_SetMinimumFrameRate(XmfRecorder* ctx, uint32_t frameRate);
XMF_EXPORT uint32_t XmfRecorder_GetFrameRate(XmfRecorder* ctx);
XMF_EXPORT void XmfRecorder_SetFrameRate(XmfRecorder* ctx, uint32_t frameRate);

/**
 * Changes the size of the frames that XmfRecorder_UpdateFrame receives.
 *
 * It can change during a recording. See XmfRecorder_SetResizeMode.
 */
XMF_EXPORT void XmfRecorder_SetFrameSize(XmfRecorder* ctx, uint32_t frameWidth, uint32_t frameHeight);

/**
 * Changes what the next recording does when the size of the frames changes. A recording in progress keeps its own mode.
 *
 * With XMF_RECORDER_RESIZE_FOLLOW, each new size costs a key frame, which takes more time and space than other frames.
 * While the user drags the border of a window, wait until its size is stable for a moment before you call
 * XmfRecorder_SetFrameSize and give frames of the new size.
 *
 * @param mode  A value of XmfRecorderResizeMode.
 * @return false if this mode does not exist. The current one then stays.
 */
XMF_EXPORT bool XmfRecorder_SetResizeMode(XmfRecorder* ctx, uint32_t mode);

XMF_EXPORT void XmfRecorder_SetVideoQuality(XmfRecorder* ctx, uint32_t videoQuality);

/**
 * Changes the longest time between key frames, for the next recording.
 *
 * Players can only seek to a key frame, and decode all the frames from there. A shorter time makes seeking faster, and the
 * file larger. See also XmfRecorder_SetCuesFirst.
 *
 * A frame that stays on the screen longer than this is a key frame itself, and so is the next one.
 *
 * @param interval  Time in milliseconds. 0 is the default: a number of frames, 15 times the frame rate or less. This can
 *                  be much longer than 15 seconds when the screen does not change often.
 */
XMF_EXPORT void XmfRecorder_SetKeyFrameInterval(XmfRecorder* ctx, uint32_t interval);

/**
 * Records the picture again when it stays longer than this, for the next recording. This is for live recordings.
 *
 * Without this, nothing is recorded while the screen does not change. A viewer then receives nothing, and a web page with Media
 * Source has a hole when a key frame comes after that: the page must seek over it. With this, there is no hole. 1000 is a good
 * value.
 *
 * The recorder has no thread, so it can only do this when the application calls it. While the screen does not change, call
 * XmfRecorder_Timeout as often as XmfRecorder_GetTimeout tells. If the calls stop, for example while the computer sleeps, viewers
 * receive nothing for this time.
 *
 * In WebM, there is then also a key frame every 30 seconds at least, and one more small frame before each key frame.
 *
 * A still screen is then not free anymore: at 1920x1200, about 0.05 to 1.2 MB each minute with an interval of one second, and 0.8 to
 * 4 MB with key frames every 5 seconds.
 *
 * With sound, the picture is already recorded again each second. A shorter time works, and a longer one changes nothing to that.
 *
 * @param interval  Time in milliseconds. 0 is the default: never. More than 10000 is the same as 10000.
 */
XMF_EXPORT void XmfRecorder_SetMaxFrameInterval(XmfRecorder* ctx, uint32_t interval);

/**
 * Chooses whether the next file has the index of its key frames at the start, instead of the end.
 *
 * Players can then seek as soon as they have the start of the file, for instance over HTTP. The file has 32 KB more. This is
 * enough for 3.5 hours with a key frame every 10 seconds, for example. After this, the index leaves out some key frames:
 * seeking still works, but starts to decode earlier. Use it with XmfRecorder_SetKeyFrameInterval, since a player can only
 * seek to key frames.
 *
 * XmfWebMMuxer_RemuxEx with XMF_WEBM_REMUX_CUES_FIRST does the same after the recording, with exactly the necessary room,
 * but it writes the whole file again.
 *
 * @param enabled  The default is false. This has no effect with a buffer.
 */
XMF_EXPORT void XmfRecorder_SetCuesFirst(XmfRecorder* ctx, bool enabled);

/**
 * Gives a track of sound to the next recording, which is encoded with Opus. A recording in progress keeps its own format.
 *
 * With sound, and always in MP4, each picture has the time when the recorder received it. In WebM without sound, pictures can be
 * recorded a little earlier, or much earlier after a still screen.
 *
 * @param format      A value of XmfRecorderAudioFormat. The other values are ignored with XMF_RECORDER_AUDIO_NONE.
 * @param sampleRate  From 8000 to 192000 Hz.
 * @param channels    1 or 2.
 * @return            False if this is not supported. The format then stays the same.
 */
XMF_EXPORT bool XmfRecorder_SetAudioFormat(XmfRecorder* ctx, uint32_t format, uint32_t sampleRate, uint32_t channels);

/**
 * Changes the bitrate of the sound for the next recording.
 *
 * @param bitRate  In bits per second. 0 is the default: 32000 for each channel.
 */
XMF_EXPORT void XmfRecorder_SetAudioBitRate(XmfRecorder* ctx, uint32_t bitRate);

/**
 * Records sound, in the format given to XmfRecorder_SetAudioFormat. Any number of samples is possible, for instance the
 * content of each buffer of the device.
 *
 * Call it within a second: pictures wait for the sound before them, but not longer. Without sound for one second, there is
 * silence instead, and sound that comes later for this time is lost. So nothing more is needed when the device stops or has
 * nothing to play, but call XmfRecorder_Timeout regularly, as XmfRecorder_GetTimeout tells.
 *
 * Small differences between the clock of the device and the time are corrected without cutting the sound.
 *
 * Like the other functions, this one must not run at the same time as another one for the same recorder. An application
 * that captures sound in its own thread needs a lock, and can wait there for as long as the encoding of a picture.
 *
 * @param samples     Can be unaligned.
 * @param frameCount  Number of samples of each channel.
 * @param time        Time of the first sample, in milliseconds, on the clock of XmfRecorder_GetCurrentTime.
 * @return            False if this sound is not recorded: there is no recording in progress, it failed, it has another format
 *                    than the last one given to XmfRecorder_SetAudioFormat, samples is null, or the sound ends more than one
 *                    second after the current time. Sound from before the first picture is ignored, and the result is true.
 */
XMF_EXPORT bool XmfRecorder_UpdateAudio(XmfRecorder* ctx, const void* samples, uint32_t frameCount, uint64_t time);

/**
 * Gives a track of events to the next recording, for XmfRecorder_AddEvent. The default is false. A recording in progress does
 * not change.
 *
 * With events, as with sound, each picture has the time when the recorder received it. Call XmfRecorder_Timeout regularly, as
 * XmfRecorder_GetTimeout tells, so that the events are soon in the file, even if the screen does not change.
 *
 * With XMF_RECORDER_CODEC_H264, the events are a track of 3GPP text. A recording that had no event has no such track.
 */
XMF_EXPORT void XmfRecorder_SetEventsEnabled(XmfRecorder* ctx, bool enabled);

/**
 * Records something that happens, such as a change of window, so that it can be found later with XmfWebMReader or
 * XmfMp4Reader. In WebM, the track is WebVTT metadata, with the name "Events". Browsers play the file, but ignore this track:
 * a page needs a reader of WebM, and can then give the events to a <track> element.
 *
 * Without XmfRecorder_SetEncryptionKey, the events are plain text in the file: anyone who has it can read them and search in
 * them. Never record passwords, and note that the text of a command can contain one.
 *
 * A finished WebM file has each event twice: also in a list at its end, so that a player finds them without reading the whole
 * file. A program that changes the text of an event without making another file must change both.
 *
 * The same rule about threads as for XmfRecorder_UpdateAudio applies.
 *
 * @param kind  One line of UTF-8, not empty. The list is free. Prefer "window", "login", "command" and "alert" for what they
 *              mean.
 * @param text  UTF-8. For several values, prefer JSON on one line. A text with blank lines or "-->" is stored exactly, but a
 *              program that exports the track to a .vtt file may split it, or make a false entry of it.
 * @param time  In milliseconds, on the clock of XmfRecorder_GetCurrentTime. An event from before the first frame is at the
 *              start. One that is older than what is already in the file is right after it. One from the next second has the
 *              current time.
 * @return      False if this event is not recorded: there is no recording in progress, it failed, it has no events, a text is
 *              NULL, is not UTF-8 or has more than 65536 bytes (65534 for both together in MP4), kind is empty or has several lines, or the time is more than one
 *              second after the current one. Also if more than 1 MB of events wait for a frame, such as the first one.
 */
XMF_EXPORT bool XmfRecorder_AddEvent(XmfRecorder* ctx, const char* kind, const char* text, uint64_t time);

/**
 * Changes a tag of the next recordings, which tells what they are. The tags stay for all the recordings that follow, until they
 * are changed. A recording in progress does not change.
 *
 * The tags are about the whole file. They are before the first frame, in a file or in a stream, so that a recording that is
 * cut short has them. XmfWebMReader_GetTag reads them, and other programs such as FFmpeg show them.
 *
 * The tags are plain text: anyone who has the file can read them, even when it is encrypted.
 *
 * MP4 files have them too. XmfMp4Reader_GetTag then gives "TITLE" and "COMMENT" last, because they have their own place.
 *
 * @param name   UTF-8, not empty. Prefer the names of the list of Matroska where there is one, such as "TITLE", "COMMENT" and
 *               "DATE_RECORDED". Otherwise, prefer simple names in capitals, such as "USER", "COMPUTER" and "SESSION_ID".
 *               See https://www.matroska.org/technical/tagging.html
 * @param value  UTF-8, not empty. It replaces the value of the tag with the same name. NULL removes the tag.
 * @return       False if nothing changes: name is NULL, a text is empty, is not UTF-8 or has more than 65536 bytes, or all the
 *               tags would have more than 1 MB.
 */
XMF_EXPORT bool XmfRecorder_SetTag(XmfRecorder* ctx, const char* name, const char* value);

/**
 * Encrypts the video, the sound and the events of the next recordings with AES-128, in files and in live streams. A recording
 * in progress does not change. See XmfWebMEncryption.h.
 *
 * - Prefer a new random key for each recording, and a random GUID as its ID. The ID is in the file, and tells the application
 *   which key it needs. Keep the keys: nothing can read a recording without its key.
 * - The tags, and the times and sizes of the frames, are not encrypted. Put what must stay secret in events, not in tags.
 * - The size of the frames of video tells how much the screen changes. The sound has a constant bitrate, so that it does not
 *   tell when somebody speaks. This takes more room in silence.
 *
 * After an error, no recording can start until this function succeeds: XmfRecorder_Init returns false, and frames are ignored.
 * So nothing is written in clear if the application does not look at the result.
 *
 * XmfRecorder_Init also returns false with a key and XMF_RECORDER_CODEC_H264, since MP4 files cannot be encrypted yet, and if
 * the system has no random number.
 *
 * @param key        16 bytes, which are copied. NULL stops the encryption, which is the default, and the result is true.
 * @param keyId      From 1 to 64 bytes.
 * @param keyIdSize  Size of keyId in bytes.
 * @return           False if keyId is NULL, empty or too long, or if this library was built without encryption.
 */
XMF_EXPORT bool XmfRecorder_SetEncryptionKey(XmfRecorder* ctx, const uint8_t* key, const uint8_t* keyId, uint32_t keyIdSize);

/**
 * Signs the next recordings with Ed25519, in files and in live streams, so that XmfWebM_CheckSignature can tell whether somebody
 * changed them. A recording in progress does not change. XmfWebMSignature.h tells what this proves, and what it does not.
 *
 * There is a signature every 10 seconds, and one at the end from XmfRecorder_Uninit. Each of them takes about 230 bytes. A recording
 * can be signed and encrypted: this is another key.
 *
 * After an error, no recording can start until this function succeeds: XmfRecorder_Init returns false, and frames are ignored.
 * So no recording is without its signatures if the application does not look at the result.
 *
 * XmfRecorder_Init also returns false with a key and XMF_RECORDER_CODEC_H264, since MP4 files cannot be signed.
 *
 * @param key  Private key of 32 random bytes, which are copied. NULL stops the signatures, which is the default, and the result is
 *             true. XmfWebM_GetPublicKey gives the public key.
 * @return     False if this library was built without signatures.
 */
XMF_EXPORT bool XmfRecorder_SetSigningKey(XmfRecorder* ctx, const uint8_t* key);

XMF_EXPORT void XmfRecorder_SetCurrentTime(XmfRecorder* ctx, uint64_t currentTime);
XMF_EXPORT uint64_t XmfRecorder_GetCurrentTime(XmfRecorder* ctx);

XMF_EXPORT void XmfRecorder_SetFileName(XmfRecorder* ctx, const char* filename);

XMF_EXPORT void XmfRecorder_SetBipBuffer(XmfRecorder* ctx, XmfBipBuffer* bb);

XMF_EXPORT bool XmfRecorder_Init(XmfRecorder* ctx);
XMF_EXPORT void XmfRecorder_Uninit(XmfRecorder* ctx);

/**
 * Tells whether the recording failed, for example because the disk is full. No other function tells it.
 *
 * Call this regularly while recording, such as after each frame, and not only at the end: once the recording failed, nothing more
 * is recorded, even if there is space again. An application that must keep a trace of everything has to know it at once. This
 * function only reads a value.
 *
 * Call it also after XmfRecorder_Uninit, which writes the end of the file, and before XmfRecorder_Free. The error stays until
 * another recording starts.
 *
 * What was recorded before the error can be read. If the file has no end, XmfWebM_RepairFile or XmfMp4_Remux makes a complete
 * copy.
 *
 * To go on, call XmfRecorder_Uninit, then XmfRecorder_SetFileName with another name, since the same one would replace the file,
 * and XmfRecorder_Init.
 *
 * An error can come up to a second after the picture that it concerns. Pictures that the codec cannot encode, for example
 * because of their size, are not errors here: the recording goes on after them.
 *
 * @return  A value of XmfRecorderError.
 */
XMF_EXPORT uint32_t XmfRecorder_GetError(XmfRecorder* ctx);

XMF_EXPORT XmfRecorder* XmfRecorder_New();
XMF_EXPORT void XmfRecorder_Free(XmfRecorder* ctx);

#ifdef __cplusplus
}
#endif

#endif /* XMF_RECORDER_H */
