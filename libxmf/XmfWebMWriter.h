#ifndef XMF_WEBM_WRITER_H
#define XMF_WEBM_WRITER_H

#include <xmf/xmf.h>

#include "XmfBipBuffer.h"

/**
 * Internal functions implemented in Rust, see rust/xmf-ffi/src/webm.rs
 */

typedef struct xmf_webm_writer XmfWebMWriter;

#ifdef __cplusplus
extern "C" {
#endif

/* Writes VP8 frames to bb if it is not NULL, and otherwise to a file. bb can be freed before the writer. */
XmfWebMWriter* XmfWebMWriter_New(uint32_t width, uint32_t height, const char* filename, const XmfBipBuffer* bb);

bool XmfWebMWriter_WriteFrame(XmfWebMWriter* writer, const uint8_t* data, size_t size, uint64_t timestampNs, bool isKeyFrame);

/* Finishes the recording and frees the writer, or deletes the file if discard is true. */
bool XmfWebMWriter_Close(XmfWebMWriter* writer, bool discard);

#ifdef __cplusplus
}
#endif

#endif /* XMF_WEBM_WRITER_H */
