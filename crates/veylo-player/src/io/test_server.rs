//! Minimal HTTP/1.1 Range server for tests (loopback only).
//!
//! Supports `HEAD` and `GET`, `Range: bytes=A-B` / `bytes=A-` / `bytes=-N`
//! with `206 Partial Content` + `Content-Range`, keep-alive, a required
//! request header, injected `503` failures, bodies cut off mid-way,
//! stalled bodies and hung requests, redirects (`302` to any URL), servers
//! that ignore `Range`, files that change or go away, a cookie to be brought
//! back, and a log of every request's headers.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone)]
pub(crate) struct ServerOptions {
    /// When false, `HEAD` answers 405 (exercises the ranged-GET probe).
    pub head_allowed: bool,
    /// Header (lowercase name, value) every request must carry, else 403.
    pub required_header: Option<(String, String)>,
    /// `(path, Location)`: requests for `path` answer `302 Found` there.
    pub redirects: Vec<(String, String)>,
    /// Answer every `GET` with `200` and the whole body, ignoring `Range`.
    pub ignore_ranges: bool,
    /// With it: no length is stated, the body comes in chunks.
    pub no_length: bool,
    /// A `GET` of everything (`bytes=0-`) is answered with `200`, as if it had
    /// named no range; others are not.
    pub whole_from_zero: bool,
    /// A `GET` that comes while another is being answered gets `403`.
    pub one_at_a_time: bool,
    /// `(path, cookie)`: an answer to `path` sets it, every other request has
    /// to bring it back, else 403.
    pub cookie: Option<(String, String)>,
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self {
            head_allowed: true,
            required_header: None,
            redirects: Vec::new(),
            ignore_ranges: false,
            no_length: false,
            whole_from_zero: false,
            one_at_a_time: false,
            cookie: None,
        }
    }
}

/// One request as the server saw it.
#[derive(Debug, Clone)]
pub(crate) struct SeenRequest {
    pub method: String,
    pub path: String,
    /// Lowercase header names and values.
    pub headers: HashMap<String, String>,
}

#[derive(Debug, Default)]
pub(crate) struct ServerState {
    pub heads: AtomicUsize,
    pub gets: AtomicUsize,
    /// The next this-many `GET`s answer `503 Service Unavailable`.
    pub fail_gets: AtomicUsize,
    /// The next this-many ranged `GET`s (any, with `ignore_ranges`) close
    /// the connection after `cut_after` body bytes.
    pub cut_gets: AtomicUsize,
    pub cut_after: AtomicUsize,
    /// When non-zero, every ranged `GET` body pauses for 3 s after this many
    /// bytes (a stalled server).
    pub stall_after: AtomicUsize,
    /// Body bytes written for ranged `GET`s.
    pub body_bytes: AtomicUsize,
    /// `Range` header of every `GET`, in order.
    pub ranges: Mutex<Vec<String>>,
    /// Pause of a stalled body in seconds (0: 3 s).
    pub stall_secs: AtomicU64,
    /// Bytes a second of an answer with `ignore_ranges` (0: as fast as it goes).
    pub bytes_per_sec: AtomicUsize,
    /// While set, every request hangs (no answer) until it is cleared or
    /// 30 s pass.
    pub hang: AtomicBool,
    /// The same for these paths alone.
    pub held: Mutex<Vec<String>>,
    /// Files that came later or changed; `None`: gone.
    pub files: Mutex<HashMap<String, Option<Arc<Vec<u8>>>>>,
    /// Every request, in order.
    pub seen: Mutex<Vec<SeenRequest>>,
    /// `GET`s being answered now.
    pub busy: AtomicUsize,
    /// Connections so far, and how many of them, the first ones, bring
    /// nothing any more.
    pub connections: AtomicUsize,
    pub dead_before: AtomicUsize,
}

impl ServerState {
    pub fn ranges(&self) -> Vec<String> {
        self.ranges.lock().unwrap().clone()
    }

    pub fn seen(&self) -> Vec<SeenRequest> {
        self.seen.lock().unwrap().clone()
    }
}

pub(crate) struct TestServer {
    pub addr: SocketAddr,
    pub state: Arc<ServerState>,
}

struct Shared {
    files: HashMap<String, Arc<Vec<u8>>>,
    opts: ServerOptions,
    state: Arc<ServerState>,
}

