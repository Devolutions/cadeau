set(MODULE_NAME "xmf")
set(MODULE_PREFIX "XMF")

set(${MODULE_PREFIX}_HEADERS
    XmfAudioDecoder.h
    XmfH264.h
    XmfImage.h
    XmfBmp.h
    XmfPng.h
    XmfAvif.h
    XmfBipBuffer.h
    XmfConverter.h
    XmfDecodeError.h
    XmfJpeg.h
    XmfLiveStream.h
    XmfRecorder.h
    XmfRedactor.h
    XmfMp4Edit.h
    XmfMp4Metadata.h
    XmfMp4Reader.h
    XmfMuxer.h
    XmfOpusDecoder.h
    XmfPreview.h
    XmfVideoDecoder.h
    XmfVpxDecoder.h
    XmfVpxEncoder.h
    XmfVpxImage.h
    XmfVpxPacket.h
    XmfVpxFrame.h
    XmfVpxTypes.h
    XmfWebMEdit.h
    XmfWebMEncryption.h
    XmfWebMRepair.h
    XmfWebMReader.h
    XmfWebMShorten.h
    XmfWebMSignature.h
    XmfWebMTypes.h
    XmfWebMWriter.h
    XmfWebP.h
    )

set(${MODULE_PREFIX}_RESOURCES "")

if(WIN32)
    set(${MODULE_PREFIX}_RESOURCES xmf.rc)

    windows_rc_generate_version_info(
            NAME "Cadeau eXtreme Media Foundation" TYPE "DLL"
            VERSION "${CADEAU_VERSION}"
            FILENAME "xmf.dll"
            VENDOR "${CADEAU_VENDOR}"
            COPYRIGHT "${CADEAU_COPYRIGHT}"
            OUTPUT ${CMAKE_CURRENT_BINARY_DIR}/version.rc)

    include_directories("${CMAKE_CURRENT_BINARY_DIR}")

    source_group("Resources" FILES ${${MODULE_PREFIX}_RESOURCES})
endif()

add_library(${MODULE_NAME} SHARED
        ${${MODULE_PREFIX}_HEADERS}
        ${${MODULE_PREFIX}_RESOURCES})

# All the functions are implemented in Rust, so there is no source to tell the language of the linker.
set_target_properties(${MODULE_NAME} PROPERTIES LINKER_LANGUAGE C)

# All the functions are always there. Those of a missing codec return an error.
set(XMF_FEATURES "all" CACHE STRING
    "What libxmf has besides the original functions: all, none, or a list of features of the crate xmf-ffi")
if("${XMF_FEATURES}" STREQUAL "")
    message(FATAL_ERROR "XMF_FEATURES is empty, use all or none")
endif()
add_rust_static_library(xmf-ffi CRATE xmf-ffi FEATURES ${XMF_FEATURES})

target_link_libraries(${MODULE_NAME} PRIVATE xmf-ffi)

target_include_directories(${MODULE_NAME}
    INTERFACE
        $<BUILD_INTERFACE:${CMAKE_SOURCE_DIR}/include> $<BUILD_INTERFACE:${CMAKE_CURRENT_SOURCE_DIR}>
        $<INSTALL_INTERFACE:include> $<INSTALL_INTERFACE:include/xmf>)

export_static_functions(${MODULE_NAME}
    FILE "${CMAKE_CURRENT_SOURCE_DIR}/exports-rust.txt")

if(XMF_COPY_PATH)
    add_custom_command(
        TARGET xmf
        POST_BUILD
        COMMAND ${CMAKE_COMMAND} -E copy
            $<TARGET_FILE:xmf>
            ${XMF_COPY_PATH}/$<TARGET_FILE_NAME:xmf>)
endif()

if(CADEAU_INSTALL)
    install(TARGETS ${MODULE_NAME}
        EXPORT cadeau-targets
        ARCHIVE DESTINATION lib
        LIBRARY DESTINATION lib
        RUNTIME DESTINATION bin)

    install(FILES ${${MODULE_PREFIX}_HEADERS} DESTINATION include/xmf)

    export(TARGETS ${MODULE_NAME}
        APPEND FILE ${PROJECT_BINARY_DIR}/cadeau-targets.cmake)

    install(EXPORT cadeau-targets
            FILE cadeau-targets.cmake
            DESTINATION "${CMAKE_EXPORT_DIR}")
endif()
