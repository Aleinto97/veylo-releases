//! Play's choice where it went wrong before 0.24.0, each as a review of it found it: against servers
//! on this computer that answer late, slowly, with the wrong film or not at all.
use super::*;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

fn el(id: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut v = id.to_vec();
    v.push(0x01);
    v.extend(&(payload.len() as u64).to_be_bytes()[1..]);
    v.extend(payload);
    v
}

/// The start of a Matroska file, 4K or `hd`, so long, with sound in one language.
fn mkv(lang: &str, seconds: f64, hd: bool) -> Vec<u8> {
    let mut info = el(&[0x2A, 0xD7, 0xB1], &[0x0F, 0x42, 0x40]);
    info.extend(el(&[0x44, 0x89], &(seconds * 1000.0).to_be_bytes()));
    let (w, h) = if hd {
        ([0x07, 0x80], [0x04, 0x38])
    } else {
        ([0x0F, 0x00], [0x08, 0x70])
    };
    let mut size = el(&[0xB0], &w);
    size.extend(el(&[0xBA], &h));
    let mut video = el(&[0x83], &[1]);
    video.extend(el(&[0xE0], &size));
    let mut audio = el(&[0x83], &[2]);
    audio.extend(el(&[0x22, 0xB5, 0x9C], lang.as_bytes()));
    let mut tracks = el(&[0xAE], &video);
    tracks.extend(el(&[0xAE], &audio));
    let mut segment = el(&[0x15, 0x49, 0xA9, 0x66], &info);
    segment.extend(el(&[0x16, 0x54, 0xAE, 0x6B], &tracks));
    segment.extend(el(&[0x1F, 0x43, 0xB6, 0x75], &[0; 40_000]));
    let mut file = el(&[0x1A, 0x45, 0xDF, 0xA3], b"hdr");
    file.extend([0x18, 0x53, 0x80, 0x67, 0x01]);
    file.extend([0xFF; 7]);
    file.extend(segment);
    file
}

fn answer(status: &str, kind: &str, body: &[u8]) -> Vec<u8> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    [head.as_bytes(), body].concat()
}

/// Serves each request on a thread of its own; returns the port and how many came.
fn serve(
    each: impl Fn(&str, &mut std::net::TcpStream) + Send + Sync + 'static,
) -> (u16, Arc<AtomicUsize>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (each, came) = (Arc::new(each), Arc::new(AtomicUsize::new(0)));
    let count = came.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let (each, count) = (each.clone(), count.clone());
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                count.fetch_add(1, Ordering::SeqCst);
                each(&String::from_utf8_lossy(&buf[..n]), &mut stream);
            });
        }
    });
    (port, came)
}

/// Films at `/<delay ms>/<404 | language>/<MB>/<seconds>/<kbit a second, 0: at once>/<name>`, those
/// called `hd…` in 1080p.
fn films() -> (u16, Arc<AtomicUsize>) {
    serve(|request, stream| {
        let request = request.to_lowercase();
        let path = request.split(' ').nth(1).unwrap_or("").to_owned();
        let p: Vec<&str> = path.split('/').collect();
        std::thread::sleep(Duration::from_millis(p[1].parse().unwrap()));
        if p[2] == "404" {
            let _ = stream.write_all(&answer("404 Not Found", "text/plain", b""));
            return;
        }
        let number = |i: usize| p[i].parse::<u64>().unwrap();
        let (total, kbit) = (number(3) * 1_000_000, number(5));
        let range = request.split("bytes=0-").nth(1).unwrap_or("0");
        let end = range.lines().next().unwrap().trim().parse::<usize>();
        let mut body = mkv(p[2], number(4) as f64, p[6].starts_with("hd"));
        if end == Ok(0) {
            body.truncate(1);
        } else if kbit > 0 {
            body.resize(end.map_or(1, |e| e + 1), 0);
        }
        let head = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Type: video/x-matroska\r\nContent-Range: bytes 0-{}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len() - 1,
            body.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let (mut last, mut sent) = (std::time::Instant::now(), 0);
        while sent < body.len() {
            // (What a line did not carry while a busy machine kept this thread waiting does not all
            // come at once afterwards.)
            let time = last.elapsed().min(Duration::from_millis(12));
            last = std::time::Instant::now();
            let due = sent + (time.as_secs_f64() * kbit as f64 * 125.) as usize;
            let to = if kbit == 0 { usize::MAX } else { due }.min(body.len());
            if stream.write_all(&body[sent..to]).is_err() {
                return;
            }
            sent = to;
            std::thread::sleep(Duration::from_millis(u64::from(kbit > 0) * 4));
        }
    })
}

/// An add-on for `kind` that answers with these streams after `delay`, or that it is down.
async fn install(kind: &'static str, delay: Duration, streams: Option<Value>) {
    let (port, _) = serve(move |request, stream| {
        let body = if request.contains("manifest.json") {
            json!({"id": format!("test.{kind}.{}", delay.as_millis()), "version": "1.0.0",
                "name": "Test", "resources": ["stream"], "types": [kind], "catalogs": []})
        } else {
            std::thread::sleep(delay);
            match &streams {
                Some(s) => json!({ "streams": s }),
                None => {
                    let _ = stream.write_all(&answer("503 Down", "application/json", b"{}"));
                    return;
                }
            }
        };
        let body = body.to_string();
        let _ = stream.write_all(&answer("200 OK", "application/json", body.as_bytes()));
    });
    let url = format!("http://127.0.0.1:{port}/manifest.json");
    exec(json!({"op":"install_addon","url":url})).await.unwrap();
}

fn stream(port: u16, path: &str, name: &str, gb: f64) -> Value {
    json!({"title": name, "url": format!("http://127.0.0.1:{port}{path}"),
        "behaviorHints": {"filename": name, "videoSize": (gb * 1e9) as u64}})
}
/// (One add-on per server: the turns at an add-on are shared by every test.)
fn link(port: u16, path: &str, name: &str, gb: f64) -> Source {
    source_of(&format!("addon {port}"), &stream(port, path, name, gb))
}

fn run<T>(work: impl Future<Output = T>) -> T {
    crate::init_test_backend();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(work)
}

fn names(list: &[Source]) -> Vec<&str> {
    list.iter().map(|s| s.filename.as_str()).collect()
}

// ------------------------------------------------------------------ the line

/// What a line of `LINE_KBIT` makes of a film in three sizes. In a process of its own: the line is
/// one for all.
#[test]
#[ignore = "run by a_film_fits_the_line"]
fn a_press_of_play_on_a_line() {
    let kbit: u64 = std::env::var("LINE_KBIT").unwrap().parse().unwrap();
    let (port, _) = films();
    let film = |name: &str, gb: u64, ms: u64| {
        let path = format!("/{ms}/eng/{}/7200/{kbit}/{name}.mkv", gb * 1000);
        link(
            port,
            &path,
            &format!("Film.2020.2160p.HDR.WEB-DL-{name}.mkv"),
            gb as f64,
        )
    };
    // The large ones answer first or last, as it happens.
    let late = u64::from(std::process::id() % 3) * 40;
    let list = vec![
        film("huge", 60, 20 + late),
        film("large", 40, 60),
        film("fits", 8, 100 - late / 2),
        film("small", 4, 30),
    ];
    let ctx = AutoplayContext {
        expected_seconds: Some(7200.),
        ..Default::default()
    };
    let pick = run(pick_source_with(list, &ctx));
    println!(
        "PICK {} LINE {:?}",
        pick.best.unwrap().filename,
        measured_mbps()
    );
}

