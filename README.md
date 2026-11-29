<p align="center">
  <img src="branding/veylo-icon.png" width="96" alt="Veylo">
</p>

<h1 align="center">Veylo</h1>

<p align="center">
  <strong>A fast, quiet media client for Android, Android TV, Windows, macOS, and Linux.</strong><br>
  A Flutter app over an all-Rust backend, with native <code>libmpv</code> HDR playback, on-device AI recommendations, offline downloads, and end-to-end encrypted sync.
</p>

<p align="center">
  <a href="https://github.com/Aleinto97/veylo-releases/releases/latest"><img src="https://img.shields.io/github/v/release/Aleinto97/veylo-releases?style=flat-square&color=111111" alt="Latest release"></a>
  <a href="https://github.com/Aleinto97/veylo-releases/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/Aleinto97/veylo-releases/ci.yml?branch=main&style=flat-square&label=CI" alt="CI"></a>
  <a href="https://github.com/Aleinto97/veylo-releases/actions/workflows/release.yml"><img src="https://img.shields.io/github/actions/workflow/status/Aleinto97/veylo-releases/release.yml?branch=main&style=flat-square&label=Release" alt="Release"></a>
  <img src="https://img.shields.io/badge/license-MIT-blue?style=flat-square" alt="MIT License">
</p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#highlights">Highlights</a> ·
  <a href="#building-from-source">Build from Source</a> ·
  <a href="#testing--verification">Testing</a> ·
  <a href="PRIVACY.md">Privacy</a>
</p>

---

## Install

Every installer downloads the latest signed/checksummed release from GitHub, verifies `SHA256SUMS.txt` before touching disk, and requires **no root or admin rights**.

### Linux (`x86_64` & `ARM64`)

Paste this line in your terminal:

```sh
curl -fsSL https://raw.githubusercontent.com/Aleinto97/veylo-releases/main/install.sh | sh
```

* **What it installs:** self-contained bundle in `~/.local/lib/veylo` (including the Picks AI model and ONNX Runtime), CLI symlink at `~/.local/bin/veylo`, desktop launcher entry + icons, and `stremio://` / `veylo://` protocol handlers.
* **Runtime libraries:** requires the system's `libmpv` and GTK 3 (the installer checks `ldd` and tells you if anything is missing):
  * **Arch / Omarchy / CachyOS:** `sudo pacman -S mpv gtk3`
  * **Ubuntu / Debian:** `sudo apt install libmpv2 libgtk-3-0`
  * **Fedora:** `sudo dnf install mpv-libs gtk3`
* **Update / Uninstall:** use the in-app **Update** button or re-run the command above. To uninstall: `rm -rf ~/.local/lib/veylo ~/.local/bin/veylo ~/.local/share/applications/veylo.desktop` (your library & settings stay in `~/.local/share/veylo-dx`).

### macOS (Apple Silicon — M1 or later)

Paste this line in Terminal:

```sh
curl -fsSL https://raw.githubusercontent.com/Aleinto97/veylo-releases/main/install.sh | sh
```

* Installs `Veylo.app` into `/Applications` (or `~/Applications` if `/Applications` is not writable) and opens it.
* Update from inside Veylo or by re-running the command. Move `Veylo.app` to the Bin to uninstall; your data stays in `~/Library/Application Support/veylo-dx`.

### Windows 10 / 11 (64-bit)

Paste this line in PowerShell:

```powershell
irm https://raw.githubusercontent.com/Aleinto97/veylo-releases/main/install.ps1 | iex
```

* Installs to `%LOCALAPPDATA%\Programs\Veylo` with Start menu and desktop shortcuts.
* Update from inside Veylo or by re-running the command. Your data lives in `%LOCALAPPDATA%\veylo-dx`.

### Android & Android TV (Android 8+)

