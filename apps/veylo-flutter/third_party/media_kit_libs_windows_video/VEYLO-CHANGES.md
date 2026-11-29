# Veylo's changes to media_kit_libs_windows_video

This is the Windows plugin from pub.dev's media_kit_libs_windows_video 1.0.11
(MIT). Its CMake build downloads the official v0.42.0 LGPL x86-64 libmpv ZIP,
checks SHA-256, and extracts the DLL and headers. For MSVC it generates a native
import library from the DLL's exports. ANGLE remains at 1.0.1, with SHA-256
verification.
