cmake_minimum_required(VERSION 3.15)

set(CMAKE_C_STANDARD 99)

project(Cadeau C)

set(CMAKE_POSITION_INDEPENDENT_CODE ON)

set(CMAKE_MODULE_PATH "${CMAKE_SOURCE_DIR}/cmake")

option(WITH_XMF "Build Media Foundation library (XMF)" ON)

option(CADEAU_INSTALL "Generate cmake installation script" ON)

option(WITH_EXAMPLES "Build the examples of docs/guide.md" OFF)

if(NOT CMAKE_BUILD_TYPE)
    set(CMAKE_BUILD_TYPE "Release")
endif()

include(RustStaticLibrary)
include(CMakePackageConfigHelpers)

if(WIN32)
    include(WindowsRC)
endif()

file(STRINGS "${CMAKE_SOURCE_DIR}/VERSION" VERSION_STRINGS)
list(GET VERSION_STRINGS 0 VERSION_STRING)

string(REGEX REPLACE "([0-9]+).[0-9]+.[0-9]+.[0-9]+" "\\1" CADEAU_VERSION_MAJOR ${VERSION_STRING})
string(REGEX REPLACE "[0-9]+.([0-9]+).[0-9]+.[0-9]+" "\\1" CADEAU_VERSION_MINOR ${VERSION_STRING})
string(REGEX REPLACE "[0-9]+.[0-9]+.([0-9]+).[0-9]+" "\\1" CADEAU_VERSION_PATCH ${VERSION_STRING})
string(REGEX REPLACE "[0-9]+.[0-9]+.[0-9]+.([0-9]+)" "\\1" CADEAU_VERSION_BUILD ${VERSION_STRING})
set(CADEAU_VERSION "${CADEAU_VERSION_MAJOR}.${CADEAU_VERSION_MINOR}.${CADEAU_VERSION_PATCH}.${CADEAU_VERSION_BUILD}")

set(CADEAU_VENDOR "Devolutions Inc.")
set(CADEAU_COPYRIGHT "Copyright 2022, ${CADEAU_VENDOR}")

if(NOT DEFINED MSVC_RUNTIME)
    set(MSVC_RUNTIME "static")
endif()

if(MSVC AND (MSVC_RUNTIME STREQUAL "static"))
    set(CMAKE_MSVC_RUNTIME_LIBRARY "MultiThreaded$<$<CONFIG:Debug>:Debug>")
endif()

if(WIN32)
    set(C_FLAGS "")
    set(C_FLAGS "${C_FLAGS} -D_UNICODE")
    set(C_FLAGS "${C_FLAGS} -D_CRT_SECURE_NO_WARNINGS")
    set(C_FLAGS "${C_FLAGS} -DWIN32_LEAN_AND_MEAN")
    set(C_FLAGS "${C_FLAGS} -D_WINSOCK_DEPRECATED_NO_WARNINGS")
    set(C_FLAGS "${C_FLAGS} -DWINVER=0x0601 -D_WIN32_WINNT=0x0601")
    set(CMAKE_C_FLAGS "${CMAKE_C_FLAGS} ${C_FLAGS}")
endif()

if(CMAKE_GENERATOR MATCHES "Ninja")
    set(CMAKE_ARCHIVE_OUTPUT_DIRECTORY ${CMAKE_BINARY_DIR}/lib)
    set(CMAKE_LIBRARY_OUTPUT_DIRECTORY ${CMAKE_BINARY_DIR}/lib)
    set(CMAKE_RUNTIME_OUTPUT_DIRECTORY ${CMAKE_BINARY_DIR}/lib)
endif()

set(CMAKE_EXPORT_DIR "lib/cmake/xpp")

# XPP: eXtreme Performance Primitives

add_subdirectory(libxpp)

# XMF: eXtreme Media Foundation

if(WITH_XMF)
    add_definitions(-DXMF_EXPORTS)

    include_directories(include)

    add_subdirectory(libxmf)

    if(WITH_EXAMPLES)
        add_subdirectory(docs/examples)
    endif()
endif()

# installation

if(CADEAU_INSTALL)
    # The licenses of the software in the libraries.
    install(FILES "${CMAKE_CURRENT_SOURCE_DIR}/THIRD-PARTY-NOTICES.md" DESTINATION share/doc/cadeau)

    export(PACKAGE xpp)

    configure_package_config_file(
        "${CMAKE_CURRENT_SOURCE_DIR}/cadeau-config.cmake.in"
        "${CMAKE_CURRENT_BINARY_DIR}/cadeau-config.cmake"
        INSTALL_DESTINATION "${CMAKE_EXPORT_DIR}")

    write_basic_package_version_file(
        "${CMAKE_CURRENT_BINARY_DIR}/cadeau-config-version.cmake"
        VERSION ${CADEAU_VERSION}
        COMPATIBILITY SameMajorVersion)

    install(DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}/include/xpp"
        DESTINATION include
        FILES_MATCHING PATTERN "*.h")

    install(DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}/include/xmf"
        DESTINATION include
        FILES_MATCHING PATTERN "*.h")

    install(FILES
        ${PROJECT_BINARY_DIR}/cadeau-config.cmake
        ${PROJECT_BINARY_DIR}/cadeau-config-version.cmake
        DESTINATION "${CMAKE_EXPORT_DIR}")
endif()