#[test]
fn a_film_fits_the_line() {
    let me = std::env::current_exe().unwrap();
    let test = "backend::sources::choice_tests::a_press_of_play_on_a_line";
    let press = |kbit: u64| {
        let mut run = std::process::Command::new(&me);
        run.args([test, "--exact", "--ignored", "--nocapture"])
            .env("LINE_KBIT", kbit.to_string())
            .env_remove("VEYLO_DX_DATA")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        run.spawn().unwrap()
    };
    let pick = |run: std::process::Child| {
        let out = run.wait_with_output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        let pick = said.lines().find(|l| l.contains("PICK"));
        pick.map(str::to_owned).unwrap_or(said)
    };
    // 9 Mbit/s are too much for a line of 6, and 44 for one of 40; taken for half or twice as fast,
    // as a busy machine or a Mac's coarse timers may have it, they still are. On a fast one all are
    // welcome.
    let mut lines = vec![(6_000, "small"), (40_000, "fits"), (0, "huge")];
    let mut picks = vec![];
    // Kept from reading for a tenth of a second, one finds the bytes of a slow line waiting all
    // together, as a fast one brings them: most have to be right, and a busy machine is asked again.
    for _ in 0..3 {
        let runs: Vec<_> = (lines.into_iter())
            .map(|line| (line, [0; 3].map(|_| press(line.0))))
            .collect();
        lines = vec![];
        for ((kbit, want), three) in runs {
            let three = three.map(pick);
            if three.iter().filter(|p| p.contains(want)).count() < 2 {
                lines.push((kbit, want));
                picks.push(format!("{kbit} kbit/s: {three:?}"));
            }
        }
        if lines.is_empty() {
            return;
        }
    }
    panic!("{}", picks.join("\n"));
}

// ------------------------------------------------------------------ a season

#[test]
fn a_season_counts_as_what_one_of_its_episodes_is() {
    let of = |v: Value| source_of("A", &v);
    let gb = |s: &Source, n: Option<usize>| episode_size(s, n).map(|b| b / 100_000_000);
    // AIOStreams: the whole season's size, as the file's.
    let season = of(json!({"url": "https://x.invalid/s",
        "behaviorHints": {"filename": "Show.S01E01.2160p.WEB-DL.HDR10.H265-GRP.mkv", "videoSize": 80_000_000_000u64},
        "description": "Show.S01.2160p.WEB-DL.HDR10.H265-GRP\nShow.S01E01.2160p.WEB-DL.HDR10.H265-GRP.mkv\n💾 80 GB"}));
    assert!(season.pack);
    assert_eq!(gb(&season, Some(10)), Some(80));
    assert_eq!(gb(&season, None), None, "how many there are is not known");
    // Torrentio: the episode's own.
    let own = of(json!({"url": "https://x.invalid/t",
        "title": "Show.S01.2160p.WEB-DL.HDR.H265-GRP\nShow.S01E01.2160p.WEB-DL.HDR.H265-GRP.mkv\n👤 12 💾 8 GB ⚙ ThePirateBay",
        "behaviorHints": {"filename": "Show.S01E01.2160p.WEB-DL.HDR.H265-GRP.mkv"}}));
    assert!(own.pack);
    assert_eq!(gb(&own, Some(10)), Some(80));
    assert_eq!(
        picture_class(&own, episode_size(&own, Some(10)).unwrap(), None),
        5
    );
}

/// As the app asks: how many episodes a season has comes from what is known of the title.
#[test]
fn play_knows_how_many_episodes_a_season_has() {
    crate::init_test_backend();
    let episode = |s: i64, e: i64| json!({"id": format!("tt9900001:{s}:{e}"), "season": s, "episode": e, "title": "One"});
    let videos: Vec<Value> = (1..=8)
        .map(|e| episode(1, e))
        .chain([episode(2, 1)])
        .collect();
    let meta = json!({"id": "tt9900001", "type": "series", "name": "Show", "videos": videos});
    let media = Media::from_json(&meta, "https://a.invalid/manifest.json").unwrap();
    let known = TitleMeta {
        episodes: title_episodes(&media.kind, &media.id, &meta),
        ..Default::default()
    };
    let known = (std::time::Instant::now(), known);
    let cache = TITLE_META_CACHE.get_or_init(Default::default);
    cache.lock().unwrap().insert(media.key(), known);
    let of = |video: &str| autoplay_context_for_media(&media, video, None).pack_episodes;
    assert_eq!(of("tt9900001:1:1"), Some(8));
    assert_eq!(of("tt9900001:2:1"), None, "one says nothing");
}

/// What its files may be called, and since when, the index inside the app says before anyone is asked.
#[test]
fn play_knows_a_film_by_every_name_it_has() {
    crate::init_test_backend();
    let film =
        json!({"id": "tt5311514", "type": "movie", "name": "Your Name.", "releaseInfo": "2017"});
    let film = Media::from_json(&film, "https://a.invalid/manifest.json").unwrap();
    let ctx = autoplay_context_for_media(&film, "tt5311514", None);
    assert_eq!(ctx.titles[0], "Your Name.", "the one on screen first");
    assert_eq!((ctx.year, &ctx.other_years[..]), (Some(2017), &[2016][..]));
    let asked = release::Asked::new(&ctx);
    for (file, its) in [
        ("Kimi.no.Na.wa.2016.1080p.BluRay.x264.mkv", true),
        ("Your.Name.2016.1080p.BluRay.x264.mkv", true),
        ("Kimi.no.Na.wa.1954.1080p.mkv", false),
    ] {
        let hints = json!({ "filename": file });
        let s = source_of(
            "A",
            &json!({"url": "https://x.invalid/k", "behaviorHints": hints}),
        );
        assert_eq!(asked.is_named_in(&release::Names::of(&s)), its, "{file}");
    }
}

// ------------------------------------------------------------------ the Italian copy

/// A film Italians know under another title, in Italian.
fn robinsons() -> AutoplayContext {
    AutoplayContext {
        titles: vec!["Meet the Robinsons".into()],
        year: Some(2007),
        expected_seconds: Some(5700.),
        preferred_language: Some("italian".into()),
        original_language: Some("english".into()),
        strict_title: true,
        ..Default::default()
    }
}

