use rustmedia_media_proxy::MediaProxy;
use serde_json::json;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    task::JoinHandle,
};
struct Server {
    base: String,
    task: JoinHandle<()>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn fixture<F>(handler: F) -> Server
where
    F: Fn(String) -> Vec<u8> + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handler = Arc::new(handler);
    let task = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let handler = handler.clone();
            tokio::spawn(async move {
                let mut data = Vec::new();
                let mut buf = [0; 1024];
                loop {
                    let n = stream.read(&mut buf).await.unwrap();
                    if n == 0 {
                        return;
                    }
                    data.extend_from_slice(&buf[..n]);
                    if data.windows(4).any(|v| v == b"\r\n\r\n") {
                        break;
                    }
                }
                let bytes = handler(String::from_utf8(data).unwrap());
                let _ = stream.write_all(&bytes).await;
            });
        }
    });
    Server { base, task }
}
fn reply(status: &str, headers: &str, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n{body}",
        body.len()
    )
    .into_bytes()
}

#[tokio::test]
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
            "/error.html" => reply("200 OK", "Content-Type: text/html\r\n", "<html>nope</html>"),
            _ => reply(
                "503 Service Unavailable",
                "Content-Type: text/plain\r\n",
                "busy",
            ),
        }
    })
    .await;
    let p = MediaProxy::new();
    let probe = |path: &str| {
        let url = format!("{}{path}", upstream.base);
        let p = &p;
        async move { p.probe(&url, &json!({}), false).await.unwrap() }
    };
    let film = probe("/film.mkv").await;
    assert_eq!(film["ok"], true);
    assert_eq!(film["bytes"], 20_864_945_180u64);
    // Plain http test fixture must not populate https-only resolved_url.
    assert!(film["resolved_url"].is_null());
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

#[tokio::test]
async fn probe_drains_its_answer_so_the_connection_is_reused() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/film.mkv", listener.local_addr().unwrap());
    let accepted = Arc::new(AtomicUsize::new(0));
    let count = accepted.clone();
    let server = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            count.fetch_add(1, SeqCst);
            tokio::spawn(async move {
                let mut data = Vec::new();
                let mut buf = [0; 1024];
                loop {
                    let n = match stream.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => n,
                    };
                    data.extend_from_slice(&buf[..n]);
                    while let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                        data.drain(..end + 4);
                        let head =
                            "HTTP/1.1 206 Partial Content\r\nContent-Type: video/x-matroska\r\n\
                            Content-Range: bytes 0-0/104857600\r\nContent-Length: 1\r\n\r\n";
                        // The byte follows the head separately, as from a CDN: an unread body
                        // would close the connection instead of returning it to the pool.
                        if stream.write_all(head.as_bytes()).await.is_err() {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        if stream.write_all(b"\0").await.is_err() {
                            return;
                        }
                    }
                }
            });
        }
    });
    let p = MediaProxy::new();
    for _ in 0..3 {
        let v = p.probe(&url, &json!({}), false).await.unwrap();
        assert_eq!(v["ok"], true, "{v}");
    }
    server.abort();
    assert_eq!(accepted.load(SeqCst), 1);
}

#[tokio::test]
async fn upstream_errors_never_carry_the_source_url() {
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let url = format!("http://127.0.0.1:{port}/debrid-secret-token-1234/film.mkv");
    let e = MediaProxy::new()
        .probe(&url, &json!({}), false)
        .await
        .unwrap_err();
    let text = format!("{e:#} {e:?}");
    assert!(!text.contains("debrid-secret-token-1234"), "{text}");
}

#[tokio::test]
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
    })
    .await;
    let to = format!("Location: {}/film.mp4\r\n", host.base);
    let site = fixture(move |_| reply("302 Found", &to, "")).await;
    let headers = json!({
        "Referer": "https://site.example/",
        "User-Agent": "Player/1",
        "Authorization": "Bearer secret",
        "X-Api-Key": "secret",
    });
    let v = MediaProxy::new()
        .probe(&format!("{}/film", site.base), &headers, false)
        .await
        .unwrap();
    assert_eq!(v["ok"], true, "{v}");
    let seen = seen.lock().unwrap();
    assert!(seen.contains("referer: https://site.example/") && seen.contains("player/1"));
    assert!(!seen.contains("secret"), "{seen}");
}

#[tokio::test]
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
    })
    .await;
    let headers = json!({
        "Host": "evil.example",
        "Connection": "keep-alive",
        "Accept-Encoding": "gzip, br",
        "Range": "bytes=0-",
        "Referer": "https://site.example/",
    });
    let v = MediaProxy::new()
        .probe(&format!("{}/film", site.base), &headers, false)
        .await
        .unwrap();
    assert_eq!(v["ok"], true, "{v}");
    let seen = seen.lock().unwrap();
    assert!(seen.contains("referer: https://site.example/") && seen.contains("range: bytes=0-0\r"));
    for other in ["evil", "gzip", "keep-alive", "bytes=0-\r"] {
        assert!(!seen.contains(other), "{other}: {seen}");
    }
}

#[tokio::test]
async fn unusable_links_and_headers_are_refused_before_any_request() {
    let p = MediaProxy::new();
    for url in [
        "http://example.invalid/a",
        "https://user:pass@example.invalid/a",
        "file:///etc/passwd",
        "ftp://example.invalid/a",
    ] {
        assert!(p.probe(url, &json!({}), false).await.is_err(), "{url}");
    }
    let asked = Arc::new(Mutex::new(0));
    let count = asked.clone();
    let server = fixture(move |_| {
        *count.lock().unwrap() += 1;
        reply("200 OK", "Content-Type: video/mp4\r\n", "")
    })
    .await;
    for h in [
        json!({"Authorization":"a\r\nInjected: yes"}),
        json!({"X-Bad\n":"x"}),
        json!({"X-Test":"a\tb"}),
        json!({"X-Test":3}),
        json!([]),
    ] {
        assert!(p.probe(&server.base, &h, false).await.is_err(), "{h}");
    }
    assert_eq!(*asked.lock().unwrap(), 0);
}

#[tokio::test]
async fn every_redirect_is_held_to_the_same_rules() {
    for location in [
        "http://example.invalid/forbidden",
        "http://user:pass@127.0.0.1/no",
        "http:////@127.0.0.1/no",
        "http://@127.0.0.1/no",
        "http:/127.0.0.1/no",
        "http:\\\\127.0.0.1\\no",
        "//user@127.0.0.1/no",
        "http://127.0.0.1/no#fragment",
    ] {
        let server =
            fixture(move |_| reply("302 Found", &format!("Location: {location}\r\n"), "")).await;
        let answer = MediaProxy::new()
            .probe(&server.base, &json!({}), false)
            .await;
        assert!(answer.is_err(), "{location}");
    }
    // One that never ends is given up.
    let server = fixture(|_| reply("302 Found", "Location: /again\r\n", "")).await;
    let answer = MediaProxy::new()
        .probe(&server.base, &json!({}), false)
        .await;
    assert!(answer.is_err());
}
