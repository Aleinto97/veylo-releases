//! A made-up world for the benchmark: four add-ons with twelve shelves, their posters and pages, all on this machine
//! and the same each time. Nothing of it is anybody's film.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use veylo_base::json;
use veylo_base::json::Value;
use veylo_player::pictures::Picture;

/// (Always the same one: what is kept on disk of a picture is known by its address.)
pub const PORT: u16 = 18470;
pub const ADDONS: usize = 4;
const SHELVES: usize = 3;
pub const TITLES: usize = 40;
const SCENES: usize = 24;

/// When somebody asked last, in milliseconds since [`began`], and how often.
static LAST: AtomicU64 = AtomicU64::new(0);
pub static ASKED: AtomicU64 = AtomicU64::new(0);
fn began() -> Instant {
    static BEGAN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *BEGAN.get_or_init(Instant::now)
}
/// For how many milliseconds nobody asked for anything.
pub fn quiet_for() -> u64 {
    (began().elapsed().as_millis() as u64).saturating_sub(LAST.load(Ordering::Relaxed))
}

const FIRST: [&str; 20] = [
    "The Silent",
    "Midnight",
    "A Winter's",
    "Return to the",
    "Golden",
    "The Last",
    "Beyond the",
    "Paper",
    "Electric",
    "The Cartographer's",
    "Seven",
    "Under the Copper",
    "Lost",
    "The Glass",
    "Northern",
    "A Brief",
    "The Extraordinarily Long and Winding",
    "Red",
    "Ten Thousand",
    "An Ordinary",
];
const SECOND: [&str; 21] = [
    "Harbour",
    "Orchard",
    "Station",
    "Lighthouse",
    "Letters",
    "Garden",
    "Engine",
    "Horizon",
    "Kingdom",
    "River",
    "Parade",
    "Constellation",
    "Afternoon",
    "Machine",
    "Island",
    "Promise",
    "Theatre",
    "Crossing",
    "Winter",
    "Architects of the Forgotten Shore",
    "Signal",
];
const WORDS: [&str; 24] = [
    "a",
    "young",
    "pilot",
    "finds",
    "the",
    "map",
    "of",
    "city",
    "that",
    "nobody",
    "remembers",
    "and",
    "has",
    "one",
    "night",
    "to",
    "bring",
    "her",
    "brother",
    "home",
    "before",
    "winter",
    "closes",
    "harbour",
];
const GENRES: [&str; 8] = [
    "Drama",
    "Adventure",
    "Comedy",
    "Science Fiction",
    "Thriller",
    "Mystery",
    "Family",
    "Animation",
];

