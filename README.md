<p align="center">
  <img src="branding/veylo-icon.png" width="96" alt="Veylo">
</p>

<h1 align="center">Veylo</h1>

<p align="center">
  <strong>A fast, quiet media client for Android, Android TV, LG televisions, Windows, macOS, and Linux.</strong><br>
  One native Rust app: its own interface, its own player, no web view and no bundled media framework.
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

Every installer downloads the latest release from GitHub, checks that its list of files (`SHA256SUMS.txt`) carries Veylo's signature and that each file is the one on the list before it touches the disk, and requires **no root or admin rights**.

### Linux (`x86_64` & `ARM64`)

Paste this line in your terminal:

```sh
curl -fsSL https://raw.githubusercontent.com/Aleinto97/veylo-releases/main/install.sh | sh
```

* **What it installs:** self-contained bundle in `~/.local/lib/veylo`, CLI symlink at `~/.local/bin/veylo`, desktop launcher entry + icons, and `stremio://` / `veylo://` protocol handlers.
* **Runtime libraries:** glibc 2.39 or newer (Ubuntu 24.04, Debian 13, Fedora 40, Arch) and otherwise only what a desktop already has: a graphics driver, and PipeWire, PulseAudio or ALSA for sound. Video is decoded by your GPU through VA-API, and what the GPU cannot decode by Veylo itself: MPEG-1, MPEG-2, MPEG-4 (DivX, Xvid), VC-1 (Windows Media Video 9), H.264, HEVC, VP8, VP9 and AV1. No codec library is used, and none is shipped.
* **Update / Uninstall:** use the in-app **Update** button or re-run the command above. To uninstall: `rm -rf ~/.local/lib/veylo ~/.local/bin/veylo ~/.local/share/applications/veylo.desktop ~/.local/share/icons/hicolor/*/apps/veylo.*` (your library & settings stay in `~/.local/share/veylo-dx`).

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

### LG televisions (webOS 5 and newer)

LG's store does not carry Veylo, so it is installed through the television's **Developer Mode**: turn that on with LG's app of the same name, then send [veylo-webos.ipk](https://github.com/Aleinto97/veylo-releases/releases/latest/download/veylo-webos.ipk) to the set with LG's `ares-install`. From then on it updates itself.

### Coming from an earlier Veylo