| Device | Download |
| --- | --- |
| **Phones, tablets & 64-bit TVs (`arm64-v8a`)** | [veylo-android-arm64.apk](https://github.com/Aleinto97/veylo-releases/releases/latest/download/veylo-android-arm64.apk) |
| **32-bit Android TVs (`armeabi-v7a`)** | [veylo-android-armv7.apk](https://github.com/Aleinto97/veylo-releases/releases/latest/download/veylo-android-armv7.apk) |

Open the APK on your device and allow installation when prompted.

### Coming from an earlier Veylo

Veylo 0.14 is the Flutter app. It replaces the earlier Dioxus app under the same file names, the same Android package (`dev.veylo.dx`) and the same signing key, so the in-app **Update** installs it over your current copy. Your library, history, settings, add-ons and account sign-in carry over: both apps keep them in the same data folder (`veylo-dx`, or the app's private storage on Android). Update rather than uninstall: uninstalling an Android app deletes its data.

### In-App Updates

Veylo checks the latest GitHub release at launch, verifies downloads against `SHA256SUMS.txt` (failing closed if verification fails), and offers a one-click **Update** button on Linux, macOS, Windows, and Android. On Android, the first in-app update asks for "Install unknown apps" permission once.

---

## Highlights

| Area | What Veylo does |
| --- | --- |
| **Native `libmpv` HDR Player** | One mpv player on every platform, drawn by the platform itself under Veylo's controls, so HDR10, HLG and HDR10+ reach an HDR screen as HDR and are tone-mapped on an SDR one. **Android / TV:** a `SurfaceView` that MediaCodec decodes straight into (zero-copy, hardware overlay), switching to mpv's renderer for image subtitles or picture adjustments, and to software decoding for Dolby Vision Profile 5 on screens without Dolby Vision. **Windows:** mpv's Direct3D 11 renderer with the screen's colour space. **macOS:** a Core Animation EDR layer. **Linux:** a 10-bit Wayland subsurface with colour management (`wp_color_management_v1`), or a GL texture on X11. Includes HTTP reconnect resilience, audio and subtitle delay, subtitle styling and online subtitle search, chapters, intro/recap/credits skipping (chapters, IntroDB and AniSkip), an **Up Next** countdown, and per-series audio/subtitle memory. |
| **Smart Autoplay** | Queries add-ons in parallel, inspects container headers (real resolution, HDR/Dolby Vision tier, codec, duration, and main vs. commentary/audio-description tracks), rejects broken, sample and non-video links, respects your screen's HDR capabilities and connection bandwidth, and fails over to the next source when one won't play or holds only part of a film. |
| **Android, Tablet & TV** | Android TV D-pad/remote navigation and Leanback banner (`arm64` + 32-bit `armv7` APKs), audio focus, pause on headphone/Bluetooth disconnect, system media controls, display refresh-rate matching, touch gestures (double-tap `±10s`, brightness/volume swipes), and Picture-in-Picture. |
| **Local AI Picks** | Endless two-card taste duel powered by an on-device INT8 `bge-small-en-v1.5` embedding model (ONNX Runtime, no cloud inference) and online Bayesian preference learning with moods, match reasons, and a live shortlist. |
| **Library & Offline Downloads** | Chronological history, filter tabs (*All, Movies, Series, In progress, Watched, Saved, Downloads*), in-library search, offline downloads with automatic offline playback, and Trakt / IMDb / Veylo JSON watch-history import & export. |
| **End-to-End Encrypted Sync** | Optional account (email, Google, or QR-code pairing between devices) that encrypts watch progress, library, likes, preferences, TMDB key and add-ons on the device with AES-256-GCM under a 256-bit Sync Key that only you hold. |
| **Neutral Add-ons & Privacy** | Ships with no streaming add-ons. Supports one-tap `stremio://` and `veylo://` links, `configurable` manifests, portable add-on bundles, and one-time Stremio collection import. Credentials are masked and never logged; browsing prefetch, diagnostics and crash reports are opt-in. See [PRIVACY.md](PRIVACY.md). |

---

## Repository Layout

| Path | What |
| --- | --- |
| `apps/veylo-flutter/` | The app: Flutter UI (`lib/`), the Rust bridge over the shared backend (`rust/`), and each platform's native video path (`android/`, `windows/runner/`, `macos/Runner/`, `linux/runner/`) |
| `apps/veylo-dx/` | The earlier Dioxus app; its `src/backend/` is the shared Rust backend the Flutter bridge compiles (add-ons, sources, metadata, store, accounts, subtitles) |
| `crates/core/` | Stremio add-on protocol, SQLite library/history/sync store, recommendations, subtitle parser & cache |
| `crates/media-proxy/` | Token-scoped loopback media relay and header-safe stream prober |
| `crates/video-surface/`, `crates/picture-check/` | The Dioxus app's desktop video surfaces and CI's colour-bar picture test |
| `tools/` | `release.sh` (release builds), `picks-ai/fetch.py`, `licenses/`, and CI launch checks (`tools/ci/`) |
| `branding/` | App icon and Android TV banner sources |

---

## Building from Source

Requires Flutter 3.50, Rust, and Python 3. The app loads its Rust backend (`libveylo_bridge`) from `apps/veylo-flutter/rust/target/release/`, so build that first.

### Desktop (Linux, Windows, macOS)

```sh
python3 tools/picks-ai/fetch.py linux-x64        # or linux-aarch64, windows-x64, macos-arm64
cd apps/veylo-flutter/rust && cargo build --release && cd ..
flutter run -d linux --release                   # or -d windows, -d macos
```

* **Linux:** GTK 3 and libmpv development packages (Ubuntu/Debian: `libgtk-3-dev libmpv-dev`), plus `wayland-scanner` for the Wayland video path.
* **macOS:** `brew install mpv dylibbundler`; the build bundles Homebrew's libmpv into `Veylo.app`.
* **Windows:** the Rust MSVC toolchain and Visual Studio's C++ workload; the build fetches mpv's official LGPL libmpv.

### Android (`arm64-v8a` / `armeabi-v7a`)

Requires the Android SDK (platform 36, build-tools 36), NDK 28 and JDK 17. `tools/release.sh` builds the Rust bridge for each ABI and the APKs:

```sh
VEYLO_PUBLISH=0 VEYLO_SIGN=0 VEYLO_TARGET=android-arm64 tools/release.sh   # unsigned APK into dist/
```

`VEYLO_PUBLISH=0 tools/release.sh` builds every platform this machine can into `dist/` without publishing.

---

## Testing & Verification

```sh
cd apps/veylo-flutter && flutter analyze && flutter test
cd rust && cargo test && cargo clippy --all-targets -- -D warnings
cargo test --workspace && cargo clippy --workspace --all-targets -- -D warnings   # repository root
```

On every push, GitHub Actions runs:

* **`build-and-test`** and **`flutter-backend-smoke`**: builds on every platform, the bridge's unit tests, and a backend smoke test (real search, title, sources and diagnostics against a throwaway store).
* **`app-runtime`**: the app itself on Linux (X11 and headless Wayland), Windows, macOS, an Android phone emulator and an Android TV emulator. It plays a matrix of test clips (H.264, HEVC, HDR10, HLG, VP9, AV1, MPEG-2, surround audio codecs) through each platform's native video path and reports which path played, time to first frame, and dropped frames.
* **`ci.yml`**: the Dioxus app's tests, self-tests, and packaged install-and-launch checks.

---

## Releases

Releases ship the Flutter app (`apps/veylo-flutter`, over the same Rust backend). Every push to `main` that raises `version` in `apps/veylo-flutter/pubspec.yaml` (kept equal to `apps/veylo-flutter/rust/Cargo.toml`) triggers `.github/workflows/release.yml`, building signed Android (`arm64` + `armv7`), Windows (`x64`), macOS (`arm64`), and Linux (`x64` + `arm64`) packages plus `SHA256SUMS.txt`; it publishes them only after the backend smoke (`flutter-backend.yml`) and an install-and-launch check on every desktop pass. The files keep the DX app's names, Android id (`dev.veylo.dx`) and signing key, so installed DX copies take the Flutter app as their next in-app update and keep their library. `tools/release.sh` runs the same build locally (`VEYLO_PUBLISH=0` builds into `dist/` without publishing; `VEYLO_TARGET=android-armv7` etc. builds one platform) and runs a privacy check ensuring no local paths or API keys appear in release artifacts.

<details>
<summary><strong>How on-device Picks AI works</strong></summary>

* **Local inference**: Runs entirely on the CPU in Rust via ONNX Runtime 1.22.0 with the pinned INT8 `bge-small-en-v1.5` model (MIT, ~34 MB bundled in releases — no Python or runtime downloads).
* **Enrichment & caching**: Synopses are enriched in the background with TMDB keywords (when configured) or Wikidata/TVmaze metadata, cached in bounded local files (`picks-metadata-v1.json`, `picks-embeddings-v1.json`, max 1,024 entries; zero API keys or URLs written).
* **Bayesian taste model (`apps/veylo-dx/src/brain.rs`, shared by the app)**: Projects 384-dim embeddings onto catalog PCA directions combined with genre, type, style, decade, and rating. Online Bayesian logistic regression tracks both lasting taste (likes, finishes, saves, plays) and tonight's session mood, using Thompson sampling so duels balance likely favorites with unexplored directions.
* **Controls**: `←` / `→` keep a card, `S` skips a pair, `N` resets tonight's direction, `?` opens page-specific shortcuts, and **Settings → Learned taste → Start over** resets learned preferences while keeping the model cache.

</details>

---

## Licence

Veylo's source code is licensed under the [MIT License](LICENSE). Releases play video with `libmpv` and FFmpeg, shipped as separate shared libraries you may replace with your own build:

* **Windows:** mpv's official LGPL `libmpv` (mpv built without GPL parts, FFmpeg LGPL-3.0-or-later).
* **Android:** mpv-android's `libmpv` and FFmpeg. These are GPL builds (FFmpeg GPL-3.0-or-later), so the Android app as distributed with them is under the GPL version 3, which Veylo's MIT licence permits.
* **macOS:** Homebrew's `mpv` and its libraries (GPL builds), with each formula's licence and recipe in `Veylo.app/Contents/Resources/licenses/homebrew`.
* **Linux:** no libmpv is shipped; the app uses your system's.

Every release carries all licence texts (`licenses/`, or `assets/licenses/` in the APK, and the in-app licence page) and a `veylo-<version>-third-party-sources.tar.gz` with the exact source of the libraries it ships. Per-platform components, versions and sources: [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md) and [NATIVE-LIBRARIES.txt](apps/veylo-flutter/assets/licenses/NATIVE-LIBRARIES.txt). The **Outfit** and **Inter** fonts are under the [SIL Open Font License 1.1](apps/veylo-dx/assets/fonts/OFL.txt), the icons are **Lucide** (ISC), and the Rust crates' notices are in `apps/veylo-flutter/assets/licenses/THIRD_PARTY_RUST.html` (`tools/licenses/rust-notices.sh`). Metadata comes from keyless public sources (Cinemeta, Kitsu, BetterPosters, ElfHosted, TVmaze, Wikidata, Wikipedia, AniList); trailers open on YouTube itself. See [PRIVACY.md](PRIVACY.md) for what is sent where.
