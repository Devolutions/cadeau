# Builds a crate of the workspace in rust/ as a static library, with cargo.
#
# add_rust_static_library(<target> CRATE <crate name> [FEATURES all | none | <feature>...])
#
# "all", which is the default, means the default features of the crate.
#
# The Rust version comes from rust/rust-toolchain.toml when cargo is installed with rustup. Set CADEAU_RUST_TARGET to
# override the target triple.

function(cadeau_rust_target OUTPUT)
    if(CADEAU_RUST_TARGET)
        set(${OUTPUT} "${CADEAU_RUST_TARGET}" PARENT_SCOPE)
        return()
    endif()

    if(MSVC)
        set(PROCESSOR "${MSVC_C_ARCHITECTURE_ID}")
    elseif(APPLE AND CMAKE_OSX_ARCHITECTURES)
        set(PROCESSOR "${CMAKE_OSX_ARCHITECTURES}")
    else()
        set(PROCESSOR "${CMAKE_SYSTEM_PROCESSOR}")
    endif()

    if(PROCESSOR MATCHES "^(x64|x86_64|amd64|AMD64)$")
        set(ARCH "x86_64")
    elseif(PROCESSOR MATCHES "^(aarch64|arm64|ARM64)$")
        set(ARCH "aarch64")
    elseif(MSVC AND PROCESSOR STREQUAL "X86")
        set(ARCH "i686")
    else()
        message(FATAL_ERROR "No known Rust target for '${PROCESSOR}', set CADEAU_RUST_TARGET")
    endif()

    if(MSVC)
        set(TARGET "${ARCH}-pc-windows-msvc")
    elseif(CMAKE_SYSTEM_NAME STREQUAL "Darwin")
        set(TARGET "${ARCH}-apple-darwin")
    elseif(CMAKE_SYSTEM_NAME STREQUAL "Linux")
        set(TARGET "${ARCH}-unknown-linux-gnu")
    elseif(CMAKE_SYSTEM_NAME STREQUAL "Android")
        set(TARGET "${ARCH}-linux-android")
    elseif((CMAKE_SYSTEM_NAME STREQUAL "iOS") AND (ARCH STREQUAL "aarch64") AND NOT (CMAKE_OSX_SYSROOT MATCHES "[Ss]imulator"))
        set(TARGET "aarch64-apple-ios")
    else()
        message(FATAL_ERROR "No known Rust target for '${CMAKE_SYSTEM_NAME}', set CADEAU_RUST_TARGET")
    endif()

    set(${OUTPUT} "${TARGET}" PARENT_SCOPE)
endfunction()

