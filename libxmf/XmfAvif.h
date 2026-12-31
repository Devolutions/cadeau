#ifndef XMF_AVIF_H
#define XMF_AVIF_H

#include <xmf/xmf.h>

/**
 * AVIF images, which are compressed with AV1, for photos and screens, with or without transparency. All current browsers show
 * them.
 *
 * Saving always loses something, even with the best quality: use PNG or WebP for exact images. Files of photos are smaller than
 * with WebP and JPEG. As in those of XmfWebP_SaveFile, small colored text is less sharp.
 *
 * The pixels are BGRA, with "step" bytes between the starts of two rows. The colors are not multiplied by the transparency. A
 * saved image has 16384 pixels at most in each direction.
 *
 * XmfImage_LoadFile also loads ".avif" files, and XmfImage_SaveFile saves them like XmfAvif_SaveFile with the quality 90.
 *
 * These functions fail in a library that was built without AV1.
 */

#ifdef __cplusplus
extern "C" {
#endif

/**
 * Loads a file with 8 or 10 bits, whatever its extension. Of an animation, only the main picture is loaded.
 *
 * The rotation, the mirror and the crop of the file are applied. Color profiles and HDR are ignored.
 *
 * Give the pixels to XmfImage_FreeData. "step" can be NULL, since it is width * 4.
 */
XMF_EXPORT bool XmfAvif_LoadFile(const char* filename, uint8_t** data, uint32_t* width, uint32_t* height, uint32_t* step);

/**
 * Saves a file.
 *
 * The colors of invisible pixels are lost, and the transparency can have small differences too.
 *
 * @param quality  From 0, the smallest file, to 100, the best image. 75 is usual, and gives about the same differences as in
 *                 XmfWebP_SaveFile.
 */
XMF_EXPORT bool XmfAvif_SaveFile(const char* filename, const uint8_t* data, uint32_t width, uint32_t height, uint32_t step,
	uint32_t quality);

/**
 * Same as XmfAvif_SaveFile, but keeps the file in memory, to send it for example.
 *
 * @param file      Receives the file. Give it to XmfImage_FreeData.
 * @param fileSize  Receives its size, in bytes.
 */
XMF_EXPORT bool XmfAvif_SaveMemory(const uint8_t* data, uint32_t width, uint32_t height, uint32_t step, uint32_t quality,
	uint8_t** file, size_t* fileSize);

#ifdef __cplusplus
}
#endif

#endif /* XMF_AVIF_H */
