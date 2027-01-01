#ifndef XMF_JPEG_H
#define XMF_JPEG_H

#include <xmf/xmf.h>

/**
 * JPEG images, for photos. All programs read them.
 *
 * Saving always loses something, even with the best quality, and the transparency is lost: use PNG or WebP for exact images.
 *
 * The pixels are BGRA, with "step" bytes between the starts of two rows. An image has 65500 pixels at most in each direction.
 *
 * XmfImage_LoadFile also loads ".jpg" and ".jpeg" files, and XmfImage_SaveFile saves them like XmfJpeg_SaveFile with the
 * quality 90.
 *
 * The functions return false after an error, and when this library was built without JPEG.
 */

#ifdef __cplusplus
extern "C" {
#endif

/**
 * Loads a file, progressive or not, whatever its extension. All the pixels are opaque.
 *
 * The colors of CMYK images are approximate. Color profiles and the orientation of the camera are ignored.
 *
 * Give the pixels to XmfImage_FreeData. "step" can be NULL, since it is width * 4.
 */
XMF_EXPORT bool XmfJpeg_LoadFile(const char* filename, uint8_t** data, uint32_t* width, uint32_t* height, uint32_t* step);

/**
 * Saves a file.
 *
 * @param quality  From 0, the smallest file, to 100, the best image. This is the scale of "cjpeg -quality".
 *                 - 75 is usual for photos;
 *                 - from 90, each pixel keeps its own color, so that small colored text stays sharp.
 */
XMF_EXPORT bool XmfJpeg_SaveFile(const char* filename, const uint8_t* data, uint32_t width, uint32_t height, uint32_t step,
	uint32_t quality);

/**
 * Same as XmfJpeg_SaveFile, but keeps the file in memory, to send it for example.
 *
 * @param file      Receives the file. Give it to XmfImage_FreeData.
 * @param fileSize  Receives its size, in bytes.
 */
XMF_EXPORT bool XmfJpeg_SaveMemory(const uint8_t* data, uint32_t width, uint32_t height, uint32_t step, uint32_t quality,
	uint8_t** file, size_t* fileSize);

#ifdef __cplusplus
}
#endif

#endif /* XMF_JPEG_H */
