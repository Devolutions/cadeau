/**
 * The examples of docs/guide.md in C. The program makes a recording in the current folder, then uses it.
 */

#include "XmfBipBuffer.h"
#include "XmfConverter.h"
#include "XmfH264.h"
#include "XmfImage.h"
#include "XmfLiveStream.h"
#include "XmfMp4Edit.h"
#include "XmfMp4Metadata.h"
#include "XmfPreview.h"
#include "XmfRecorder.h"
#include "XmfRedactor.h"
#include "XmfVideoDecoder.h"
#include "XmfVpxEncoder.h"
#include "XmfWebMEdit.h"
#include "XmfWebMEncryption.h"
#include "XmfWebMReader.h"
#include "XmfWebMSignature.h"
#include "XmfWebMWriter.h"

#define WIDTH 640
#define HEIGHT 360
#define STEP (WIDTH * 4)

/** Draws a square that moves. A pixel is blue, green, red and one byte that is not used. */
static void draw(uint8_t* pixels, int index)
{
	memset(pixels, 40, STEP * HEIGHT);

	for (int y = 100; y < 200; y++)
		memset(&pixels[y * STEP + (index * 8 % (WIDTH - 100)) * 4], 200, 100 * 4);
}

static bool record(const char* path, uint8_t* pixels)
{
	XmfRecorder* recorder = XmfRecorder_New();
	XmfRecorder_SetFileName(recorder, path);
	XmfRecorder_SetFrameSize(recorder, WIDTH, HEIGHT);
	XmfRecorder_SetFrameRate(recorder, 10);
	XmfRecorder_SetCodec(recorder, XMF_RECORDER_CODEC_VP9);
	XmfRecorder_SetKeyFrameInterval(recorder, 2000);
	XmfRecorder_SetCurrentTime(recorder, 1);

	bool success = XmfRecorder_Init(recorder);

	for (int i = 0; success && i < 100; i++)
	{
		draw(pixels, i);
		XmfRecorder_SetCurrentTime(recorder, 1 + i * 100);
		XmfRecorder_UpdateFrame(recorder, pixels, 0, 0, WIDTH, HEIGHT, STEP);
		success = XmfRecorder_GetError(recorder) == XMF_RECORDER_ERROR_NONE; // The disk can be full.
	}

	XmfRecorder_Uninit(recorder); // Completes the file.
	success = success && XmfRecorder_GetError(recorder) == XMF_RECORDER_ERROR_NONE;
	XmfRecorder_Free(recorder);
	return success;
}

static void send_to_viewers(const uint8_t* data, size_t size)
{
	(void) data;
	printf("live: %zu bytes\n", size);
}

static bool forward(XmfBipBuffer* buffer, XmfLiveStream* stream)
{
	uint8_t piece[16384];
	int size;

	while ((size = XmfBipBuffer_Read(buffer, piece, sizeof(piece))) > 0)
	{
		if (XmfLiveStream_Write(stream, piece, size) != 0)
			return false;
		send_to_viewers(piece, size);
	}

	return true;
}

static bool record_live(uint8_t* pixels)
{
	XmfBipBuffer* buffer = XmfBipBuffer_New(1024 * 1024);
	XmfLiveStream* stream = XmfLiveStream_New(0);

	XmfRecorder* recorder = XmfRecorder_New();
	XmfRecorder_SetBipBuffer(recorder, buffer); // Instead of XmfRecorder_SetFileName.
	XmfRecorder_SetFrameSize(recorder, WIDTH, HEIGHT);
	XmfRecorder_SetFrameRate(recorder, 10);
	XmfRecorder_SetKeyFrameInterval(recorder, 2000);
	XmfRecorder_SetCurrentTime(recorder, 1);

	bool success = XmfRecorder_Init(recorder);

	for (int i = 0; success && i < 100; i++)
	{
		draw(pixels, i);
		XmfRecorder_SetCurrentTime(recorder, 1 + i * 100);
		XmfRecorder_UpdateFrame(recorder, pixels, 0, 0, WIDTH, HEIGHT, STEP);
		success = forward(buffer, stream);
	}

	// What a viewer who comes now must receive first.
	const uint8_t* start;
	size_t start_size;
	uint64_t time;
	if (XmfLiveStream_GetStart(stream, &start, &start_size, &time) > 0)
		send_to_viewers(start, start_size);

	XmfRecorder_Uninit(recorder);
	success = success && forward(buffer, stream); // The end of the stream.

	XmfRecorder_Free(recorder);
	XmfLiveStream_Free(stream);
	XmfBipBuffer_Free(buffer);
	return success;
}

