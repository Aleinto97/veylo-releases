use super::Data;
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
};
use veylo_base::json;

struct Reply {
    status: u16,
    headers: &'static str,
    body: &'static str,
}
struct Server {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    task: Option<JoinHandle<()>>,
}
impl Server {
    fn new(handler: impl Fn(&str) -> Reply + Send + Sync + 'static) -> Self {
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = socket.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let handler = Arc::new(handler);
        let task = thread::spawn(move || {
            for connection in socket.incoming() {
                let Ok(mut stream) = connection else { break };
                if stopped.load(Ordering::SeqCst) {
                    break;
                }
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                    .unwrap();
                let mut bytes = Vec::new();
                let mut chunk = [0u8; 1024];
                loop {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => bytes.extend_from_slice(&chunk[..n]),
                    }
                    if bytes.windows(4).any(|part| part == b"\r\n\r\n") || bytes.len() > 8192 {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&bytes);
                let Some(path) = request
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                else {
                    continue;
                };
                let reply = handler(path);
                let response = format!(
                    "HTTP/1.1 {} test\r\n{}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                    reply.status,
                    reply.headers,
                    reply.body.len(),
                    reply.body
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        Self {
            addr,
            stop,
            task: Some(task),
        }
    }
    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        self.task.take().unwrap().join().unwrap();
    }
}
const SRT: &str = "1\n00:00:01,000 --> 00:00:02,000\nHello\n";

#[veylo_base::async_test]
async fn redirect_works_and_no_store_is_never_cached() {
    let hits = Arc::new(AtomicUsize::new(0));
    let count = hits.clone();
    let server = Server::new(move |path| {
        count.fetch_add(1, Ordering::Relaxed);
        if path == "/start" {
            Reply {
                status: 302,
                headers:
                    "Location: /subtitle\r\nCache-Control: public\r\nCache-Control: no-store\r\n",
                body: "",
            }
        } else {
            Reply {
                status: 200,
                headers: "Cache-Control: max-age=600\r\n",
                body: SRT,
            }
        }
    });
    let data = Data::new();
    let core = data.core();
    for _ in 0..2 {
        let result = core
            .execute(json!({"op":"subtitle_file", "url":server.url("/start")}))
            .await
            .unwrap();
        assert_eq!(result["count"], 1);
        assert_eq!(result["cached"], false);
        assert!(result["cache_path"].is_null());
    }
    assert_eq!(hits.load(Ordering::Relaxed), 4);
    let kept = std::fs::read_dir(data.0.join("subtitles")).map_or(0, |d| d.count());
    assert_eq!(kept, 0);
}

#[veylo_base::async_test]
async fn unreadable_response_does_not_poison_cache() {
    let hits = Arc::new(AtomicUsize::new(0));
    let count = hits.clone();
    let server = Server::new(move |_| Reply {
        status: 200,
        headers: "",
        body: if count.fetch_add(1, Ordering::Relaxed) == 0 {
            "<html>please wait</html>"
        } else {
            SRT
        },
    });
    let data = Data::new();
    let core = data.core();
    let request = json!({"op":"subtitle_file", "url":server.url("/file")});
    assert!(core.execute(request.clone()).await.is_err());
    let result = core.execute(request).await.unwrap();
    assert_eq!(result["count"], 1);
    assert_eq!(hits.load(Ordering::Relaxed), 2);
}

#[veylo_base::async_test]
async fn redirect_to_non_loopback_http_requires_explicit_consent() {
    let server = Server::new(|_| Reply {
        status: 302,
        headers: "Location: http://192.0.2.1/private\r\n",
        body: "",
    });
    let data = Data::new();
    let core = data.core();
    let error = core
        .execute(json!({"op":"subtitle_file", "url":server.url("/start")}))
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("allow_http"));
}

#[veylo_base::async_test]
async fn redirects_are_bounded() {
    let server = Server::new(|_| Reply {
        status: 302,
        headers: "Location: /again\r\n",
        body: "",
    });
    let data = Data::new();
    let core = data.core();
    let error = core
        .execute(json!({"op":"subtitle_file", "url":server.url("/start")}))
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("Too many subtitle redirects"));
}

#[veylo_base::async_test]
async fn no_cache_response_revalidates_by_fetching_again() {
    let hits = Arc::new(AtomicUsize::new(0));
    let count = hits.clone();
    let server = Server::new(move |_| {
        count.fetch_add(1, Ordering::Relaxed);
        Reply {
            status: 200,
            headers: "Cache-Control: max-age=100\r\nCache-Control: NO-CACHE\r\n",
            body: SRT,
        }
    });
    let data = Data::new();
    let core = data.core();
    let request = json!({"op":"subtitle_file", "url":server.url("/file")});
    for _ in 0..2 {
        let result = core.execute(request.clone()).await.unwrap();
        assert!(result["cache_path"].is_string());
        assert_eq!(result["cached"], false);
    }
    assert_eq!(hits.load(Ordering::Relaxed), 2);
}

#[veylo_base::async_test]
async fn ordinary_valid_response_can_be_reused() {
    let hits = Arc::new(AtomicUsize::new(0));
    let count = hits.clone();
    let server = Server::new(move |_| {
        count.fetch_add(1, Ordering::Relaxed);
        Reply {
            status: 200,
            headers: "Cache-Control: max-age=600\r\n",
            body: SRT,
        }
    });
    let data = Data::new();
    let core = data.core();
    let request = json!({"op":"subtitle_file", "url":server.url("/file")});
    let first = core.execute(request.clone()).await.unwrap();
    let second = core.execute(request).await.unwrap();
    assert_eq!(first["cached"], false);
    assert_eq!(second["cached"], true);
    assert!(first["cache_path"].is_string());
    assert_eq!(hits.load(Ordering::Relaxed), 1);
}

#[veylo_base::async_test]
async fn exhausted_max_age_refetches_but_still_provides_export_path() {
    let hits = Arc::new(AtomicUsize::new(0));
    let count = hits.clone();
    let server = Server::new(move |_| {
        count.fetch_add(1, Ordering::Relaxed);
        Reply {
            status: 200,
            headers: "Cache-Control: max-age=10\r\nAge: 10\r\n",
            body: SRT,
        }
    });
    let data = Data::new();
    let core = data.core();
    let request = json!({"op":"subtitle_file", "url":server.url("/file")});
    for _ in 0..2 {
        let result = core.execute(request.clone()).await.unwrap();
        assert_eq!(result["cached"], false);
        assert!(std::path::Path::new(result["cache_path"].as_str().unwrap()).exists());
    }
    assert_eq!(hits.load(Ordering::Relaxed), 2);
}

#[veylo_base::async_test]
async fn temporary_redirect_without_explicit_freshness_is_never_reused() {
    let hits = Arc::new(AtomicUsize::new(0));
    let count = hits.clone();
    let server = Server::new(move |path| {
        count.fetch_add(1, Ordering::Relaxed);
        if path == "/start" {
            Reply {
                status: 302,
                headers: "Location: /file\r\n",
                body: "",
            }
        } else {
            Reply {
                status: 200,
                headers: "Cache-Control: max-age=3600\r\n",
                body: SRT,
            }
        }
    });
    let data = Data::new();
    let core = data.core();
    let request = json!({"op":"subtitle_file", "url":server.url("/start")});
    for _ in 0..2 {
        let response = core.execute(request.clone()).await.unwrap();
        assert_eq!(response["cached"], false);
        assert!(response["cache_path"].is_string());
    }
    assert_eq!(hits.load(Ordering::Relaxed), 4);
}

#[veylo_base::async_test]
async fn heuristic_freshness_subtracts_existing_age() {
    let hits = Arc::new(AtomicUsize::new(0));
    let count = hits.clone();
    let server = Server::new(move |_| {
        count.fetch_add(1, Ordering::Relaxed);
        Reply {
            status: 200,
            headers: "Age: 7200\r\n",
            body: SRT,
        }
    });
    let data = Data::new();
    let core = data.core();
    let request = json!({"op":"subtitle_file", "url":server.url("/file")});
    for _ in 0..2 {
        let response = core.execute(request.clone()).await.unwrap();
        assert_eq!(response["cached"], false);
        assert!(response["cache_path"].is_string());
    }
    assert_eq!(hits.load(Ordering::Relaxed), 2);
}

#[veylo_base::async_test]
async fn unwritable_cache_still_returns_the_subtitle() {
    let server = Server::new(|_| Reply {
        status: 200,
        headers: "Cache-Control: max-age=600\r\n",
        body: SRT,
    });
    let data = Data::new();
    // A file where the cache directory belongs: every cache write fails, like a Windows
    // sharing violation or an antivirus lock would.
    std::fs::write(data.0.join("subtitles"), b"not a directory").unwrap();
    let core = data.core();
    let result = core
        .execute(json!({"op":"subtitle_file", "url":server.url("/file")}))
        .await
        .unwrap();
    assert_eq!(result["count"], 1);
    assert_eq!(result["cues"][0]["text"], "Hello");
    assert!(result["cache_path"].is_null());
}

/// Kept from an earlier day, a subtitle is there when nothing answers any more.
#[veylo_base::async_test]
async fn a_kept_subtitle_is_used_when_the_server_is_out_of_reach() {
    let up = Arc::new(AtomicUsize::new(1));
    let alive = up.clone();
    let server = Server::new(move |_| Reply {
        status: if alive.load(Ordering::Relaxed) == 1 {
            200
        } else {
            500
        },
        headers: "Cache-Control: max-age=0\r\n",
        body: SRT,
    });
    let data = Data::new();
    let core = data.core();
    let ask = json!({"op":"subtitle_file", "url":server.url("/film.srt")});
    let first = core.execute(ask.clone()).await.unwrap();
    up.store(0, Ordering::Relaxed);
    let later = core.execute(ask).await.unwrap();
    assert_eq!(later["count"], 1);
    assert_eq!(later["cache_path"], first["cache_path"]);
    let other = json!({"op":"subtitle_file", "url":server.url("/other.srt")});
    assert!(core.execute(other).await.is_err());
}
