set(MODULE_NAME "xpp")
set(MODULE_PREFIX "XPP")

set(${MODULE_PREFIX}_INCLUDE_DIR "${CMAKE_SOURCE_DIR}/include/xpp")

set(${MODULE_PREFIX}_HEADERS
    "${${MODULE_PREFIX}_INCLUDE_DIR}/xpp.h"
    "${${MODULE_PREFIX}_INCLUDE_DIR}/platform.h"
    "${${MODULE_PREFIX}_INCLUDE_DIR}/simd.h"
    "${${MODULE_PREFIX}_INCLUDE_DIR}/threads.h"
    "${${MODULE_PREFIX}_INCLUDE_DIR}/primitive.h"
    "${${MODULE_PREFIX}_INCLUDE_DIR}/copy.h"
    "${${MODULE_PREFIX}_INCLUDE_DIR}/compare.h"
    "${${MODULE_PREFIX}_INCLUDE_DIR}/color.h"
    "${${MODULE_PREFIX}_INCLUDE_DIR}/math.h")

# All the functions are implemented in Rust.
add_rust_static_library(xpp-ffi CRATE xpp-ffi)
get_target_property(RUST_LIBRARY xpp-ffi IMPORTED_LOCATION)

# An imported library cannot be installed, so this library is a copy of it under the usual name. As an object, the Rust
# library is a dependency of the copy. This also creates an archive, but only lib.exe accepts libraries as members.
add_library(${MODULE_NAME} STATIC ${${MODULE_PREFIX}_HEADERS} "${RUST_LIBRARY}")
set_source_files_properties("${RUST_LIBRARY}" PROPERTIES GENERATED TRUE EXTERNAL_OBJECT TRUE)
set_target_properties(${MODULE_NAME} PROPERTIES LINKER_LANGUAGE C)
add_dependencies(${MODULE_NAME} xpp-ffi-cargo)
add_custom_command(
    TARGET ${MODULE_NAME}
    POST_BUILD
    COMMAND ${CMAKE_COMMAND} -E copy "${RUST_LIBRARY}" $<TARGET_FILE:${MODULE_NAME}>
    VERBATIM)

# Programs that link the library need the same system libraries as Rust.
get_target_property(SYSTEM_LIBRARIES xpp-ffi INTERFACE_LINK_LIBRARIES)
target_link_libraries(${MODULE_NAME} INTERFACE ${SYSTEM_LIBRARIES})

# Without this, the headers declare the functions of a DLL on Windows, and programs do not link.
target_compile_definitions(${MODULE_NAME} INTERFACE XPP_STATIC)

target_include_directories(${MODULE_NAME}
    INTERFACE $<BUILD_INTERFACE:${CMAKE_SOURCE_DIR}/include> $<INSTALL_INTERFACE:include>)

if(CADEAU_INSTALL)
    install(TARGETS ${MODULE_NAME}
        EXPORT cadeau-targets
        ARCHIVE DESTINATION lib
        LIBRARY DESTINATION lib)

    export(TARGETS ${MODULE_NAME}
        APPEND FILE ${PROJECT_BINARY_DIR}/cadeau-targets.cmake)

    install(EXPORT cadeau-targets
            FILE cadeau-targets.cmake
            DESTINATION "${CMAKE_EXPORT_DIR}")
endif()
