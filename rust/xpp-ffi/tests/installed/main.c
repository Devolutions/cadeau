/* Calls all the functions of the headers once, with a result that is easy to compute by hand. */

#include <xpp/color.h>
#include <xpp/compare.h>
#include <xpp/copy.h>
#include <xpp/math.h>
#include <xpp/platform.h>
#include <xpp/primitive.h>
#include <xpp/simd.h>
#include <xpp/threads.h>
#include <xpp/xpp.h>

static int failures = 0;

static void check(bool ok, const char* text, int line)
{
	if (!ok)
	{
		fprintf(stderr, "line %d: %s\n", line, text);
		failures++;
	}
}

#define CHECK(condition) check((condition), #condition, __LINE__)

enum
{
	WIDTH = 6,
	HEIGHT = 4,
	STEP = WIDTH * 4
};

static uint8_t image[HEIGHT * STEP];
static uint8_t result[HEIGHT * STEP];

/* Fills the image with one color. */
static void fill(uint8_t blue, uint8_t green, uint8_t red, uint8_t alpha)
{
	const uint8_t pixel[4] = { blue, green, red, alpha };

	for (size_t i = 0; i < sizeof(image); i++)
		image[i] = pixel[i % 4];

	memset(result, 0, sizeof(result));
}

/* All the pixels are the same, and near this color. */
static bool is_color(const uint8_t* data, int blue, int green, int red, int alpha, int error)
{
	const int pixel[4] = { blue, green, red, alpha };

	for (size_t i = 0; i < sizeof(image); i++)
	{
		if (abs(data[i] - pixel[i % 4]) > error)
			return false;
	}
	return true;
}

static void test_copy_and_compare(void)
{
	XppRect rect = { 0 };

	fill(1, 2, 3, 4);
	CHECK(Xpp_Compare32(image, STEP, result, STEP, WIDTH, HEIGHT, &rect) == 1);
	CHECK(rect.left == 0 && rect.top == 0 && rect.right == WIDTH && rect.bottom == HEIGHT);

	CHECK(Xpp_Copy(result, STEP, 0, 0, WIDTH, HEIGHT, image, STEP, 0, 0) == XppSuccess);
	CHECK(memcmp(image, result, sizeof(image)) == 0);
	CHECK(Xpp_Compare32(image, STEP, result, STEP, WIDTH, HEIGHT, &rect) == 0);
	CHECK(rect.left == 0 && rect.top == 0 && rect.right == 0 && rect.bottom == 0);
	CHECK(Xpp_Compare8(image, STEP, result, STEP, STEP, HEIGHT, &rect) == 0);

	/* The last row first. */
	memset(image, 9, STEP);
	CHECK(Xpp_Copy(result, STEP, 0, 0, WIDTH, HEIGHT, image + (HEIGHT - 1) * STEP, -STEP, 0, 0) == XppSuccess);
	CHECK(result[0] == 1 && result[(HEIGHT - 1) * STEP] == 9);

	CHECK(Xpp_Move(result, STEP, 0, 0, WIDTH, 1, 0, HEIGHT - 1) == XppSuccess);
	CHECK(result[0] == 9 && result[STEP] == 1);

	CHECK(Xpp_Copy(NULL, STEP, 0, 0, WIDTH, HEIGHT, image, STEP, 0, 0) != XppSuccess);
}

