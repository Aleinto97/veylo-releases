# Third-Party Licences & Notices

Veylo's own source code is licensed under the MIT License (`LICENSE`). This file lists what the
Veylo 0.14.0 releases (the Flutter app, `apps/veylo-flutter`) ship besides it, per platform.
Every release file carries the full licence texts in a `licenses/` folder (on Android:
`assets/licenses/` inside the APK); they are also shown in the app's licence page. The source is
`apps/veylo-flutter/assets/licenses/` (its `INDEX.txt` lists the files).

## Video playback: libmpv and FFmpeg (LGPL)

Veylo plays video through [media_kit](https://github.com/media-kit/media-kit) and the prebuilt
libmpv/FFmpeg libraries of its `media_kit_libs_*_video` packages (versions pinned by
`apps/veylo-flutter/pubspec.lock`). We checked the exact archives the build downloads (their
embedded build configuration): **all of them are built without GPL parts**, mpv with
`-Dgpl=false` (LGPL-2.1-or-later) and FFmpeg 6.0 with `--disable-gpl --disable-nonfree
--enable-version3` (LGPL-3.0-or-later). No GPL code is shipped, so Veylo's releases stay under
Veylo's MIT licence with these LGPL libraries beside it.

| Platform | Component | Version / tag | Pinned by | Licence | Source |
|---|---|---|---|---|---|
| Android (arm64, armv7) | libmpv + FFmpeg (`libmpv.so`), media_kit `libmediakitandroidhelper.so` | libmpv-android-video-build **v1.1.7**, flavour `default` (`default-<abi>.jar`, MD5 `83df25b6…` arm64 / `22e21526…` armv7); mpv `78d43740f5` (v0.36.0+549), FFmpeg n6.0 | media_kit_libs_android_video 1.3.8 | LGPL-3.0-or-later (FFmpeg), LGPL-2.1-or-later (mpv); helper MIT | https://github.com/media-kit/libmpv-android-video-build/tree/v1.1.7 |
| Windows x64 | libmpv + FFmpeg (`libmpv-2.dll`) | libmpv-win32-video-build **2023-09-24** (`mpv-dev-x86_64-20230924-git-652a1dd.7z`, MD5 `a832ef24b3a6ff97cd2560b5b9d04cd8`); mpv `652a1dd907`, FFmpeg n6.0 | media_kit_libs_windows_video 1.0.11 | LGPL-3.0-or-later / LGPL-2.1-or-later | https://github.com/media-kit/libmpv-win32-video-build/releases/tag/2023-09-24 |
| Windows x64 | ANGLE (`libEGL.dll`, `libGLESv2.dll`), SwiftShader (`vk_swiftshader.dll`), Vulkan loader (`vulkan-1.dll`), zlib (`zlib.dll`), `d3dcompiler_47.dll` | flutter-windows-ANGLE-OpenGL-ES **v1.0.1** (`ANGLE.7z`, MD5 `e866f13e8d552348058afaafe869b1ed`) | media_kit_libs_windows_video 1.0.11 | BSD-3-Clause (ANGLE), Apache-2.0 (SwiftShader, Vulkan loader), zlib, Microsoft redistributable (d3dcompiler) | https://github.com/alexmercerind/flutter-windows-ANGLE-OpenGL-ES/releases/tag/v1.0.1 |
| macOS arm64 | libmpv + FFmpeg + libass, FreeType, FriBidi, HarfBuzz, dav1d, Mbed TLS, libpng, uchardet, libxml2 (frameworks) | libmpv-darwin-build **v0.6.0** (`libmpv-xcframeworks_v0.6.0_macos-universal-video-default.tar.gz`, SHA-256 `84d2ad98e046e82c6dc34d8547d76c2afeaee89c0f53032773be8985c95536d6`); mpv 0.36.0, FFmpeg 6.0 | media_kit_libs_macos_video 1.1.4 | LGPL-3.0-or-later / LGPL-2.1-or-later; others permissive | https://github.com/media-kit/libmpv-darwin-build/releases/tag/v0.6.0 |
| Linux | none: the system's libmpv (`libmpv2` / `mpv-libs`) | your distribution's | — | — | — |

`licenses/NATIVE-LIBRARIES.txt` lists every library built into each of these, with its licence
text, and the LGPL texts are in `COPYING.LGPLv3` (with `COPYING.GPLv3`, which it extends) and
`COPYING.LGPLv2.1`.

**Replacing the libraries (LGPL).** You may replace libmpv/FFmpeg with your own build of the same
or modified source and Veylo will use it: they are separate shared libraries
(`lib/<abi>/libmpv.so` in the APK, which you then re-sign; `libmpv-2.dll` next to
`veylo-dx.exe`; the frameworks in `Veylo.app/Contents/Frameworks`). Veylo places no technical or
licence restriction on doing so.

**Corresponding source.** Every release has a `veylo-<version>-third-party-sources.tar.gz` asset
with the exact upstream source of mpv, FFmpeg and the LGPL libraries built into them (FriBidi,
uchardet), plus media_kit's build scripts that produced the prebuilt libraries, each checked
against the SHA-256 in `tools/licenses/third-party-sources.txt`. We will also provide the same
source on request, for at least three years after the release that shipped it: open an issue at
https://github.com/Aleinto97/veylo-releases/issues.

## Native components on every platform

| Component | Version | Licence | Where | Source |
|---|---|---|---|---|
| Flutter engine and framework, every Dart package | Flutter 3.50.1; packages in `pubspec.lock` | BSD-3-Clause and others | the app | Flutter writes all their notices to `flutter_assets/NOTICES.Z`, shown in the in-app licence page |
| media_kit, media_kit_video (vendored with Veylo's changes, `apps/veylo-flutter/third_party/media_kit_video/VEYLO-CHANGES.md`) | 1.2.6 / 1.3.1 | MIT | the app | https://github.com/media-kit/media-kit |
| Veylo's Rust backend dependencies (`libveylo_bridge`) | `apps/veylo-flutter/rust/Cargo.lock` | MIT, Apache-2.0, ISC, BSD-3-Clause, Unicode-3.0, CDLA-Permissive-2.0 | the app | `licenses/THIRD_PARTY_RUST.html` (generated by `tools/licenses/rust-notices.sh` with cargo-about) |
| ONNX Runtime | 1.22.0 | MIT (its `ThirdPartyNotices.txt` travels beside it) | `picks-ai/runtime/` | https://github.com/microsoft/onnxruntime |
| bge-small-en-v1.5 (INT8 ONNX export) | revision `ea104dacec62c0de699686887e3f920caeb4f3e3` | MIT (BAAI) | `picks-ai/` | https://huggingface.co/Xenova/bge-small-en-v1.5 |
| Mozilla CA certificate bundle (`assets/tls/cacert.pem`, curl's extract) | certificate data of 2026-08-13 | MPL-2.0 (`licenses/MPL-2.0.txt`) | the app | https://curl.se/docs/caextract.html |
| Outfit, Inter (fonts) | Outfit 2021, Inter 2020 | SIL Open Font License 1.1 (`licenses/OFL.txt`) | the app | https://github.com/Outfitio/Outfit-Fonts, https://github.com/rsms/inter |
| Lucide icons (generated into `lib/widgets/veylo_icons.g.dart` from `apps/veylo-dx/src/icons.rs`) | — | ISC; icons from Feather MIT (`licenses/LUCIDE-ISC.txt`) | the app | https://lucide.dev |

## Windows only

| Component | Licence | Notice |
|---|---|---|
| Microsoft Visual C++ runtime (`msvcp140.dll`, `vcruntime140.dll`, `vcruntime140_1.dll`), copied from the redistributable folder of the Visual Studio that built the release (`VCToolsRedistDir`) | Microsoft Software License Terms (distributable code) | `licenses/Microsoft-VC-Redist-License.rtf`; © Microsoft Corporation |
| ONNX Runtime's own copy of the VC++ runtime (`picks-ai/runtime/`), from Microsoft's VC++ 2022 redistributable | same | `picks-ai/runtime/Microsoft-VC-Redist-License.rtf` |

## Android only

- AndroidX Credentials, Google Identity (Google ID) and Google Play services code scanner
  libraries: Apache-2.0 (`licenses/APACHE-2.0.txt`) and the Android SDK licence terms; Flutter's
  Android embedding: BSD-3-Clause (in `NOTICES.Z`).

The Flutter APK does not contain the Media3 FFmpeg audio extension (`tools/media3-ffmpeg/`); that
was the DX app's.

## Metadata & artwork attributions

- **TVmaze**: series metadata and air schedules, CC BY-SA 4.0. https://www.tvmaze.com/
- **Wikidata & Wikimedia Commons**: open metadata and franchise links under CC0; images under
  their authors' licences. https://www.wikidata.org/
- **Wikipedia**: person biographies via the Wikipedia REST API, CC BY-SA 4.0.
  https://www.wikipedia.org/
- **TMDB**: images from TMDB's image server via the keyless ElfHosted TMDB add-on. This product
  uses the TMDB API but is not endorsed or certified by TMDB.
- **TheTVDB, AniList, Kitsu, Metahub, BetterPosters**: artwork and ids from their public endpoints.
- **YouTube**: trailer thumbnails; trailers open on YouTube itself.