static int decode(const char* path)
{
	const uint32_t video = 1; // Recordings have the video in their first track.
	int error;
	int count = 0;
	XmfWebMTrackInfo track = { sizeof(track) };
	XmfWebMFrame packet = { sizeof(packet) };
	XmfVideoFrame frame = { sizeof(frame) };

	XmfWebMReader* reader = XmfWebMReader_Open(path, &error);
	if (!reader)
		return error;
	XmfWebMReader_GetTrack(reader, video, &track);

	XmfVideoDecoder* decoder = XmfVideoDecoder_New(track.codec, 2);
	XmfVideoDecoder_SetCodecPrivate(decoder, track.codec_private, track.codec_private_size);
	XmfVideoDecoder_SetColors(decoder, track.color_matrix, track.color_range);

	while (XmfWebMReader_NextFrame(reader, &packet) > 0)
	{
		if (packet.track != video)
			continue;

		XmfVideoDecoder_Decode(decoder, packet.data, packet.size, packet.time);

		while (XmfVideoDecoder_NextFrame(decoder, &frame) > 0)
		{
			uint8_t* pixels = malloc((size_t) frame.width * frame.height * 4);
			XmfVideoDecoder_ToBgra(decoder, pixels, frame.width, frame.height, frame.width * 4);
			free(pixels); // Use them here.
			count++;
		}
	}

	XmfVideoDecoder_Free(decoder);
	XmfWebMReader_Close(reader);
	return count;
}

static bool save_thumbnail(const char* path, const char* image_path)
{
	int error;
	bool success = false;
	XmfPreviewPicture picture = { sizeof(picture) };

	XmfPreview* preview = XmfPreview_Open(path, &error);
	if (!preview)
		return false;

	if (XmfPreview_GetFirstPicture(preview, 320, 180, &picture) == 0)
		success = XmfImage_SaveFile(image_path, picture.data, picture.width, picture.height, picture.step);

	XmfPreview_Close(preview);
	return success;
}

static bool cut(const char* path, const char* output_path)
{
	const uint64_t second = 1000000000;
	uint64_t real_start;

	// From 5 to 8 seconds.
	return XmfWebM_CutFile(path, output_path, 5 * second, 8 * second, &real_start) == 0;
}

/** Same as draw, but the background is transparent. The last byte of a pixel is the alpha. */
static void draw_transparent(uint8_t* pixels, int index)
{
	draw(pixels, index);

	for (int i = 0; i < STEP * HEIGHT; i += 4)
		pixels[i + 3] = pixels[i] == 40 ? 0 : 255;
}