Veylo 0.15 is the native Rust app. It replaces the earlier Flutter app (0.14) and Dioxus app under the same file names, the same Android package (`dev.veylo.dx`) and the same signing key, so the in-app **Update** installs it over your current copy. Your library, history, settings, add-ons and account sign-in carry over: every Veylo keeps them in the same data folder (`veylo-dx`, or the app's private storage on Android). Update rather than uninstall: uninstalling an Android app deletes its data.

### In-App Updates

Veylo checks the latest GitHub release at launch and every few hours while it is open, and offers a one-click **Update** button on Linux, macOS, Windows, and Android. What it downloads must be on the release's signed list, or it is not installed. An update that arrives during a film waits for its end. A television has nothing to press: it fetches a new version while no film is on, and puts it in once you leave Veylo (on Android TV from Android 12 on; an older one asks). On a computer the new version is tried before it takes the old one's place, and the old one comes back if the new one does not start. On Android, televisions included, the first in-app update asks for "Install unknown apps" permission once.

---

## Highlights

| Area | What Veylo does |
| --- | --- |
| **Its own player** | `crates/veylo-player`: files and recordings (MKV, WebM, MP4, MPEG-TS, FLV, WAV) and streams in pieces (HLS, DASH, which follow what your line carries), audio decoding (AAC and HE-AAC, Dolby Digital and Digital Plus, TrueHD, DTS, Opus, FLAC, Vorbis, MP3, PCM) by decoders written here and A/V sync, all in Rust, video decoded by the device's own hardware decoder (VA-API, Media Foundation, VideoToolbox, MediaCodec) and drawn by the GPU inside the app's window, with HDR10 / HLG / Dolby Vision as HDR where the screen shows it and tone mapping where it does not. Seeking shows the film's own frames to choose from, made while it plays by decoders written here and so there at once, and goes on before a line, never in the middle of a word; a step back plays the last lines again with subtitles, which then go by themselves. A film left paused turns into a quiet screen with the time. What fails on the way (a connection, a decoder, a sound device) is replaced while the film goes on. Audio and subtitle tracks (SRT, WebVTT, ASS, TTML, and the pictures of Blu-ray and DVD), online subtitle search (those made for the very file, its release and its frame rate first, and put in step with the film by the times of its own subtitles), audio and subtitle delay, subtitle styling, chapters, playback speed, a sleep timer, intro / recap skipping (chapters, IntroDB and AniSkip), a button for the next episode and an **Up Next** countdown at the end of one, and per-series audio / subtitle memory. |
| **Smart Autoplay** | Queries add-ons in parallel, reads what they offer by name (the title in every name it has, its year, season and episode however they are written; no extras, spin-offs or another country's version), inspects container headers (real resolution, HDR tier, codec, duration, main vs. commentary tracks), rejects broken, sample and non-video links, puts what your device has no decoder for last, respects what your screen can show and what your connection carries (measured with the first file that answers), asks again for a file a debrid service is still fetching, and fails over to the next source when one won't play. **Choose a source** lists everything the add-ons offer as they answer, and says what it doubts. |
| **Android, Tablet & TV** | One APK layout for phones, tablets and Android TV (`arm64` + 32-bit `armv7`): remote-first D-pad navigation with a visible focus ring and a Leanback banner, touch gestures in the player (double-tap seek, brightness and volume swipes), headphone and remote media keys, and Picture-in-Picture. |
| **Search** | Answers every letter, offline first: an index of thirty thousand films and series and the people who made them is inside the app, and the add-ons' catalogs and TMDB (through a keyless add-on) join in. Titles are found by their English, Italian or original name, written wrong or as it sounds ("harry poter", "sofia loren"); an actor or a director shows with their picture and opens a page of what they made, and two of them with what they made together; genres and themes are tiles to press, and words ask for them too ("italian comedy 80s", "thriller with brad pitt"). |
| **English and Italian** | The whole interface, titles, synopses, episode names and posters where they exist, following the system's language or your choice in **Settings → Display**. |
| **Picks** | An endless two-card taste duel over what films are about, as told by Veylo's own small model (8 MB, inside the app, English and Italian; no cloud, nothing to download), with online Bayesian preference learning, moods to tap or describe, match reasons, and a live shortlist. |
| **Search by vibe** | Describe a film ("a tense thriller that happens in one night", "qualcosa come Arrival") and the ones that fit best come out of the 30,000 titles of the index inside the app, at once and offline. |
| **Coming back to a film** | Continue watching shows the very frame a film was left at, and a series that goes on stands there with its next episode. After some days away the last scenes come back like photographs while the film opens, and the last one becomes the film. Whoever fell asleep is asked for the last thing they remember, over several episodes too; what played to nobody is unwatched again. |
| **Library & Offline Downloads** | History, saved titles, in-progress and watched filters, per-episode watched state, offline downloads that stand back while a film needs the line, and the whole watch history as a file, out and in (Veylo JSON, Trakt JSON, IMDb CSV). |
| **End-to-End Encrypted Sync** | Optional account (email, Google, or QR-code pairing between devices) that encrypts watch progress, library, likes, preferences and add-ons on the device with AES-256-GCM under a 256-bit Sync Key that only you hold. Each account's library stays its own on a shared device, and every other device can be signed out at once. |
| **Neutral Add-ons & Privacy** | Ships with no streaming add-ons. Supports one-tap `stremio://` and `veylo://` links, portable add-on bundles, and one-time Stremio collection import. Credentials are masked and never logged. See [PRIVACY.md](PRIVACY.md). |

---

## Repository Layout

Veylo is written from the ground up: window, controls, typefaces, player and every decoder, network, store. The one library taken from others is encryption (rustls, ring and Mozilla's root certificates).

| Path | What |
| --- | --- |
| `apps/veylo/` | The app: the screens (`src/app/`), the player screen (`src/player.rs`, `src/player/`), playback orchestration (`src/playback/`), the data backend (`src/backend/`: add-ons, sources, metadata, store, accounts, subtitles), Picks (`src/brain.rs`, `src/gist.rs`, `src/picks_*.rs`), the self-updater, the Android manifest, resources and the 126 lines of Java Android insists on (`android/`), what the LG package says of itself (`webos/`) and the rules of the account service (`firebase/`) |
| `crates/veylo-player/` | The player: demuxers, bitstream parsers, hardware decoders, our own decoders of MPEG-1, MPEG-2, MPEG-4 (DivX, Xvid), H.264, HEVC, VP8, VP9 and AV1, the stills to seek by, audio decoders and outputs, subtitle rendering, and the GPU renderers |
| `crates/window/` | Our own windows on every system: Wayland and X11, Windows, macOS, Android |
| `crates/ui/` | Our own controls, layout and drawing, which the screens are made of |
| `crates/type/` | Our own typefaces: reading them, setting text of every script in them, drawing their letters, emoji |
| `crates/base/` | What every part needs and the standard library does not have, all our own: JSON, errors, patterns, old encodings, packing, addresses, many things at once, and what we ask of each system |
| `crates/core/` | Stremio add-on protocol, the store of library, history and sync, recommendations, subtitle parser & cache |
| `crates/media-proxy/` | Checks that a source delivers a film before Play opens it, without sending its secrets elsewhere |
| `crates/lang/` | The macros that hold every line of the interface in English and Italian |
| `crates/gist/` | Our own small model of what a text is about: what reads it (no dependencies) and what teaches it (`examples/train/`) |
| `crates/http/` | The HTTP client every crate uses, our own: over rustls with ring and Mozilla's root certificates |
| `crates/picture-check/` | The colour-bar picture test CI runs against a screenshot of the playing app |
| `crates/tools/` | Our own program for everything around the app, run by `tools/do.sh`: it puts the packages together and looks into them, makes the search index from Wikidata and Wikipedia, lays out what the Picks model learns from, cuts the typefaces, and holds the privacy gate |
| `tools/` | `release.sh` and `native/` (packages for every platform), `licenses/`, `ci/` (launch checks, UI walk, updates end to end) |
| `licenses/` | The licence texts every package carries |
| `branding/` | App icon and Android TV banner sources |

---

## Building from Source

Requires a recent stable Rust toolchain, and nothing else that is not named below.

### Desktop (Linux, Windows, macOS)

```sh
cd apps/veylo && cargo run --release --locked
```

* **Linux:** a C compiler's linker (Ubuntu/Debian: `build-essential`).
* **Windows:** the Rust MSVC toolchain and Visual Studio's C++ build tools.
* **macOS:** Xcode's command line tools.

`cargo run --release --locked -- assets/colour-bars.mp4` opens the player on a test picture; `VEYLO_DX_DATA=<folder>` runs against a separate, empty library.

### Android (`arm64-v8a` / `armeabi-v7a`)

Requires the Android SDK (platform 36, build-tools 36), NDK 28 and JDK 17. There is no Gradle project: `tools/native/apk.sh` compiles the Rust library, four small Java classes and the resources, and assembles the APK.

```sh
VEYLO_PUBLISH=0 VEYLO_SIGN=0 VEYLO_TARGET=android-arm64 tools/release.sh   # unsigned APK into dist/
```

`VEYLO_PUBLISH=0 tools/release.sh` builds every platform this machine can into `dist/` without publishing.

---

## Testing & Verification

```sh
# One workspace from the repository root: the app, the player and the core crates.
cargo test --workspace --locked && cargo clippy --workspace --all-targets --locked -- -D warnings
```

GitHub Actions (`.github/workflows/ci.yml`) runs on every pull request and every push to `main`, only for what a change touches:

* **First signal in minutes:** formatting, a privacy gate (no local paths, private addresses or keys in tracked files), clippy with warnings denied and the unit tests of every crate, plus a font coverage test (every character the interface can draw exists in the bundled fonts).
* **Every platform compiles and tests itself:** Windows and macOS run the app's clippy and tests natively; Android `arm64` and 32-bit `armv7` are checked with clippy, the player's and the core's tests also run in 32 bits; the LG build plays whole films against a stand-in for the television's pipeline.
* **The package is the product:** each platform's package is built by `tools/release.sh`, installed with the real installer, and the *installed* copy is started; it must stay up, log no panic, play colour bars that a screenshot check recognises, and pass a scripted walk through every screen that fails on a black, frozen or endlessly repainting screen. The in-app update is run whole against a release served on the machine itself: a good one, one with a wrong signature, one that does not start.
* **Android:** the APK is started on a phone emulator and an Android TV emulator through its launcher entries, and must install over the previous build with its data intact; the release APKs must be able to replace the published ones (same package, same signer, higher version code). The television has to find a made-up release by itself, leave Veylo alone while it is open, and be the new version once it is left.

---

## Releases

Every push to `main` that raises `version` in `apps/veylo/Cargo.toml` (`tools/bump-version.sh <version>`) triggers `.github/workflows/release.yml`: signed Android (`arm64` + `armv7`), Windows (`x64`), macOS (`arm64`), Linux (`x64` + `arm64`) and LG (`veylo-webos.ipk`) packages plus `SHA256SUMS.txt` and its signature `SHA256SUMS.txt.sig`, built in parallel. It publishes only after the CI above and an install-and-launch check of every package pass. The files keep the names, the Android id (`dev.veylo.dx`) and the signing key of every earlier Veylo, so installed copies take a new release as their next in-app update and keep their library. `tools/release.sh` runs the same build locally and checks each package before it is written: its exact file list, the libraries it links, and that no local path or key is inside it.

<details>
<summary><strong>How Picks works</strong></summary>

* **Our own model (`crates/gist`, `apps/veylo/assets/gist.bin`)**: a table with a row of 256 numbers for each of 50,000 English and Italian words. A text is the sum of its words' rows, and what is about alike points the same way; reading one takes microseconds and no library, on every device alike. The 30,600 titles of the search index have their rows in it, made from more than the few sentences an add-on tells of them. It was taught on a laptop in a few minutes: by the plots of both Wikipedias, by the themes films are filed under, by what readers go on to, and by an older open model (bge-small-en-v1.5, 34 MB) that it has replaced. On 3,400 films it had not learned from, and 138 descriptions, it does better than that one in English (0.27 against 0.23 of a full mark; 0.31 where the index knows the title) and in Italian (0.24 against 0.04), and it learns a taste from fewer likes.
* **Nothing to wait for or keep**: titles are read when they are needed. Only what an add-on's description said of a voted title that the index lacks is written down with the vote; no API keys or URLs are. Nothing is looked up online for this.
* **Bayesian taste model (`apps/veylo/src/brain.rs`)**: Sees each title along the 96 directions in which titles differ the most, together with its genre, type, style, decade and rating. Online Bayesian logistic regression tracks both lasting taste (likes, finishes, saves, plays) and tonight's moods and votes; every launch and every **New night** starts a fresh night from the lasting taste. The pool is ranked again after each vote: the film you keep stays, and the best one not shown yet stands against it.
* **Controls**: `←` / `→` keep a card, `S` skips a pair, `N` drops both, `?` opens page-specific shortcuts, and **Settings → Learned taste → Start over** resets learned preferences.

</details>

---

## Licence

Veylo's source code is licensed under the [MIT License](LICENSE). Releases contain no libmpv, FFmpeg or other GPL / LGPL code: video is decoded by the operating system's own decoders or by Veylo's Rust code, and everything else is that code and its crates.

Every release carries all licence texts (`licenses/`, or `assets/licenses/` in the APK, and the in-app licence page). Components, versions and sources: [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md). The **Outfit** and **Inter** fonts are under the [SIL Open Font License 1.1](licenses/Inter-OFL.txt), the icons are **Lucide** (ISC), and the Rust crates' notices are in `licenses/THIRD_PARTY_RUST.html` (`tools/licenses/rust-notices.sh`). Metadata comes from keyless public sources (Cinemeta, Kitsu, BetterPosters, ElfHosted, TVmaze, Wikidata, Wikipedia, AniList). See [PRIVACY.md](PRIVACY.md) for what is sent where.