#[test]
fn a_wrong_copy_that_answers_first_does_not_lose_the_right_one() {
    let (port, _) = films();
    for (kind, wrong) in [("wrong-first", 0), ("wrong-last", 600)] {
        let streams = json!([
            stream(
                port,
                &format!("/0/eng/20000/5700/0/{kind}en.mkv"),
                "Meet.the.Robinsons.2007.2160p.HDR.WEB-DL-EN.mkv",
                20.
            ),
            stream(
                port,
                &format!("/{wrong}/ita/15000/7200/0/{kind}w.mkv"),
                "Un Altro Film (2007) ITA 1080p.mkv",
                15.
            ),
            stream(
                port,
                &format!("/250/ita/8000/5700/0/{kind}r.mkv"),
                "I Robinson - Una Famiglia Spaziale (2007) ITA 1080p.mkv",
                8.
            ),
        ]);
        let pick = run(async {
            install(kind, Duration::ZERO, Some(streams)).await;
            autoplay_for(kind, "x", robinsons()).await
        });
        let best = pick.best.unwrap().filename;
        assert!(best.starts_with("I Robinson"), "{kind}: {best}");
        assert!(pick.in_language);
    }
}

#[test]
fn of_two_films_with_one_name_the_length_tells_which_it_is() {
    let (port, _) = films();
    let ctx = AutoplayContext {
        titles: vec!["Dune".into()],
        shared_titles: vec!["Dune".into()],
        year: Some(2021),
        expected_seconds: Some(9300.),
        preferred_language: Some("italian".into()),
        strict_title: true,
        ..Default::default()
    };
    let film = |path: &str, name: &str, gb: f64| stream(port, path, name, gb);
    let streams = json!([
        film(
            "/0/eng/20000/9300/0/dune-en.mkv",
            "Dune.2021.2160p.HDR.WEB-DL-EN.mkv",
            20.
        ),
        // The one of 1984.
        film(
            "/0/ita/15000/8220/0/dune-old.mkv",
            "Dune [BDRip 1080p] ITA.mkv",
            15.
        ),
        film(
            "/100/ita/8000/9300/0/dune-new.mkv",
            "Dune [BluRay 1080p] ITA ENG.mkv",
            8.
        ),
    ]);
    let mut by_hand: Vec<Source> = (streams.as_array().unwrap().iter())
        .map(|v| source_of("A", v))
        .collect();
    let pick = run(async {
        install("namesakes", Duration::ZERO, Some(streams)).await;
        autoplay_for("namesakes", "x", ctx.clone()).await
    });
    assert_eq!(
        pick.best.unwrap().filename,
        "Dune [BluRay 1080p] ITA ENG.mkv"
    );
    assert!(pick.rest.iter().all(|s| !s.filename.contains("BDRip")));
    // Who chooses by hand sees them all.
    classify_manual_sources_with(&mut by_hand, &ctx);
    assert!(by_hand.len() == 3 && by_hand.iter().all(|s| !s.off_title));
}

#[test]
fn after_an_italian_copy_come_the_other_italian_ones() {
    let (port, _) = films();
    let ita = |i: u64| {
        let name = format!("I Robinson - Una Famiglia Spaziale (2007) ITA 1080p {i}.mkv");
        stream(
            port,
            &format!("/0/ita/{}/5700/0/hd{i}.mkv", 9000 - i * 1000),
            &name,
            9. - i as f64,
        )
    };
    let english = stream(
        port,
        "/0/eng/20000/5700/0/en.mkv",
        "Meet.the.Robinsons.2007.2160p.HDR.WEB-DL-EN.mkv",
        20.,
    );
    let pick = run(async {
        install(
            "dubbed",
            Duration::ZERO,
            Some(json!([english, ita(1), ita(2), ita(3)])),
        )
        .await;
        autoplay_for("dubbed", "x", robinsons()).await
    });
    let best = pick.best.unwrap().filename;
    let rest = names(&pick.rest);
    assert!(best.ends_with("1.mkv"), "{best}, then {rest:?}");
    // (Of those one that is known to work goes before one that was not checked.)
    assert!(rest[..2].iter().all(|n| n.contains("ITA")), "{rest:?}");
    assert!(rest[2].ends_with("EN.mkv"));
}

// ------------------------------------------------------------------ what comes next

#[test]
fn what_was_found_to_work_comes_before_what_nobody_checked() {
    let (port, _) = films();
    // An Italian viewer and a film nobody has in Italian.
    let film = |what: &str, i: u64, gb: u64| {
        let path = format!("/0/{what}/{}/7200/0/{what}{i}.mkv", gb * 1000);
        link(
            port,
            &path,
            &format!("Film.2020.2160p.WEB-DL-{what}{i}.mkv"),
            gb as f64,
        )
    };
    let mut list: Vec<Source> = (0..4).map(|i| film("eng", i, 40 - i)).collect();
    list.extend((0..16).map(|i| film("404", i, 30 - i)));
    let ctx = AutoplayContext {
        preferred_language: Some("italian".into()),
        original_language: Some("english".into()),
        ..Default::default()
    };
    let pick = run(pick_source_with(list, &ctx));
    assert!(pick.best.unwrap().filename.contains("eng0"));
    let next = names(&pick.rest)[..3].join(" ");
    assert_eq!(next.matches("eng").count(), 3, "{next}");
}

/// An Italian viewer: the best Italian file works, and nothing marked Italian is any better.
#[test]
fn only_what_may_be_better_is_checked_any_further() {
    let (port, came) = films();
    let film = |ms: u64, lang: &str, gb: u64, name: &str| {
        let path = format!("/{ms}/{lang}/{}/7200/0/{name}.mkv", gb * 1000);
        link(port, &path, &format!("Film.2020.{name}.mkv"), gb as f64)
    };
    let mut list = vec![film(0, "ita", 20, "iTA.2160p.HDR.WEB-DL")];
    list.extend((0..9).map(|i| film(900, "ita", 15 - i, &format!("iTA.1080p.WEB-DL-{i}"))));
    list.extend((0..4).map(|i| film(900, "eng", 60 - i, &format!("2160p.HDR.REMUX-{i}"))));
    let ctx = AutoplayContext {
        preferred_language: Some("italian".into()),
        original_language: Some("english".into()),
        ..Default::default()
    };
    let choose = |list: Vec<Source>| {
        let started = std::time::Instant::now();
        let pick = run(pick_source_with(list, &ctx));
        (pick.best.unwrap().filename, started.elapsed())
    };
    let (best, took) = choose(list.clone());
    assert!(best.contains("iTA.2160p"), "{best}");
    assert!(took < Duration::from_millis(1900), "{took:?}");
    // One that says it has several languages may be better than the nine before it.
    list[0] = film(0, "ita", 16, "iTA.1080p.WEB-DL-A");
    list.push(film(300, "ita", 30, "MULTi.2160p.HDR.WEB-DL"));
    let before = came.load(Ordering::SeqCst);
    let (best, took) = choose(list);
    assert!(best.contains("MULTi"), "{best}");
    assert!(took < Duration::from_millis(2300), "{took:?}");
    let asked = came.load(Ordering::SeqCst) - before;
    assert!(asked <= 12, "the first round and that one: {asked}");
}

// ------------------------------------------------------------------ a debrid service at work

