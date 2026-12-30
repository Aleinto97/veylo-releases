# RustMedia core

`rustmedia_core::Core::open(data_dir)` opens the store of a folder (see [The store](#the-store)); a new one begins with the built-in Cinemeta/Kitsu **descriptors**. It makes no network requests. `Core` is cloneable, `Send + Sync`; `execute(Value)` is async and must run on a Tokio runtime. It returns a `Result<Value>` (`veylo_base::error`); transport errors deliberately omit configured URLs. The store is never held across an await.

## JSON protocol

Requests are objects with `op` and the fields below. Unknown response/stream fields are retained unless explicitly noted. Types and IDs are raw Stremio strings, not inferred from names.

| Operation | Request fields | Response |
|---|---|---|
| `addons` | — | `{addons:[manifest + manifest_url]}` |
| `install_addon` | `url`, optional `allow_http` | Manifest descriptor directly |
| `remove_addon` | `url` | `{removed:bool}` |
| `refresh_addons` | `skip?:[hosts]` | `{addons:[...],results:[{addon,error?}]}`; independent failures retain old descriptors; removed/reinstalled generations ignore stale responses |
| `catalog` | `addon_url,type,id,extra?:object,force?:bool` | `{metas:[],cached:bool,...}` |
| `meta` | `addon_url,type,id,force?:bool,background?:bool` | `{meta:object,cached:bool,stale?,...}`; for an add-on that is gone, another that lists the id is asked, else the stored details are told |
| `streams` | `type,id,addon_url?` | `{groups:[{addon_url,addon_name,streams:[raw objects],error?}]}` |
| `subtitles` | `type,id,extra?:object,addon_url?` | `{subtitles:[raw objects],errors:[]}` |
| `search` | `query,extra?:object,skip?:[hosts]` | `{groups:[{addon_name,addon_url,catalog_id,type,metas,cached?,stale?,error?}]}`; `Core::search` tells each group as it comes |
| `library` | — | `{items:[metadata + state]}` for saved/history/feedback rows and titles with watched episodes |
| `history` | `limit?` (default 600) | `{items:[metadata without episode lists + state + seen]}`, latest first |
| `set_library` | `type,id,addon_url,saved,meta?` | `{item:metadata + state}` |
| `playback` | `type,id,addon_url,video_id` | `{video_id,position_ms,duration_ms,watched_ms,watched}` for that exact video; unknown returns zeros/false |
| `progress` | `type,id,addon_url,position_ms,duration_ms,video_id?,watched_ms?,watched_add_ms?,credits_ms?,reset?,quiet?,meta?` | `{item:metadata + state}`, or `{updated}` with `quiet` |
| `mark_watched` | `type,id,addon_url,watched,meta?` | `{item:metadata + state}` |
| `mark_videos` | `type,id,addon_url,watched,video_ids,meta?` | `{item:metadata + state}` |
| `leave` | `type,id,addon_url` | `{item:metadata + state}`: the place in what is under way goes, watched marks stay |
| `forget` | `type,id,addon_url` | `{forgotten,kept,updated}`: history, places and marks go; a saved or liked title stays |
| `feedback` | `type,id,addon_url,value` (-1, 0 or 1) | `{item:metadata + state}` |
| `recommendations` | `limit?` (default 24, cap 100) | `{metas:[metadata + reason],needs_history,source}` |
| `franchise` | `type,id,addon_url` | `{name,metas}`: the stored titles of this one's collection, where its add-on names one |
| `sync_changes` / `sync_apply` | see `db.rs` | rows changed since a cursor / another device's rows merged in |
| `diagnostics` | — | Count/concurrency/cache diagnostics; no request URLs |

Mutation `meta` must be an object when supplied. Omitted `meta` and `{}` both mean merge no fields, **not** clear metadata: an existing row's metadata and addon provenance are preserved without a metadata rewrite. A missing row gets minimal `id`/`type` metadata. Nonempty metadata keeps existing merge/null/source-switch rules and recursively strips streams before persistence. Mutations still return `{item:metadata + state}`. The library lists every title with a state of its own or a watched episode, latest first, then by key.

State fields are `library`, `watched`, `video_watched`, `position_ms`, `duration_ms`, `watched_ms`, `liked` (-1/0/1), `addon_url`, and optional latest `video_id`, `again` (watched before and under way once more), `anew` (its video was played again on another day than it was watched, to its end or not: a series is being watched again from there) and `seen_videos` (episodes watched). They are never read from supplied metadata. History stays editable after an addon is removed. Metadata updates do not erase user state. Arbitrary IDs include addon scope and media type; established `tt<digits>` and `kitsu:<digits>` namespaces deduplicate across addons **within the same media type**, with the complete raw ID retained. Kitsu is never silently converted to IMDb.

`watched_ms` is **cumulative measured playback time for that video**, not a delta and not a seek position. Repeated reports use the maximum measured time per video. Omission records zero additional evidence. Auto-watch requires at least 80% measured viewing AND a position at least 90% through, or past `credits_ms` (then 80% of what comes before the credits, and the video is stored as run to its end); explicit `mark_watched` is also available. A report from a clip of under five minutes in place of a video four times as long is ignored. Completion is sticky **per video** and uses the retained maximum measured time, including when later reports omit or lower `watched_ms`. Automatic completion sets title-level `watched` only for `type:"movie"`; completing a series/anime episode does not mark the whole title watched. `mark_watched` remains a title-level toggle and does not change any video's evidence/completion. `video_watched` describes only the latest `video_id` and is false when no playback exists. The item's `position_ms`/`duration_ms` and `video_id` describe the latest reported video; its `watched_ms` aggregates measured evidence across all videos. Use `playback` (not the library aggregate) to resume a selected episode: it returns that video's own evidence and completion, without writing anything or requiring the addon to remain installed.

A title is two halves that change apart: its marks (saved, liked, watched) and the place in it. Each has its own time (`marks_at`, `place_at`; `mark_at`, `place_at` for a video), and `sync_apply` takes each by that time, so a film playing on one device never undoes what was done with it on another. `again_media`/`again_playback` in its answer name the rows whose merged state the other side lacks: pass them back as `also_media`/`also_playback` to `sync_changes`. Rows without these times (older versions) go by `updated` for both halves.

## The store

What is yours and what the add-ons said is kept by a store of our own (`src/store/`): one file, `core.store`, that only grows at its end. A change is one piece there: what the rows it touched are now, and the long texts among them, with checks of both. The rows are held in memory; the long texts (a title's details in two parts, the answers of add-ons) stay in the file and are read when they are asked for.

- **A crash or a power cut** costs nothing that was there before. A change counts when all of its piece is there; one that was cut off was never made. Changes are handed to the disk together, 0.4 seconds after they are made. Of the last 2 MiB the long texts are looked at too when the store is opened: a title whose new details did not all come to the disk keeps the ones before.
- **Damage in the middle** costs the change it hit and no more: the next whole piece is looked for. The store is then written anew, what it was stays beside it (`core.damaged-<time>.store`, two at most), and what was lost is looked for in the old file of 0.35, if there is one.
- **Waste:** when more than half of the file (and 16 MiB) is of no use any more, what is left goes into a new file on a thread of its own, which then takes its place with what changed meanwhile.
- `core.lock` is locked for as long as the store is open: a second copy of Veylo waits five seconds and gives up.
- Each value has the number of its place in its row, and each table a number: a later version may add some, an earlier one passes over them. Never give a number another meaning.

**Stores of 0.35 and before** were kept by SQLite (`core.sqlite3`). The first start reads such a file with a reader of our own (`src/store/sqlite.rs`: all page sizes, the log beside it, all three kinds of our tables), writes the new store, reads both again and compares every row (`src/takeover.rs`). The old file stays as it is. If an older version goes on with it for a while, what changed there comes over as from another device. Where the disk has no room for all of it, what is yours is taken over without the catalogues' titles; where there is no room for that either, the library can be seen as it was and takes no changes. Titles marked by the first kind of tables, which did not tell marks given by hand from those of finished episodes, keep them; `mark_watched:false` takes an unwanted one off.

## Addon transport and storage

- HTTPS by default; `stremio://` becomes HTTPS. HTTP requires loopback or explicit `allow_http:true` during install. Consent also applies to redirects; credentials in URL authority are rejected.
- Configured manifest path and query are preserved. Resource path segments and extras are UTF-8 percent-encoded (including slash, ampersand and equals inside values).
- Stream/subtitle requests match manifest resources, media types and ID prefixes. Catalog required extras are validated before network work. Search skips catalogs whose other required extras are not supplied. Optional search `extra` can supply those values.
- Explicit install is an upsert with a fresh persisted generation token. Refresh only conditionally updates the captured generation; it never inserts and cannot resurrect removed addons or overwrite an intervening remove/reinstall, explicit reinstall, or newer successful refresh. Ignored responses are reported as per-addon errors.
- Requests run in three lanes: streams (16), what a page waits for (4) and catalogues (6); independent addon failures do not discard successful groups. Connect timeout is 15s; request timeout is 30s; redirects are capped at three; responses at 8 MiB. A series' stored details are told after 2.5s without an answer.
- Catalog default TTL is 15 minutes; metadata default is 6 hours. All `Cache-Control` field lines are combined before applying `no-store`, `private`, `no-cache` and TTL policy. `max-age` is honored with a 24-hour cap (the minimum if repeated), along with `Age`; field-qualified `private`/`no-cache` are treated conservatively. Offline/error fallback is explicitly labeled `{cached:true,stale:true,error}`. `force:true` revalidates but can still return labeled stale data on failure.
- Resource cache is bounded to 500 entries / 64 MiB of raw bodies. The metadata recommendation index retains at most 10,000 inactive candidates; saved/history/feedback rows are retained. Expired metadata can remain available for explicit stale fallback.
- Streams are cached only in volatile memory, for 60s by default and at most 180s. They are never written to the store or logged. Subtitles are fetched without persistent caching. Stream `name`, `title`, `description`, line breaks, Unicode and unknown fields are untouched. Volatile stream cache is bounded to 64 entries / 16 MiB. Responses containing inline `streams` keys are returned untouched and are never resource-cached: serving a stripped response would violate exclusive inline-stream semantics. Only a recursively sanitized metadata index/history is persisted for ranking. The UI should use fresh inline streams when provided instead of querying stream addons.
- Use an app-private `data_dir`. Configured addon URLs/descriptors and ordinary metadata are kept in the store, not encrypted by this crate. The Android layer must protect that directory and avoid credential-bearing addon URLs in logs/backups. No embedded third-party provider tokens exist.

## Recommendations and collections

Ranking uses only cached content and local saved/watched/liked/measured-viewing signals: shared genres/tags, director and cast, with type preference and negative-feedback penalties. Reasons explain actual shared fields. Cold start sets `needs_history:true`; there is no hidden network discovery, cloud recommender or account sync.

Franchises require explicit addon metadata objects (`collection`, `belongsToCollection` or `franchise`) with an ID and name, scoped to addon and media type. Title similarity alone never fabricates a franchise.

This crate implements addon protocol/state, not torrent resolution, video decoding, DRM, an Android UI, or full Stremio parity. Bootstrap descriptors should be refreshed to obtain current public manifests. No external provider availability is required by tests.

## Verification

```sh
cargo test -p rustmedia-core
cargo fmt -p rustmedia-core -- --check
cargo clippy -p rustmedia-core --all-targets -- -D warnings
```

The tests (`src/tests/`, `src/store/tests.rs`) run a small HTTP server of their own on this device and stores in folders of their own, never real add-ons. The store's are tried again and again on random changes: cut, torn, damaged, killed. `VEYLO_ROUNDS=20000` tries each so many times; `VEYLO_ODD=<folder>` reads other files that SQLite wrote (each `x.sqlite3` with an `x.json` of its rows). `src/tests/stores/` holds stores that old releases wrote, and what 0.35 answered about them.

### How long it takes

```sh
cargo test --release -p rustmedia-core tests::performance -- --ignored --nocapture
```

Against SQLite in 0.35, on this development host (Apple M1, its slow cores), a store with 2,500 titles, 300 of them somebody's:

| | SQLite | Ours |
|---|---|---|
| progress of a film | 0.47 ms, 15 ms at worst | 0.09 ms, 0.5 ms at worst |
| history | 9.8 ms | 4.5 ms |
| library, with all episodes | 34 ms | 35 ms |
| all that sync tells | 38 ms | 22 ms |
| a catalogue of 100 titles | 10.2 ms | 3.7 ms |
| the first start, once | | 0.26 s |