static bool save_transparent(const char* path, uint8_t* pixels)
{
	XmfVpxEncoderConfig config = {
		.codec = VP9, .width = WIDTH, .height = HEIGHT, .bitrate = 2000, // In kbit/s.
		.timebase_num = 1, .timebase_den = 1000, .threads = 1, .preset = XMF_VPX_PRESET_SANE
	};
	XmfVpxEncoderQuantizerRange options = {
		.struct_size = sizeof(options), .min_quantizer = XMF_VPX_UNSET, .max_quantizer = XMF_VPX_UNSET,
		.image_format = XMF_VPX_UNSET, .transparency = XMF_VPX_TRANSPARENT, .alpha_quantizer = XMF_VPX_UNSET
	};
	XmfVpxEncoder* encoder = XmfVpxEncoder_CreateEx(config, &options);
	if (!encoder)
		return false;

	XmfWebMTrackInfo track = {
		.struct_size = sizeof(track), .type = XMF_WEBM_VIDEO, .codec = XMF_WEBM_CODEC_VP9, .width = WIDTH, .height = HEIGHT,
		.color_primaries = 1, .color_transfer = 13, .color_matrix = 1, .color_range = 2, // Those of XmfVpxEncoder_EncodeBgra.
		.flags = XMF_WEBM_TRACK_TRANSPARENT
	};
	XmfWebMWriter* writer = XmfWebMWriter_New();
	XmfWebMWriter_SetFileName(writer, path);
	bool success = XmfWebMWriter_AddTrack(writer, &track) == 1;

	for (int i = 0; success && i < 50; i++)
	{
		draw_transparent(pixels, i);
		success = XmfVpxEncoder_EncodeBgra(encoder, pixels, STEP, i * 40, 40, 0) == 0;

		vpx_codec_iter_t position = NULL;
		XmfVpxPacket* packet = XmfVpxEncoder_GetPacket(encoder, &position);
		if (!packet)
			continue; // The encoder dropped the picture, to stay under the bitrate.

		XmfVpxFrame* encoded = XmfVpxPacket_GetFrame(packet);
		XmfWebMFrame frame = { .struct_size = sizeof(frame), .track = 1, .time = i * 40000000ull };
		frame.flags = XmfVpxFrame_GetFlags(encoded) & VPX_FRAME_IS_KEY ? XMF_WEBM_KEY_FRAME : 0;
		XmfVpxFrame_GetBuffer(encoded, &frame.data, &frame.size);
		XmfVpxFrame_GetAlpha(encoded, &frame.alpha, &frame.alpha_size);
		success = success && XmfWebMWriter_WriteFrame(writer, &frame) == 0;

		XmfVpxEncoder_FreeEncodedFrame((uint8_t*) frame.data);
		XmfVpxEncoder_FreeEncodedFrame((uint8_t*) frame.alpha);
		XmfVpxFrame_Destroy(encoded);
		XmfVpxPacket_Destroy(packet);
	}

	success = XmfWebMWriter_Finish(writer) == 0 && success;
	XmfWebMWriter_Free(writer);
	XmfVpxEncoder_Destroy(encoder);
	return success;
}

static bool convert_matroska(const char* path, const char* output_path)
{
	uint32_t left_out;
	return XmfWebM_ConvertContainer(path, output_path, XMF_WEBM_CONTAINER_WEBM, 0, &left_out) == 0;
}

static bool convert_container(const char* path, const char* output_path)
{
	uint32_t left_out;
	return XmfMp4_ConvertContainer(path, output_path, XMF_MP4_CONTAINER_MATROSKA, 0, &left_out) == 0;
}

static bool change_tags(const char* path, const char* tagged_path)
{
	int error = 0;
	XmfMp4Metadata* metadata = XmfMp4Metadata_Read(path, &error);
	if (!metadata)
		return false;

	bool success = XmfMp4Metadata_SetTag(metadata, "TITLE", "Demo") == 0
		&& XmfMp4Metadata_AddChapter(metadata, 0, "Start") == 0
		&& XmfMp4Metadata_Write(metadata, path, tagged_path) == 0;
	XmfMp4Metadata_Free(metadata);
	return success;
}

static bool write_segments(const char* path, const char* folder_path)
{
	uint32_t left_out;
	return XmfMp4_WriteSegments(path, folder_path, 0, 0, &left_out) == 0;
}

static bool convert(const char* path, const char* output_path)
{
	int error;
	bool success;

	XmfConverter* converter = XmfConverter_Open(path, &error);
	if (!converter)
		return false;

	XmfConverter_SetCodec(converter, XMF_RECORDER_CODEC_H264);
	if (XmfConverter_GetLosses(converter, output_path) & XMF_CONVERTER_LOSS_SOUND)
		puts("The new file will have no sound.");

	// The third argument is a function that gets the progress, and can cancel.
	success = XmfConverter_Run(converter, output_path, NULL, NULL) == 0;
	XmfConverter_Close(converter);
	return success;
}

