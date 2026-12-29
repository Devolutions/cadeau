/* Loads, uses and unloads the library of the first argument several times. */

#include <stdio.h>

#ifdef _WIN32
#include <windows.h>
#define LOAD(path) LoadLibraryA(path)
#define FIND(library, name) GetProcAddress(library, name)
#define UNLOAD(library) FreeLibrary(library)
#define IS_LOADED(path) (GetModuleHandleA(path) != NULL)
#define WAIT() Sleep(50)
typedef HMODULE Library;
#else
#include <dlfcn.h>
#include <unistd.h>
#define LOAD(path) dlopen(path, RTLD_NOW)
#define FIND(library, name) dlsym(library, name)
#define UNLOAD(library) dlclose(library)
#define WAIT() usleep(50000)
typedef void* Library;
#endif

/* Returns whether everything worked. */
static int use(const char* path, int ends_threads)
{
	Library library = LOAD(path);
	int (*copy_large_image)(void);
	void (*end_threads)(void);

	if (!library)
		return 0;
	copy_large_image = (int (*)(void)) FIND(library, "copy_large_image");
	end_threads = (void (*)(void)) FIND(library, "end_threads");
	if (!copy_large_image || !end_threads || !copy_large_image())
		return 0;
	if (ends_threads)
		end_threads();
	UNLOAD(library);
	WAIT();
	return 1;
}

int main(int argc, char** argv)
{
	if (argc != 2)
		return 2;
	for (int i = 0; i < 5; i++)
	{
		if (!use(argv[1], 1))
		{
			printf("failed after %d times\n", i);
			return 1;
		}
	}
#ifdef _WIN32
	if (IS_LOADED(argv[1]))
	{
		printf("still loaded without threads\n");
		return 1;
	}
	/* The threads keep the library in memory. */
	if (!use(argv[1], 0) || !IS_LOADED(argv[1]) || !use(argv[1], 0))
	{
		printf("failed with threads\n");
		return 1;
	}
	/* Nothing uses it any more after its threads ended. */
	if (!use(argv[1], 1) || IS_LOADED(argv[1]))
	{
		printf("still loaded after its threads ended\n");
		return 1;
	}
#endif
	printf("passed\n");
	return 0;
}