/// A debrid service with an add-on before it: `/<ready after ms>/<language>/<MB>/<name>` is its
/// notice until so long after it was first asked for, then a two-hour film (those called `…LATE…`
/// take their time to answer). Also what was asked for, in order.
fn debrid() -> (u16, Arc<Mutex<Vec<String>>>) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let first = Mutex::new(HashMap::<String, std::time::Instant>::new());
    let log = asked.clone();
    let (port, _) = serve(move |request, stream| {
        let path = request.split(' ').nth(1).unwrap_or("").to_owned();
        let p: Vec<&str> = path.split('/').collect();
        if p[1] == "videos" {
            let _ = stream.write_all(&answer("200 OK", "video/mp4", &[0; 9000]));
            return;
        }
        let head = !request.to_lowercase().contains("range: bytes=0-0");
        if !head {
            log.lock().unwrap().push(p[4].to_owned());
        }
        let late = u64::from(p[4].contains("LATE")) * 240;
        std::thread::sleep(Duration::from_millis(60 + late));
        let since = *first
            .lock()
            .unwrap()
            .entry(path.clone())
            .or_insert_with(std::time::Instant::now);
        if since.elapsed() < Duration::from_millis(p[1].parse().unwrap()) {
            let to = "HTTP/1.1 302 Found\r\nLocation: /videos/downloading_v2.mp4\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(to.as_bytes());
            return;
        }
        let total = p[3].parse::<u64>().unwrap() * 1_000_000;
        let mut body = mkv(p[2], 7200., p[4].contains("1080p"));
        if !head {
            body.truncate(1);
        }
        let head = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Type: video/x-matroska\r\nContent-Range: bytes 0-{}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len() - 1,
            body.len()
        );
        let _ = stream.write_all(&[head.as_bytes(), &body].concat());
    });
    (port, asked)
}

const NEVER: u64 = 3_600_000;

/// `name` as add-on number `by` offers it.
fn offered(port: u16, ready: u64, lang: &str, gb: u64, name: &str, by: u8) -> Source {
    let mut offer = stream(
        port,
        &format!("/{ready}/{lang}/{}/{name}?{by}", gb * 1000),
        name,
        gb as f64,
    );
    offer["name"] = json!(format!("[RD+] Add-on {by}"));
    source_of(&format!("addon {port}"), &offer)
}

#[test]
fn a_file_being_fetched_is_asked_for_again() {
    let (port, asked) = debrid();
    let (soon, never) = (
        "Film.2020.2160p.HDR.REMUX-SOON.mkv",
        "Film.2020.2160p.HDR.REMUX-NEVER.mkv",
    );
    let list = vec![
        offered(port, NEVER, "eng", 60, never, 1),
        // (The same file through two more add-ons: they would say the same.)
        offered(port, NEVER, "eng", 60, never, 2),
        offered(port, NEVER, "eng", 60, never, 3),
        offered(port, 900, "eng", 50, soon, 1),
        offered(port, 900, "eng", 50, soon, 2),
    ];
    let started = std::time::Instant::now();
    let pick = run(pick_source_with(list, &AutoplayContext::default()));
    let took = started.elapsed();
    assert_eq!(pick.best.unwrap().filename, soon);
    assert!(took < Duration::from_secs(4), "{took:?}");
    assert!(pick.rest.is_empty(), "{:?}", names(&pick.rest));
    let asked = asked.lock().unwrap();
    assert!(asked.iter().all(|a| a.ends_with("?1")), "{asked:?}");
    let times = |name: &str| asked.iter().filter(|a| a.starts_with(name)).count();
    assert_eq!(times(soon), 2, "{asked:?}");
    assert!(times(never) <= 3, "{asked:?}");
}

#[test]
fn what_works_does_not_wait_for_what_is_no_better() {
    let (port, _) = debrid();
    let film = |ready: u64, gb: u64, name: &str| {
        offered(port, ready, "eng", gb, &format!("Film.2020.{name}.mkv"), 1)
    };
    let choose = |list: Vec<Source>| {
        let started = std::time::Instant::now();
        let pick = run(pick_source_with(list, &AutoplayContext::default()));
        (pick.best.unwrap().filename, started.elapsed())
    };
    let (name, _) = choose(vec![
        film(900, 22, "2160p.HDR.WEB-DL-A"),
        film(0, 20, "2160p.HDR.WEB-DL-B"),
    ]);
    assert!(name.contains("-B"), "{name}");
    // Nor in the next round, after the first six.
    let mut list = vec![film(0, 30, "2160p.HDR.WEB-DL-E")];
    list.extend((0..5).map(|i| film(NEVER, 40 - i, &format!("2160p.HDR.WEB-DL-LATE{i}"))));
    list.extend((0..4).map(|i| film(NEVER, 60 - i, &format!("2160p.HDR.WEB-DL-F{i}"))));
    let (name, took) = choose(list);
    assert!(name.contains("-E."), "{name}");
    assert!(took < Duration::from_millis(1900), "{took:?}");
    // One better by a whole class is worth two seconds.
    let (name, _) = choose(vec![
        film(900, 22, "2160p.HDR.WEB-DL-C"),
        film(0, 9, "1080p.WEB-DL-LATE"),
    ]);
    assert!(name.contains("-C"), "{name}");
}

/// An Italian viewer, and a film the service has only in English.
#[test]
fn another_language_is_better_than_nothing() {
    let (port, _) = debrid();
    let mut list: Vec<Source> = (0..20)
        .map(|i| {
            let name = format!("Film.2020.iTA.2160p.HDR.WEB-DL-{i}.mkv");
            offered(port, NEVER, "ita", 60 - i, &name, 1)
        })
        .collect();
    list.push(offered(
        port,
        0,
        "eng",
        20,
        "Film.2020.2160p.HDR.WEB-DL-EN.mkv",
        1,
    ));
    let ctx = AutoplayContext {
        preferred_language: Some("italian".into()),
        original_language: Some("english".into()),
        ..Default::default()
    };
    let started = std::time::Instant::now();
    let pick = run(pick_source_with(list.clone(), &ctx));
    let took = started.elapsed();
    assert!(pick.best.unwrap().filename.contains("-EN"));
    assert!(!pick.in_language);
    assert!(took < PROBE_EMPTY_BUDGET * 2, "{took:?}");
    // One in Italian that is ready in the meantime goes first.
    list[3] = offered(
        port,
        3000,
        "ita",
        30,
        "Film.2020.iTA.2160p.HDR.WEB-DL-AT-LAST.mkv",
        1,
    );
    let pick = run(pick_source_with(list, &ctx));
    assert!(pick.best.unwrap().filename.contains("-AT-LAST"));
    assert!(pick.in_language);
}

