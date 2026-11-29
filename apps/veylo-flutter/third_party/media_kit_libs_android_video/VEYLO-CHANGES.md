# Veylo's changes to media_kit_libs_android_video

This is the Android plugin from pub.dev's media_kit_libs_android_video 1.3.8 (MIT).
The Gradle task stages the SHA-256-verified mpv-android 2026-09-17 libmpv, FFmpeg
and C++ runtime for arm64, ARMv7 and x86-64. It extracts only the native Android
helper from each media_kit v1.1.7 JAR. The helper's Java source and Flutter
registration come from the original pub package.
