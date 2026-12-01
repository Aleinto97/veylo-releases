# This file is a part of media_kit (https://github.com/media-kit/media-kit).
#
# Copyright © 2021 & onwards, Hitesh Kumar Saini <saini123hitesh@gmail.com>.
# All rights reserved.
# Use of this source code is governed by MIT license that can be found in the LICENSE file.

cmake_minimum_required(VERSION 3.14)

# This option is read by the other packages which are part of package:media_kit.
option(MEDIA_KIT_LIBS_AVAILABLE "package:media_kit libraries are available." ON)

set(PROJECT_NAME "media_kit_libs_windows_video")
project(${PROJECT_NAME} LANGUAGES CXX)

# Deal with MSVC incompatiblity
add_compile_definitions(_DISABLE_CONSTEXPR_MUTEX_CONSTRUCTOR)

# ------------------------------------------------------------------------------
function(fetch_and_extract url sha256 archive destination)
  if(EXISTS "${archive}")
    file(SHA256 "${archive}" cached_hash)
    if(NOT cached_hash STREQUAL sha256)
      file(REMOVE "${archive}")
    endif()
  endif()
  if(NOT EXISTS "${archive}")
    set(delay 2)
    foreach(attempt RANGE 1 5)
      # EXPECTED_HASH makes transfer failures fatal even with STATUS.
      file(DOWNLOAD "${url}" "${archive}.part"
        STATUS status TLS_VERIFY ON TIMEOUT 300 INACTIVITY_TIMEOUT 60 SHOW_PROGRESS)
      list(GET status 0 status_code)
      if(status_code EQUAL 0)
        file(SHA256 "${archive}.part" downloaded_hash)
        if(downloaded_hash STREQUAL sha256)
          file(RENAME "${archive}.part" "${archive}")
          break()
        endif()
        set(status "SHA-256 verification failed")
      endif()

      file(REMOVE "${archive}.part")
      message(WARNING "Download attempt ${attempt}/5 failed for ${url}: ${status}")
      if(attempt EQUAL 5)
        message(FATAL_ERROR "Download failed for ${url} after ${attempt} attempts")
      endif()
      execute_process(COMMAND "${CMAKE_COMMAND}" -E sleep ${delay})
      math(EXPR delay "${delay} * 2")
    endforeach()
  endif()

  if(NOT EXISTS "${destination}/${sha256}.stamp")
    # Rebuild stale extraction directories left by media_kit's old archives.
    file(REMOVE_RECURSE "${destination}")
    file(MAKE_DIRECTORY "${destination}")
    execute_process(
      COMMAND "${CMAKE_COMMAND}" -E tar xf "${archive}"
      WORKING_DIRECTORY "${destination}"
      RESULT_VARIABLE status)
    if(NOT status EQUAL 0)
      message(FATAL_ERROR "Could not extract ${archive}: ${status}")
    endif()
    file(WRITE "${destination}/${sha256}.stamp" "")
  endif()
endfunction()

set(LIBMPV "libmpv-v0.42.0-x86_64-w64-mingw32-lgpl.zip")
set(LIBMPV_SRC "${CMAKE_BINARY_DIR}/libmpv")
fetch_and_extract(
  "https://github.com/mpv-player/mpv/releases/download/v0.42.0/${LIBMPV}"
  "8e5f77430efc53ef175804ba6618527e3af0448a0dcabf04d3cc72659d1a6fce"
  "${CMAKE_BINARY_DIR}/${LIBMPV}"
  "${LIBMPV_SRC}")

set(mpv_import_library "${LIBMPV_SRC}/libmpv.dll.a")
if(MSVC)
  # Generate the Visual Studio import library from the exact DLL exports.
  # The upstream archive also provides the original MinGW .dll.a.
  set(mpv_import_library "${LIBMPV_SRC}/mpv.lib")
  if(NOT EXISTS "${mpv_import_library}")
    execute_process(
      COMMAND "${CMAKE_LINKER}" /dump /nologo /exports "${LIBMPV_SRC}/libmpv-2.dll"
      OUTPUT_VARIABLE dump RESULT_VARIABLE status)
    string(REGEX MATCHALL " +[0-9]+ +[0-9A-Fa-f]+ +[0-9A-Fa-f]+ +mpv_[A-Za-z0-9_]+" exports "${dump}")
    if(NOT status EQUAL 0 OR NOT exports)
      message(FATAL_ERROR "Could not read the exports of libmpv-2.dll")
    endif()
    set(definition "LIBRARY libmpv-2.dll\nEXPORTS\n")
    foreach(export IN LISTS exports)
      string(REGEX MATCH "mpv_[A-Za-z0-9_]+$" symbol "${export}")
      string(APPEND definition "  ${symbol}\n")
    endforeach()
    set(def_file "${LIBMPV_SRC}/mpv.def")
    file(WRITE "${def_file}" "${definition}")
    execute_process(
      COMMAND "${CMAKE_LINKER}" /lib /nologo /machine:x64
              "/def:${def_file}" "/out:${mpv_import_library}"
      RESULT_VARIABLE status)
    if(NOT status EQUAL 0)
      file(REMOVE "${mpv_import_library}")
      message(FATAL_ERROR "Could not create the libmpv import library: ${status}")
    endif()
  endif()
endif()
set(MEDIA_KIT_MPV_IMPORT_LIBRARY "${mpv_import_library}" PARENT_SCOPE)

set(ANGLE_SRC "${CMAKE_BINARY_DIR}/ANGLE")
fetch_and_extract(
  "https://github.com/alexmercerind/flutter-windows-ANGLE-OpenGL-ES/releases/download/v1.0.1/ANGLE.7z"
  "cc5911bb15d596fd5a2b362613ad35b7093b427117269a7359054a65746a5f9a"
  "${CMAKE_BINARY_DIR}/ANGLE.7z"
  "${ANGLE_SRC}")

set(PLUGIN_NAME "media_kit_libs_windows_video_plugin")

add_library(
  ${PLUGIN_NAME} SHARED
  "include/media_kit_libs_windows_video/media_kit_libs_windows_video_plugin_c_api.h"
  "media_kit_libs_windows_video_plugin_c_api.cpp"
)

apply_standard_settings(${PLUGIN_NAME})

set_target_properties(
  ${PLUGIN_NAME}
  PROPERTIES
  CXX_VISIBILITY_PRESET
  hidden
)
target_compile_definitions(
  ${PLUGIN_NAME}
  PRIVATE
  FLUTTER_PLUGIN_IMPL
)

target_include_directories(
  ${PLUGIN_NAME} INTERFACE
  "${CMAKE_CURRENT_SOURCE_DIR}/include"
)
target_link_libraries(
  ${PLUGIN_NAME}
  PRIVATE
  flutter
  flutter_wrapper_plugin
)

set(
  media_kit_libs_windows_video_bundled_libraries
  "${LIBMPV_SRC}/libmpv-2.dll"
  "${ANGLE_SRC}/d3dcompiler_47.dll"
  "${ANGLE_SRC}/libEGL.dll"
  "${ANGLE_SRC}/libGLESv2.dll"
  "${ANGLE_SRC}/vk_swiftshader.dll"
  "${ANGLE_SRC}/vulkan-1.dll"
  "${ANGLE_SRC}/zlib.dll"
  PARENT_SCOPE
)