/// Some services play a short clip in the film's place, under its own name.
#[test]
fn a_notice_is_no_answer_to_be_remembered() {
    let (port, came) = films();
    let src = link(
        port,
        "/0/eng/5/200/0/film.mkv",
        "Film.2020.2160p.REMUX.mkv",
        60.,
    );
    let pick = || {
        run(pick_source_with(
            vec![src.clone()],
            &AutoplayContext::default(),
        ))
    };
    assert_eq!(pick().debrid.as_deref(), Some(NOTICE));
    let asked = came.load(Ordering::SeqCst);
    assert_eq!(asked, 2, "asked again, once: it does not say that it comes");
    std::thread::sleep(FETCHING_PAUSE);
    assert_eq!(pick().debrid.as_deref(), Some(NOTICE));
    assert!(
        came.load(Ordering::SeqCst) > asked,
        "it may be there by now"
    );
}

/// The same for an episode out of a whole season, whose size says nothing of the file's. (Found with
/// real add-ons: once the line was known the clip fitted it better than the episode did.)
#[test]
fn a_notice_is_no_episode_either() {
    let (port, _) = films();
    let season = |path: &str, tag: &str, release: &str| {
        source_of(
            &format!("addon {port}"),
            &json!({"url": format!("http://127.0.0.1:{port}{path}"),
                "behaviorHints": {"filename": format!("Show.S01.{release}-{tag}.mkv")},
                "description": format!("Show.S01.{release}-{tag}\n💾 90 GB")}),
        )
    };
    let list = vec![
        season("/0/eng/5/600/0/clip.mkv", "CLIP", "2160p.HDR.WEB-DL"),
        // (No quality in its name: the season's size says enough.)
        season("/1/eng/6/600/0/clip.mkv", "CLIP", "WEB-DL"),
        season(
            "/60/eng/9000/3000/0/episode.mkv",
            "EPISODE",
            "2160p.HDR.WEB-DL",
        ),
    ];
    assert!(list.iter().all(|s| s.pack));
    let ctx = AutoplayContext {
        episode_code: Some((1, 1)),
        pack_episodes: Some(9),
        ..Default::default()
    };
    let pick = run(pick_source_with(list, &ctx));
    assert!(pick.best.unwrap().filename.contains("EPISODE"));
    assert!(pick.rest.is_empty(), "{:?}", names(&pick.rest));
}

/// A service that is fetching the file, and a second one that refuses: the first is waited for.
#[test]
fn a_refusal_of_a_copy_does_not_call_off_the_fetching() {
    let first = Mutex::new(None::<std::time::Instant>);
    let (port, _) = serve(move |request, stream| {
        let path = request.split(' ').nth(1).unwrap_or("").to_owned();
        let to = |clip: &str| {
            format!("HTTP/1.1 302 Found\r\nLocation: /videos/{clip}.mp4\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        };
        if path.starts_with("/videos/") {
            let _ = stream.write_all(&answer("200 OK", "video/mp4", &[0; 9000]));
            return;
        }
        if path == "/b" {
            let _ = stream.write_all(to("failed_access_v2").as_bytes());
            return;
        }
        let since = *(first.lock().unwrap()).get_or_insert_with(std::time::Instant::now);
        if since.elapsed() < Duration::from_millis(900) {
            let _ = stream.write_all(to("downloading_v2").as_bytes());
            return;
        }
        let body = mkv("eng", 7200., false);
        let head = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Type: video/x-matroska\r\nContent-Range: bytes 0-{}/20000000000\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len() - 1,
            body.len()
        );
        let _ = stream.write_all(&[head.as_bytes(), &body].concat());
    });
    let copy = |path: &str, tag: &str| {
        let mut one = stream(port, path, "Film.2020.2160p.HDR.WEB-DL-A.mkv", 20.);
        one["name"] = json!(format!("[{tag}+] Add-on"));
        source_of(&format!("addon {port}"), &one)
    };
    let list = vec![copy("/a", "RD"), copy("/b", "AD")];
    assert_eq!(group_releases(&list, None).len(), 1);
    let pick = run(pick_source_with(list, &AutoplayContext::default()));
    assert!(pick.best.is_some(), "{:?}", pick.debrid);
}

/// What the service lacks, as the add-on says: asked for only where nothing it has is left, and no
/// more than two of them, for each is fetched into the viewer's account.
#[test]
fn what_would_have_to_be_fetched_comes_last() {
    let (port, asked) = debrid();
    let film = |ready: u64, gb: u64, name: &str, mark: &str| {
        let mut one = stream(
            port,
            &format!("/{ready}/eng/{}/{name}", gb * 1000),
            name,
            gb as f64,
        );
        one["name"] = json!(format!("[{mark}] Torrentio\n2160p"));
        source_of(&format!("addon {port}"), &one)
    };
    for mark in ["RD download", "RD⏳", "RD⬇️"] {
        assert!(film(0, 40, "a.mkv", mark).uncached, "{mark}");
    }
    assert!(!film(0, 40, "a.mkv", "RD+").uncached && !film(0, 40, "a.mkv", "RD⚡").uncached);
    let mut list: Vec<Source> = (0..6)
        .map(|i| {
            let name = format!("Film.2020.2160p.HDR.WEB-DL-U{i}.mkv");
            film(NEVER, 60 - i, &name, "RD download")
        })
        .collect();
    let ready = "Film.2020.2160p.HDR.WEB-DL-READY.mkv";
    list.push(film(0, 20, ready, "RD+"));
    let ctx = AutoplayContext::default();
    let order = play_order_with_ctx(&list, &ctx);
    assert_eq!(order[0].filename, ready);
    let pick = run(pick_source_with(order, &ctx));
    assert_eq!(pick.best.unwrap().filename, ready);
    // Nothing else is there: the best two are asked for, again and again.
    list.pop();
    let pick = run(pick_source_with(play_order_with_ctx(&list, &ctx), &ctx));
    assert_eq!(pick.debrid.as_deref(), Some(FETCHING));
    let asked = asked.lock().unwrap();
    let begun: HashSet<&String> = asked.iter().filter(|a| a.contains("-U")).collect();
    assert_eq!(begun.len(), 2, "{asked:?}");
}

// ------------------------------------------------------------------ streams of the web

/// A film as a playlist, whose add-on says how large the film is.
#[test]
fn a_playlist_is_not_measured_by_the_films_size() {
    let (port, _) = serve(|_, stream| {
        let head = "HTTP/1.1 206 Partial Content\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Range: bytes 0-0/300\r\nContent-Length: 1\r\nConnection: close\r\n\r\n#";
        let _ = stream.write_all(head.as_bytes());
    });
    let film = link(port, "/master.m3u8", "Film.2020.2160p.WEB-DL.mkv", 1.2);
    let found = run(probe_one(film.clone(), None)).unwrap();
    assert!(found.ok && found.debrid.is_none(), "{found:?}");
    let pick = run(pick_source_with(vec![film], &AutoplayContext::default()));
    let best = pick.best.unwrap();
    assert_eq!(
        best.size_bytes,
        Some(1_200_000_000),
        "the film's, as it was said"
    );
    // And one that nobody stated stays unknown.
    let bare = json!({"title": "Film 1080p", "url": format!("http://127.0.0.1:{port}/b.m3u8")});
    let bare = source_of(&format!("addon {port}"), &bare);
    let pick = run(pick_source_with(vec![bare], &AutoplayContext::default()));
    assert_eq!(pick.best.unwrap().size_bytes, None);
}

#[test]
fn links_that_share_no_more_than_a_bare_name_are_no_copies() {
    let web = |host: u8, name: &str, title: &str| {
        let hints = json!({ "filename": name });
        source_of(
            "Web",
            &json!({"title": title, "url": format!("https://h{host}.invalid/x"), "behaviorHints": hints}),
        )
    };
    let bare: Vec<Source> = (0..3).map(|h| web(h, "master.m3u8", "Film")).collect();
    assert_eq!(group_releases(&bare, None).len(), 3);
    let named: Vec<Source> = (0..3)
        .map(|h| web(h, "", "Film.2020.1080p.WEB-DL.mkv"))
        .collect();
    assert_eq!(group_releases(&named, None).len(), 1);
    // One name in two resolutions is two releases.
    let two = [
        web(1, "Film.2020.mkv", "Film 2160p"),
        web(2, "Film.2020.mkv", "Film 1080p"),
    ];
    assert_eq!(group_releases(&two, None).len(), 2);
}

/// Only a large file from far away says how fast the line is.
#[test]
fn a_small_host_is_no_measure_of_the_line() {
    let at = |url: &str, gb: f64| {
        let hints = json!({"videoSize": (gb * 1e9) as u64});
        source_of(
            "A",
            &json!({"title": "Film 2160p", "url": url, "behaviorHints": hints}),
        )
    };
    assert!(measures_the_line(&at("https://cdn.invalid/film", 20.)));
    assert!(!measures_the_line(&at("https://cdn.invalid/film", 0.4)));
    assert!(!measures_the_line(&at(
        "http://192.168.1.20:8096/film",
        20.
    )));
    let mut unknown = at("https://cdn.invalid/film", 20.);
    unknown.size_bytes = None;
    assert!(!measures_the_line(&unknown));
    let mut led_home = at("https://cdn.invalid/film", 20.);
    led_home.address = Some("http://10.0.0.2/film".into());
    assert!(!measures_the_line(&led_home));
}

/// The address a link led to is where the film is opened; the link stays with it, to be asked again.
#[test]
fn the_add_ons_link_is_kept_beside_the_address_it_led_to() {
    let (port, _) = serve(|request, stream| {
        if request.contains(" /link") {
            let to = "HTTP/1.1 302 Found\r\nLocation: /The Film.mkv?sig=1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(to.as_bytes());
            return;
        }
        let body = mkv("eng", 7200., false);
        let head = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Type: video/x-matroska\r\nContent-Range: bytes 0-{}/20000000000\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len() - 1,
            body.len()
        );
        let _ = stream.write_all(&[head.as_bytes(), &body].concat());
    });
    let mut film = link(port, "/link", "Film.2020.2160p.WEB-DL.mkv", 20.);
    film.headers = vec![("Authorization".into(), "x".into())];
    let pick = run(pick_source_with(
        vec![film.clone()],
        &AutoplayContext::default(),
    ));
    let best = pick.best.unwrap();
    assert_eq!((&best.url, &best.headers), (&film.url, &film.headers));
    assert!(best.opens_at().ends_with("/The%20Film.mkv?sig=1"));
}

