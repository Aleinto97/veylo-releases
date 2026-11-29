# Corresponding source for Veylo's LGPL libraries

This archive comes with a Veylo release. It holds the source of the LGPL-licensed libraries in
that release's Windows, macOS and Android builds, and the scripts that built them. Linux
releases ship none (they use the system's libmpv).

| Platform | Prebuilt libraries (media_kit) | Build scripts | Sources here |
|---|---|---|---|
| Android | `libmpv-android-video-build` v1.1.7, flavour "default" (`default-<abi>.jar`) | `libmpv-android-video-build-v1.1.7.tar.gz` (`buildscripts/include/depinfo.sh` pins every dependency) | mpv `78d43740f5`, FFmpeg 6.0, FriBidi 1.0.12 |
| Windows | `libmpv-win32-video-build` 2023-09-24 (`mpv-dev-x86_64-20230924-git-652a1dd.7z`) | `libmpv-win32-video-build-2023-09-24-scripts.tar.gz` (the repository on that day: shinchiro/mpv-winbuild-cmake packages) | mpv `652a1dd907`, FFmpeg 6.0 (n6.0). Its other dependencies were taken from their upstream repositories by those scripts on 2023-09-24. |
| macOS | `libmpv-darwin-build` v0.6.0 (`libmpv-xcframeworks_v0.6.0_macos-universal-video-default`) | `libmpv-darwin-build-v0.6.0.tar.gz` (`downloads.lock` pins every dependency) | mpv 0.36.0, FFmpeg 6.0, FriBidi 1.0.13, uchardet 0.0.8 |

All are built without GPL-only parts: mpv with `-Dgpl=false` (LGPL-2.1-or-later), FFmpeg with
`--disable-gpl --disable-nonfree --enable-version3` (LGPL-3.0-or-later). `MANIFEST.txt` lists
every file with its SHA-256 and where it came from; `NATIVE-LIBRARIES.txt` lists every library
in each build and its licence.

To use your own build, replace the library in the installed app: `lib/<abi>/libmpv.so` in the
APK (re-sign it with your own key), `libmpv-2.dll` beside `veylo-dx.exe`, or the frameworks in
`Veylo.app/Contents/Frameworks`. Questions or a request for this source: open an issue at
https://github.com/Aleinto97/veylo-releases/issues.
