# Builds the C program of docs/guide.md with an installed Cadeau:
#
#   cmake -S docs/examples -B build-guide -G Ninja -Dcadeau_DIR=<absolute path of the install folder>/lib/cmake/xpp
#   cmake --build build-guide

cmake_minimum_required(VERSION 3.15)

project(CadeauGuide C)

find_package(cadeau REQUIRED CONFIG)

add_executable(guide guide.c)
set_target_properties(guide PROPERTIES C_STANDARD 99)
target_link_libraries(guide PRIVATE xmf)

if(WIN32)
    # The program needs the DLL next to it.
    add_custom_command(
        TARGET guide
        POST_BUILD
        COMMAND ${CMAKE_COMMAND} -E copy_if_different $<TARGET_FILE:xmf> $<TARGET_FILE_DIR:guide>)
endif()