/// An address in the viewer's home that an add-on on the internet names: Play lets it be, who
/// chooses by hand sees what it is.
#[test]
fn nobody_in_the_internet_has_play_knock_at_the_routers_door() {
    let film = |url: &str| source_of("A", &json!({"title": "Film 2020 2160p", "url": url}));
    let router = film("http://192.168.1.1/film.mkv");
    assert!(leads_home("https://addon.invalid/manifest.json", &router));
    assert!(leads_home(
        "https://addon.invalid/manifest.json",
        &film("http://127.0.0.1:9/film.mkv")
    ));
    assert!(!leads_home(
        "http://192.168.1.5:7000/manifest.json",
        &film("http://192.168.1.5:7000/x")
    ));
    assert!(!leads_home(
        "https://addon.invalid/manifest.json",
        &film("https://cdn.invalid/x")
    ));
    let mut list = vec![router];
    list[0].at_home = true;
    let ctx = AutoplayContext::simple("Film", Some(2020), None);
    assert!(classify_and_order(&mut list.clone(), &ctx).is_empty());
    classify_manual_sources_with(&mut list, &ctx);
    assert_eq!(list[0].doubt(), Some("In your home network"));
}

/// The chooser hides nothing that an add-on offers for a title; it says what it doubts.
#[test]
fn who_chooses_by_hand_sees_what_play_refuses() {
    let hints = |name: &str| json!({"filename": name, "videoSize": 9_000_000_000u64});
    let one = |i: u8, name: &str| {
        source_of(
            "A",
            &json!({"title": name, "url": format!("https://x.invalid/{i}"), "behaviorHints": hints(name)}),
        )
    };
    let mut list = vec![
        one(1, "Judy.BDRemux.1080p.mkv"),
        source_of(
            "B",
            &json!({"title": "Original Audio", "name": "4K", "url": "https://x.invalid/2"}),
        ),
        one(3, "Digger.2026.1080p.WEB.mkv"),
    ];
    let ctx = AutoplayContext::simple("Digger", Some(2026), None);
    classify_manual_sources_with(&mut list, &ctx);
    let told: Vec<_> = list.iter().map(|s| (s.url.as_str(), s.doubt())).collect();
    assert_eq!(
        told,
        [
            ("https://x.invalid/3", None),
            ("https://x.invalid/2", None),
            ("https://x.invalid/1", Some("May be another title")),
        ]
    );
    // Play takes the one that names nothing when there is no other, and the wrong one never.
    let order = classify_and_order(&mut list, &ctx);
    let order: Vec<_> = order
        .iter()
        .filter(|s| !s.off_title)
        .map(|s| s.url.as_str())
        .collect();
    assert_eq!(order, ["https://x.invalid/3", "https://x.invalid/2"]);
}

// ------------------------------------------------------------------ waits and words

#[test]
fn a_link_that_says_nothing_does_not_hold_the_other_add_ons_up() {
    let (port, _) = films();
    let ctx = || AutoplayContext {
        titles: vec!["Film".into()],
        year: Some(2020),
        strict_title: true,
        ..Default::default()
    };
    let took = run(async {
        let silent = stream(
            port,
            "/60000/eng/3000/7200/0/x.mkv",
            "Film.2020.1080p.WEB-DL-X.mkv",
            3.,
        );
        let top = stream(
            port,
            "/0/eng/20000/7200/0/t.mkv",
            "Film.2020.2160p.HDR.WEB-DL-TOP.mkv",
            20.,
        );
        install("silent-link", Duration::ZERO, Some(json!([silent]))).await;
        install(
            "silent-link",
            Duration::from_millis(300),
            Some(json!([top])),
        )
        .await;
        install("silent-link", Duration::from_secs(60), Some(json!([]))).await;
        let started = std::time::Instant::now();
        let pick = autoplay_for("silent-link", "x", ctx()).await;
        assert!(pick.best.unwrap().filename.ends_with("TOP.mkv"));
        started.elapsed()
    });
    assert!(took < Duration::from_millis(4500), "{took:?}");
}

