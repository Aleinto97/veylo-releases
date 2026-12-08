cmake_minimum_required(VERSION 3.13)
project(runner LANGUAGES CXX)

# Define the application target. To change its name, change BINARY_NAME in the
# top-level CMakeLists.txt, not the value here, or `flutter run` will no longer
# work.
#
# Any new source files that you add to the application should be added here.
add_executable(${BINARY_NAME}
  "main.cc"
  "my_application.cc"
  "wayland_video.cc"
  "x11_video_texture.cc"
  "${FLUTTER_MANAGED_DIR}/generated_plugin_registrant.cc"
)

# Apply the standard set of build settings. This can be removed for applications
# that need different build settings.
apply_standard_settings(${BINARY_NAME})

# Add preprocessor definitions for the application ID.
add_definitions(-DAPPLICATION_ID="${APPLICATION_ID}")

find_package(PkgConfig REQUIRED)
pkg_check_modules(VEYLO_VIDEO REQUIRED IMPORTED_TARGET wayland-client wayland-egl egl epoxy mpv)

find_program(WAYLAND_SCANNER wayland-scanner)
if(WAYLAND_SCANNER)
  enable_language(C)
  # wayland-protocols 1.50, MIT, vendored with its licence header.
  # https://gitlab.freedesktop.org/wayland/wayland-protocols/-/tree/1.50/staging/color-management
  set(COLOR_XML "${CMAKE_CURRENT_SOURCE_DIR}/protocols/color-management-v1.xml")
  set(COLOR_HEADER "${CMAKE_CURRENT_BINARY_DIR}/color-management-v1-client.h")
  set(COLOR_CODE "${CMAKE_CURRENT_BINARY_DIR}/color-management-v1-protocol.c")
  add_custom_command(
    OUTPUT "${COLOR_HEADER}" "${COLOR_CODE}"
    COMMAND "${WAYLAND_SCANNER}" client-header "${COLOR_XML}" "${COLOR_HEADER}"
    COMMAND "${WAYLAND_SCANNER}" private-code "${COLOR_XML}" "${COLOR_CODE}"
    DEPENDS "${COLOR_XML}" "${WAYLAND_SCANNER}"
    VERBATIM
  )
  # wayland-protocols 1.50 stable/presentation-time, MIT, vendored with its
  # licence header: when frames reach the screen (playback diagnostics).
  set(PRESENTATION_XML "${CMAKE_CURRENT_SOURCE_DIR}/protocols/presentation-time.xml")
  set(PRESENTATION_HEADER "${CMAKE_CURRENT_BINARY_DIR}/presentation-time-client-protocol.h")
  set(PRESENTATION_CODE "${CMAKE_CURRENT_BINARY_DIR}/presentation-time-client-protocol.c")
  add_custom_command(
    OUTPUT "${PRESENTATION_HEADER}" "${PRESENTATION_CODE}"
    COMMAND "${WAYLAND_SCANNER}" client-header "${PRESENTATION_XML}" "${PRESENTATION_HEADER}"
    COMMAND "${WAYLAND_SCANNER}" private-code "${PRESENTATION_XML}" "${PRESENTATION_CODE}"
    DEPENDS "${PRESENTATION_XML}" "${WAYLAND_SCANNER}"
    VERBATIM
  )
  target_sources(${BINARY_NAME} PRIVATE
    "${COLOR_HEADER}" "${COLOR_CODE}" "${PRESENTATION_HEADER}" "${PRESENTATION_CODE}")
  target_include_directories(${BINARY_NAME} PRIVATE "${CMAKE_CURRENT_BINARY_DIR}")
  target_compile_definitions(${BINARY_NAME} PRIVATE
    VEYLO_WAYLAND_COLOR_MANAGEMENT HAVE_WP_PRESENTATION)
else()
  message(STATUS "wayland-scanner missing: building Wayland video with SDR output only "
                 "and without presentation feedback")
endif()

# Force system libgcc_s before libflutter_linux_gtk.so so _Unwind_RaiseException
# resolves to libgcc_s rather than Flutter's embedded unwinder (fixes LuaJIT/C++ SIGSEGV).
target_link_libraries(${BINARY_NAME} PRIVATE -Wl,--no-as-needed gcc_s -Wl,--as-needed)
# Add dependency libraries. Add any application-specific dependencies here.
target_link_libraries(${BINARY_NAME} PRIVATE flutter)
target_link_libraries(${BINARY_NAME} PRIVATE PkgConfig::GTK)
target_link_libraries(${BINARY_NAME} PRIVATE PkgConfig::VEYLO_VIDEO)

target_include_directories(${BINARY_NAME} PRIVATE "${CMAKE_SOURCE_DIR}")
