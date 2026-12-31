#ifndef XMF_AVIF_H
#define XMF_AVIF_H

#include <xmf/xmf.h>

/**
 * AVIF images, which are compressed with AV1. They can only be loaded.
 *
 * XmfImage_LoadFile also loads ".avif" files.
 */

#ifdef __cplusplus
extern "C" {
#endif

/**
 * Loads a file with 8 or 10 bits, whatever its extension. Of an animation, only the main picture is loaded.
 *
 * The rotation, the mirror and the crop of the file are applied. Color profiles and HDR are ignored.
 *
 * It fails in a library that was built without AV1.
 *
 * The pixels are BGRA, and the colors are not multiplied by the transparency. Give them to XmfImage_FreeData. "step" can be
 * NULL, since it is width * 4.
 */
XMF_EXPORT bool XmfAvif_LoadFile(const char* filename, uint8_t** data, uint32_t* width, uint32_t* height, uint32_t* step);

#ifdef __cplusplus
}
#endif

#endif /* XMF_AVIF_H */