/// Who chooses by hand does not wait for the slowest add-on, and what Play was told is there at once.
#[test]
fn the_list_fills_as_the_add_ons_answer() {
    let kind = "as-they-come";
    let one = |i: u8| {
        json!([stream(
            1,
            &format!("/{i}"),
            &format!("Film.2020.1080p.WEB-DL-{i}.mkv"),
            3.
        )])
    };
    let media = json!({"id": "x", "type": kind, "name": "Film", "releaseInfo": "2020"});
    let media = Media::from_json(&media, "https://a.invalid/manifest.json").unwrap();
    run(async {
        install(kind, Duration::ZERO, Some(one(1))).await;
        install(kind, Duration::from_millis(1500), Some(one(2))).await;
        let started = std::time::Instant::now();
        let mut told = Vec::new();
        let found = sources_as_they_come(&media, "x", |list| {
            told.push((started.elapsed(), list.len()));
        });
        let (list, failed) = found.await.unwrap();
        assert!(started.elapsed() >= Duration::from_millis(1500) && failed.is_empty());
        assert_eq!(names(&list).len(), 2);
        let (first, found) = told[0];
        assert!(
            first < Duration::from_millis(1200) && found == 1,
            "{told:?}"
        );
        // Play asks, and the sheet has its answer without asking anybody.
        assert_eq!(play_sources(kind, "x", None).await.0.len(), 2);
        let started = std::time::Instant::now();
        let again = sources_as_they_come(&media, "x", |_| {}).await.unwrap();
        assert!(again.0.len() == 2 && started.elapsed() < Duration::from_millis(1000));
    });
}

/// Regression: until the last add-on had answered equals stood in the order they came in, then
/// in the add-ons' order in Settings, and only then a file that two offer was one row: the list
/// moved under the pointer.
#[test]
fn the_rows_seen_stay_where_they_are_when_the_last_add_on_answers() {
    let kind = "rows-stay";
    let some = |ids: &[u8]| {
        let film = |i: &u8| {
            let name = format!("Film.2020.1080p.WEB-DL-{i}.mkv");
            stream(1, &format!("/{i}"), &name, 3.)
        };
        json!(ids.iter().map(film).collect::<Vec<_>>())
    };
    let media = json!({"id": "x", "type": kind, "name": "Film", "releaseInfo": "2020"});
    let media = Media::from_json(&media, "https://a.invalid/manifest.json").unwrap();
    run(async {
        // The first in Settings is the slowest, and offers one file of the second's too.
        install(kind, Duration::from_millis(900), Some(some(&[1, 2]))).await;
        install(kind, Duration::from_millis(400), Some(some(&[3, 2]))).await;
        install(kind, Duration::ZERO, Some(some(&[4, 5]))).await;
        let mut told = Vec::new();
        let found = sources_as_they_come(&media, "x", |list| told.push(list));
        let list = found.await.unwrap().0;
        assert_eq!(list.len(), 5);
        assert!(told.len() >= 2);
        for seen in told {
            let still = &list[..seen.len()];
            assert_eq!(names(&seen), names(still), "what was seen has moved");
        }
    });
}

#[test]
fn few_lists_are_kept_and_a_film_leaves_only_its_own() {
    let kind = "kept-lists";
    run(async {
        let one = json!([stream(1, "/a", "Film.2020.1080p.WEB-DL.mkv", 3.)]);
        install(kind, Duration::ZERO, Some(one)).await;
        for id in ["1", "2", "3", "4", "5"] {
            assert_eq!(play_sources(kind, id, None).await.0.len(), 1);
        }
    });
    assert!(kept_sources(kind, "1").is_none());
    assert!(AHEAD.get().unwrap().lock().unwrap().len() <= MOST_AHEAD);
}

#[test]
fn add_ons_that_are_down_have_not_said_that_there_is_nothing() {
    let say = |kind: &'static str, streams: Option<Value>| {
        let pick = run(async {
            install(kind, Duration::ZERO, streams).await;
            let ctx = AutoplayContext::simple("Film", None, None);
            autoplay_for(kind, "x", ctx).await
        });
        pick.debrid
    };
    assert_eq!(say("all-down", None).as_deref(), Some(NO_ANSWER));
    assert_eq!(say("nothing", Some(json!([]))).as_deref(), Some(NO_SOURCES));
}

#[test]
fn names_are_read_for_what_they_say() {
    let of = |name: &str| {
        source_of(
            "A",
            &json!({"title": name, "url": "https://x.invalid/a",
            "behaviorHints": {"filename": name, "videoSize": 14_000_000_000u64}}),
        )
    };
    for (name, quality) in [
        (
            "Film.2024.1080p.UHD.BluRay.DV.HDR.x265.DDP7.1-GRP.mkv",
            "1080p",
        ),
        ("Film.2024.UHD.BluRay.1080p.x265-GRP.mkv", "1080p"),
        ("Film.2024.720p.UHD.BluRay.x264-GRP.mkv", "720p"),
        ("Film.2024.2160p.UHD.BluRay.REMUX-GRP.mkv", "4K"),
        ("Film.2024.UHD.BluRay.REMUX-GRP.mkv", "4K"),
        ("Film.2024.4K.WEB-DL-GRP.mkv", "4K"),
        ("Film.1966.4K.Remaster.1080p.BluRay-GRP.mkv", "1080p"),
        ("Film 4K 2160p", "4K"),
        ("Film_2024_2160p_WEB.mkv", "4K"),
    ] {
        assert_eq!(of(name).quality, Some(quality), "{name}");
    }
    // Between underscores as well.
    assert!(is_cinema_copy("Nosferatu_2024_1080p_TS.mkv"));
    assert_eq!(codec_in("Dune_2021_x265_1080p"), Some(Codec::Hevc));
    assert_eq!(find_hdr("Dune_2021_HDR10+_2160p"), Some("HDR10+"));
    assert_eq!(source_tier("Dune_2021_REMUX_2160p"), Some(4));
    // What comes along with a season says nothing of its episodes.
    let pack = "[Group] Attack on Titan (S01-S04 + OVA + NCOP/NCED) [BD 1080p]";
    let mut list = vec![source_of(
        "A",
        &json!({"title": format!("{pack}\nAttack on Titan - S01E01.mkv"), "url": "https://x.invalid/a",
        "behaviorHints": {"filename": "Attack on Titan - S01E01.mkv"}}),
    )];
    let ctx = AutoplayContext {
        episode_code: Some((1, 1)),
        ..AutoplayContext::simple("Attack on Titan", Some(2013), None)
    };
    classify_sources(&mut list, &ctx);
    assert!(list.len() == 1 && !list[0].off_title);
    // A channel, not two pictures side by side.
    assert!(!is_3d(
        "Alone.Australia.S01E01.1080p.SBS.WEB-DL.AAC2.0.H.264-GRP.mkv"
    ));
    for name in [
        "Film.2010.1080p.3D.HSBS.BluRay.mkv",
        "Film.2010.1080p.SBS.BluRay.mkv",
    ] {
        assert!(is_3d(name), "{name}");
    }
    // A film, whatever its name says.
    let mut list = vec![of("A.Complete.Unknown.2024.2160p.WEB-DL.HDR.mkv")];
    let ctx = AutoplayContext::simple("A Complete Unknown", Some(2024), None);
    classify_sources(&mut list, &ctx);
    assert!(!list[0].pack && !list[0].off_title);
}

