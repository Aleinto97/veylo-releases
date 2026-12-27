//! One Veylo per data folder on Windows and Linux: a second start hands what it was asked to open
//! to the copy already running, which comes to the front, and ends. Two copies on one data folder
//! undo each other's settings. (macOS and Android keep an app single themselves.)
//!
//! The running copy listens on loopback and leaves the port and a random token in a private file
//! in the data folder. It first proves that it knows the token, so an add-on link (which can carry
//! a key) never reaches another program that got the port since. It says yes only once its window
//! took the request: a copy that is gone, hangs, is closing, speaks another protocol, belongs to
//! another desktop session or has another data folder just leaves the second one to start as usual.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// What a second start wants from the running copy.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// Nothing but its window.
    Show,
    /// An add-on link, as the system passed it.
    Link(String),
    /// A video file.
    File(PathBuf),
}

const HELLO: &str = "veylo-2";
/// How long a running copy's window may take to answer; one still starting up gets longer.
const ANSWER: Duration = Duration::from_secs(5);
const ANSWER_STARTING: Duration = Duration::from_secs(10);
/// No message is longer (an add-on link is at most a few KB).
const MAX_MESSAGE: u64 = 64 * 1024;

fn file(data_dir: &Path) -> PathBuf {
    data_dir.join("instance.json")
}

/// The desktop session: a copy on another one can't show its window here.
fn session() -> String {
    ["WAYLAND_DISPLAY", "DISPLAY"]
        .map(|v| std::env::var(v).unwrap_or_default())
        .join("|")
}

fn random_hex() -> Option<String> {
    let mut raw = [0u8; 16];
    getrandom::fill(&mut raw).ok()?;
    Some(crate::hex(&raw))
}

/// A path's own bytes: on Linux its name may be in no encoding text can hold.
fn bytes_of(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    return std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()).to_vec();
    #[cfg(not(unix))]
    path.to_string_lossy().into_owned().into_bytes()
}
fn path_of(bytes: &[u8]) -> Option<PathBuf> {
    #[cfg(unix)]
    return Some(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(bytes).into());
    #[cfg(not(unix))]
    Some(std::str::from_utf8(bytes).ok()?.into())
}
fn unhex(text: &str) -> Option<Vec<u8>> {
    let digit = |c: u8| (c as char).to_digit(16);
    (text.len() % 2 == 0).then_some(())?;
    (text.as_bytes().chunks_exact(2))
        .map(|two| Some((digit(two[0])? * 16 + digit(two[1])?) as u8))
        .collect()
}

fn proof(token: &str, nonce: &str) -> String {
    use sha2::{Digest, Sha256};
    crate::hex(&Sha256::digest(format!("{HELLO} {token} {nonce}")))
}

fn read_line(from: &mut impl BufRead) -> Option<String> {
    let mut line = String::new();
    from.take(MAX_MESSAGE).read_line(&mut line).ok()?;
    line.ends_with('\n').then(|| line.trim_end().to_owned())
}

// ---------------------------------------------------------------- the second start

/// Hand `request` to the copy running on `data_dir`. False when there is none that answers.
pub fn hand_over(data_dir: &Path, request: &Request) -> bool {
    ask(data_dir, request, ANSWER_STARTING + ANSWER).is_some()
}

fn ask(data_dir: &Path, request: &Request, patience: Duration) -> Option<()> {
    let known: Value = serde_json::from_str(&std::fs::read_to_string(file(data_dir)).ok()?).ok()?;
    let port = u16::try_from(known["port"].as_u64()?).ok()?;
    let token = known["token"].as_str().filter(|t| !t.is_empty())?;
    if known["session"].as_str() != Some(session().as_str()) {
        return None;
    }
    // Windows takes its time to refuse a port nobody listens on any more.
    let to = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let socket = TcpStream::connect_timeout(&to, Duration::from_millis(400)).ok()?;
    socket.set_write_timeout(Some(ANSWER)).ok()?;
    socket.set_read_timeout(Some(Duration::from_secs(1))).ok()?;
    let nonce = random_hex()?;
    (&socket)
        .write_all(format!("{HELLO} {nonce}\n").as_bytes())
        .ok()?;
    let mut from = BufReader::new(&socket);
    if read_line(&mut from)? != proof(token, &nonce) {
        return None;
    }
    let message = match request {
        Request::Show => json!({ "token": token }),
        Request::Link(link) => json!({ "token": token, "link": link }),
        Request::File(path) => json!({ "token": token, "file": crate::hex(&bytes_of(path)) }),
    };
    (&socket)
        .write_all(format!("{message}\n").as_bytes())
        .ok()?;
    socket.set_read_timeout(Some(patience)).ok()?;
    (read_line(&mut from)? == "ok").then_some(())
}

