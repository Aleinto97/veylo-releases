# Veylo's changes to media_kit_video

This folder is `media_kit_video` 2.0.1 from pub.dev (https://github.com/media-kit/media-kit,
MIT License, see `LICENSE`, copyright Hitesh Kumar Saini), vendored through
`dependency_overrides` in `apps/veylo-flutter/pubspec.yaml`. Everything not listed here is
unchanged; `diff -r ~/.pub-cache/hosted/pub.dev/media_kit_video-2.0.1 .` shows the exact changes.

## Linux (`linux/`)

The 2.0.1 upstream EGLImage renderer overlaps with Veylo's context management and
teardown. Veylo keeps its GDK-managed renderer and software path in the files below;
the rest of the package follows 2.0.1.

- `video_output.cc`, `include/media_kit_video/video_output.h`: on GTK's X11/GLX backend, where
  textures can't be shared reliably with Flutter's raster context, mpv's software renderer is set
  up before media opens; the raster thread binds GDK's EGL context itself; a platform callback
  still queued after Dart disposed the mpv handle is ignored instead of touching freed state;
  VA-API gets the native display.
- `texture_gl.cc`, `include/media_kit_video/texture_gl.h`: `texture_gl_release_resources()`
  frees the GL texture and mpv render context while the video output's context is current;
  the texture reports its current size and target.
- `texture_sw.cc`: before the first frame a 1×1 black buffer is returned (mpv's `rgb0` leaves the
  alpha byte unspecified, which showed as garbage).

## macOS (`macos/Classes/plugin/`)

- `gl/OpenGLHelpers.swift`: `CGLChoosePixelFormat` no longer force-unwrapped; without an
  accelerated renderer (macOS VMs, some remote/headless sessions) it retries with lighter
  requirements (8-bit colour, no float buffers, any renderer) and otherwise returns nil.
- `TextureHW.swift`: failable initializer: nil without a usable OpenGL renderer.
- `common/VideoOutput.swift`: falls back to software rendering when `TextureHW` is nil, instead
  of crashing (EXC_BREAKPOINT).
## Windows (`windows/`)

- `CMakeLists.txt` uses the official archive's `include/mpv` layout and the
  import library prepared by Veylo's vendored `media_kit_libs_windows_video`.
