#ifndef XPP_THREADS_H
#define XPP_THREADS_H

#include <xpp/xpp.h>

#ifdef __cplusplus
extern "C" {
#endif

/* The library chooses the number of threads. */
#define XPP_THREADS_AUTO    0

/*
 * How many threads a call can use for a large image, with the one of the caller. 1 means no other thread.
 * The variable XPP_THREADS of the environment gives the initial value. Set returns the same as Get.
 */
XPP_EXPORT uint32_t Xpp_ThreadsGet(void);
XPP_EXPORT uint32_t Xpp_ThreadsSet(uint32_t count);

/*
 * Whether the threads stay alive after a call, for the next ones. Otherwise, each call for a very large image starts
 * and ends its own. Setting it to false also ends the threads that are alive, and waits for them.
 * With the variable XPP_THREAD_POOL=0 in the environment, it is false from the beginning.
 */
XPP_EXPORT bool Xpp_ThreadPoolGet(void);
XPP_EXPORT void Xpp_ThreadPoolSet(bool enabled);

#ifdef __cplusplus
}
#endif

#endif /* XPP_THREADS_H */