// ---------------------------------------------------------------- the running copy

/// Where the listening thread leaves a request for the window.
#[derive(Default)]
struct Desk {
    state: Mutex<DeskState>,
    changed: Condvar,
}
#[derive(Default)]
struct DeskState {
    request: Option<Request>,
    /// Wakes the window; there is none before its first frame.
    window: Option<egui::Context>,
    closed: bool,
}

impl Desk {
    /// Leave `request` for the window; whether it took it in time.
    fn deliver(&self, request: Request, answer: Duration, answer_starting: Duration) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if state.closed {
            return false;
        }
        state.request = Some(request);
        let wait = match &state.window {
            Some(ctx) => {
                ctx.request_repaint();
                answer
            }
            None => answer_starting,
        };
        let Ok((mut state, _)) = self
            .changed
            .wait_timeout_while(state, wait, |s| s.request.is_some() && !s.closed)
        else {
            return false;
        };
        // Not taken: the other copy starts by itself now, so it must not be opened here later.
        state.request.take().is_none()
    }

    fn take(&self, ctx: &egui::Context) -> Option<Request> {
        let mut state = self.state.lock().ok()?;
        if state.window.is_none() {
            state.window = Some(ctx.clone());
        }
        let request = state.request.take()?;
        self.changed.notify_all();
        Some(request)
    }

    fn close(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.closed = true;
            self.changed.notify_all();
        }
    }

    fn open(&self) {
        if let Ok(mut state) = self.state.lock() {
            (state.closed, state.window) = (false, None);
        }
    }
}