static bool hide(const char* path, const char* output_path)
{
	const uint64_t second = 1000000000;
	int error;
	bool success;

	XmfRedactor* redactor = XmfRedactor_Open(path, &error);
	if (!redactor)
		return false;

	XmfRedactArea area = { sizeof(area) };
	area.x = 100;
	area.y = 200;
	area.width = 300;
	area.height = 40;
	area.start = 5 * second;
	area.end = 9 * second;
	success = XmfRedactor_AddArea(redactor, &area) == 0 && XmfRedactor_Run(redactor, output_path, NULL, NULL) == 0;
	if (success && XmfRedactor_GetRemainingTexts(redactor) > 0)
		puts("Some texts of this time are still there.");
	XmfRedactor_Close(redactor);
	return success;
}

static bool encrypt(const char* path, const char* output_path, const uint8_t* key)
{
	const char* key_id = "recording 1"; // Anyone can read it in the file.
	return XmfWebM_ChangeKey(path, output_path, NULL, key, (const uint8_t*) key_id, (uint32_t) strlen(key_id)) == 0;
}

static bool encrypt_mp4(const char* path, const char* output_path, const XmfMp4Key* key)
{
	// XmfMp4Key has the 16 bytes of the ID, then the 16 bytes of the key.
	return XmfMp4_ChangeKey(path, output_path, NULL, 0, key, XMF_MP4_SCHEME_CENC) == 0;
}

/** Records one second with a signature. */
static bool record_signed(const char* path, uint8_t* pixels, const uint8_t* key)
{
	XmfRecorder* recorder = XmfRecorder_New();
	XmfRecorder_SetFileName(recorder, path);
	XmfRecorder_SetFrameSize(recorder, WIDTH, HEIGHT);
	XmfRecorder_SetFrameRate(recorder, 10);
	XmfRecorder_SetCurrentTime(recorder, 1);
	bool success = XmfRecorder_SetSigningKey(recorder, key) && XmfRecorder_Init(recorder);

	for (int i = 0; success && i < 10; i++)
	{
		draw(pixels, i);
		XmfRecorder_SetCurrentTime(recorder, 1 + i * 100);
		XmfRecorder_UpdateFrame(recorder, pixels, 0, 0, WIDTH, HEIGHT, STEP);
	}

	XmfRecorder_Uninit(recorder);
	success = success && XmfRecorder_GetError(recorder) == XMF_RECORDER_ERROR_NONE;
	XmfRecorder_Free(recorder);
	return success;
}

static bool is_unchanged(const char* path, const uint8_t* public_key)
{
	XmfWebMSignatureInfo info = { .struct_size = sizeof(info) };
	int result = XmfWebM_CheckSignature(path, public_key, &info);
	return result == 0 && info.has_end;
}

static XmfVideoDecoder* decoder;
static XmfH264Joiner* joiner;
static uint8_t screen[STEP * HEIGHT];

/** Draws a packet in the image of the client. */
static bool receive(uint32_t picture, const uint8_t* data, size_t size, const XmfArea* areas, size_t area_count)
{
	XmfVideoFrame frame = { sizeof(frame) };
	if (XmfVideoDecoder_Decode(decoder, data, size, 0) < 0 || XmfVideoDecoder_NextFrame(decoder, &frame) <= 0)
		return false; // Ask for a key frame.

	XmfH264Joiner_TakePicture(joiner, picture, decoder);
	return XmfH264Joiner_ToBgra(joiner, picture, screen, WIDTH, HEIGHT, STEP, areas, area_count) == 0;
}

/** A real program sends the packet and its areas to the client through the network. */
static void send_packet(uint32_t picture, const uint8_t* data, size_t size, const XmfArea* areas, size_t area_count)
{
	if (!receive(picture, data, size, areas, area_count))
		puts("The client cannot draw the packet.");
}