// ------------------------------------------------------------------ what the device plays

/// The same film in three codecs, on a device that decodes `WITHOUT`'s not. In a process of its own:
/// links are checked on other threads.
#[test]
#[ignore = "run by a_file_the_device_cannot_decode_is_the_last_choice"]
fn a_press_of_play_on_a_device() {
    use super::super::decodes::tests::EVERYWHERE;
    let none = CodecDecode::default();
    let all = DecodeCaps::ALL_HARDWARE;
    let caps = match std::env::var("WITHOUT").unwrap().as_str() {
        "AV1" => DecodeCaps { av1: none, ..all },
        "HEVC" => DecodeCaps { hevc: none, ..all },
        _ => all,
    };
    EVERYWHERE.set(caps).unwrap();
    let (port, _) = films();
    let ctx = AutoplayContext {
        preferred_language: Some("italian".into()),
        ..Default::default()
    };
    // What the device lacks answers at once, the others take their time.
    let list = ["AV1", "HEVC", "H264"].map(|codec| {
        let name = format!("Film.2020.iTA.2160p.HDR.{codec}.WEB-DL.mkv");
        let late = u64::from(std::env::var("WITHOUT").as_deref() != Ok(codec)) * 150;
        link(
            port,
            &format!("/{late}/ita/9000/7200/0/{codec}.mkv"),
            &name,
            9.,
        )
    });
    let codecs = |of: &mut dyn Iterator<Item = &Source>| {
        let codecs: Vec<String> = of.map(|s| format!("{:?}", codec_of(s).unwrap())).collect();
        codecs.join(" ")
    };
    let pick = run(pick_source_with(list.to_vec(), &ctx));
    let mut manual = list.to_vec();
    classify_manual_sources_with(&mut manual, &ctx);
    println!(
        "PICK {}, by hand {}",
        codecs(&mut pick.best.iter().chain(&pick.rest)),
        codecs(&mut manual.iter())
    );
}

#[test]
fn a_file_the_device_cannot_decode_is_the_last_choice() {
    let me = std::env::current_exe().unwrap();
    let test = "backend::sources::choice_tests::a_press_of_play_on_a_device";
    // A television of before 2020, and a Windows without the extension from its store.
    for (without, first, last) in [
        ("nothing", "PICK Av1", ""),
        ("AV1", "PICK Hevc", "Av1"),
        ("HEVC", "PICK Av1", "Hevc"),
    ] {
        let out = std::process::Command::new(&me)
            .args([test, "--exact", "--ignored", "--nocapture"])
            .env("WITHOUT", without)
            .env_remove("VEYLO_DX_DATA")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        let pick = said.lines().find_map(|l| l.find("PICK").map(|at| &l[at..]));
        let pick = pick.unwrap_or(&said);
        let (picked, by_hand) = pick.split_once(", by hand ").unwrap_or((pick, ""));
        assert!(picked.starts_with(first), "without {without}: {pick}");
        assert!(
            picked.ends_with(last) && by_hand.ends_with(last),
            "without {without}: {pick}"
        );
    }
}

// ------------------------------------------------------------------ what a title's details tell

#[test]
fn a_titles_details_tell_its_releases_from_others() {
    // Played straight from a card: only its name and the year of its American premiere are known.
    let mut ctx = AutoplayContext::simple("Cinema Paradiso", Some(1990), None);
    let mut list = [
        "Nuovo.Cinema.Paradiso.1988.iTALiAN.1080p.BluRay.x264.mkv",
        "Cinema.Paradiso.1988.Directors.Cut.1080p.BluRay.x264.mkv",
    ]
    .map(|name| link(1, "/x", name, 9.))
    .to_vec();
    classify_sources(&mut list, &ctx);
    assert!(list.iter().all(|s| s.off_title));
    let details = TitleMeta {
        released: "1988-11-17T00:00:00.000Z".into(),
        country: "Italy, France".into(),
        runtime: "155 min".into(),
        alt_titles: vec!["Nuovo Cinema Paradiso".into()],
        ..Default::default()
    };
    assert!(ctx.add_details(&details), "it changes how names are read");
    assert!(!ctx.add_details(&details), "but only once");
    assert_eq!(ctx.expected_seconds, Some(9300.));
    assert_eq!(ctx.original_language.as_deref(), Some("italian"));
    classify_sources(&mut list, &ctx);
    assert!(list.iter().all(|s| !s.off_title));
}

#[test]
fn a_list_of_episodes_tells_of_every_season() {
    let episode = |season: i64, number: i64, released: &str| Episode {
        id: format!("tt1:{season}:{number}"),
        season,
        number,
        title: format!("Name {season}{number}"),
        original_title: String::new(),
        thumbnail: String::new(),
        overview: String::new(),
        released: released.into(),
    };
    let all = [
        episode(1, 1, "2014-05-06T00:00:00.000Z"),
        episode(1, 2, "2014-05-13T00:00:00.000Z"),
        episode(2, 1, "2016-12-27T00:00:00.000Z"),
        episode(2, 2, "2017-01-03T00:00:00.000Z"),
        episode(2, 3, ""),
        episode(0, 1, "2019-01-01T00:00:00.000Z"),
    ];
    let mut ctx = AutoplayContext::simple("Show", Some(2014), None);
    ctx.add_episodes(&all, (2, 2));
    assert_eq!(ctx.pack_episodes, Some(3));
    assert_eq!(ctx.seasons, [(1, 2), (2, 3)], "without the specials");
    assert_eq!(ctx.aired, Some((2016, 2017)));
    assert_eq!(ctx.episode_titles, ["Name 22"]);
    assert_eq!(ctx.other_episodes.len(), 5);
}

#[test]
fn a_tag_is_found_next_to_any_alphabet() {
    // (And fast: labels have flags, and with the word boundaries of every alphabet two thousand of
    // them took a second on a television.)
    assert!(hdr_any().as_str().contains(r"(?-u:\b)"));
    assert_eq!(find_quality("Дюна1080pБлюрей"), Some("1080p"));
    assert_eq!(find_hdr("Дюна.HDR10+"), Some("HDR10+"));
    assert_eq!(find_quality("Film 21080px 🇮🇹"), None);
    assert!(is_cinema_copy("ОппенгеймерHDTS.x264"));
    assert!(!is_cinema_copy("Camper.Hats.2160p.WEB-DL.🇬🇧"));
}
