use rustmedia_media_proxy::MediaProxy;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use veylo_base::json;

struct Server {
    base: String,
}
/// Answers every request as it says, each on a connection of its own.
fn fixture<F>(handler: F) -> Server
where
    F: Fn(String) -> Vec<u8> + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handler = Arc::new(handler);
    thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            let handler = handler.clone();
            thread::spawn(move || {
                if let Some(request) = next_request(&mut stream) {
                    let _ = stream.write_all(&handler(request));
                }
            });
        }
    });
    Server { base }
}
fn next_request(stream: &mut TcpStream) -> Option<String> {
    let (mut data, mut byte) = (Vec::new(), [0]);
    while !data.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).ok()?;
        data.push(byte[0]);
    }
    String::from_utf8(data).ok()
}
fn reply(status: &str, headers: &str, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n{body}",
        body.len()
    )
    .into_bytes()
}

#[veylo_base::async_test]
async fn probe_accepts_only_real_film_sized_sources() {
    let upstream = fixture(move |r| {
        let path = r.split_whitespace().nth(1).unwrap_or("").to_owned();
        match path.as_str() {
            "/film.mkv" => reply(
                "206 Partial Content",
                "Content-Type: video/x-matroska\r\nContent-Range: bytes 0-0/20864945180\r\n",
                "x",
            ),
            "/resolve/uncached" => {
                reply("302 Found", "Location: /videos/downloading_v2.mp4\r\n", "")
            }
            "/videos/downloading_v2.mp4" => reply(
                "206 Partial Content",
                "Content-Type: video/mp4\r\nContent-Range: bytes 0-0/812345\r\n",
                "x",
            ),
            "/tiny.mp4" => reply(
                "206 Partial Content",
                "Content-Type: video/mp4\r\nContent-Range: bytes 0-0/900000\r\n",
                "x",
            ),
            "/web/index.m3u8" | "/web/playlist" => reply(
                "200 OK",
                "Content-Type: application/vnd.apple.mpegurl\r\n",
                "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nlow.m3u8\n",
            ),
            "/moved" => reply("302 Found", "Location: /The Film.mkv#start\r\n", ""),
            "/The%20Film.mkv" => reply(
                "206 Partial Content",
                "Content-Type: video/x-matroska\r\nContent-Range: bytes 0-0/20864945180\r\n",
                "x",
            ),
            "/error.html" => reply("200 OK", "Content-Type: text/html\r\n", "<html>nope</html>"),
            _ => reply(
                "503 Service Unavailable",
                "Content-Type: text/plain\r\n",
                "busy",
            ),
        }
    });
    let p = MediaProxy::new();
    let probe = |path: &str| {
        let url = format!("{}{path}", upstream.base);
        let p = &p;
        async move { p.probe(&url, &json!({})).await.unwrap().verdict }
    };
    let film = probe("/film.mkv").await;
    assert_eq!(film["ok"], true);
    assert_eq!(film["bytes"], 20_864_945_180u64);
    // It is where its link said.
    assert!(film["resolved_url"].is_null());
    let moved = probe("/moved").await;
    assert_eq!(moved["ok"], true, "{moved}");
    let to = moved["resolved_url"].as_str().unwrap();
    assert!(to.ends_with("/The%20Film.mkv"), "{to}");
    let uncached = probe("/resolve/uncached").await;
    assert_eq!(uncached["ok"], false);
    assert_eq!(uncached["debrid_status"], "downloading");
    assert_eq!(probe("/tiny.mp4").await["ok"], false);
    // A web stream's HLS playlist is small and still a real source; a small page is not.
    assert_eq!(probe("/web/index.m3u8").await["ok"], true);
    assert_eq!(probe("/web/playlist").await["playlist"], true);
    assert_eq!(probe("/error.html").await["ok"], false);
    let busy = probe("/busy").await;
    assert_eq!(busy["ok"], false);
    assert_eq!(busy["status"], 503);
}

#[veylo_base::async_test]
async fn probe_drains_its_answer_so_the_connection_is_reused() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/film.mkv", listener.local_addr().unwrap());
    let accepted = Arc::new(AtomicUsize::new(0));
    let count = accepted.clone();
    thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            count.fetch_add(1, SeqCst);
            thread::spawn(move || {
                while next_request(&mut stream).is_some() {
                    let head = "HTTP/1.1 206 Partial Content\r\nContent-Type: video/x-matroska\r\n\
                        Content-Range: bytes 0-0/104857600\r\nContent-Length: 1\r\n\r\n";
                    // The byte follows the head separately, as from a CDN: an unread body
                    // would close the connection instead of returning it to the pool.
                    let _ = stream.write_all(head.as_bytes());
                    thread::sleep(Duration::from_millis(50));
                    let _ = stream.write_all(b"\0");
                }
            });
        }
    });
    let p = MediaProxy::new();
    for _ in 0..3 {
        let checked = p.probe(&url, &json!({})).await.unwrap();
        assert_eq!(checked.verdict["ok"], true, "{checked:?}");
        assert_eq!(checked.head, b"\0", "how the film begins");
    }
    assert_eq!(accepted.load(SeqCst), 1);
}