static void test_colors(void)
{
	static int16_t words[3][HEIGHT * WIDTH];
	static uint8_t bytes[3][HEIGHT * WIDTH];
	int16_t* wordPlanes[3] = { words[0], words[1], words[2] };
	uint8_t* bytePlanes[3] = { bytes[0], bytes[1], bytes[2] };
	uint32_t wordSteps[3] = { WIDTH * 2, WIDTH * 2, WIDTH * 2 };
	uint32_t byteSteps[3] = { WIDTH, WIDTH / 2, WIDTH / 2 };

	fill(30, 120, 200, 255);
	CHECK(Xpp_RGBToA710_16s_P3AC4R(image, STEP, wordPlanes, wordSteps, WIDTH, HEIGHT) == XppSuccess);
	CHECK(Xpp_A710ToRGB_16s_P3AC4R((const int16_t**) wordPlanes, wordSteps, result, STEP, WIDTH, HEIGHT) == XppSuccess);
	CHECK(is_color(result, 30, 120, 200, 255, 3));

	fill(30, 120, 200, 255);
	CHECK(Xpp_RGBToYCoCgR_16s_P3AC4R(image, STEP, wordPlanes, wordSteps, WIDTH, HEIGHT) == XppSuccess);
	CHECK(words[1][0] == 200 - 30);
	CHECK(Xpp_YCoCgRToRGB_16s_P3AC4R((const int16_t**) wordPlanes, wordSteps, result, STEP, WIDTH, HEIGHT) == XppSuccess);
	CHECK(is_color(result, 30, 120, 200, 255, 0));

	fill(30, 120, 200, 255);
	CHECK(Xpp_RGBToYCoCgR420_8u_P3AC4R(image, STEP, bytePlanes, byteSteps, WIDTH, HEIGHT) == XppSuccess);
	CHECK(Xpp_YCoCgR420ToRGB_8u_P3AC4R((const uint8_t**) bytePlanes, byteSteps, result, STEP, WIDTH, HEIGHT) == XppSuccess);
	CHECK(is_color(result, 30, 120, 200, 255, 3));

	fill(30, 120, 200, 255);
	CHECK(Xpp_RGBToYCbCr420_8u_P3AC4R(image, STEP, bytePlanes, byteSteps, WIDTH, HEIGHT) == XppSuccess);
	CHECK(Xpp_YCbCr420ToRGB_8u_P3AC4R((const uint8_t**) bytePlanes, byteSteps, result, STEP, WIDTH, HEIGHT) == XppSuccess);
	CHECK(is_color(result, 30, 120, 200, 255, 3));

	byteSteps[1] = byteSteps[2] = WIDTH;
	fill(30, 120, 200, 255);
	CHECK(Xpp_RGBToYCbCr444_8u_P3AC4R(image, STEP, bytePlanes, byteSteps, WIDTH, HEIGHT) == XppSuccess);
	CHECK(Xpp_YCbCr444ToRGB_8u_P3AC4R((const uint8_t**) bytePlanes, byteSteps, result, STEP, WIDTH, HEIGHT) == XppSuccess);
	CHECK(is_color(result, 30, 120, 200, 255, 4));
}

static void test_alpha_and_math(void)
{
	int16_t values[3] = { 100, -100, 7 };

	fill(50, 100, 150, 51);
	CHECK(Xpp_MultiplyAlpha(image, STEP, result, STEP, WIDTH, HEIGHT) == XppSuccess);
	CHECK(is_color(result, 10, 20, 30, 51, 0));
	CHECK(Xpp_UnmultiplyAlpha(result, STEP, result, STEP, WIDTH, HEIGHT) == XppSuccess);
	CHECK(is_color(result, 50, 100, 150, 51, 0));

	CHECK(Xpp_MulC_16s_I(3, values, 3) == XppSuccess);
	CHECK(values[0] == 300 && values[1] == -300 && values[2] == 21);
	CHECK(Xpp_DivC_16s_I(3, values, 3) == XppSuccess);
	CHECK(values[0] == 100 && values[1] == -100 && values[2] == 7);
	CHECK(Xpp_DivC_16s_I(0, values, 3) != XppSuccess);
}

static void test_primitives(void)
{
	XppPrimitives primitives;
	XppPrimitives* shared = XppPrimitives_Get();

	CHECK(shared && shared->Copy && shared->Compare32 && shared->Move);
	CHECK(XppPrimitives_Init(&primitives, XPP_PRIMITIVES_ALL));
	CHECK(primitives.Copy && primitives.YCoCgRToRGB_16s_P3AC4R && primitives.RGBToYCoCgR420_8u_P3AC4R);

	fill(1, 2, 3, 4);
	CHECK(primitives.Copy(result, STEP, 0, 0, WIDTH, HEIGHT, image, STEP, 0, 0) == XppSuccess);
	CHECK(memcmp(image, result, sizeof(image)) == 0);

	CHECK(Xpp_SimdInit() == Xpp_SimdGet());
	CHECK(Xpp_SimdSet(XPP_SIMD_NONE) == XPP_SIMD_NONE);
	CHECK(Xpp_SimdGet() == XPP_SIMD_NONE);
	CHECK(Xpp_SimdAuto() == Xpp_SimdGet());
}

static void test_threads(void)
{
	CHECK(Xpp_ThreadsSet(3) == 3);
	CHECK(Xpp_ThreadsGet() == 3);
	CHECK(Xpp_ThreadsSet(XPP_THREADS_AUTO) >= 1);

	CHECK(Xpp_ThreadPoolGet());
	Xpp_ThreadPoolSet(false);
	CHECK(!Xpp_ThreadPoolGet());
	Xpp_ThreadPoolSet(true);
	CHECK(Xpp_ThreadPoolGet());
}

int main(void)
{
	test_copy_and_compare();
	test_colors();
	test_alpha_and_math();
	test_primitives();
	test_threads();
	printf("%d failures\n", failures);
	return failures ? 1 : 0;
}
