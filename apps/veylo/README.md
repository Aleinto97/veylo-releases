# Veylo native

The app uses Rust for the interface, input handling, recommendations, playback orchestration and GPU rendering. The interface (egui) and the video share one native window and one GPU renderer. There is no browser engine or external player process. This is the Veylo that is released for Android, Android TV, Windows, macOS and Linux; it replaced the earlier Flutter and Dioxus clients and keeps their data format and installed identity, so installed copies update in place.

## Run

From this directory, with a recent stable Rust toolchain, run

```sh
cargo run --release --locked
```

Open a local film by dropping it onto the window, entering its path in Settings, or supplying its path as the first argument. For a reproducible picture test, run

```sh
cargo run --release --locked -- assets/colour-bars.mp4
```

On Linux it needs a working X11 or Wayland session. The renderer needs a graphics driver with Direct3D 12, Metal or OpenGL 3.3 / ES 3 (see Rendering). On Linux, VA-API and an accessible render node enable hardware decoding. No codec library is needed: where the hardware does not decode MPEG-1, MPEG-2, MPEG-4 (DivX, Xvid), VC-1 (Windows Media Video 9), H.264, HEVC, VP8, VP9 or AV1, Veylo does it itself. The application keeps the earlier clients' data format and location (the `veylo-dx` folders). Set VEYLO_DX_DATA to a new directory before launch for a separate library.

## Find a film

The [programme design notes](PROGRAMME.md) describe the look (it follows the Flutter client), the controls and the preview settings.


- Home opens on tonight's four films: pick one from the tray of posters beside the picture, and pick it again to see its page. Continue watching and every catalog follow as shelves.
- Picks learns from likes, dislikes and watch history. More like leads from a liked film to those that are about the same. Filter with the pills under the picture: known runtimes under two hours, films before 2000, or picks outside the top ten of each catalog.
- Search accepts a title or, in Vibe mode, a description in English or Italian, answered out of the index inside the app: "a chess prodigy", "qualcosa come Arrival", "a western under two hours", "un musical degli anni 50" (length, years, film or series are taken at their word). The runtime control in Picks applies a strict filter.
- A film page shows the film's own title logo, cast portraits with character names, crew, critics' scores (IMDb, Tomatometer, Metascore), certificate, trailers and its collection. This comes from keyless public sources (BetterPosters, TVmaze, ElfHosted's TMDB mirror, Wikidata, Metahub); no API key or sign-in is needed.
- Save, like, dismiss or mark titles watched. Revisit those decisions in Library. Trailers and clips from YouTube play inside the app (`src/youtube.rs`), with the browser as the way out when one will not. A title's Sources menu lists matching direct streams from installed providers. No streaming credentials are bundled. Add a provider in Settings to use online playback or downloads.

## Playback

Hardware decoding is enabled by default. The player requests VA-API on Linux, Media Foundation on Windows, VideoToolbox on macOS and MediaCodec on Android. Codec and profile support depend on the device; Play asks it first (`src/backend/decodes.rs`). Software decoding handles streams the hardware does not, and takes over when the hardware's fails: MPEG-1, MPEG-2, MPEG-4 (DivX, Xvid), H.264, HEVC, VP8, VP9 and AV1 by Veylo's own decoders (`crates/veylo-player/src/swdec/`), other formats by installed libraries. The shader handles scaling, color conversion and HDR tone mapping to SDR. On a display that shows HDR (Android HDR10/HLG panels, Windows in HDR mode, macOS EDR screens) HDR videos leave as HDR, with no setting to turn on; Dolby Vision Profile 5 is converted to HDR10 where the device cannot show Dolby Vision itself.

## Rendering

The interface and the picture are drawn by the GPU on every platform. The window is Veylo's own (`crates/window`) everywhere but on macOS, where it is eframe's, with one of two renderers (`src/gpu.rs`):

| Platform | Default | Picture path |
| --- | --- | --- |
| Windows | Direct3D 11 | a layer of its own under the interface: the decoder's textures drawn in place, HDR10 when the display is in HDR; planes that a decoder on the processor made are uploaded |
| Linux, Wayland and X11 | OpenGL (EGL) | VA-API pictures imported in place (DMA-BUF, no copy) |
| macOS | wgpu on Metal | a system video layer under the interface shows VideoToolbox's pixel buffers, HDR where the screen has headroom; what it cannot take is drawn on Metal from the same memory. OpenGL as the fallback |
| Android, Android TV | OpenGL ES (EGL) | the display's own video layer under the interface, or MediaCodec pictures imported in place (hardware buffers, no copy) |
| LG televisions | OpenGL ES (SDL2) | the television's media pipeline decodes and shows the film under the interface |

On macOS the other renderer opens in the same process if the default one cannot start; `VEYLO_RENDERER=wgpu|gl|auto` forces one there, and wgpu's own `WGPU_BACKEND`, `WGPU_ADAPTER_NAME` and `WGPU_POWER_PREF` work as documented by wgpu. On a Windows computer without graphics the processor draws (WARP). Only when the GPU refuses the video pipeline are pictures converted on the CPU (at most 1920 pixels wide); the app says so on stderr. `VEYLO_PROFILE=1` prints the adapter in use and how many times the interface was redrawn (an idle window is not redrawn). `VEYLO_OWN_FRAME=1` shows Veylo's own title bar on a Wayland desktop that would draw one (GNOME's does not).

`VEYLO_PICTURE_TEST=<out.png>` with the colour-bar clip has the renderer read back its own frame, measures the six bars and exits 0 when the colours are right; CI runs it on every desktop platform (`tools/ci/picture-test.sh`).

| Shortcut | Action |
| --- | --- |
| Ctrl/Cmd + K or / | Search |
| Left / right | Browse the spotlight or seek ten seconds |
| Space | Pause or resume |
| M / C | Mute or cycle subtitles |
| F | Toggle full screen |
| I | Show decoder and frame counts |
| Escape | Close the current view or cancel a source lookup |
| Down (nothing focused) | Give focus to Play; arrows then move between controls |
| Tab | Navigation first, then the page; the focused control scrolls into view |
| Page Up / Page Down | Turn the page |
| Play / Pause, Stop, Next, Previous (media keys) | The player; on Android from headphones and a watch as well |
| Arrows on a television (`VEYLO_TV=1`) | Move between controls and section names; the page follows; Escape returns to where a film was opened |

## Verify

```sh
cargo test --locked
cargo clippy --locked --all-targets
cargo run --release --locked -- --self-test --require-hardware
```

The hardware check requires the SDR H.264 sample to decode on hardware. The separate High 10 sample verifies PQ and BT.2020 metadata and may use software. Both run from temporary files without opening the library. The color bars fixture was made by encoding 180 seconds from the repository's picture-check Y4M generator using libx264 baseline, a ten-frame keyframe interval, and MP4 fast start.

For Android the native library exports android_main for NativeActivity; `tools/native/apk.sh` (through `tools/release.sh`) packs it with the manifest, resources and Java classes in `android/` into the APK without Gradle. Check the Rust side with the Android NDK using cargo clippy --locked --lib --target aarch64-linux-android. A target check does not exercise a physical device.
