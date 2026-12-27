mod common;
use common::Data;
use rustmedia_core::Core;
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread,
};
struct Reply {
    status: u16,
    body: Value,
    cache: &'static str,
    location: Option<String>,
}
impl Reply {
    fn ok(body: Value) -> Self {
        Self {
            status: 200,
            body,
            cache: "max-age=3600",
            location: None,
        }
    }
}
struct Server {
    addr: std::net::SocketAddr,
    paths: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}
impl Server {
    fn new(handler: impl Fn(&str) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let paths = Arc::new(Mutex::new(Vec::new()));
        let (s, p, h) = (stop.clone(), paths.clone(), Arc::new(handler));
        let join = thread::spawn(move || {
            let mut workers = Vec::new();
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                if s.load(Ordering::SeqCst) {
                    break;
                }
                let (p, h) = (p.clone(), h.clone());
                workers.push(thread::spawn(move || {
                    stream.set_read_timeout(Some(std::time::Duration::from_secs(2))).unwrap();
                    let mut all = Vec::new();
                    let mut buf = [0; 2048];
                    loop {
                        match stream.read(&mut buf) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => all.extend_from_slice(&buf[..n]),
                        }
                        if all.windows(4).any(|w| w == b"\r\n\r\n") { break; }
                        if all.len() > 32768 { return; }
                    }
                    let req = String::from_utf8_lossy(&all);
                    let path = req.lines().next().unwrap().split_whitespace().nth(1).unwrap().to_owned();
                    p.lock().unwrap().push(path.clone());
                    let reply = h(&path);
                    let body = reply.body.to_string();
                    let location = reply.location.map(|s| format!("Location: {s}\r\n")).unwrap_or_default();
                    let response = format!(
                        "HTTP/1.1 {} OK\r\nContent-Type: application/json\r\nCache-Control: {}\r\n{}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                        reply.status, reply.cache, location, body.len(), body
                    );
                    let _ = stream.write_all(response.as_bytes());
                }));
            }
            for worker in workers {
                worker.join().unwrap();
            }
        });
        Self {
            addr,
            paths,
            stop,
            join: Some(join),
        }
    }
    fn url(&self) -> String {
        format!("http://{}/configured/manifest.json?key=demo", self.addr)
    }
    fn count(&self, part: &str) -> usize {
        self.paths
            .lock()
            .unwrap()
            .iter()
            .filter(|p| p.contains(part))
            .count()
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        self.join.take().unwrap().join().unwrap();
    }
}
fn manifest() -> Value {
    json!({
        "id":"test.local","name":"Local test","version":"1.0.0","types":["movie","series","anime"],
        "resources":["catalog",{"name":"meta","types":["movie","series","anime"],"idPrefixes":["tt","kitsu:"]},{"name":"stream","types":["series"],"idPrefixes":["tt"]},"subtitles"],
        "catalogs":[{"type":"movie","id":"top","extra":[{"name":"search"},{"name":"skip"}]},{"type":"anime","id":"required","extra":[{"name":"search"},{"name":"genre","isRequired":true}]}],"unknown":{"preserve":true}
    })
}
async fn empty(core: &Core) {
    let a = core.execute(json!({"op":"addons"})).await.unwrap();
    for a in a["addons"].as_array().unwrap() {
        core.execute(json!({"op":"remove_addon","url":a["manifest_url"]}))
            .await
            .unwrap();
    }
}
async fn install(core: &Core, s: &Server) {
    core.execute(json!({"op":"install_addon","url":s.url()}))
        .await
        .unwrap();
}