fn serve(listener: TcpListener, token: &str, desk: &Desk) {
    for socket in listener.incoming() {
        match socket {
            Ok(socket) => {
                let _ = answer(&socket, token, desk);
            }
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

fn answer(socket: &TcpStream, token: &str, desk: &Desk) -> Option<()> {
    let patience = Some(Duration::from_secs(1));
    socket.set_read_timeout(patience).ok()?;
    socket.set_write_timeout(patience).ok()?;
    let mut to = socket;
    let mut from = BufReader::new(socket);
    let hello = read_line(&mut from)?;
    let nonce = hello.strip_prefix(HELLO)?.strip_prefix(' ')?;
    to.write_all(format!("{}\n", proof(token, nonce)).as_bytes())
        .ok()?;
    let message: Value = serde_json::from_str(&read_line(&mut from)?).ok()?;
    if message["token"].as_str() != Some(token) {
        return None;
    }
    let request = if let Some(link) = message["link"].as_str() {
        Request::Link(link.to_owned())
    } else if let Some(path) = message["file"].as_str() {
        Request::File(path_of(&unhex(path)?)?)
    } else {
        Request::Show
    };
    if desk.deliver(request, ANSWER, ANSWER_STARTING) {
        to.write_all(b"ok\n").ok()?;
    }
    Some(())
}

static DESK: std::sync::OnceLock<Arc<Desk>> = std::sync::OnceLock::new();

fn desk() -> &'static Arc<Desk> {
    DESK.get_or_init(Default::default)
}

/// Take the requests of later starts on `data_dir` from now on. Without a socket or its file this
/// copy just is not found.
pub fn listen(data_dir: &Path) {
    let _ = listen_with(data_dir, desk().clone());
}

fn listen_with(data_dir: &Path, desk: Arc<Desk>) -> Option<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
    let port = listener.local_addr().ok()?.port();
    let token = random_hex()?;
    let note = json!({ "port": port, "token": token, "session": session() }).to_string();
    let path = file(data_dir);
    std::thread::Builder::new()
        .name("instance".into())
        .spawn(move || {
            if crate::backend::write_private_file(&path, note.as_bytes()).is_ok() {
                serve(listener, &token, &desk);
            }
        })
        .ok()?;
    Some(())
}

/// The request waiting for this copy's window, asked on every frame. `ctx` is woken for the next.
pub fn take(ctx: &egui::Context) -> Option<Request> {
    desk().take(ctx)
}

/// This copy is closing: a start from now on opens its own window.
pub fn close() {
    desk().close();
}

/// This copy has a window (again: it may have been closed and opened on the other renderer).
pub fn open() {
    desk().open();
}

/// Bring the window to the front, as far as the system lets an app do that: a Wayland desktop
/// decides by itself what a request for attention does.
pub fn raise(ctx: &egui::Context) {
    use egui::{UserAttentionType, ViewportCommand};
    let (focused, minimized) = ctx.input(|i| (i.viewport().focused, i.viewport().minimized));
    if minimized == Some(true) {
        ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
    } else if focused == Some(true) {
        return;
    }
    ctx.send_viewport_cmd(ViewportCommand::Focus);
    if cfg!(target_os = "linux") {
        let attention = UserAttentionType::Informational;
        ctx.send_viewport_cmd(ViewportCommand::RequestUserAttention(attention));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A running copy on `dir` whose window answers, if `window` is given.
    fn running(dir: &Path, window: Option<&egui::Context>) -> Arc<Desk> {
        let desk = Arc::new(Desk::default());
        if let Some(ctx) = window {
            assert_eq!(desk.take(ctx), None);
        }
        listen_with(dir, desk.clone()).unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while !file(dir).exists() {
            assert!(std::time::Instant::now() < until);
            std::thread::sleep(Duration::from_millis(5));
        }
        desk
    }

    #[test]
    fn a_second_start_hands_its_link_to_the_running_copy() {
        let dir = tempfile::tempdir().unwrap();
        let link = Request::Link("veylo://install?url=https%3A%2F%2Fa.invalid%2Fkey".into());
        assert!(!hand_over(dir.path(), &link), "nobody runs yet");
        let ctx = egui::Context::default();
        let desk = running(dir.path(), Some(&ctx));
        for request in [
            link,
            Request::Show,
            Request::File("/films/a \"film\".mkv".into()),
            Request::File(path_of(b"/films/caff\xe8.mkv").unwrap_or_else(|| "/a.mkv".into())),
        ] {
            let window = std::thread::spawn({
                let (desk, ctx) = (desk.clone(), ctx.clone());
                move || loop {
                    if let Some(request) = desk.take(&ctx) {
                        return request;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
            assert!(hand_over(dir.path(), &request));
            assert_eq!(window.join().unwrap(), request);
        }
        // Closing: the next start opens its own window.
        desk.close();
        assert!(!hand_over(dir.path(), &Request::Show));
        // Its window was only opened again: it is asked as before.
        desk.open();
        let window = std::thread::spawn({
            let (desk, ctx) = (desk.clone(), egui::Context::default());
            move || loop {
                if let Some(request) = desk.take(&ctx) {
                    return request;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        assert!(hand_over(dir.path(), &Request::Show));
        assert_eq!(window.join().unwrap(), Request::Show);
        desk.close();
        // Another data folder is another Veylo.
        let other = tempfile::tempdir().unwrap();
        assert!(!hand_over(other.path(), &Request::Show));
    }

    #[test]
    fn a_window_that_hangs_does_not_take_the_request_later() {
        let ctx = egui::Context::default();
        let desk = Desk::default();
        let short = Duration::from_millis(30);
        assert!(!desk.deliver(Request::Show, short, short), "still starting");
        assert_eq!(desk.take(&ctx), None);
        assert!(!desk.deliver(Request::Show, short, Duration::MAX), "hung");
        assert_eq!(desk.take(&ctx), None);
    }

    #[test]
    fn a_stale_or_foreign_port_never_gets_the_link() {
        let dir = tempfile::tempdir().unwrap();
        // Another program got the port of a Veylo that crashed.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let note = json!({ "port": port, "token": "t", "session": session() });
        std::fs::write(file(dir.path()), note.to_string()).unwrap();
        let foreign = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut heard = [0u8; 4096];
            let _ = socket.read(&mut heard);
            let _ = socket.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n");
            let mut rest = String::new();
            let _ = socket.read_to_string(&mut rest);
            String::from_utf8_lossy(&heard).into_owned() + &rest
        });
        let link = Request::Link("veylo://install?url=SECRET".into());
        assert!(!hand_over(dir.path(), &link));
        assert!(!foreign.join().unwrap().contains("SECRET"));
        // Nobody listens there any more, or the file is damaged.
        assert!(!hand_over(dir.path(), &link));
        std::fs::write(file(dir.path()), "{").unwrap();
        assert!(!hand_over(dir.path(), &link));
    }
}
