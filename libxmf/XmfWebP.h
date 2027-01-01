#ifndef XMF_WEBP_H
#define XMF_WEBP_H

#include <xmf/xmf.h>

/**
 * WebP images, for photos and screens, with or without transparency. All current browsers show them.
 *
 * The pixels are BGRA, with "step" bytes between the starts of two rows. An image has 16383 pixels at most in each direction.
 *
 * XmfImage_LoadFile also loads ".webp" files, and XmfImage_SaveFile saves them like XmfWebP_SaveLosslessFile with level 6.
 *
 * The functions return false after an error, and when this library was built without WebP.
 */

#ifdef __cplusplus
extern "C" {
#endif

/**
 * Loads a file, lossy or not, whatever its extension. Of an animation, this is the first image.
 *
 * Give the pixels to XmfImage_FreeData. "step" can be NULL, since it is width * 4.
 */
XMF_EXPORT bool XmfWebP_LoadFile(const char* filename, uint8_t** data, uint32_t* width, uint32_t* height, uint32_t* step);

/**
 * Saves a file with small differences, but much smaller than without loss for photos. The transparency stays exact.
 *
 * @param quality  From 0, the smallest file, to 100, the best image. 75 is usual. This is the scale of "cwebp -q".
 */
XMF_EXPORT bool XmfWebP_SaveFile(const char* filename, const uint8_t* data, uint32_t width, uint32_t height, uint32_t step,
	uint32_t quality);

/**
 * Saves a file without any difference, even in transparent pixels.
 *
 * @param level  From 0, the fastest, to 9, the smallest file. This is the scale of "cwebp -z". For images of screens:
 *               - 0 is faster than XmfPng_SaveFile, but the file can be larger;
 *               - 6 is usual: the file is about a third smaller than PNG, and takes up to 5 times as long;
 *               - 9 can take more than 10 times as long as 6, for a file that is only a little smaller.
 */
XMF_EXPORT bool XmfWebP_SaveLosslessFile(const char* filename, const uint8_t* data, uint32_t width, uint32_t height,
	uint32_t step, uint32_t level);

/**
 * Same as XmfWebP_SaveFile, but keeps the file in memory, to send it for example.
 *
 * @param file      Receives the file. Give it to XmfImage_FreeData.
 * @param fileSize  Receives its size, in bytes.
 */
XMF_EXPORT bool XmfWebP_SaveMemory(const uint8_t* data, uint32_t width, uint32_t height, uint32_t step, uint32_t quality,
	uint8_t** file, size_t* fileSize);

#ifdef __cplusplus
}
#endif

#endif /* XMF_WEBP_H */
