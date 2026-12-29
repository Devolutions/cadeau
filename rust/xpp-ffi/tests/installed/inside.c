/* A library that contains xpp and uses its threads. */

#include <xpp/copy.h>
#include <xpp/threads.h>

#ifdef _WIN32
#include <windows.h>
#define EXPORT __declspec(dllexport)
#else
#define EXPORT __attribute__((visibility("default")))
#endif

EXPORT int copy_large_image(void);
EXPORT void end_threads(void);

int copy_large_image(void)
{
	enum { WIDTH = 1920, HEIGHT = 1080, STEP = WIDTH * 4 };
	uint8_t* from = malloc(STEP * HEIGHT);
	uint8_t* to = calloc(STEP, HEIGHT);
	int is_copied = 0;

	if (from && to)
	{
		memset(from, 7, STEP * HEIGHT);
		is_copied = Xpp_ThreadPoolGet() && Xpp_Copy(to, STEP, 0, 0, WIDTH, HEIGHT, from, STEP, 0, 0) == XppSuccess &&
			memcmp(from, to, STEP * HEIGHT) == 0;
	}
	free(from);
	free(to);
	return is_copied;
}

void end_threads(void)
{
	Xpp_ThreadPoolSet(false);
	Xpp_ThreadPoolSet(true);
}

#ifdef _WIN32
/* No thread can start before this returns, so the copy must work without the others. */
BOOL WINAPI DllMain(HINSTANCE instance, DWORD reason, LPVOID reserved)
{
	(void) instance;
	(void) reserved;
	return reason != DLL_PROCESS_ATTACH || copy_large_image();
}
#endif