impl TestServer {
    pub fn start(files: Vec<(&str, Vec<u8>)>, opts: ServerOptions) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
        let addr = listener.local_addr().expect("local addr");
        let state = Arc::new(ServerState::default());
        let shared = Arc::new(Shared {
            files: files
                .into_iter()
                .map(|(p, d)| (p.to_string(), Arc::new(d)))
                .collect(),
            opts,
            state: state.clone(),
        });
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let shared = shared.clone();
                let number = shared.state.connections.fetch_add(1, Ordering::SeqCst);
                std::thread::spawn(move || {
                    let _ = serve(stream, &shared, number);
                });
            }
        });
        Self { addr, state }
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    /// `path` is this from now on, or gone.
    pub fn put(&self, path: &str, file: Option<Vec<u8>>) {
        let mut files = self.state.files.lock().unwrap();
        files.insert(path.to_string(), file.map(Arc::new));
    }

    /// Requests for `path` hang, or no longer.
    pub fn hold(&self, path: &str, on: bool) {
        let mut held = self.state.held.lock().unwrap();
        held.retain(|p| p != path);
        if on {
            held.push(path.to_string());
        }
    }

    /// How often `path` was asked for.
    pub fn asked(&self, path: &str) -> usize {
        let seen = self.state.seen.lock().unwrap();
        seen.iter().filter(|q| q.path == path).count()
    }
}

fn serve(stream: TcpStream, shared: &Shared, number: usize) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let mut parts = line.split_whitespace();
        let method = parts.next().unwrap_or("").to_string();
        let target = parts.next().unwrap_or("/").to_string();
        let mut headers = HashMap::new();
        loop {
            let mut h = String::new();
            if reader.read_line(&mut h)? == 0 {
                return Ok(());
            }
            let h = h.trim_end();
            if h.is_empty() {
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }
        if number < shared.state.dead_before.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_secs(30));
            return Ok(());
        }
        let close = headers
            .get("connection")
            .is_some_and(|v| v.eq_ignore_ascii_case("close"));
        respond(&mut writer, shared, &method, &target, &headers)?;
        if close {
            return Ok(());
        }
    }
}