#[tokio::test]
async fn startup_persistence_and_send_sync() {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<Core>();
    let d = Data::new();
    let core = d.core();
    assert_eq!(
        core.execute(json!({"op":"addons"})).await.unwrap()["addons"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    empty(&core).await;
    drop(core);
    assert_eq!(
        d.core().execute(json!({"op":"addons"})).await.unwrap()["addons"],
        json!([])
    );
}
#[tokio::test]
async fn paths_extras_cache_and_required_search() {
    let s = Server::new(|p| {
        if p.contains("manifest.json") {
            Reply::ok(manifest())
        } else {
            Reply::ok(json!({"metas":[{"id":"tt1","type":"movie","name":"Raw name"}],"custom":42}))
        }
    });
    let d = Data::new();
    let core = d.core();
    empty(&core).await;
    install(&core, &s).await;
    let req = json!({"op":"catalog","addon_url":s.url(),"type":"movie","id":"top","extra":{"search":"a/b & 日本","skip":10}});
    let a = core.execute(req.clone()).await.unwrap();
    let b = core.execute(req).await.unwrap();
    assert_eq!(a["cached"], false);
    assert_eq!(b["cached"], true);
    assert_eq!(b["custom"], 42);
    assert_eq!(s.count("/catalog/"), 1);
    assert!(s.paths.lock().unwrap().contains(&"/configured/catalog/movie/top/search=a%2Fb%20%26%20%E6%97%A5%E6%9C%AC&skip=10.json?key=demo".to_owned()));
    let result = core
        .execute(json!({"op":"search","query":"another"}))
        .await
        .unwrap();
    assert_eq!(result["groups"].as_array().unwrap().len(), 1);
    assert_eq!(result["groups"][0]["catalog_id"], "top");
    assert!(core
        .execute(json!({"op":"catalog","addon_url":s.url(),"type":"anime","id":"required"}))
        .await
        .is_err());
    assert_eq!(s.count("/anime/required/"), 0);
    assert_eq!(
        core.execute(json!({"op":"search","query":"anime","extra":{"genre":"Adventure"}}))
            .await
            .unwrap()["groups"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}
#[tokio::test]
async fn search_work_is_bounded_for_hostile_manifests() {
    // A manifest may legally declare thousands of search catalogs. One user
    // search must queue bounded work instead of one task (and one full manifest
    // copy) per catalog.
    let catalogs = (0..200)
        .map(|i| json!({"type":"movie","id":format!("c{i}"),"extra":[{"name":"search"}]}))
        .collect::<Vec<_>>();
    let hostile = json!({"id":"hostile.local","name":"Hostile","version":"1.0.0",
        "types":["movie"],"resources":["catalog"],"catalogs":catalogs});
    let s = Server::new(move |p| {
        if p.contains("manifest.json") {
            Reply::ok(hostile.clone())
        } else {
            Reply::ok(json!({"metas":[]}))
        }
    });
    let d = Data::new();
    let core = d.core();
    empty(&core).await;
    install(&core, &s).await;
    let result = core
        .execute(json!({"op":"search","query":"x"}))
        .await
        .unwrap();
    assert_eq!(result["groups"].as_array().unwrap().len(), 32);
    assert!(
        s.count("/catalog/") <= 32,
        "search queued {} catalog requests",
        s.count("/catalog/")
    );
}

#[tokio::test]
async fn durable_metadata_is_bounded_across_oversized_merges() {
    // Each response is under the 8 MiB transport cap but adds a brand-new large
    // field. Merging every field would grow this one durable row without bound;
    // the per-row budget must drop what does not fit.
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let s = Server::new(move |p| {
        if p.contains("manifest.json") {
            Reply::ok(manifest())
        } else if p.contains("/meta/") {
            let n = counter.fetch_add(1, Ordering::SeqCst);
            let mut body = json!({"meta":{"id":"tt1","type":"movie","name":"Bounded"}});
            body["meta"][format!("bulk{n}")] = json!("x".repeat(300 * 1024));
            Reply {
                status: 200,
                body,
                cache: "max-age=0",
                location: None,
            }
        } else {
            Reply::ok(json!({"metas":[]}))
        }
    });
    let d = Data::new();
    let core = d.core();
    empty(&core).await;
    install(&core, &s).await;
    core.execute(json!({"op":"set_library","type":"movie","id":"tt1",
        "addon_url":s.url(),"saved":true,"meta":{"id":"tt1","name":"Bounded"}}))
        .await
        .unwrap();
    for _ in 0..8 {
        core.execute(
            json!({"op":"meta","addon_url":s.url(),"type":"movie","id":"tt1","force":true}),
        )
        .await
        .unwrap();
    }
    assert_eq!(calls.load(Ordering::SeqCst), 8);
    let library = core.execute(json!({"op":"library"})).await.unwrap();
    let item = library["items"]
        .as_array()
        .unwrap()
        .first()
        .unwrap()
        .to_string();
    assert!(
        item.len() < 1_200_000,
        "durable metadata grew to {} bytes",
        item.len()
    );
}

#[tokio::test]
async fn streams_are_verbatim_filtered_and_never_persisted() {
    let raw = json!([{"name":"Provider\n1080p 🟢","title":"Title\r\nSecond line","description":"Untouched  text\nsize: 1 GB","url":"https://example.test/video?secret=do-not-persist","behaviorHints":{"bingeGroup":"raw"},"unknown":[1,{"x":true}]},{"infoHash":"0000000000000000000000000000000000000000","fileIdx":3}]);
    let returned = raw.clone();
    let s = Server::new(move |p| {
        if p.contains("manifest.json") {
            Reply::ok(manifest())
        } else {
            Reply::ok(json!({"streams":returned}))
        }
    });
    let d = Data::new();
    let core = d.core();
    empty(&core).await;
    install(&core, &s).await;
    let req = json!({"op":"streams","type":"series","id":"tt123:1/2"});
    assert_eq!(
        core.execute(req.clone()).await.unwrap()["groups"][0]["streams"],
        raw
    );
    assert_eq!(
        core.execute(req.clone()).await.unwrap()["groups"][0]["streams"],
        raw
    );
    assert_eq!(s.count("/stream/"), 1);
    assert!(s
        .paths
        .lock()
        .unwrap()
        .contains(&"/configured/stream/series/tt123%3A1%2F2.json?key=demo".to_owned()));
    for (kind, id) in [
        ("anime", "kitsu:123"),
        ("movie", "tt123"),
        ("series", "other:1"),
    ] {
        assert_eq!(
            core.execute(json!({"op":"streams","type":kind,"id":id}))
                .await
                .unwrap()["groups"],
            json!([])
        );
    }
    assert_eq!(
        core.execute(json!({"op":"diagnostics"})).await.unwrap()["cache_entries"],
        0
    );
    drop(core);
    let core = d.core();
    core.execute(req).await.unwrap();
    assert_eq!(s.count("/stream/"), 2);
    for name in ["core.sqlite3", "core.sqlite3-wal"] {
        if let Ok(bytes) = std::fs::read(d.0.join(name)) {
            assert!(!bytes
                .windows(b"do-not-persist".len())
                .any(|w| w == b"do-not-persist"));
        }
    }
}
#[tokio::test]
async fn stale_force_no_store_and_missing_fields() {
    let failing = Arc::new(AtomicBool::new(false));
    let flag = failing.clone();
    let s = Server::new(move |p| {
        if p.contains("manifest.json") {
            Reply::ok(manifest())
        } else if flag.load(Ordering::SeqCst) {
            Reply {
                status: 503,
                body: json!({}),
                cache: "no-store",
                location: None,
            }
        } else {
            Reply::ok(json!({}))
        }
    });
    let d = Data::new();
    let core = d.core();
    empty(&core).await;
    install(&core, &s).await;
    let mut req = json!({"op":"catalog","addon_url":s.url(),"type":"movie","id":"top"});
    assert_eq!(core.execute(req.clone()).await.unwrap()["metas"], json!([]));
    assert!(core
        .execute(json!({"op":"meta","addon_url":s.url(),"type":"movie","id":"tt1"}))
        .await
        .is_err());
    failing.store(true, Ordering::SeqCst);
    req["force"] = json!(true);
    let stale = core.execute(req).await.unwrap();
    assert_eq!(stale["stale"], true);
    assert_eq!(stale["cached"], true);
    assert!(!stale["error"].as_str().unwrap().contains("key=demo"));
    let no_store = Server::new(|p| {
        if p.contains("manifest.json") {
            Reply::ok(manifest())
        } else {
            Reply {
                status: 200,
                body: json!({"metas":[]}),
                cache: "no-store",
                location: None,
            }
        }
    });
    install(&core, &no_store).await;
    for _ in 0..2 {
        assert_eq!(
            core.execute(
                json!({"op":"catalog","addon_url":no_store.url(),"type":"movie","id":"top"})
            )
            .await
            .unwrap()["cached"],
            false
        );
    }
    assert_eq!(no_store.count("/catalog/"), 2);
}
/// A film's kept details are on screen at once and renewed behind; a series' wait for the answer,
/// for an episode may have come out since.
#[tokio::test]
async fn a_films_kept_details_are_told_at_once_and_renewed_behind() {
    let edition = Arc::new(AtomicUsize::new(1));
    let now = edition.clone();
    let s = Server::new(move |p| {
        if p.contains("manifest.json") {
            return Reply::ok(manifest());
        }
        let name = format!("Edition {}", now.load(Ordering::SeqCst));
        Reply {
            // Kept, and old as soon as it is.
            cache: "max-age=0",
            ..Reply::ok(json!({"meta":{"id":"tt1","type":"movie","name":name}}))
        }
    });
    let d = Data::new();
    let core = d.core();
    empty(&core).await;
    install(&core, &s).await;
    let ask = |kind: &'static str| {
        let core = core.clone();
        let req = json!({"op":"meta","addon_url":s.url(),"type":kind,"id":"tt1"});
        async move {
            let said = core.execute(req).await.unwrap();
            said["meta"]["name"].as_str().unwrap().to_owned()
        }
    };
    assert_eq!(ask("movie").await, "Edition 1");
    assert_eq!(ask("series").await, "Edition 1");
    edition.store(2, Ordering::SeqCst);
    assert_eq!(ask("movie").await, "Edition 1", "what is here comes first");
    assert_eq!(ask("series").await, "Edition 2");
    // The film's newer one is kept once it has come.
    let mut said = String::new();
    for _ in 0..100 {
        said = ask("movie").await;
        if said == "Edition 2" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(said, "Edition 2");
}
#[tokio::test]
async fn http_consent_redirect_validation_and_bad_requests() {
    let d = Data::new();
    let core = d.core();
    empty(&core).await;
    let e=core.execute(json!({"op":"install_addon","url":"http://example.invalid/private/manifest.json?token=secret"})).await.unwrap_err();
    assert!(e.to_string().contains("allow_http"));
    assert!(!e.to_string().contains("secret"));
    for req in [
        json!(null),
        json!({}),
        json!({"op":"bogus"}),
        json!({"op":"progress"}),
        json!({"op":"set_library","type":"movie","id":"tt1","addon_url":"https://example.test/manifest.json","saved":"true"}),
    ] {
        assert!(core.execute(req).await.is_err());
    }
    let bad = Server::new(|_| Reply::ok(json!({"id":"bad","name":"Missing version"})));
    assert!(core
        .execute(json!({"op":"install_addon","url":bad.url()}))
        .await
        .is_err());
    let redirect = Server::new(|_| Reply {
        status: 302,
        body: json!({}),
        cache: "no-store",
        location: Some("http://example.invalid/manifest.json".into()),
    });
    assert!(core
        .execute(json!({"op":"install_addon","url":redirect.url()}))
        .await
        .unwrap_err()
        .to_string()
        .contains("allow_http"));
}
#[tokio::test]
async fn history_seek_is_not_watching_and_identities_do_not_collide() {
    let d = Data::new();
    let core = d.core();
    let a = "https://a.test/config/manifest.json";
    let b = "https://b.test/manifest.json";
    let item=core.execute(json!({"op":"progress","type":"movie","id":"tt1","addon_url":a,"position_ms":99000,"duration_ms":100000,"meta":{"name":"A"}})).await.unwrap();
    assert_eq!(item["item"]["watched"], false);
    assert_eq!(item["item"]["watched_ms"], 0);
    assert_eq!(
        core.execute(json!({"op":"recommendations"})).await.unwrap()["needs_history"],
        true
    );
    core.execute(json!({"op":"progress","type":"movie","id":"tt1","addon_url":a,"position_ms":99000,"duration_ms":100000,"watched_ms":85000})).await.unwrap();
    for (kind, id, addon) in [
        ("movie", "tt1", b),
        ("series", "tt1", a),
        ("anime", "kitsu:1", a),
        ("anime", "kitsu:1", b),
        ("anime", "tt1", a),
        ("movie", "custom:1", a),
        ("movie", "custom:1", b),
    ] {
        core.execute(
            json!({"op":"set_library","type":kind,"id":id,"addon_url":addon,"saved":true}),
        )
        .await
        .unwrap();
    }
    let lib = core.execute(json!({"op":"library"})).await.unwrap();
    assert_eq!(lib["items"].as_array().unwrap().len(), 6);
    let watched = lib["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "tt1" && m["type"] == "movie")
        .unwrap();
    assert_eq!(watched["watched"], true);
    assert_eq!(watched["watched_ms"], 85000);
    drop(core);
    assert_eq!(
        d.core().execute(json!({"op":"library"})).await.unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
}
#[tokio::test]
async fn rankings_feedback_similarity_collections_and_subtitles() {
    let s = Server::new(|p| {
        if p.contains("manifest.json") {
            Reply::ok(manifest())
        } else if p.contains("/subtitles/") {
            Reply::ok(
                json!({"subtitles":[{"id":"s1","lang":"eng","url":"https://example.test/s.vtt","unknown":"raw"}]}),
            )
        } else {
            Reply::ok(json!({"metas":[
                {"id":"tt1","name":"Seed","genres":["Adventure"],"director":["Alex"],"collection":{"id":"saga","name":"Curated saga"}},
                {"id":"tt2","name":"Space next","genres":["Adventure"],"director":["Alex"],"collection":{"id":"saga","name":"Curated saga"}},
                {"id":"tt3","name":"Crime","genres":["Crime"]},{"id":"tt4","name":"Crime sequel","genres":["Crime"]},{"id":"tt5","name":"Seed 2","genres":["Drama"]}
            ]}))
        }
    });
    let d = Data::new();
    let core = d.core();
    empty(&core).await;
    install(&core, &s).await;
    core.execute(json!({"op":"catalog","addon_url":s.url(),"type":"movie","id":"top"}))
        .await
        .unwrap();
    core.execute(
        json!({"op":"set_library","type":"movie","id":"tt1","addon_url":s.url(),"saved":true}),
    )
    .await
    .unwrap();
    core.execute(json!({"op":"feedback","type":"movie","id":"tt1","addon_url":s.url(),"value":1}))
        .await
        .unwrap();
    core.execute(json!({"op":"feedback","type":"movie","id":"tt3","addon_url":s.url(),"value":-1}))
        .await
        .unwrap();
    let rec = core
        .execute(json!({"op":"recommendations","limit":2}))
        .await
        .unwrap();
    assert_eq!(rec["needs_history"], false);
    assert_eq!(rec["metas"][0]["id"], "tt2");
    let reason = rec["metas"][0]["reason"].as_str().unwrap();
    assert!(reason.starts_with("Because you liked "), "{reason}");
    assert!(reason.contains("director"), "{reason}");
    assert!(rec["metas"]
        .as_array()
        .unwrap()
        .iter()
        .all(|m| m["id"] != "tt3"));
    let saga = core
        .execute(json!({"op":"franchise","type":"movie","id":"tt1","addon_url":s.url()}))
        .await
        .unwrap();
    assert_eq!(saga["name"], "Curated saga");
    assert_eq!(saga["metas"].as_array().unwrap().len(), 2);
    let none = core
        .execute(json!({"op":"franchise","type":"movie","id":"tt3","addon_url":s.url()}))
        .await
        .unwrap();
    assert_eq!(none["metas"], json!([]));
    let subtitles = core
        .execute(json!({"op":"subtitles","type":"movie","id":"tt1","extra":{"videoHash":"a/b"}}))
        .await
        .unwrap();
    assert_eq!(subtitles["subtitles"][0]["unknown"], "raw");
    assert!(s
        .paths
        .lock()
        .unwrap()
        .iter()
        .any(|p| p.contains("/subtitles/movie/tt1/videoHash=a%2Fb.json")));
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_calls_are_send_and_database_is_not_locked_during_network() {
    let d = Data::new();
    let core = d.core();
    let mut jobs = Vec::new();
    for n in 0..24 {
        let c = core.clone();
        jobs.push(tokio::spawn(async move{c.execute(json!({"op":"set_library","type":"anime","id":format!("kitsu:{n}"),"addon_url":"https://example.test/manifest.json","saved":true})).await.unwrap()}));
    }
    for job in jobs {
        job.await.unwrap();
    }
    assert_eq!(
        core.execute(json!({"op":"library"})).await.unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        24
    );
    let (tx, rx) = std::sync::mpsc::channel();
    let notify = Mutex::new(Some(tx));
    let s = Server::new(move |p| {
        if p.contains("manifest.json") {
            Reply::ok(manifest())
        } else {
            if let Some(tx) = notify.lock().unwrap().take() {
                tx.send(()).unwrap();
            }
            thread::sleep(std::time::Duration::from_millis(250));
            Reply::ok(json!({"metas":[]}))
        }
    });
    empty(&core).await;
    install(&core, &s).await;
    let c = core.clone();
    let url = s.url();
    let net = tokio::spawn(async move {
        c.execute(json!({"op":"catalog","addon_url":url,"type":"movie","id":"top"}))
            .await
            .unwrap()
    });
    tokio::task::spawn_blocking(move || {
        rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap()
    })
    .await
    .unwrap();
    tokio::time::timeout(
        std::time::Duration::from_millis(100),
        core.execute(json!({"op":"diagnostics"})),
    )
    .await
    .unwrap()
    .unwrap();
    net.await.unwrap();
}

#[tokio::test]
async fn metadata_refresh_ttl_and_inline_stream_security() {
    let version = Arc::new(AtomicUsize::new(1));
    let current = version.clone();
    let s = Server::new(move |p| {
        if p.contains("manifest.json") {
            let mut m = manifest();
            m["version"] = json!(format!("{}.0.0", current.load(Ordering::SeqCst)));
            Reply::ok(m)
        } else if p.contains("/meta/") {
            Reply::ok(json!({"meta":{
                "id":"tt9","type":"series","name":"Episode title","unknown":{"still":"raw"},
                "videos":[{"id":"tt9:1:1","title":"Raw\nEpisode","streams":[{"url":"https://example.test/video?inline-secret-never-persist=1","name":"Raw\nName"}]}]
            }}))
        } else {
            Reply {
                status: 200,
                body: json!({"metas":[]}),
                cache: "max-age=0",
                location: None,
            }
        }
    });
    let d = Data::new();
    let core = d.core();
    empty(&core).await;
    install(&core, &s).await;
    let req = json!({"op":"meta","addon_url":s.url(),"type":"series","id":"tt9"});
    let fresh = core.execute(req.clone()).await.unwrap();
    assert_eq!(
        fresh["meta"]["videos"][0]["streams"][0]["name"],
        "Raw\nName"
    );
    let second = core.execute(req.clone()).await.unwrap();
    assert_eq!(second["cached"], false);
    assert_eq!(second["meta"]["unknown"]["still"], "raw");
    assert_eq!(
        second["meta"]["videos"][0]["streams"],
        fresh["meta"]["videos"][0]["streams"]
    );
    assert_eq!(s.count("/meta/"), 2);
    let mut forced = req;
    forced["force"] = json!(true);
    assert_eq!(core.execute(forced).await.unwrap()["cached"], false);
    assert_eq!(s.count("/meta/"), 3);
    assert_eq!(
        core.execute(json!({"op":"diagnostics"})).await.unwrap()["cache_entries"],
        0
    );
    // A caller may pass fresh inline metadata into library; history must sanitize that too.
    core.execute(json!({"op":"set_library","type":"series","id":"tt9","addon_url":s.url(),"saved":true,"meta":fresh["meta"]})).await.unwrap();
    for name in ["core.sqlite3", "core.sqlite3-wal"] {
        if let Ok(bytes) = std::fs::read(d.0.join(name)) {
            assert!(!bytes
                .windows(b"inline-secret-never-persist".len())
                .any(|w| w == b"inline-secret-never-persist"));
        }
    }
    for _ in 0..2 {
        assert_eq!(
            core.execute(json!({"op":"catalog","addon_url":s.url(),"type":"movie","id":"top"}))
                .await
                .unwrap()["cached"],
            false
        );
    }
    assert_eq!(s.count("/catalog/"), 2);
    version.store(2, Ordering::SeqCst);
    let updated = core.execute(json!({"op":"refresh_addons"})).await.unwrap();
    assert_eq!(updated["addons"][0]["version"], "2.0.0");
    assert_eq!(updated["addons"][0]["unknown"]["preserve"], true);
    drop(core);
    assert_eq!(
        d.core().execute(json!({"op":"addons"})).await.unwrap()["addons"][0]["version"],
        "2.0.0"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn addon_errors_are_independent_and_fanout_is_bounded() {
    let active = Arc::new(AtomicUsize::new(0));
    let maximum = Arc::new(AtomicUsize::new(0));
    let (a, m) = (active.clone(), maximum.clone());
    let s = Server::new(move |p| {
        if p.contains("manifest.json") {
            return Reply::ok(manifest());
        }
        let now = a.fetch_add(1, Ordering::SeqCst) + 1;
        m.fetch_max(now, Ordering::SeqCst);
        thread::sleep(std::time::Duration::from_millis(40));
        a.fetch_sub(1, Ordering::SeqCst);
        if p.contains("/configured/0/") {
            Reply {
                status: 503,
                body: json!({}),
                cache: "no-store",
                location: None,
            }
        } else {
            Reply::ok(
                json!({"streams":[{"title":"Kept\nverbatim","url":"https://example.test/legal-video.mp4"}]}),
            )
        }
    });
    let d = Data::new();
    let core = d.core();
    empty(&core).await;
    for n in 0..12 {
        let url = s
            .url()
            .replace("/configured/", &format!("/configured/{n}/"));
        core.execute(json!({"op":"install_addon","url":url}))
            .await
            .unwrap();
    }
    let result = core
        .execute(json!({"op":"streams","type":"series","id":"tt123"}))
        .await
        .unwrap();
    let groups = result["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 12);
    assert!(groups[0].get("error").is_some());
    assert_eq!(groups[0]["streams"], json!([]));
    for g in &groups[1..] {
        assert!(g.get("error").is_none());
        assert_eq!(g["streams"][0]["title"], "Kept\nverbatim");
    }
    assert!((2..=16).contains(&maximum.load(Ordering::SeqCst)));
    assert_eq!(active.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn episode_progress_feedback_validation_and_transaction_rollback() {
    let d = Data::new();
    let core = d.core();
    let addon = "https://example.test/manifest.json";
    for (video, watched) in [
        ("kitsu:1:1", 12000),
        ("kitsu:1:2", 10000),
        ("kitsu:1:1", 1000),
    ] {
        core.execute(json!({"op":"progress","type":"anime","id":"kitsu:1","video_id":video,"addon_url":addon,"position_ms":20000,"duration_ms":100000,"watched_ms":watched,"meta":{"name":"Anime"}})).await.unwrap();
    }
    let lib = core.execute(json!({"op":"library"})).await.unwrap();
    assert_eq!(lib["items"][0]["watched_ms"], 22000);
    assert_eq!(lib["items"][0]["watched"], false);
    for (op, extra) in [
        ("feedback", json!({"value":2})),
        ("progress", json!({"position_ms":-1,"duration_ms":100})),
    ] {
        let mut req = json!({"op":op,"type":"movie","id":"tt999","addon_url":addon});
        req.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        assert!(core.execute(req).await.is_err());
    }
    assert_eq!(
        core.execute(json!({"op":"diagnostics"})).await.unwrap()["items"],
        1
    );
    assert_eq!(core.execute(json!({"op":"mark_watched","type":"anime","id":"kitsu:1","addon_url":addon,"watched":true})).await.unwrap()["item"]["watched"],true);
    assert_eq!(core.execute(json!({"op":"mark_watched","type":"anime","id":"kitsu:1","addon_url":addon,"watched":false})).await.unwrap()["item"]["watched"],false);
    core.execute(json!({"op":"mark_videos","type":"anime","id":"kitsu:1","addon_url":addon,"watched":true,"video_ids":["kitsu:1:1","kitsu:1:2"]})).await.unwrap();
    assert_eq!(core.execute(json!({"op":"playback","type":"anime","id":"kitsu:1","addon_url":addon,"video_id":"kitsu:1:2"})).await.unwrap()["watched"],true);
    core.execute(json!({"op":"mark_videos","type":"anime","id":"kitsu:1","addon_url":addon,"watched":false,"video_ids":["kitsu:1:2"]})).await.unwrap();
    assert_eq!(core.execute(json!({"op":"playback","type":"anime","id":"kitsu:1","addon_url":addon,"video_id":"kitsu:1:2"})).await.unwrap()["watched"],false);
    assert_eq!(core.execute(json!({"op":"playback","type":"anime","id":"kitsu:1","addon_url":addon,"video_id":"kitsu:1:1"})).await.unwrap()["watched"],true);
    assert!(core.execute(json!({"op":"mark_videos","type":"anime","id":"kitsu:1","addon_url":addon,"video_ids":[""]})).await.is_err());
    core.execute(json!({"op":"forget","type":"anime","id":"kitsu:1","addon_url":addon}))
        .await
        .unwrap();
    assert_eq!(
        core.execute(json!({"op":"diagnostics"})).await.unwrap()["items"],
        0
    );
    assert_eq!(
        core.execute(json!({"op":"library"})).await.unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}

/// "Remove from Continue watching" on a saved, liked film clears what was watched, on this device
/// and on the others, and keeps it saved and liked. A title that is neither is deleted.
#[tokio::test]
async fn forgetting_keeps_saved_and_liked_titles_on_every_device() {
    let (here, there) = (Data::new(), Data::new());
    let (here, there) = (here.core(), there.core());
    let addon = "https://a.test/manifest.json";
    let ask = |op: &str, id: &str, extra: Value| {
        let mut req = json!({"op":op,"type":"movie","id":id,"addon_url":addon});
        req.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        req
    };
    let watch = json!({"position_ms":40_000,"duration_ms":100_000,"watched_ms":40_000});
    for id in ["tt1", "tt2"] {
        here.execute(ask("progress", id, watch.clone()))
            .await
            .unwrap();
    }
    here.execute(ask("set_library", "tt1", json!({"saved":true})))
        .await
        .unwrap();
    here.execute(ask("feedback", "tt1", json!({"value":1})))
        .await
        .unwrap();
    let everything = json!({"op":"sync_changes","media_since":0,"playback_since":0,"since":0});
    let send = |changes: Value| json!({"op":"sync_apply","media":changes["media"],"playback":changes["playback"]});
    there
        .execute(send(here.execute(everything.clone()).await.unwrap()))
        .await
        .unwrap();

    let kept = here.execute(ask("forget", "tt1", json!({}))).await.unwrap();
    assert_eq!(kept["kept"], true);
    let gone = here.execute(ask("forget", "tt2", json!({}))).await.unwrap();
    assert_eq!(gone["kept"], false);
    there
        .execute(send(here.execute(everything).await.unwrap()))
        .await
        .unwrap();

    for (name, core) in [("here", &here), ("there", &there)] {
        let library = core.execute(json!({"op":"library"})).await.unwrap();
        let film = library["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == "tt1")
            .unwrap_or_else(|| panic!("{name}: the saved film is gone"));
        assert_eq!(film["library"], true, "{name}");
        assert_eq!(film["liked"], 1, "{name}");
        assert_eq!(film["position_ms"], 0, "{name}");
        assert_eq!(film["watched_ms"], 0, "{name}");
        let at = core
            .execute(ask("playback", "tt1", json!({"video_id":"tt1"})))
            .await
            .unwrap();
        assert_eq!(at["position_ms"], 0, "{name}");
    }
}

#[tokio::test]
async fn curated_relationships_keep_addon_provenance_when_known_ids_merge() {
    let d = Data::new();
    let core = d.core();
    let a = "https://a.test/manifest.json";
    let b = "https://b.test/manifest.json";
    for (id, addon) in [("tt1", a), ("tt2", a), ("tt1", b)] {
        core.execute(json!({"op":"set_library","type":"movie","id":id,"addon_url":addon,"saved":true,
            "meta":{"name":id,"collection":{"id":"shared-looking-id","name":"Source collection"}}
        })).await.unwrap();
    }
    let saga = |id: &str, addon: &str| {
        core.execute(json!({"op":"franchise","type":"movie","id":id,"addon_url":addon}))
    };
    for (id, addon) in [("tt1", b), ("tt2", a)] {
        assert_eq!(saga(id, addon).await.unwrap()["metas"], json!([]), "{id}");
    }
    core.execute(json!({"op":"set_library","type":"movie","id":"tt3","addon_url":b,"saved":true,
        "meta":{"name":"Another","collection":{"id":"shared-looking-id","name":"Source collection"}}
    })).await.unwrap();
    let curated = saga("tt3", b).await.unwrap();
    assert_eq!(curated["metas"].as_array().unwrap().len(), 2);
    assert!(curated["metas"]
        .as_array()
        .unwrap()
        .iter()
        .all(|m| m["addon_url"] == b));
    assert_eq!(
        core.execute(json!({"op":"diagnostics"})).await.unwrap()["items"],
        3
    );
}

#[tokio::test]
async fn progress_with_zero_position_or_duration_keeps_stored_values_unless_reset() {
    let d = Data::new();
    let core = d.core();
    let a = "https://a.test/manifest.json";
    let progress = |position: i64, duration: i64, extra: Value| {
        let mut req = json!({"op":"progress","type":"movie","id":"tt9","addon_url":a,
            "position_ms":position,"duration_ms":duration});
        req.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        req
    };
    core.execute(progress(40_000, 100_000, json!({})))
        .await
        .unwrap();
    let item = core.execute(progress(0, 0, json!({}))).await.unwrap()["item"].clone();
    assert_eq!(item["position_ms"], 40_000);
    assert_eq!(item["duration_ms"], 100_000);
    let playback = core
        .execute(json!({"op":"playback","type":"movie","id":"tt9","addon_url":a,"video_id":"tt9"}))
        .await
        .unwrap();
    assert_eq!(playback["position_ms"], 40_000);
    assert_eq!(playback["duration_ms"], 100_000);
    // A genuine non-zero report still replaces both; an explicit reset clears the position.
    let item = core
        .execute(progress(10_000, 100_000, json!({})))
        .await
        .unwrap()["item"]
        .clone();
    assert_eq!(item["position_ms"], 10_000);
    let item = core
        .execute(progress(0, 100_000, json!({"reset":true})))
        .await
        .unwrap()["item"]
        .clone();
    assert_eq!(item["position_ms"], 0);
}

#[tokio::test]
async fn subtitle_download_errors_never_carry_the_url() {
    let d = Data::new();
    let core = d.core();
    let err = core
        .execute(json!({"op":"subtitle_file","url":"http://127.0.0.1:1/TOKEN_SECRET/sub.srt?key=KEY_SECRET"}))
        .await
        .unwrap_err();
    for rendered in [format!("{err}"), format!("{err:#}"), format!("{err:?}")] {
        assert!(!rendered.contains("SECRET"), "{rendered}");
    }
}

#[tokio::test]
async fn playback_lookup_is_episode_type_and_opaque_addon_scoped() {
    let d = Data::new();
    let core = d.core();
    let a = "https://a.test/config/manifest.json";
    let b = "https://b.test/manifest.json";
    let req = json!({"op":"playback","type":"series","id":"opaque","addon_url":a,"video_id":"ep1"});
    assert_eq!(
        core.execute(req.clone()).await.unwrap(),
        json!({"video_id":"ep1","position_ms":0,"duration_ms":0,"watched_ms":0,"watched":false,"again":false})
    );
    assert_eq!(
        core.execute(json!({"op":"diagnostics"})).await.unwrap()["items"],
        0
    );
    for (video, position, watched) in [("ep1", 12000, 10000), ("ep2", 23000, 21000)] {
        core.execute(json!({"op":"progress","type":"series","id":"opaque","addon_url":a,"video_id":video,"position_ms":position,"duration_ms":100000,"watched_ms":watched})).await.unwrap();
    }
    assert_eq!(
        core.execute(req.clone()).await.unwrap()["position_ms"],
        12000
    );
    let mut other = req.clone();
    other["addon_url"] = json!(b);
    assert_eq!(core.execute(other).await.unwrap()["position_ms"], 0);
    core.execute(json!({"op":"progress","type":"series","id":"opaque","addon_url":b,"video_id":"ep1","position_ms":34000,"duration_ms":100000,"watched_ms":30000})).await.unwrap();
    assert_eq!(
        core.execute(req.clone()).await.unwrap()["position_ms"],
        12000
    );
    assert_eq!(
        core.execute(
            json!({"op":"playback","type":"series","id":"opaque","addon_url":b,"video_id":"ep1"})
        )
        .await
        .unwrap()["position_ms"],
        34000
    );
    let mut other = req.clone();
    other["type"] = json!("anime");
    assert_eq!(core.execute(other).await.unwrap()["position_ms"], 0);
    let mut other = req.clone();
    other["video_id"] = json!("ep3");
    assert_eq!(core.execute(other).await.unwrap()["position_ms"], 0);
    for (kind, id) in [("series", "tt42"), ("anime", "kitsu:42")] {
        core.execute(json!({"op":"progress","type":kind,"id":id,"addon_url":a,"video_id":"ep1","position_ms":90000,"duration_ms":100000,"watched_ms":80000})).await.unwrap();
        assert_eq!(
            core.execute(
                json!({"op":"playback","type":kind,"id":id,"addon_url":b,"video_id":"ep1"})
            )
            .await
            .unwrap()["watched"],
            true
        );
    }
    let lib = core.execute(json!({"op":"library"})).await.unwrap();
    let opaque = lib["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "opaque" && m["addon_url"] == a)
        .unwrap();
    assert_eq!(opaque["video_id"], "ep2");
    assert_eq!(opaque["position_ms"], 23000);
    assert_eq!(opaque["watched_ms"], 31000);
    drop(core);
    assert_eq!(d.core().execute(req).await.unwrap()["position_ms"], 12000);
}

/// What is under way, as the app reads it from the library.
fn continue_items(library: &Value) -> Vec<Value> {
    let going = |m: &&Value| {
        let seen = m["video_watched"] == true || m["type"] == "movie" && m["watched"] == true;
        m["position_ms"].as_i64().unwrap() > 0 && (!seen || m["again"] == true)
    };
    let items = library["items"].as_array().unwrap().iter();
    items.filter(going).cloned().collect()
}

#[tokio::test]
async fn completion_is_per_video_uses_retained_evidence_and_keeps_movie_behavior() {
    let d = Data::new();
    let core = d.core();
    let addon = "https://example.test/manifest.json";
    for kind in ["series", "anime", "movie"] {
        // First retain measured viewing without reaching the end. The next report
        // omits watched_ms and must still complete using the retained evidence.
        let mut progress = json!({"op":"progress","type":kind,"id":"opaque","addon_url":addon,"video_id":"ep1","position_ms":70000,"duration_ms":100000,"watched_ms":85000});
        let first = core.execute(progress.clone()).await.unwrap();
        assert_eq!(first["item"]["video_watched"], false);
        progress["position_ms"] = json!(95000);
        progress.as_object_mut().unwrap().remove("watched_ms");
        let completed = core.execute(progress.clone()).await.unwrap();
        assert_eq!(completed["item"]["video_watched"], true);
        assert_eq!(completed["item"]["watched"], kind == "movie");
        assert!(
            continue_items(&core.execute(json!({"op":"library"})).await.unwrap())
                .iter()
                .all(|m| m["type"] != kind)
        );
        // Completion survives replay/seek and lower measured time reports.
        progress["position_ms"] = json!(1000);
        progress["watched_ms"] = json!(100);
        assert_eq!(
            core.execute(progress.clone()).await.unwrap()["item"]["video_watched"],
            true
        );
        if kind != "movie" {
            progress["video_id"] = json!("ep2");
            let next = core.execute(progress.clone()).await.unwrap();
            assert_eq!(next["item"]["watched"], false);
            assert_eq!(next["item"]["video_watched"], false);
            let continued = continue_items(&core.execute(json!({"op":"library"})).await.unwrap());
            assert!(continued.iter().any(|m| m["type"] == kind
                && m["video_id"] == "ep2"
                && m["video_watched"] == false));
            // Manual mark remains title-scoped, without changing episode evidence: an episode
            // under way stays that.
            let mut mark = json!({"op":"mark_watched","type":kind,"id":"opaque","addon_url":addon,"watched":true});
            assert_eq!(
                core.execute(mark.clone()).await.unwrap()["item"]["watched"],
                true
            );
            mark["watched"] = json!(false);
            core.execute(mark).await.unwrap();
            assert!(
                !continue_items(&core.execute(json!({"op":"library"})).await.unwrap()).is_empty()
            );
            // A smaller explicitly supplied counter also uses retained evidence.
            progress["position_ms"] = json!(80000);
            progress["watched_ms"] = json!(85000);
            core.execute(progress.clone()).await.unwrap();
            progress["position_ms"] = json!(95000);
            progress["watched_ms"] = json!(100);
            assert_eq!(
                core.execute(progress).await.unwrap()["item"]["video_watched"],
                true
            );
            assert!(
                continue_items(&core.execute(json!({"op":"library"})).await.unwrap())
                    .iter()
                    .all(|m| m["type"] != kind)
            );
        }
    }
    drop(core);
    let core = d.core();
    assert_eq!(core.execute(json!({"op":"playback","type":"series","id":"opaque","addon_url":addon,"video_id":"ep1"})).await.unwrap(),json!({"video_id":"ep1","position_ms":1000,"duration_ms":100000,"watched_ms":85000,"watched":true,"again":true}));
}

#[tokio::test]
async fn v1_migration_preserves_history_manual_marks_cache_and_addons() {
    let d = Data::new();
    let db = d.db();
    db.execute_batch("
        CREATE TABLE addons(url TEXT PRIMARY KEY,manifest TEXT NOT NULL,allow_http INTEGER NOT NULL DEFAULT 0);
        CREATE TABLE cache(key TEXT PRIMARY KEY,body TEXT NOT NULL,expires INTEGER NOT NULL,updated INTEGER NOT NULL);
        CREATE TABLE media(key TEXT PRIMARY KEY,type TEXT NOT NULL,raw_id TEXT NOT NULL,addon_url TEXT NOT NULL,meta TEXT NOT NULL,saved INTEGER NOT NULL DEFAULT 0,watched INTEGER NOT NULL DEFAULT 0,position_ms INTEGER NOT NULL DEFAULT 0,duration_ms INTEGER NOT NULL DEFAULT 0,watched_ms INTEGER NOT NULL DEFAULT 0,liked INTEGER NOT NULL DEFAULT 0,video_id TEXT,updated INTEGER NOT NULL);
        CREATE TABLE playback(media_key TEXT NOT NULL REFERENCES media(key) ON DELETE CASCADE,video_id TEXT NOT NULL,position_ms INTEGER NOT NULL,duration_ms INTEGER NOT NULL,watched_ms INTEGER NOT NULL,updated INTEGER NOT NULL,PRIMARY KEY(media_key,video_id));
        PRAGMA user_version=1;
    ").unwrap();
    let addon = "https://example.test/manifest.json";
    db.execute(
        "INSERT INTO addons VALUES(?1,?2,1)",
        rusqlite::params![addon, manifest().to_string()],
    )
    .unwrap();
    db.execute("INSERT INTO cache VALUES('retained','{}',123,100)", [])
        .unwrap();
    for (kind, id, video, pos, evidence, watched) in [
        ("series", "tt9", "tt9:1:1", 95000, 85000, true),
        ("movie", "tt8", "tt8", 95000, 85000, true),
        ("anime", "kitsu:7", "kitsu:7:1", 95000, 0, false),
    ] {
        let key = json!([kind, id, ""]).to_string();
        db.execute("INSERT INTO media(key,type,raw_id,addon_url,meta,saved,watched,position_ms,duration_ms,watched_ms,liked,video_id,updated) VALUES(?1,?2,?3,?4,?5,1,?6,?7,100000,?8,1,?9,100)",rusqlite::params![key,kind,id,addon,json!({"name":"Retained"}).to_string(),watched,pos,evidence,video]).unwrap();
        db.execute(
            "INSERT INTO playback VALUES(?1,?2,?3,100000,?4,100)",
            rusqlite::params![key, video, pos, evidence],
        )
        .unwrap();
    }
    drop(db);
    for _ in 0..2 {
        let core = d.core();
        let diagnostics = core.execute(json!({"op":"diagnostics"})).await.unwrap();
        assert_eq!(diagnostics["schema_version"], 3);
        assert_eq!(diagnostics["addons"], 1);
        assert_eq!(diagnostics["cache_entries"], 1);
        assert_eq!(diagnostics["playback_entries"], 3);
        let lib = core.execute(json!({"op":"library"})).await.unwrap();
        assert_eq!(lib["items"].as_array().unwrap().len(), 3);
        for m in lib["items"].as_array().unwrap() {
            assert_eq!(m["library"], true);
            assert_eq!(m["liked"], 1);
            assert_eq!(m["name"], "Retained");
            // v3 keeps what the app showed: an episode played past 80% (no measured time) is watched.
            assert_eq!(m["video_watched"], true);
            // Old manual/automatic marks are indistinguishable; don't erase either.
            assert_eq!(m["watched"], m["type"] != "anime");
            assert_eq!(core.execute(json!({"op":"playback","type":m["type"],"id":m["id"],"addon_url":addon,"video_id":m["video_id"]})).await.unwrap()["watched"],m["video_watched"]);
        }
    }
    let db = d.db();
    let (consent, generation): (bool, String) = db
        .query_row("SELECT allow_http,generation FROM addons", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert!(consent);
    assert_eq!(generation.len(), 32);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refresh_does_not_resurrect_remove_or_overwrite_reinstall() {
    for action in ["remove", "remove-reinstall", "upsert"] {
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let notify = Mutex::new(Some(started_tx));
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release = Mutex::new(release_rx);
        let s = Server::new(move |_| {
            let n = count.fetch_add(1, Ordering::SeqCst);
            if n == 1 {
                notify.lock().unwrap().take().unwrap().send(()).unwrap();
                release
                    .lock()
                    .unwrap()
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap();
            }
            let mut m = manifest();
            m["version"] = json!(format!("{}.0.0", n + 1));
            Reply::ok(m)
        });
        let d = Data::new();
        let core = d.core();
        empty(&core).await;
        install(&core, &s).await;
        let c = core.clone();
        let refresh =
            tokio::spawn(async move { c.execute(json!({"op":"refresh_addons"})).await.unwrap() });
        tokio::task::spawn_blocking(move || {
            started_rx
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap()
        })
        .await
        .unwrap();
        if action != "upsert" {
            core.execute(json!({"op":"remove_addon","url":s.url()}))
                .await
                .unwrap();
        }
        if action != "remove" {
            core.execute(json!({"op":"install_addon","url":s.url(),"allow_http":true}))
                .await
                .unwrap();
        }
        release_tx.send(()).unwrap();
        let refreshed = refresh.await.unwrap();
        assert!(refreshed["results"][0]["error"]
            .as_str()
            .unwrap()
            .contains("stale response ignored"));
        if action == "remove" {
            assert_eq!(refreshed["addons"], json!([]));
        } else {
            assert_eq!(refreshed["addons"][0]["version"], "3.0.0");
            let db = d.db();
            assert!(db
                .query_row("SELECT allow_http FROM addons", [], |r| r.get::<_, bool>(0))
                .unwrap());
        }
        drop(core);
        let persisted = d.core().execute(json!({"op":"addons"})).await.unwrap();
        assert_eq!(persisted["addons"], refreshed["addons"]);
    }
}

#[tokio::test]
async fn repeated_cache_control_headers_apply_restrictive_policy_to_disk_and_memory() {
    for control in [
        "max-age=3600\r\nCache-Control: no-store",
        "max-age=3600\r\nCache-Control: private=\"Set-Cookie\"",
        "max-age=3600\r\nCache-Control: no-cache",
        "public\r\nCache-Control: max-age = \"0\"",
        "max-age=3600\r\nCache-Control: max-age=0",
    ] {
        let s = Server::new(move |p| {
            if p.contains("manifest.json") {
                return Reply::ok(manifest());
            }
            let body = if p.contains("/stream/") {
                json!({"streams":[{"url":"https://example.test/video"}]})
            } else {
                json!({"metas":[{"id":"tt1","name":"Cache check"}]})
            };
            Reply {
                status: 200,
                body,
                cache: control,
                location: None,
            }
        });
        let d = Data::new();
        let core = d.core();
        empty(&core).await;
        install(&core, &s).await;
        for _ in 0..2 {
            assert_eq!(
                core.execute(json!({"op":"catalog","addon_url":s.url(),"type":"movie","id":"top"}))
                    .await
                    .unwrap()["cached"],
                false,
                "{control}"
            );
            core.execute(json!({"op":"streams","type":"series","id":"tt1"}))
                .await
                .unwrap();
        }
        assert_eq!(s.count("/catalog/"), 2, "{control}");
        assert_eq!(s.count("/stream/"), 2, "{control}");
        let diagnostics = core.execute(json!({"op":"diagnostics"})).await.unwrap();
        assert_eq!(diagnostics["memory_stream_entries"], 0, "{control}");
        if control.contains("no-store") || control.contains("private") {
            assert_eq!(diagnostics["cache_entries"], 0, "{control}");
            assert_eq!(diagnostics["items"], 0, "{control}");
        }
    }
}

#[tokio::test]
async fn exact_last_position_survives_restart_for_movies_series_and_anime() {
    let d = Data::new();
    let core = d.core();
    let addon = "https://resume.test/manifest.json";
    let titles = [
        ("movie", "tt9001", "tt9001"),
        ("series", "tt9002", "tt9002:2:7"),
        ("anime", "kitsu:9003", "kitsu:9003:12"),
    ];
    for (kind, id, video) in titles {
        if kind != "movie" {
            core.execute(json!({"op":"progress","type":kind,"id":id,"addon_url":addon,"video_id":"previous-episode","position_ms":98765,"duration_ms":200000})).await.unwrap();
        }
        // The last checkpoint wins, even after a backward seek; never round to
        // seconds, use MAX(position), or inherit a different episode's timestamp.
        for position in [12345, 67890, 23456] {
            core.execute(json!({"op":"progress","type":kind,"id":id,"addon_url":addon,"video_id":video,"position_ms":position,"duration_ms":200000,"watched_ms":10000})).await.unwrap();
        }
        core.execute(json!({"op":"set_library","type":kind,"id":id,"addon_url":addon,"saved":true,"meta":{"name":"Refreshed title"}})).await.unwrap();
    }
    drop(core);
    let core = d.core();
    for (kind, id, video) in titles {
        let progress = core
            .execute(
                json!({"op":"playback","type":kind,"id":id,"addon_url":addon,"video_id":video}),
            )
            .await
            .unwrap();
        assert_eq!(progress["position_ms"], 23456);
        let library = core.execute(json!({"op":"library"})).await.unwrap();
        let item = library["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == id)
            .unwrap();
        assert_eq!(item["video_id"], video);
        assert_eq!(item["position_ms"], 23456);
        if kind != "movie" {
            assert_eq!(core.execute(json!({"op":"playback","type":kind,"id":id,"addon_url":addon,"video_id":"previous-episode"})).await.unwrap()["position_ms"], 98765);
        }
    }
}

#[tokio::test]
async fn the_library_holds_what_is_somebodys_and_recommendations_obey_their_limit() {
    let d = Data::new();
    let core = d.core();
    let addon = "https://personal.test/manifest.json";
    for i in 0..130 {
        core.execute(
            json!({"op":"set_library","type":"series","id":format!("tt{}",1000+i),
            "addon_url":addon,"saved":false,"meta":{"name":format!("Title {i}"),"genres":["Drama"]}}),
        )
        .await
        .unwrap();
    }
    let library = |core: Core| async move { core.execute(json!({"op":"library"})).await.unwrap() };
    assert_eq!(library(core.clone()).await["items"], json!([]));
    for limit in [None, Some(0), Some(1), Some(20), Some(101), Some(u64::MAX)] {
        let mut req = json!({"op":"recommendations"});
        if let Some(limit) = limit {
            req["limit"] = json!(limit);
        }
        let answer = core.execute(req).await.unwrap();
        let expected = limit.unwrap_or(24).min(100) as usize;
        assert_eq!(answer["metas"].as_array().unwrap().len(), expected);
        assert_eq!(answer["needs_history"], true);
    }
    for (id, op, fields) in [
        ("tt1000", "set_library", json!({"saved":true})),
        ("tt1001", "feedback", json!({"value":-1})),
        ("tt1002", "feedback", json!({"value":1})),
        ("tt1003", "mark_watched", json!({"watched":true})),
        (
            "tt1004",
            "progress",
            json!({"position_ms":1000,"duration_ms":100000}),
        ),
        (
            "tt1005",
            "progress",
            json!({"position_ms":0,"duration_ms":100000,"watched_ms":60000}),
        ),
        (
            "tt1006",
            "progress",
            json!({"position_ms":95000,"duration_ms":100000,"watched_ms":85000,"video_id":"ep1"}),
        ),
        // Known by its marked episodes alone.
        ("tt1008", "mark_videos", json!({"video_ids":["tt1008:1:1"]})),
    ] {
        let mut req = json!({"op":op,"type":"series","id":id,"addon_url":addon});
        req.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        let result = core.execute(req).await.unwrap();
        let library = library(core.clone()).await;
        let mut items = library["items"].as_array().unwrap().iter();
        assert_eq!(items.find(|m| m["id"] == id), Some(&result["item"]));
    }
    // A duration/video ID alone is not history and must not enter the SQL library.
    let duration_only = core
        .execute(json!({"op":"progress","type":"series","id":"tt1007",
        "addon_url":addon,"position_ms":0,"duration_ms":100000}))
        .await
        .unwrap();
    assert_eq!(duration_only["item"]["position_ms"], 0);
    let library = library(core.clone()).await;
    assert_eq!(library["items"].as_array().unwrap().len(), 8);
    assert!(continue_items(&library).iter().all(|m| m["id"] != "tt1006"));
    let answer = core
        .execute(json!({"op":"recommendations","limit":100}))
        .await
        .unwrap();
    assert_eq!(answer["needs_history"], false);
    // Seen, saved or disliked: not recommended; begun for a moment, or liked: still.
    for id in ["tt1000", "tt1001", "tt1003", "tt1005", "tt1006", "tt1008"] {
        let mut metas = answer["metas"].as_array().unwrap().iter();
        assert!(metas.all(|m| m["id"] != id), "{id}");
    }
    for limit in [json!(-1), json!(null), json!("20"), json!(true), json!(1.5)] {
        let req = json!({"op":"recommendations","limit":limit});
        assert!(core.execute(req).await.is_err(), "{limit}");
    }
}

#[tokio::test]
async fn metadata_free_mutations_preserve_exact_json_provenance_and_return_state() {
    let d = Data::new();
    let core = d.core();
    let a = "https://a.test/manifest.json";
    let b = "https://b.test/manifest.json";
    let meta = json!({"name":"Kept","genres":["Drama"],"unknown":{"keep":true},
        "collection":{"id":"saga","name":"Source A"},
        "videos":[{"id":"ep1","streams":[{"url":"https://secret.test/do-not-store"}]}]});
    let first = core.execute(json!({"op":"set_library","type":"series","id":"tt77","addon_url":a,"saved":true,"meta":meta})).await.unwrap();
    assert!(first["item"]["videos"][0].get("streams").is_none());
    let key = json!(["series", "tt77", ""]).to_string();
    let db = d.db();
    let old: String = db
        .query_row("SELECT meta FROM media WHERE key=?1", [&key], |r| r.get(0))
        .unwrap();
    let old = serde_json::to_string_pretty(&serde_json::from_str::<Value>(&old).unwrap()).unwrap();
    db.execute(
        "UPDATE media SET meta=?2 WHERE key=?1",
        rusqlite::params![key, old],
    )
    .unwrap();
    // A metadata-free mutation must not even assign the meta column. Whitespace
    // also detects parse/merge/reserialize instead of preserving the stored blob.
    db.execute_batch("CREATE TRIGGER forbid_meta_update BEFORE UPDATE OF meta ON media BEGIN SELECT RAISE(ABORT,'metadata rewritten'); END;").unwrap();
    for empty in [false, true] {
        for (op, fields) in [
            (
                "progress",
                json!({"position_ms":95000,"duration_ms":100000,"watched_ms":85000,"video_id":"ep1"}),
            ),
            ("set_library", json!({"saved":false})),
            ("mark_watched", json!({"watched":true})),
            ("feedback", json!({"value":-1})),
        ] {
            let mut req = json!({"op":op,"type":"series","id":"tt77","addon_url":b});
            req.as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            if empty {
                req["meta"] = json!({});
            }
            let result = core.execute(req).await.unwrap();
            assert_eq!(result["item"]["addon_url"], a);
            for field in ["name", "genres", "unknown", "collection", "videos"] {
                assert_eq!(result["item"][field], first["item"][field]);
            }
            let library = core.execute(json!({"op":"library"})).await.unwrap();
            assert_eq!(library["items"][0], result["item"]);
            assert_eq!(
                db.query_row("SELECT meta FROM media WHERE key=?1", [&key], |r| r
                    .get::<_, String>(0))
                    .unwrap(),
                old
            );
        }
    }
    db.execute_batch("DROP TRIGGER forbid_meta_update;")
        .unwrap();
    // Only an actually empty object takes the fast path. Identity-only objects
    // still merge normally, and even a null field preserves source-switch rules.
    let identity_only = core.execute(json!({"op":"set_library","type":"series","id":"tt77","addon_url":b,"saved":true,"meta":{"id":"wrong","type":"wrong"}})).await.unwrap();
    assert_eq!(identity_only["item"]["addon_url"], a);
    assert_eq!(identity_only["item"]["id"], "tt77");
    assert_eq!(identity_only["item"]["type"], "series");
    let switched = core.execute(json!({"op":"set_library","type":"series","id":"tt77","addon_url":b,"saved":true,"meta":{"name":null}})).await.unwrap();
    assert_eq!(switched["item"]["addon_url"], b);
    assert_eq!(switched["item"]["name"], "Kept");
    assert!(switched["item"].get("collection").is_none());
    for bad in [json!(null), json!([]), json!(""), json!(false)] {
        assert!(core
            .execute(
                json!({"op":"progress","type":"series","id":"tt77","addon_url":b,
            "position_ms":0,"duration_ms":100000,"meta":bad})
            )
            .await
            .is_err());
    }
    drop(core);
    assert_eq!(
        d.core().execute(json!({"op":"library"})).await.unwrap()["items"][0],
        switched["item"]
    );
}

#[tokio::test]
async fn metadata_free_new_rows_return_minimal_items_and_remain_identity_scoped() {
    let d = Data::new();
    let core = d.core();
    let a = "https://a.test/manifest.json";
    let b = "https://b.test/manifest.json";
    for (i, (kind, id, addon)) in [
        ("movie", "opaque", a),
        ("movie", "opaque", b),
        ("series", "opaque", a),
        ("anime", "kitsu:7", a),
        ("anime", "kitsu:7", b),
        ("movie", "tt7", a),
        ("movie", "tt7", b),
        ("series", "tt7", a),
    ]
    .into_iter()
    .enumerate()
    {
        let mut req = json!({"op":"progress","type":kind,"id":id,"addon_url":addon,
            "position_ms":12345+i,"duration_ms":100000});
        if i % 2 == 0 {
            req["meta"] = json!({});
        }
        let item = core.execute(req).await.unwrap();
        let source = if (kind, id) == ("anime", "kitsu:7") || (kind, id) == ("movie", "tt7") {
            a
        } else {
            addon
        };
        assert_eq!(
            item,
            json!({"item":{"id":id,"type":kind,"addon_url":source,"library":false,
            "watched":false,"video_watched":false,"position_ms":12345+i,"duration_ms":100000,
            "watched_ms":0,"liked":0,"video_id":id}})
        );
    }
    assert_eq!(
        core.execute(json!({"op":"diagnostics"})).await.unwrap()["items"],
        6
    );
}

#[tokio::test]
async fn large_metadata_replacement_fits_the_resulting_row_budget() {
    let data = Data::new();
    let core = data.core();
    let request = |value: &str| {
        json!({"op":"set_library","type":"series","id":"tt9990001",
        "addon_url":"https://fixture.invalid/manifest.json","saved":true,
        "meta":{"name":"Large metadata","description":value}})
    };
    core.execute(request(&"A".repeat(600_000))).await.unwrap();
    let result = core.execute(request(&"B".repeat(600_000))).await.unwrap();
    assert_eq!(result["item"]["description"], "B".repeat(600_000));
    let oversized = core.execute(request(&"C".repeat(1_100_000))).await.unwrap();
    assert_eq!(oversized["item"]["description"], "B".repeat(600_000));
}

#[tokio::test]
async fn measured_time_adds_up_across_sessions_and_unmarking_resets_the_total() {
    let d = Data::new();
    let core = d.core();
    let a = "https://a.test/manifest.json";
    let film = |position: i64, add: i64| json!({"op":"progress","type":"movie","id":"tt9","addon_url":a,"position_ms":position,"duration_ms":100000,"watched_add_ms":add,"meta":{"name":"F"}});
    // Two sittings of 45%: neither alone counts, together they do once the end is reached.
    let first = core.execute(film(45000, 45000)).await.unwrap();
    assert_eq!(first["item"]["watched"], false);
    core.execute(film(50000, 0)).await.unwrap();
    let done = core.execute(film(95000, 45000)).await.unwrap();
    assert_eq!(done["item"]["watched_ms"], 90000);
    assert_eq!(done["item"]["watched"], true);
    // A jump to the end with little playback is not watching.
    let skip = core.execute(json!({"op":"progress","type":"movie","id":"tt8","addon_url":a,"position_ms":99000,"duration_ms":100000,"watched_add_ms":3000})).await.unwrap();
    assert_eq!(skip["item"]["watched"], false);
    // Never more than the whole video.
    let big = core.execute(json!({"op":"progress","type":"movie","id":"tt7","addon_url":a,"position_ms":10,"duration_ms":1000,"watched_add_ms":999999})).await.unwrap();
    assert_eq!(big["item"]["watched_ms"], 1000);

    let ep = |video: &str| json!({"op":"progress","type":"series","id":"tt5","video_id":video,"addon_url":a,"position_ms":95000,"duration_ms":100000,"watched_add_ms":90000});
    core.execute(ep("tt5:1:1")).await.unwrap();
    core.execute(ep("tt5:1:2")).await.unwrap();
    let watched = core
        .execute(json!({"op":"watched_videos","type":"series","id":"tt5"}))
        .await
        .unwrap();
    let mut ids: Vec<&str> = watched["video_ids"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    ids.sort();
    assert_eq!(ids, ["tt5:1:1", "tt5:1:2"]);
    let after = core.execute(json!({"op":"mark_videos","type":"series","id":"tt5","addon_url":a,"watched":false,"video_ids":["tt5:1:1"]})).await.unwrap();
    assert_eq!(after["item"]["watched_ms"], 90000);
    let watched = core
        .execute(json!({"op":"watched_videos","type":"series","id":"tt5"}))
        .await
        .unwrap();
    assert_eq!(watched["video_ids"], json!(["tt5:1:2"]));

    let history = core.execute(json!({"op":"history"})).await.unwrap();
    let items = history["items"].as_array().unwrap();
    assert_eq!(items.len(), 4);
    assert!(items
        .iter()
        .all(|i| i["seen"].as_i64().unwrap() > 0 && i["type"].is_string()));
}

#[tokio::test]
async fn removing_an_addon_drops_its_cached_responses() {
    let s = Server::new(|p| {
        if p.contains("manifest.json") {
            Reply::ok(manifest())
        } else {
            Reply::ok(json!({"metas":[{"id":"tt1","type":"movie","name":"A"}]}))
        }
    });
    let d = Data::new();
    let core = d.core();
    empty(&core).await;
    install(&core, &s).await;
    core.execute(json!({"op":"catalog","addon_url":s.url(),"type":"movie","id":"top"}))
        .await
        .unwrap();
    let cached = |core: Core| async move {
        core.execute(json!({"op":"diagnostics"})).await.unwrap()["cache_entries"]
            .as_i64()
            .unwrap()
    };
    assert_eq!(cached(core.clone()).await, 1);
    core.execute(json!({"op":"remove_addon","url":s.url()}))
        .await
        .unwrap();
    assert_eq!(cached(core.clone()).await, 0);
    assert_eq!(
        core.execute(json!({"op":"addons"})).await.unwrap()["addons"],
        json!([])
    );
}

#[tokio::test]
async fn an_unmarked_film_is_not_marked_again_by_the_next_report() {
    let d = Data::new();
    let core = d.core();
    let a = "https://a.test/manifest.json";
    let report = |position: i64, add: i64| json!({"op":"progress","type":"movie","id":"tt3","addon_url":a,"position_ms":position,"duration_ms":100000,"watched_add_ms":add});
    // Stopped with 15 % to go: not watched, it goes on from there.
    let stopped = core.execute(report(85000, 84000)).await.unwrap();
    assert_eq!(stopped["item"]["watched"], false);
    // Stopped at its credits, wherever somebody says they begin, or at nine tenths: watched.
    let mut credits = report(85500, 500);
    credits["credits_ms"] = json!(85200);
    let done = core.execute(credits).await.unwrap();
    assert_eq!(done["item"]["watched"], true);
    assert_eq!(done["item"]["position_ms"], 100000, "it is over");
    assert_eq!(
        core.execute(report(91000, 0)).await.unwrap()["item"]["watched"],
        true
    );
    let unmarked = core
        .execute(
            json!({"op":"mark_watched","type":"movie","id":"tt3","addon_url":a,"watched":false}),
        )
        .await
        .unwrap();
    assert_eq!(unmarked["item"]["watched"], false);
    assert_eq!(unmarked["item"]["watched_ms"], 0);
    // Watching it again: ten seconds in, it stays unwatched.
    assert_eq!(
        core.execute(report(10000, 10000)).await.unwrap()["item"]["watched"],
        false
    );
}

#[tokio::test]
async fn old_history_played_past_80_percent_stays_watched_after_the_upgrade() {
    let d = Data::new();
    drop(d.core());
    let db = rusqlite::Connection::open(d.0.join("core.sqlite3")).unwrap();
    let addon = "https://example.test/manifest.json";
    for (kind, id, video, position, measured) in [
        ("movie", "tt1", "tt1", 85000, 0),
        ("series", "tt2", "tt2:1:1", 82000, 0),
        ("movie", "tt3", "tt3", 50000, 0),
        ("movie", "tt4", "tt4", 85000, 10000),
    ] {
        let key = json!([kind, id, ""]).to_string();
        db.execute("INSERT INTO media(key,type,raw_id,addon_url,meta,position_ms,duration_ms,watched_ms,video_id,updated) VALUES(?1,?2,?3,?4,'{}',?5,100000,?7,?6,1)",
            rusqlite::params![key, kind, id, addon, position, video, measured]).unwrap();
        db.execute("INSERT INTO playback(media_key,video_id,position_ms,duration_ms,watched_ms,updated) VALUES(?1,?2,?3,100000,?4,1)",
            rusqlite::params![key, video, position, measured]).unwrap();
    }
    db.execute_batch("PRAGMA user_version=2;").unwrap();
    drop(db);
    let core = d.core();
    let item = |id: &'static str, kind: &'static str| {
        let core = core.clone();
        async move {
            core.execute(json!({"op":"item","type":kind,"id":id,"addon_url":addon}))
                .await
                .unwrap()["item"]
                .clone()
        }
    };
    assert_eq!(item("tt1", "movie").await["watched"], true);
    assert_eq!(item("tt3", "movie").await["watched"], false);
    // Measured time already decides; the upgrade doesn't second-guess it.
    assert_eq!(item("tt4", "movie").await["watched"], false);
    let videos = core
        .execute(json!({"op":"watched_videos","type":"series","id":"tt2"}))
        .await
        .unwrap();
    assert_eq!(videos["video_ids"], json!(["tt2:1:1"]));
    assert_eq!(
        core.execute(json!({"op":"item","type":"movie","id":"tt9","addon_url":addon}))
            .await
            .unwrap()["item"],
        Value::Null
    );
}

#[tokio::test]
async fn removing_an_addon_keeps_its_neighbours_cache() {
    let d = Data::new();
    drop(d.core());
    let gone = "https://host.test/manifest.json?key=a";
    d.install(gone, &manifest());
    let db = d.db();
    for key in [
        "https://host.test/catalog/movie/top.json?key=a", // the removed addon's
        "https://host.test/catalog/movie/top.json?key=b", // same path, another query
        "https://host.test/sort=x|rd=K/catalog/movie/top.json", // a configured addon on the host
        "https://other.test/catalog/movie/top.json?key=a",
    ] {
        db.execute(
            "INSERT INTO cache(key,body,expires,updated) VALUES(?1,'{}',9999999999,1)",
            [key],
        )
        .unwrap();
    }
    drop(db);
    let core = d.core();
    core.execute(json!({"op":"remove_addon","url":gone}))
        .await
        .unwrap();
    let left: Vec<String> = d
        .db()
        .prepare("SELECT key FROM cache ORDER BY key")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        left,
        [
            "https://host.test/catalog/movie/top.json?key=b",
            "https://host.test/sort=x|rd=K/catalog/movie/top.json",
            "https://other.test/catalog/movie/top.json?key=a",
        ]
    );
}

#[tokio::test]
async fn interactive_requests_retry_a_transient_failure_once() {
    let streams = Arc::new(AtomicUsize::new(0));
    let (stream_calls, catalog_calls) = (streams.clone(), Arc::new(AtomicUsize::new(0)));
    let catalogs = catalog_calls.clone();
    let s = Server::new(move |p| {
        if p.contains("manifest.json") {
            Reply::ok(manifest())
        } else if p.contains("/stream/") {
            // The first stream request meets a gateway hiccup; the retry succeeds.
            if stream_calls.fetch_add(1, Ordering::SeqCst) == 0 {
                Reply {
                    status: 503,
                    body: json!({}),
                    cache: "no-store",
                    location: None,
                }
            } else {
                Reply::ok(json!({"streams":[{"url":"https://example.test/v.mkv"}]}))
            }
        } else {
            catalogs.fetch_add(1, Ordering::SeqCst);
            Reply {
                status: 503,
                body: json!({}),
                cache: "no-store",
                location: None,
            }
        }
    });
    let d = Data::new();
    let core = d.core();
    empty(&core).await;
    install(&core, &s).await;
    let started = std::time::Instant::now();
    let result = core
        .execute(json!({"op":"streams","type":"series","id":"tt1:1:1"}))
        .await
        .unwrap();
    assert_eq!(
        result["groups"][0]["streams"][0]["url"],
        "https://example.test/v.mkv"
    );
    assert_eq!(streams.load(Ordering::SeqCst), 2);
    let waited = started.elapsed();
    assert!(
        waited >= std::time::Duration::from_millis(250),
        "{waited:?}"
    );
    // Background catalog rows are not retried: Home moves on and refreshes later.
    let catalog = core
        .execute(json!({"op":"catalog","addon_url":s.url(),"type":"movie","id":"top"}))
        .await;
    assert!(catalog.unwrap_err().to_string().contains("HTTP 503"));
    assert_eq!(catalog_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn concurrent_identical_requests_share_one_fetch() {
    let s = Server::new(|p| {
        if p.contains("manifest.json") {
            Reply::ok(manifest())
        } else {
            std::thread::sleep(std::time::Duration::from_millis(300));
            Reply::ok(json!({"meta":{"id":"tt7","type":"movie","name":"Shared"}}))
        }
    });
    let d = Data::new();
    let core = d.core();
    empty(&core).await;
    install(&core, &s).await;
    let request = json!({"op":"meta","addon_url":s.url(),"type":"movie","id":"tt7"});
    let answers = futures_join(&core, &request, 4).await;
    for answer in &answers {
        assert_eq!(answer["meta"]["name"], "Shared");
    }
    assert_eq!(s.count("/meta/"), 1, "one network request for four callers");
    // A later call is served from the cache the shared fetch stored.
    let again = core.execute(request).await.unwrap();
    assert_eq!(again["cached"], true);
    assert_eq!(s.count("/meta/"), 1);
}

async fn futures_join(core: &Core, request: &Value, n: usize) -> Vec<Value> {
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..n {
        let (core, request) = (core.clone(), request.clone());
        tasks.spawn(async move { core.execute(request).await.unwrap() });
    }
    let mut answers = Vec::new();
    while let Some(answer) = tasks.join_next().await {
        answers.push(answer.unwrap());
    }
    answers
}

/// Titles of an add-on that was taken out, or set up again under another link, keep their page:
/// another add-on that knows the id is asked, else what the store has is told.
#[tokio::test]
async fn a_title_outlives_its_add_on() {
    let own = Server::new(|p| {
        if p.contains("manifest.json") {
            let mut m = manifest();
            m["resources"] = json!([{"name":"meta","types":["series"],"idPrefixes":["x:"]}]);
            Reply::ok(m)
        } else {
            Reply::ok(
                json!({"meta":{"id":"x:1","type":"series","name":"Theirs","videos":[{"id":"x:1:1"},{"id":"x:1:2"}]}}),
            )
        }
    });
    let other = Server::new(|p| {
        if p.contains("manifest.json") {
            Reply::ok(manifest())
        } else {
            Reply::ok(json!({"meta":{"id":"tt1","type":"series","name":"Known elsewhere"}}))
        }
    });
    let d = Data::new();
    let core = d.core();
    empty(&core).await;
    install(&core, &own).await;
    let ask = |id: &str| json!({"op":"meta","addon_url":own.url(),"type":"series","id":id});
    core.execute(ask("x:1")).await.unwrap();
    core.execute(
        json!({"op":"set_library","type":"series","id":"x:1","addon_url":own.url(),"saved":true}),
    )
    .await
    .unwrap();
    core.execute(json!({"op":"remove_addon","url":own.url()}))
        .await
        .unwrap();
    let kept = core.execute(ask("x:1")).await.unwrap();
    assert_eq!(kept["meta"]["videos"].as_array().unwrap().len(), 2);
    assert_eq!(kept["stale"], true);
    assert!(core.execute(ask("tt1")).await.is_err(), "nobody knows it");
    install(&core, &other).await;
    let found = core.execute(ask("tt1")).await.unwrap();
    assert_eq!(found["meta"]["name"], "Known elsewhere");
}

/// A line that has gone silent does not leave a series' page empty for half a minute.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_series_kept_details_do_not_wait_for_a_silent_line() {
    let asked = Arc::new(AtomicUsize::new(0));
    let n = asked.clone();
    let s = Server::new(move |p| {
        if p.contains("manifest.json") {
            return Reply::ok(manifest());
        }
        if n.fetch_add(1, Ordering::SeqCst) > 0 {
            thread::sleep(std::time::Duration::from_secs(5));
        }
        let mut reply = Reply::ok(
            json!({"meta":{"id":"tt1","type":"series","name":"Kept","videos":[{"id":"tt1:1:1"}]}}),
        );
        reply.cache = "max-age=0";
        reply
    });
    let d = Data::new();
    let core = d.core();
    empty(&core).await;
    install(&core, &s).await;
    let ask = json!({"op":"meta","addon_url":s.url(),"type":"series","id":"tt1"});
    core.execute(ask.clone()).await.unwrap();
    let started = std::time::Instant::now();
    let kept = core.execute(ask).await.unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(4));
    assert_eq!(kept["meta"]["videos"][0]["id"], "tt1:1:1");
    assert_eq!(kept["stale"], true);
}

/// What Go and others write for an empty list.
#[tokio::test]
async fn null_is_an_empty_answer() {
    let s = Server::new(|p| {
        if p.contains("manifest.json") {
            Reply::ok(manifest())
        } else {
            Reply::ok(json!({"metas":null,"streams":null,"subtitles":null}))
        }
    });
    let d = Data::new();
    let core = d.core();
    empty(&core).await;
    install(&core, &s).await;
    let streams = core
        .execute(json!({"op":"streams","type":"series","id":"tt1"}))
        .await
        .unwrap();
    assert!(streams["groups"][0]["error"].is_null(), "{streams}");
    assert_eq!(streams["groups"][0]["streams"], json!([]));
    let subtitles = core
        .execute(json!({"op":"subtitles","type":"series","id":"tt1"}))
        .await
        .unwrap();
    assert_eq!(subtitles["errors"], json!([]));
    let shelf = core
        .execute(json!({"op":"catalog","addon_url":s.url(),"type":"movie","id":"top"}))
        .await
        .unwrap();
    assert!(shelf["error"].is_null() && shelf["metas"] == json!([]));
}

/// Each add-on's titles are told as they come; one left out is not asked; and who gives the
/// search up gives its requests up.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_search_tells_each_answer_as_it_comes() {
    let quick = Server::new(|p| {
        if p.contains("manifest.json") {
            Reply::ok(manifest())
        } else {
            Reply::ok(json!({"metas":[{"id":"tt1","name":"Quick"}]}))
        }
    });
    let slow = Server::new(|p| {
        if p.contains("manifest.json") {
            return Reply::ok(manifest());
        }
        thread::sleep(std::time::Duration::from_millis(1500));
        Reply::ok(json!({"metas":[{"id":"tt2","name":"Slow"}]}))
    });
    let d = Data::new();
    let core = d.core();
    empty(&core).await;
    install(&core, &slow).await;
    install(&core, &quick).await;
    let started = std::time::Instant::now();
    let told = Mutex::new(Vec::new());
    let all = core
        .search(&json!({"query":"dune"}), |group| {
            told.lock().unwrap().push((
                group["metas"][0]["name"].as_str().unwrap().to_owned(),
                started.elapsed().as_millis(),
            ));
        })
        .await
        .unwrap();
    let told = told.into_inner().unwrap();
    assert_eq!((told[0].0.as_str(), told[1].0.as_str()), ("Quick", "Slow"));
    assert!(told[0].1 < 1200, "{told:?}");
    assert_eq!(all["groups"].as_array().unwrap().len(), 2);
    let without = json!({"op":"search","query":"alien","skip":["127.0.0.1"]});
    let groups = core.execute(without).await.unwrap()["groups"].clone();
    assert_eq!(groups, json!([]));
    assert_eq!(slow.count("alien") + quick.count("alien"), 0);
}

/// Details asked for by something nobody waits for hold up neither Play nor a page.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn play_never_waits_behind_details() {
    let s = Server::new(|p| {
        if p.contains("manifest.json") {
            return Reply::ok(manifest());
        }
        if p.contains("/meta/") {
            thread::sleep(std::time::Duration::from_millis(1200));
            return Reply::ok(json!({"meta":{"id":"tt1","name":"M"}}));
        }
        Reply::ok(json!({"streams":[{"url":"https://example.test/a.mp4"}]}))
    });
    let d = Data::new();
    let core = d.core();
    empty(&core).await;
    install(&core, &s).await;
    let mut asked = tokio::task::JoinSet::new();
    for n in 0..8 {
        let core = core.clone();
        let req = json!({"op":"meta","addon_url":s.url(),"type":"series","id":format!("tt{n}")});
        asked.spawn(async move { core.execute(req).await.is_ok() });
    }
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let started = std::time::Instant::now();
    let streams = core
        .execute(json!({"op":"streams","type":"series","id":"tt99"}))
        .await
        .unwrap();
    assert_eq!(streams["groups"][0]["streams"].as_array().unwrap().len(), 1);
    assert!(started.elapsed() < std::time::Duration::from_millis(900));
    while asked.join_next().await.is_some() {}
}

#[tokio::test]
async fn another_store_takes_this_ones_place_while_the_app_runs() {
    let d = Data::new();
    let core = d.core();
    let save = json!({"op":"set_library","type":"movie","id":"tt1","addon_url":"https://a.test/manifest.json","saved":true});
    core.execute(save).await.unwrap();
    let (here, aside) = (d.0.join("core.sqlite3"), d.0.join("anna.sqlite3"));
    let saved = |core: Core| async move {
        core.execute(json!({"op":"library"})).await.unwrap()["items"]
            .as_array()
            .unwrap()
            .len()
    };
    core.reopen(&d.0, || Ok(std::fs::rename(&here, &aside)?))
        .unwrap();
    assert_eq!(saved(core.clone()).await, 0);
    // A swap that fails leaves the store it had.
    let failed = core.reopen(&d.0, || anyhow::bail!("no room"));
    assert!(failed.is_err());
    core.reopen(&d.0, || Ok(std::fs::rename(&aside, &here)?))
        .unwrap();
    assert_eq!(saved(core.clone()).await, 1);
}

#[tokio::test]
async fn an_addon_that_must_be_configured_first_is_not_installed() {
    let s = Server::new(|p| {
        let mut m = manifest();
        m["behaviorHints"] =
            json!({"configurable":true,"configurationRequired":!p.contains("set-up")});
        Reply::ok(m)
    });
    let d = Data::new();
    let core = d.core();
    let plain = core.execute(json!({"op":"install_addon","url":s.url()}));
    let refused = plain.await.unwrap_err();
    assert_eq!(refused.to_string(), rustmedia_core::NEEDS_SETUP);
    let ready = s.url().replace("/configured/", "/set-up/");
    core.execute(json!({"op":"install_addon","url":ready}))
        .await
        .unwrap();
}