fn title(n: usize) -> String {
    format!(
        "{} {}",
        FIRST[n * 7 % FIRST.len()],
        SECOND[n * 5 % SECOND.len()]
    )
}
fn about(n: usize) -> String {
    let words: Vec<_> = (0..34)
        .map(|i| WORDS[(n * 11 + i * i + i * 5) % WORDS.len()])
        .collect();
    let mut text = words.join(" ");
    text[..1].make_ascii_uppercase();
    text + "."
}
/// Which title of them all this is.
fn number(addon: usize, shelf: usize, place: usize) -> usize {
    (addon * SHELVES + shelf) * TITLES + place
}
fn kind(shelf: usize) -> &'static str {
    ["movie", "series", "movie"][shelf % 3]
}
fn short(base: &str, n: usize, kind: &str) -> Value {
    json!({
        "id": format!("tt9{n:06}"),
        "type": kind,
        "name": title(n),
        "poster": format!("{base}/poster/{n}.jpg"),
        "background": format!("{base}/scene/{n}.jpg"),
        "logo": format!("{base}/logo/{n}.png"),
        "description": about(n),
        "releaseInfo": format!("{}", 1980 + n * 13 % 46),
        "imdbRating": format!("{}.{}", 5 + n % 4, n * 3 % 10),
        "runtime": format!("{} min", 84 + n * 7 % 70),
        "genres": [GENRES[n % 8], GENRES[(n * 3 + 1) % 8]],
        "cast": [title(n + 1), title(n + 2), title(n + 3)],
        "director": [title(n + 4)],
    })
}
fn whole(base: &str, n: usize, kind: &str) -> Value {
    let mut its = short(base, n, kind);
    if kind == "series" {
        let videos = (1..=3).flat_map(|season| (1..=8).map(move |episode| (season, episode)));
        let videos = videos.map(|(season, episode)| {
            json!({
                "id": format!("tt9{n:06}:{season}:{episode}"),
                "season": season,
                "episode": episode,
                "title": title(n + season * 8 + episode),
                "overview": about(n + season * 8 + episode),
                "released": format!("20{:02}-03-{:02}T00:00:00.000Z", 10 + season, episode),
                "thumbnail": format!("{base}/scene/{}.jpg", n + episode),
            })
        });
        its["videos"] = Value::Array(videos.collect());
    }
    its
}
/// Whether the add-ons have films to play as well (VEYLO_BENCH_SOURCES, when the store is made, too): what a title's
/// sources look like, without anybody's. `=2000`: so many of them, as some add-ons have.
fn has_sources() -> bool {
    std::env::var_os("VEYLO_BENCH_SOURCES").is_some()
}
fn many_sources() -> usize {
    let said = std::env::var("VEYLO_BENCH_SOURCES").ok();
    let many = said.and_then(|many| many.parse().ok());
    many.filter(|many| *many > 1).unwrap_or(6)
}
/// Where the films are, if it is somewhere else (VEYLO_BENCH_FILMS, as `http://127.0.0.1:18471`: the server of
/// `examples/waits.rs`, which is far away): three that play, however many are offered, each of so many gigabytes.
fn films() -> Option<(String, f64)> {
    let its = std::env::var("VEYLO_BENCH_FILMS").ok()?;
    let (at, size) = its.split_once(',').unwrap_or((&its, "4.7"));
    Some((at.to_owned(), size.parse().ok()?))
}
fn sources(base: &str, n: usize) -> Value {
    if let Some((at, size)) = films() {
        let name = title(n).replace(' ', ".");
        let streams = [
            "1080p.WEB-DL.H264.AAC.ITA",
            "1080p.WEBRip.H264.ITA",
            "1080p.HDTV.H264",
        ];
        let many = many_sources().max(streams.len());
        let streams = streams.iter().cycle().take(many).enumerate();
        let streams = streams.map(|(i, rest)| {
            json!({
                "name": format!("Bench\n{i}"),
                "title": format!("{name}.{}.{rest}\n👤 {} 💾 {size} GB", 1980 + n * 13 % 46, 9000 - i),
                "url": format!("{at}/{i}/film.mkv"),
                "behaviorHints": { "videoSize": (size * 1e9) as u64, "filename": format!("{name}.{rest}.mkv") },
            })
        });
        return json!({ "streams": streams.collect::<Vec<_>>() });
    }
    let its = [
        ("2160p", "BluRay.REMUX.DV.HDR10.HEVC.TrueHD.7.1.Atmos", 68.2),
        ("2160p", "WEB-DL.DV.HDR.H265.DDP5.1.Atmos.ITA.ENG", 24.1),
        ("1080p", "BluRay.x264.DTS-HD.MA.5.1", 14.7),
        ("1080p", "WEB-DL.H264.DDP5.1.ITA", 8.3),
        ("1080p", "WEBRip.x265.10bit.AAC5.1", 2.9),
        ("720p", "HDTV.x264.AAC", 1.4),
    ];
    let name = title(n).replace(' ', ".");
    let all = its.iter().cycle().take(many_sources()).enumerate();
    let streams = all.map(|(i, (size, rest, gigabytes))| {
        let gigabytes = (gigabytes * (1. + (i / 6) as f64 / 400.) * 10.).round() / 10.;
        let group = [b'A' + (i / 6 % 26) as u8, b'A' + (i / 156 % 26) as u8];
        let rest = match i / 6 {
            0 => (*rest).to_owned(),
            _ => format!("{rest}-{}", String::from_utf8_lossy(&group)),
        };
        json!({
            "name": format!("Bench\n{size}"),
            "title": format!("{name}.{}.{size}.{rest}\n👤 {} 💾 {gigabytes} GB", 1980 + n * 13 % 46, 210 / (i + 1)),
            "url": format!("{base}/film/{i}.mkv"),
            "behaviorHints": { "videoSize": (gigabytes * 1e9) as u64, "filename": format!("{name}.{size}.{rest}.mkv") },
        })
    });
    json!({ "streams": streams.collect::<Vec<_>>() })
}
fn manifest(addon: usize) -> Value {
    let catalogs = (0..SHELVES).map(|shelf| {
        json!({
            "type": kind(shelf),
            "id": format!("shelf{shelf}"),
            "name": format!("{} {}", SECOND[addon * SHELVES + shelf], ["films", "series", "nights"][shelf]),
        })
    });
    json!({
        "id": format!("veylo.bench.{addon}"),
        "version": "1.0.0",
        "name": format!("Bench {addon}"),
        "description": "A made-up world",
        "resources": if has_sources() { json!(["catalog", "meta", "stream"]) } else { json!(["catalog", "meta"]) },
        "types": ["movie", "series"],
        "idPrefixes": ["tt9"],
        "catalogs": catalogs.collect::<Vec<_>>(),
    })
}