fn respond(
    w: &mut TcpStream,
    shared: &Shared,
    method: &str,
    target: &str,
    headers: &HashMap<String, String>,
) -> std::io::Result<()> {
    let head = method == "HEAD";
    let send = |w: &mut TcpStream, status: &str, extra: &[String], body: &[u8]| {
        let mut out = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n", body.len());
        for e in extra {
            out.push_str(e);
            out.push_str("\r\n");
        }
        out.push_str("\r\n");
        w.write_all(out.as_bytes())?;
        if !head {
            w.write_all(body)?;
        }
        w.flush()
    };
    let path = target.split('?').next().unwrap_or("/");
    shared.state.seen.lock().unwrap().push(SeenRequest {
        method: method.to_string(),
        path: path.to_string(),
        headers: headers.clone(),
    });
    let hang_until = std::time::Instant::now() + Duration::from_secs(30);
    let held = || {
        let paths = shared.state.held.lock().unwrap();
        shared.state.hang.load(Ordering::SeqCst) || paths.iter().any(|p| p == path)
    };
    while held() && std::time::Instant::now() < hang_until {
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut set_cookie = Vec::new();
    if let Some((from, cookie)) = &shared.opts.cookie {
        let brought = headers.get("cookie").is_some_and(|c| c.contains(cookie));
        if from == path {
            set_cookie.push(format!("Set-Cookie: {cookie}; Path=/; HttpOnly"));
        } else if !brought {
            return send(w, "403 Forbidden", &[], b"no cookie");
        }
    }
    if let Some((_, location)) = shared.opts.redirects.iter().find(|(p, _)| p == path) {
        set_cookie.push(format!("Location: {location}"));
        return send(w, "302 Found", &set_cookie, b"");
    }
    match method {
        "HEAD" => {
            shared.state.heads.fetch_add(1, Ordering::SeqCst);
            if !shared.opts.head_allowed {
                return send(w, "405 Method Not Allowed", &[], b"");
            }
        }
        "GET" => {
            shared.state.gets.fetch_add(1, Ordering::SeqCst);
            shared
                .state
                .ranges
                .lock()
                .unwrap()
                .push(headers.get("range").cloned().unwrap_or_default());
            let fail = &shared.state.fail_gets;
            let mut n = fail.load(Ordering::SeqCst);
            let failing = loop {
                if n == 0 {
                    break false;
                }
                match fail.compare_exchange(n, n - 1, Ordering::SeqCst, Ordering::SeqCst) {
                    Ok(_) => break true,
                    Err(cur) => n = cur,
                }
            };
            if failing {
                return send(w, "503 Service Unavailable", &[], b"busy");
            }
        }
        _ => return send(w, "405 Method Not Allowed", &[], b""),
    }
    if let Some((name, value)) = &shared.opts.required_header {
        if headers.get(name) != Some(value) {
            return send(w, "403 Forbidden", &[], b"forbidden");
        }
    }
    let changed = shared.state.files.lock().unwrap().get(path).cloned();
    let Some(data) = changed.unwrap_or_else(|| shared.files.get(path).cloned()) else {
        return send(w, "404 Not Found", &[], b"not found");
    };
    let data = &*data;
    let len = data.len() as u64;
    // (Whatever else the answer says goes with it.)
    let mut accept = set_cookie.clone();
    accept.insert(0, "Accept-Ranges: bytes".to_string());
    let accept = accept.join("\r\n");
    if shared.opts.ignore_ranges {
        if take_one(&shared.state.cut_gets) {
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\n\r\n");
            w.write_all(head.as_bytes())?;
            w.write_all(&data[..shared.state.cut_after.load(Ordering::SeqCst)])?;
            w.flush()?;
            let _ = w.shutdown(std::net::Shutdown::Both);
            return Err(std::io::Error::other("cut"));
        }
        if head {
            return send(w, "200 OK", &[], data);
        }
        let chunked = shared.opts.no_length;
        set_cookie.push(match chunked {
            true => "Transfer-Encoding: chunked".to_owned(),
            false => format!("Content-Length: {len}"),
        });
        let body = set_cookie.join("\r\n");
        w.write_all(format!("HTTP/1.1 200 OK\r\n{body}\r\n\r\n").as_bytes())?;
        for part in data.chunks(64 << 10) {
            if chunked {
                w.write_all(format!("{:x}\r\n", part.len()).as_bytes())?;
            }
            w.write_all(part)?;
            if chunked {
                w.write_all(b"\r\n")?;
            }
            let pace = shared.state.bytes_per_sec.load(Ordering::SeqCst);
            if pace > 0 {
                let secs = part.len() as f64 / pace as f64;
                std::thread::sleep(Duration::from_secs_f64(secs));
            }
        }
        if chunked {
            w.write_all(b"0\r\n\r\n")?;
        }
        return w.flush();
    }
    struct Busy<'a>(&'a AtomicUsize);
    impl Drop for Busy<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let busy = &shared.state.busy;
    let others = busy.fetch_add(1, Ordering::SeqCst);
    let _ours = Busy(busy);
    if shared.opts.one_at_a_time && others > 0 {
        return send(w, "403 Forbidden", &[], b"one at a time");
    }
    let spec = headers.get("range");
    let Some(spec) = spec.filter(|s| !(shared.opts.whole_from_zero && *s == "bytes=0-")) else {
        if head {
            // Content-Length of the full resource, no body.
            let out = format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\n{accept}\r\n\r\n");
            w.write_all(out.as_bytes())?;
            return w.flush();
        }
        return send(w, "200 OK", &[accept], data);
    };
    let Some(range) = parse_range(spec, len) else {
        return send(
            w,
            "416 Range Not Satisfiable",
            &[format!("Content-Range: bytes */{len}")],
            b"",
        );
    };
    let (a, b) = range;
    let body = &data[a as usize..=b as usize];
    let state = &shared.state;
    let cut = take_one(&state.cut_gets).then(|| state.cut_after.load(Ordering::SeqCst));
    let stall = state.stall_after.load(Ordering::SeqCst);
    if cut.is_none() && stall == 0 {
        state.body_bytes.fetch_add(body.len(), Ordering::SeqCst);
        return send(
            w,
            "206 Partial Content",
            &[accept, format!("Content-Range: bytes {a}-{b}/{len}")],
            body,
        );
    }
    let head = format!(
        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\n{accept}\r\nContent-Range: bytes {a}-{b}/{len}\r\n\r\n",
        body.len()
    );
    w.write_all(head.as_bytes())?;
    if let Some(cut) = cut {
        let part = &body[..cut.min(body.len())];
        w.write_all(part)?;
        state.body_bytes.fetch_add(part.len(), Ordering::SeqCst);
        w.flush()?;
        let _ = w.shutdown(std::net::Shutdown::Both);
        return Err(std::io::Error::other("cut"));
    }
    let first = &body[..stall.min(body.len())];
    w.write_all(first)?;
    w.flush()?;
    state.body_bytes.fetch_add(first.len(), Ordering::SeqCst);
    if first.len() == body.len() {
        return Ok(());
    }
    let pause = match state.stall_secs.load(Ordering::SeqCst) {
        0 => 3,
        n => n,
    };
    std::thread::sleep(Duration::from_secs(pause));
    let rest = &body[first.len()..];
    w.write_all(rest)?;
    state.body_bytes.fetch_add(rest.len(), Ordering::SeqCst);
    w.flush()
}

/// Decrements a non-zero counter; true when it did.
fn take_one(counter: &AtomicUsize) -> bool {
    let mut n = counter.load(Ordering::SeqCst);
    while n > 0 {
        match counter.compare_exchange(n, n - 1, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return true,
            Err(cur) => n = cur,
        }
    }
    false
}

/// Parses a single `bytes=` range into inclusive bounds within `len`.
fn parse_range(spec: &str, len: u64) -> Option<(u64, u64)> {
    let r = spec.trim().strip_prefix("bytes=")?;
    let (a, b) = r.split_once('-')?;
    let (a, b) = if a.is_empty() {
        let n: u64 = b.parse().ok()?;
        (len.checked_sub(n.min(len))?, len.checked_sub(1)?)
    } else {
        let a: u64 = a.parse().ok()?;
        let b = if b.is_empty() {
            len.checked_sub(1)?
        } else {
            b.parse::<u64>().ok()?.min(len.checked_sub(1)?)
        };
        (a, b)
    };
    (a < len && a <= b).then_some((a, b))
}
