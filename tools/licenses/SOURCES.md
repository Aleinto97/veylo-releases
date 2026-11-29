# Corresponding source for Veylo's (L)GPL libraries

This archive comes with a Veylo release. It holds the source of the GPL- and LGPL-licensed
libraries in that release's Windows and Android builds, and the scripts that built them. Linux
releases ship none (they use the system's libmpv); macOS releases carry Homebrew's recipes.

| Platform | Prebuilt libraries | Build scripts | Sources here |
|---|---|---|---|
| Android | mpv-android release 2026-09-17 (`app-default-<abi>-release.apk`, `lib/<abi>/*.so`), libmediakitandroidhelper.so from media-kit/libmpv-android-video-build v1.1.7 | `mpv-android-2026-09-17.tar.gz` (`buildscripts/include/depinfo.sh` pins the versioned dependencies) | mpv `0b7ed670f7`, FFmpeg `094a2f8a2a`, libplacebo `3330a515d6`, FriBidi 1.0.16 |
| Windows | mpv v0.42.0 official release (`libmpv-v0.42.0-x86_64-w64-mingw32-lgpl.zip`) | `FFmpeg-Builds-c63bb308a1de656b425c132a8102f8fd5389afc5.tar.gz` (BtbN/FFmpeg-Builds' win64-lgpl image; `scripts.d` pins every library) | mpv v0.42.0, FFmpeg `baa68e68b3`, libplacebo v7.387.0 |
| macOS | Homebrew's mpv bottle and every library it loads | each formula's recipe (`.rb`, with its source URL and SHA-256) in `Veylo.app/Contents/Resources/licenses/homebrew` | the recipes' source URLs |

Licences as built: on Windows mpv is built with `-Dgpl=false` (LGPL-2.1-or-later) and FFmpeg
with `--enable-version3` and no GPL parts (LGPL-3.0-or-later). On Android mpv is a GPL build
(GPL-2.0-or-later) and FFmpeg is configured with `--enable-gpl --enable-version3`
(GPL-3.0-or-later); Homebrew's mpv and FFmpeg are GPL builds too. `MANIFEST.txt` lists every
file with its SHA-256 and where it came from; `NATIVE-LIBRARIES.txt` lists every library in
each build and its licence.

To use your own build, replace the library in the installed app: `lib/<abi>/libmpv.so` (and
its `libav*`/`libsw*` libraries) in the APK (re-sign it with your own key), `libmpv-2.dll`
beside `veylo-dx.exe`, or `libmpv.2.dylib` and its libraries in `Veylo.app/Contents/Frameworks`.
Questions or a request for this source: open an issue at
https://github.com/Aleinto97/veylo-releases/issues.