#[veylo_base::async_test]
async fn upstream_errors_never_carry_the_source_url() {
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let url = format!("http://127.0.0.1:{port}/debrid-secret-token-1234/film.mkv");
    let e = MediaProxy::new().probe(&url, &json!({})).await.unwrap_err();
    let text = format!("{e:#} {e:?}");
    assert!(!text.contains("debrid-secret-token-1234"), "{text}");
}

#[veylo_base::async_test]
async fn a_checked_link_keeps_its_referer_but_no_secret_on_another_host() {
    let seen = Arc::new(Mutex::new(String::new()));
    let heard = seen.clone();
    let host = fixture(move |r| {
        *heard.lock().unwrap() = r.to_ascii_lowercase();
        reply(
            "206 Partial Content",
            "Content-Type: video/mp4\r\nContent-Range: bytes 0-0/104857600\r\n",
            "x",
        )
    });
    let to = format!("Location: {}/film.mp4\r\n", host.base);
    let site = fixture(move |_| reply("302 Found", &to, ""));
    let headers = json!({
        "Referer": "https://site.example/",
        "User-Agent": "Player/1",
        "Authorization": "Bearer secret",
        "X-Api-Key": "secret",
    });
    let v = MediaProxy::new()
        .probe(&format!("{}/film", site.base), &headers)
        .await
        .unwrap()
        .verdict;
    assert_eq!(v["ok"], true, "{v}");
    let seen = seen.lock().unwrap();
    assert!(seen.contains("referer: https://site.example/") && seen.contains("player/1"));
    assert!(!seen.contains("secret"), "{seen}");
}

#[veylo_base::async_test]
async fn a_browsers_own_headers_are_left_out() {
    let seen = Arc::new(Mutex::new(String::new()));
    let heard = seen.clone();
    let site = fixture(move |r| {
        *heard.lock().unwrap() = r.to_ascii_lowercase();
        reply(
            "206 Partial Content",
            "Content-Type: video/mp4\r\nContent-Range: bytes 0-0/104857600\r\n",
            "x",
        )
    });
    let headers = json!({
        "Host": "evil.example",
        "Connection": "keep-alive",
        "Accept-Encoding": "gzip, br",
        "Range": "bytes=0-",
        "Referer": "https://site.example/",
    });
    let v = MediaProxy::new()
        .probe(&format!("{}/film", site.base), &headers)
        .await
        .unwrap()
        .verdict;
    assert_eq!(v["ok"], true, "{v}");
    let seen = seen.lock().unwrap();
    assert!(
        seen.contains("referer: https://site.example/") && seen.contains("range: bytes=0-32767\r")
    );
    for other in ["evil", "gzip", "keep-alive", "bytes=0-\r"] {
        assert!(!seen.contains(other), "{other}: {seen}");
    }
}

#[veylo_base::async_test]
async fn unusable_links_and_headers_are_refused_before_any_request() {
    let p = MediaProxy::new();
    for url in ["file:///etc/passwd", "ftp://example.invalid/a", "nonsense"] {
        assert!(p.probe(url, &json!({})).await.is_err(), "{url}");
    }
    let asked = Arc::new(Mutex::new(0));
    let count = asked.clone();
    let server = fixture(move |_| {
        *count.lock().unwrap() += 1;
        reply("200 OK", "Content-Type: video/mp4\r\n", "")
    });
    for h in [
        json!({"Authorization":"a\r\nInjected: yes"}),
        json!({"X-Bad\n":"x"}),
        json!({"X-Test":"a\tb"}),
        json!({"X-Test":3}),
        json!([]),
    ] {
        assert!(p.probe(&server.base, &h).await.is_err(), "{h}");
    }
    assert_eq!(*asked.lock().unwrap(), 0);
}

#[veylo_base::async_test]
async fn a_redirect_that_never_ends_is_given_up() {
    let server = fixture(|_| reply("302 Found", "Location: /again\r\n", ""));
    let answer = MediaProxy::new().probe(&server.base, &json!({})).await;
    assert!(answer.is_err());
}
