# CMake includes this after every project() call of every CMake build cargo runs in this repo, because
# whisper-rs-sys and llama-cpp-sys-2 both forward CMAKE_* from the environment. Only whisper.cpp is patched.
#
# whisper.cpp 1.8.3's ggml aborts the process when a Metal command buffer fails, which a GPU reset caused
# by any other app does to every buffer in flight. The patch is ggml-org/llama.cpp#20306 unchanged, in
# whisper.cpp from 1.8.4: the failed decode returns an error and the next one gets a fresh backend.
if(NOT APPLE OR NOT CMAKE_PROJECT_NAME STREQUAL "whisper.cpp")
    return()
endif()

set(_yogurt_metal_ctx "${CMAKE_SOURCE_DIR}/ggml/src/ggml-metal/ggml-metal-context.m")
file(READ "${_yogurt_metal_ctx}" _yogurt_metal_src)
# True once patched, since whisper-rs-sys reuses its copy of the sources, and for a whisper.cpp that ships the fix.
if(_yogurt_metal_src MATCHES "has_error")
    return()
endif()

execute_process(
    COMMAND patch -p1 --forward -i "${CMAKE_CURRENT_LIST_DIR}/ggml-metal-no-abort.patch"
    WORKING_DIRECTORY "${CMAKE_SOURCE_DIR}"
    RESULT_VARIABLE _yogurt_patch_rc
)
if(NOT _yogurt_patch_rc EQUAL 0)
    message(FATAL_ERROR "ggml-metal-no-abort.patch did not apply to ${_yogurt_metal_ctx}")
endif()
file(REMOVE "${_yogurt_metal_ctx}.orig")
