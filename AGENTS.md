# Working on Veylo

Veylo is one all-Rust app (`apps/veylo`: egui + eframe, a single window, no web view) for Android, Android TV, Windows, macOS and Linux, on top of `crates/veylo-player` (the player), `crates/core` (data/network core) and `crates/media-proxy`. Start with [README.md](README.md).

## Where to work

- `apps/veylo/src/`: `lib.rs` (entry, flags), `app.rs` and `app/view/` for the screens (`chrome.rs` navigation and update pill, `stage.rs` hero, `discovery.rs` Home and Picks, `details.rs` title page, `collection.rs` Library and Settings, `search.rs`, `motion.rs` one page into the next, `lights.rs` the dark room a film opens in, `prints.rs` the moments told in it, `tvnav.rs` remote focus), `glass.rs` shared controls, `player.rs` and `player/` for the player screen, `playback/` for playback orchestration, `presenter.rs` for the picture, `backend/` for core access (`sources.rs` Play's choice, `release.rs` what the names of a release say, `decodes.rs` what this device plays, `metadata.rs` TMDB/BetterPosters/TVmaze, `answers.rs` what they said, kept on disk, `ratings.rs` whose rating is right, `store.rs` settings and saved state, `subtitles.rs`, `account.rs`, `local.rs` a title's name, words and poster in Italian, `people.rs` a person's page, `trail.rs` the small frames a film leaves behind), `atlas.rs` and `atlas/` (the index inside the app: titles in two languages, people, genres, what a title is like), `lang.rs` (English or Italian), `app/finder.rs` and `app/places.rs` (what Search answers, and a genre's or a person's page), `app/going.rs` (what Continue watching holds) and `app/recall.rs` (what who comes back to a film is told), `picks_rules.rs` and `brain.rs` for Picks, `updater.rs`, `instance.rs` (one copy per data folder), `android.rs`.
- `apps/veylo/android/`: manifest template, resources and the Java classes (sign-in, in-app update, activity); `tools/native/apk.sh` builds the APK without Gradle. `apps/veylo/FLUTTER-SPEC.md` and `PROGRAMME.md` define the look.
- `crates/veylo-player/`: demuxers, hardware and audio decoders, `decoders.rs` (what a device decodes), `stills/` (the frames to seek by: key pictures of H.264 and HEVC by our own decoders; `examples/stills.rs` writes them out to compare with another decoder's), subtitles, renderers. `crates/core/`: addon protocol, SQLite/history, recommendations, subtitles. `crates/media-proxy/`: source checks before Play. `crates/http/`: every HTTP client (rustls, ring, Mozilla roots; clippy refuses others). `crates/picture-check/`: CI's colour-bar picture test.
- `crates/lang/`: the `tr!` and `word!` macros.
- `tools/`: `release.sh` and `native/` (packaging and package checks), `ci/` (launch checks, UI walk, privacy gate), `picks-ai/`, `licenses/`, `atlas/` (`fetch.py`, the inside model over the plots and `build.py` make `apps/veylo/assets/atlas.bin`, see the head of `build.py`; run them now and then so new titles are in it). `licenses/`: the licence set every package carries. `branding/`: logo sources.

## Change rules

1. Preserve pre-existing changes. Keep library/history migrations and provider URLs compatible. Use isolated temporary stores for tests, never the owner's database.
2. Never log or commit a configured addon URL, API key, token or full authenticated request.
3. UI copy is English and Italian, in one line of code: `tr!("Play {name}")` (or `word!` for a constant, said with `lang::say`), with its Italian in `apps/veylo/lang/it.txt` (`it.words.txt` for genres, languages and other single words). A line without Italian does not compile. Names used as keys (shelves, genres, settings) stay English and are `say`-ed when drawn. Provider strings stay verbatim; a title is shown by `Media::title()`, never by its `name`. Credentials are masked by default.
4. Delete files only after tracing their references. Preserve licences and reproducible build inputs.
5. The installed identity never changes: release file names, Android package `dev.veylo.dx` with its launcher alias and signing key, `veylo-dx.exe`, the `veylo-dx` data folders. Installed copies update in place only while these stay the same.

## Verify

`cargo test --workspace` and `cargo clippy --workspace --all-targets` in the root: one workspace (one `Cargo.lock`, one `target/`) holds the app, the player and the core crates; the player's feature variants are `-p veylo-player --no-default-features [--features wgpu-render]`. Look at real pixels before calling UI work done: `. apps/veylo/tools/review-env.sh` (private display, isolated store). For device work, select a serial through `VEYLO_ADB_SERIAL`; do not hardcode a wireless-debugging address.

## Host filesystem caveat

On this host atomic new-file writers can leave broken `.l2s` links. Create files using direct Python `open(path, 'w')` or shell redirection.