/** Shows the pixels in another place, and compares what the client has in the end. */
static bool share_screen(uint8_t* pixels)
{
	const uint64_t millisecond = 1000000;
	decoder = XmfVideoDecoder_New(XMF_WEBM_CODEC_H264, 1);
	XmfVideoDecoder_SetLowDelay(decoder, 1); // Each packet gives its picture at once.
	joiner = XmfH264Joiner_New(XMF_H264_444_V2, XMF_H264_MAIN_CHROMA_DETECT);

	XmfH264EncoderConfig config = { sizeof(config), WIDTH, HEIGHT, XMF_H264_444_V2 };
	config.bitrate = 10000000; // What the connection can carry, in bits per second. 0 if there is no limit.
	XmfH264Encoder* encoder = XmfH264Encoder_New(&config);

	for (int i = 0; encoder && i < 130; i++)
	{
		XmfArea changed = { 0, 100, WIDTH, 100 }; // It can be larger than what really changed.
		XmfH264FrameOptions options = { sizeof(options), 0, &changed, 1 };
		if (i < 100)
			draw(pixels, i);
		else if (XmfH264Encoder_IsComplete(encoder))
			break;
		else
			options.changed_count = 0; // Nothing changes now, but what did not fit in the bitrate is still missing.

		XmfH264Encoder_EncodeBgra(encoder, pixels, STEP, i * 33 * millisecond, &options);
		XmfH264Packet packet = { sizeof(packet) };
		while (XmfH264Encoder_NextPacket(encoder, &packet) > 0)
			send_packet(packet.picture, packet.data, packet.size, packet.areas, packet.area_count);
	}

	XmfH264Encoder_Free(encoder);
	XmfH264Joiner_Free(joiner);
	XmfVideoDecoder_Free(decoder);

	for (int i = 0; i < STEP * HEIGHT; i++)
	{
		if (i % 4 != 3 && abs(screen[i] - pixels[i]) > 24)
			return false;
	}
	return true;
}

int main(void)
{
	const uint8_t signing_key[XMF_WEBM_SIGNING_KEY_SIZE] = { 1, 2, 3 }; // A real key is random too.
	uint8_t public_key[XMF_WEBM_SIGNING_KEY_SIZE];
	const uint8_t key[XMF_WEBM_KEY_SIZE] = { 1, 2, 3 }; // A real key is random.
	const XmfMp4Key mp4_key = { { 4, 5, 6 }, { 1, 2, 3 } }; // So is its ID.
	static uint8_t pixels[STEP * HEIGHT];

	bool success = record("guide.webm", pixels) && record_live(pixels) && decode("guide.webm") == 100 &&
	               save_thumbnail("guide.webm", "guide.png") && cut("guide.webm", "guide-cut.webm") &&
	               convert("guide.webm", "guide.mp4") && convert_container("guide.mp4", "guide.mkv") &&
	               write_segments("guide.mp4", "guide-segments") && change_tags("guide.mp4", "guide-tagged.mp4") &&
	               hide("guide.webm", "guide-hidden.webm") &&
	               save_transparent("guide-transparent.webm", pixels) && decode("guide-transparent.webm") > 0 &&
	               encrypt("guide.webm", "guide-encrypted.webm", key) &&
	               encrypt_mp4("guide.mp4", "guide-encrypted.mp4", &mp4_key) &&
	               record_signed("guide-signed.webm", pixels, signing_key) &&
	               XmfWebM_GetPublicKey(signing_key, public_key) == 0 && is_unchanged("guide-signed.webm", public_key) &&
	               !is_unchanged("guide.webm", public_key) && // It is not signed.
	               share_screen(pixels) &&
	               convert_matroska("guide.webm", "guide-converted.webm"); // A WebM file is also a Matroska file.

	puts(success ? "success" : "failure");
	return success ? 0 : 1;
}