/// Something like a poster: a sky of two colours, hills before it, a sun, and grain as film has.
fn drawn(seed: usize, wide: usize, high: usize) -> Vec<u8> {
    let part = |i: usize| ((seed * 2_654_435_761 + i * 40_503) % 997) as f32 / 997.;
    let colour = |i: usize| [part(i), part(i + 1), part(i + 2)].map(|v| 30. + 200. * v);
    let (above, below, hill, sun) = (colour(1), colour(5), colour(9), colour(13));
    let (sun_at, large) = ([part(20), 0.15 + 0.3 * part(21)], 0.06 + 0.12 * part(22));
    let (turns, lift) = (2. + 5. * part(23), 0.5 + 0.3 * part(24));
    let its = Picture::drawn(wide, high, |x, y| {
        let (u, v) = (x as f32 / wide as f32, y as f32 / high as f32);
        let mut point: [f32; 3] = std::array::from_fn(|i| above[i] + (below[i] - above[i]) * v);
        let far = ((u - sun_at[0]).powi(2) + ((v - sun_at[1]) * high as f32 / wide as f32).powi(2))
            .sqrt();
        if far < large {
            point = sun;
        }
        for layer in 0..3 {
            let edge = lift
                + 0.13 * layer as f32
                + 0.05 * (u * turns * (layer + 1) as f32 + part(30 + layer) * 6.).sin();
            if v > edge {
                point = hill.map(|v| v * (0.8 - 0.25 * layer as f32));
            }
        }
        let grain = ((x * 7919 + y * 104_729 + x * y * 31) % 23) as f32 - 11.;
        let [r, g, b] = point.map(|v| (v + grain).clamp(0., 255.) as u8);
        [r, g, b, 255]
    });
    let bytes = its
        .bytes
        .chunks_exact(4)
        .flat_map(|p| [p[0], p[1], p[2]])
        .collect();
    Picture::new(wide, high, 3, bytes).map_or_else(Vec::new, |its| its.as_jpeg(86))
}
fn logo(seed: usize) -> Vec<u8> {
    Picture::drawn(480, 160, |x, y| {
        let bar = x * 9 / 480;
        let is_on = x % 53 < 34 && y > 20 + (bar * 13 + seed * 7) % 40 && y < 140;
        [245, 240, 230, if is_on { 255 } else { 0 }]
    })
    .as_png()
}
/// Every picture of the world, in this folder. (Made once: it takes some seconds.)
pub fn paint(folder: &Path) {
    let _ = std::fs::create_dir_all(folder);
    let next = AtomicU64::new(0);
    let all = ADDONS * SHELVES * TITLES;
    // (VEYLO_BENCH_SMALL: where nobody looks at them, and the program is not made to be fast.)
    let by = match std::env::var_os("VEYLO_BENCH_SMALL") {
        Some(_) => 5,
        None => 1,
    };
    let put = |name: String, make: &dyn Fn() -> Vec<u8>| {
        let path = folder.join(name);
        if !path.exists() {
            let _ = std::fs::write(path, make());
        }
    };
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| loop {
                let n = next.fetch_add(1, Ordering::Relaxed) as usize;
                match n {
                    n if n < all => {
                        put(format!("poster-{n}"), &|| drawn(n + 1, 500 / by, 750 / by))
                    }
                    n if n < all + SCENES => put(format!("scene-{}", n - all), &|| {
                        drawn(n * 3, 1280 / by, 720 / by)
                    }),
                    n if n < all + 2 * SCENES => {
                        put(format!("logo-{}", n - all - SCENES), &|| logo(n))
                    }
                    _ => break,
                }
            });
        }
    });
}

