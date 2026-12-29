# Checks the installed library: builds a C program with it, as another project does.
#
#   cmake -S . -B build -DCMAKE_BUILD_TYPE=Release -Dcadeau_DIR=<folder of cmake --install>/lib/cmake/xpp
#   cmake --build build
#   ctest --test-dir build --output-on-failure

cmake_minimum_required(VERSION 3.15)
project(XppInstalledTest C)

find_package(cadeau REQUIRED CONFIG)

add_executable(xpp-test main.c)
target_link_libraries(xpp-test PRIVATE xpp)
set(PROGRAMS xpp-test)

if(TARGET xmf)
    # Both libraries have the two functions for YCbCr. Whichever comes first, there must be no conflict.
    add_executable(xpp-xmf-test main.c)
    target_link_libraries(xpp-xmf-test PRIVATE xpp xmf)
    add_executable(xmf-xpp-test main.c)
    target_link_libraries(xmf-xpp-test PRIVATE xmf xpp)
    list(APPEND PROGRAMS xpp-xmf-test xmf-xpp-test)
endif()

# A library that contains xpp, and a program that unloads it while the thread pool exists.
add_library(xpp-inside MODULE inside.c)
target_link_libraries(xpp-inside PRIVATE xpp)
add_executable(unload-test unload.c)
target_link_libraries(unload-test PRIVATE ${CMAKE_DL_LIBS})
list(APPEND PROGRAMS xpp-inside unload-test)

if(MSVC AND NOT CMAKE_MSVC_RUNTIME_LIBRARY)
    # The default runtime of cadeau, see MSVC_RUNTIME.
    set_target_properties(${PROGRAMS} PROPERTIES MSVC_RUNTIME_LIBRARY "MultiThreaded$<$<CONFIG:Debug>:Debug>")
endif()

enable_testing()
# The other programs are only linked: they would need to find the shared library xmf.
add_test(NAME xpp-test COMMAND xpp-test)
add_test(NAME unload-test COMMAND unload-test $<TARGET_FILE:xpp-inside>)
set_tests_properties(unload-test PROPERTIES TIMEOUT 60)