function(add_rust_static_library NAME)
    cmake_parse_arguments(ARG "" "CRATE" "FEATURES" ${ARGN})

    find_program(CARGO_COMMAND cargo NO_CMAKE_FIND_ROOT_PATH)
    if(NOT CARGO_COMMAND)
        message(FATAL_ERROR "cargo is needed to build ${ARG_CRATE}, see https://rustup.rs")
    endif()
    cadeau_rust_target(RUST_TARGET)

    set(RUST_DIR "${CMAKE_SOURCE_DIR}/rust")
    set(TARGET_DIR "${CMAKE_BINARY_DIR}/rust")
    string(REPLACE "-" "_" LIBRARY_NAME "${ARG_CRATE}")
    set(LIBRARY
        "${TARGET_DIR}/${RUST_TARGET}/release/${CMAKE_STATIC_LIBRARY_PREFIX}${LIBRARY_NAME}${CMAKE_STATIC_LIBRARY_SUFFIX}")

    set(CARGO_ENV "CARGO_TARGET_DIR=${TARGET_DIR}")
    if(MSVC AND (MSVC_RUNTIME STREQUAL "static"))
        list(APPEND CARGO_ENV "RUSTFLAGS=-Ctarget-feature=+crt-static")
    endif()

    set(FEATURE_ARGS "")
    if(NOT ("${ARG_FEATURES}" MATCHES "^(all)?$"))
        set(FEATURE_ARGS --no-default-features)
        if(NOT ("${ARG_FEATURES}" STREQUAL "none"))
            # Cargo stops at an unknown name.
            string(REPLACE ";" "," FEATURES "${ARG_FEATURES}")
            list(APPEND FEATURE_ARGS --features "${FEATURES}")
        endif()
        message(STATUS "Features of ${ARG_CRATE}: ${ARG_FEATURES}")
    endif()

    message(STATUS "Rust target of ${ARG_CRATE}: ${RUST_TARGET}")

    # Cargo finds out by itself what must be built again.
    add_custom_target(${NAME}-cargo
        COMMAND ${CMAKE_COMMAND} -E env ${CARGO_ENV}
            ${CARGO_COMMAND} build --locked --release --package ${ARG_CRATE} ${FEATURE_ARGS} --target ${RUST_TARGET}
        WORKING_DIRECTORY "${RUST_DIR}"
        BYPRODUCTS "${LIBRARY}"
        COMMENT "Building ${ARG_CRATE}"
        VERBATIM)

    add_library(${NAME} STATIC IMPORTED GLOBAL)
    set_target_properties(${NAME} PROPERTIES IMPORTED_LOCATION "${LIBRARY}")
    add_dependencies(${NAME} ${NAME}-cargo)

    if(MSVC)
        # C objects ask for the C runtime, but a library without C code has none, and Rust objects do not ask for it.
        set(RUNTIME "msvcrt")
        if(MSVC_RUNTIME STREQUAL "static")
            set(RUNTIME "libcmt")
        endif()
        set_property(TARGET ${NAME} APPEND PROPERTY
            INTERFACE_LINK_OPTIONS "/DEFAULTLIB:${RUNTIME}$<$<CONFIG:Debug>:d>")
    endif()

    # System libraries of the Rust standard library, see `rustc --print native-static-libs`.
    if(WIN32)
        set(SYSTEM_LIBRARIES kernel32 ntdll userenv ws2_32 dbghelp advapi32)
        if(MSVC AND (MSVC_RUNTIME STREQUAL "static"))
            # The library is always built in release mode, and asks for the release runtime.
            set_property(TARGET ${NAME} APPEND PROPERTY
                INTERFACE_LINK_OPTIONS "$<$<CONFIG:Debug>:/NODEFAULTLIB:LIBCMT>")
        endif()
    elseif(APPLE)
        set(SYSTEM_LIBRARIES "-framework CoreFoundation" iconv)
    elseif(CMAKE_SYSTEM_NAME STREQUAL "Android")
        set(SYSTEM_LIBRARIES dl log unwind m)
    else()
        set(SYSTEM_LIBRARIES pthread dl m)
    endif()
    set_property(TARGET ${NAME} APPEND PROPERTY INTERFACE_LINK_LIBRARIES "${SYSTEM_LIBRARIES}")
endfunction()

# Exports the functions of a static library from a shared library.
#
# export_static_functions(<target> FILE <list of functions>)
function(export_static_functions NAME)
    cmake_parse_arguments(ARG "" "FILE" "" ${ARGN})

    set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS "${ARG_FILE}")
    set_property(TARGET ${NAME} APPEND PROPERTY LINK_DEPENDS "${ARG_FILE}")
    file(STRINGS "${ARG_FILE}" FUNCTIONS)

    if(WIN32)
        string(REPLACE ";" "\n    " LINES "${FUNCTIONS}")
        set(DEFINITIONS "${CMAKE_CURRENT_BINARY_DIR}/${NAME}-exports.def")
        file(WRITE "${DEFINITIONS}" "EXPORTS\n    ${LINES}\n")
        target_sources(${NAME} PRIVATE "${DEFINITIONS}")
    elseif(APPLE)
        list(TRANSFORM FUNCTIONS PREPEND "_" OUTPUT_VARIABLE LINES)
        string(REPLACE ";" "\n" LINES "${LINES}")
        set(DEFINITIONS "${CMAKE_CURRENT_BINARY_DIR}/${NAME}-exports.txt")
        file(WRITE "${DEFINITIONS}" "${LINES}\n")
        list(TRANSFORM FUNCTIONS PREPEND "-Wl,-u,_")
        target_link_options(${NAME} PRIVATE ${FUNCTIONS} "-Wl,-exported_symbols_list,${DEFINITIONS}")
    else()
        string(REPLACE ";" ";\n        " LINES "${FUNCTIONS}")
        set(DEFINITIONS "${CMAKE_CURRENT_BINARY_DIR}/${NAME}-exports.map")
        file(WRITE "${DEFINITIONS}" "{\n    global:\n        ${LINES};\n    local:\n        *;\n};\n")
        list(TRANSFORM FUNCTIONS PREPEND "-Wl,-u,")
        target_link_options(${NAME} PRIVATE ${FUNCTIONS} "-Wl,--version-script,${DEFINITIONS}")
    endif()
endfunction()