fn answer(path: &str, folder: &Path) -> Option<(&'static str, Vec<u8>)> {
    let base = format!("http://127.0.0.1:{PORT}");
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let of = |name: &str| name.split('.').next()?.parse::<usize>().ok();
    let said = |its: Value| Some(("application/json", json::to_vec(&its)));
    let file = |name: String| std::fs::read(folder.join(name)).ok();
    match parts[..] {
        ["poster", name] => Some(("image/jpeg", file(format!("poster-{}", of(name)?))?)),
        ["scene", name] => Some(("image/jpeg", file(format!("scene-{}", of(name)? % SCENES))?)),
        ["logo", name] => Some(("image/png", file(format!("logo-{}", of(name)? % SCENES))?)),
        [addon, "manifest.json"] => said(manifest(addon.parse().ok()?)),
        [addon, "catalog", kind, shelf] => {
            let shelf = of(shelf.strip_prefix("shelf")?)?;
            let first = number(addon.parse().ok()?, shelf, 0);
            let metas = (first..first + TITLES).map(|n| short(&base, n, kind));
            said(json!({ "metas": metas.collect::<Vec<_>>() }))
        }
        [_, "meta", kind, id] => {
            let n = of(id.strip_prefix("tt9")?)?;
            said(json!({ "meta": whole(&base, n, kind) }))
        }
        ["film", _] => Some(("video/x-matroska", file("film.mkv".into())?)),
        ["0", "stream", _, id] => {
            let n = of(id.strip_prefix("tt9")?.split(':').next()?)?;
            said(sources(&base, n))
        }
        _ => None,
    }
}
fn one(mut stream: TcpStream, folder: &Path) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    loop {
        let mut first = String::new();
        if reader.by_ref().take(1 << 14).read_line(&mut first)? == 0 {
            return Ok(());
        }
        let mut line = String::new();
        while reader.by_ref().take(1 << 14).read_line(&mut line)? > 2 {
            line.clear();
        }
        LAST.store(began().elapsed().as_millis() as u64, Ordering::Relaxed);
        ASKED.fetch_add(1, Ordering::Relaxed);
        let path = first.split(' ').nth(1).unwrap_or_default();
        // (VEYLO_BENCH_SLOW=400: so many milliseconds until an answer, as over a line.)
        static SLOW: std::sync::LazyLock<u64> = std::sync::LazyLock::new(|| {
            let said = std::env::var("VEYLO_BENCH_SLOW").ok();
            said.and_then(|ms| ms.parse().ok()).unwrap_or(0)
        });
        std::thread::sleep(std::time::Duration::from_millis(*SLOW));
        let (status, kind, body) = match answer(path, folder) {
            Some((kind, body)) => ("200 OK", kind, body),
            None => ("404 Not Found", "text/plain", Vec::new()),
        };
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes())?;
        stream.write_all(&body)?;
    }
}
/// Answers from now on.
pub fn open(folder: PathBuf) -> std::io::Result<()> {
    began();
    let at = TcpListener::bind(("127.0.0.1", PORT))?;
    let folder = Arc::new(folder);
    std::thread::Builder::new()
        .name("world".into())
        .spawn(move || {
            for stream in at.incoming().flatten() {
                let folder = folder.clone();
                let _ = std::thread::Builder::new()
                    .name("world".into())
                    .spawn(move || one(stream, &folder));
            }
        })?;
    Ok(())
}
/// What the store knows at first: these add-ons and no others, and what somebody began to watch and keeps.
pub async fn settle_in() -> veylo_base::error::Result<()> {
    use crate::backend::exec;
    let known = exec(json!({"op": "addons"})).await?;
    let known = known["addons"].as_array().cloned().unwrap_or_default();
    for addon in known {
        exec(json!({"op": "remove_addon", "url": addon["manifest_url"]})).await?;
    }
    let base = format!("http://127.0.0.1:{PORT}");
    for addon in 0..ADDONS {
        let url = format!("{base}/{addon}/manifest.json");
        exec(json!({"op": "install_addon", "url": url, "allow_http": true})).await?;
    }
    for i in 0..30 {
        let (addon, shelf) = (i % ADDONS, i % SHELVES);
        let (n, kind) = (number(addon, shelf, i), kind(shelf));
        let meta = short(&base, n, kind);
        let (id, url) = (meta["id"].clone(), format!("{base}/{addon}/manifest.json"));
        exec(json!({
            "op": "set_library", "type": kind, "id": id, "addon_url": url, "saved": true, "meta": meta
        }))
        .await?;
        if i < 8 && kind == "movie" {
            exec(json!({
                "op": "progress", "type": kind, "id": id, "addon_url": url, "video_id": id, "meta": meta,
                "position_ms": 600_000 * (i + 1), "duration_ms": 6_600_000
            }))
            .await?;
        }
    }
    Ok(())
}
