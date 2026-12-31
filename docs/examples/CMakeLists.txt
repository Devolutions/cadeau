# The programs of docs/guide.md, so that they always compile.

remove_definitions(-DXMF_EXPORTS)

add_executable(cadeau-guide guide.c)
target_include_directories(cadeau-guide PRIVATE "${CMAKE_SOURCE_DIR}/include" "${CMAKE_SOURCE_DIR}/libxmf")
target_link_libraries(cadeau-guide PRIVATE xmf)
