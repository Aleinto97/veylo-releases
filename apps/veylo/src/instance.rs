//! One Veylo per data folder on Windows and Linux: a second start hands what it was asked to open
//! to the copy already running, which comes to the front, and ends. Two copies on one data folder
//! undo each other's settings. (macOS and Android keep an app single themselves.)
//!
//! Whose start is the first is decided by a lock on a file in the data folder, which the system
//! lets go however a copy ends: two starts at once can not both think so, and the first asks
//! nobody. It then listens on loopback and leaves the port and a random token in a private file
//! beside it. It first proves that it knows the token, so an add-on link (which can carry a key)
//! never reaches another program that got the port since. It says yes only once its window took the
//! request: a copy that hangs, is closing, speaks another protocol, belongs to another desktop
//! session or has another data folder just leaves the second one to start as usual.
use std::collections::VecDeque;
use std::fs::{File, TryLockError};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use veylo_base::json;
use veylo_base::json::Value;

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
/// A running copy that says nothing for so long is taken for hung. (It may only just have started.)
const PATIENCE: Duration = Duration::from_secs(20);
const ASK_AGAIN: Duration = Duration::from_millis(60);
/// No message is longer (an add-on link is at most a few KB).
const MAX_MESSAGE: u64 = 64 * 1024;

fn file(data_dir: &Path) -> PathBuf {
    data_dir.join("instance.json")
}
/// The lock on a data folder. `None`: another copy has it.
fn lock(data_dir: &Path) -> std::io::Result<Option<File>> {
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(data_dir.join("instance.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

/// The desktop session: a copy on another one can't show its window here.
fn session() -> String {
    ["WAYLAND_DISPLAY", "DISPLAY"]
        .map(|v| std::env::var(v).unwrap_or_default())
        .join("|")
}

fn random_hex() -> Option<String> {
    let mut raw = [0u8; 16];
    crate::secrets::fill(&mut raw).ok()?;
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
    crate::hex(&crate::secrets::sha256(format!("{HELLO} {token} {nonce}")))
}

fn read_line(from: &mut impl BufRead) -> Option<String> {
    let mut line = String::new();
    from.take(MAX_MESSAGE).read_line(&mut line).ok()?;
    line.ends_with('\n').then(|| line.trim_end().to_owned())
}

// ---------------------------------------------------------------- the second start

/// Whether this start is the one that opens a window: from now on it takes the requests of later
/// ones. False when a copy running on `data_dir` took `request`.
pub fn first(data_dir: &Path, request: &Request) -> bool {
    first_with(data_dir, request, desk(), PATIENCE)
}

fn first_with(data_dir: &Path, request: &Request, desk: &Arc<Desk>, patience: Duration) -> bool {
    let until = Instant::now() + patience;
    loop {
        match lock(data_dir) {
            Ok(Some(held)) => {
                desk.hold(held);
                // (The last run's port is nobody's.)
                let _ = std::fs::remove_file(file(data_dir));
                listen(data_dir, desk);
                return true;
            }
            Ok(None) => match ask(data_dir, request, ANSWER_STARTING + ANSWER) {
                Ok(()) => return false,
                // It is not up yet, it answers somebody else, or it is just going.
                Err(Refused::Silent) if Instant::now() < until => std::thread::sleep(ASK_AGAIN),
                Err(_) => return true,
            },
            // A folder that knows no locks: whoever listens there is asked, once.
            Err(_) => {
                let taken = ask(data_dir, request, ANSWER_STARTING + ANSWER).is_ok();
                if !taken {
                    listen(data_dir, desk);
                }
                return !taken;
            }
        }
    }
}

/// Why a running copy did not take a request.
#[derive(Debug, PartialEq)]
enum Refused {
    /// Nobody answered, or not as Veylo does.
    Silent,
    /// Its window would open on another desktop, or did not take it: this start opens its own.
    Elsewhere,
}

fn ask(data_dir: &Path, request: &Request, patience: Duration) -> Result<(), Refused> {
    let known = std::fs::read_to_string(file(data_dir)).ok();
    let known: Option<Value> = known.and_then(|t| json::from_str(&t).ok());
    let known = known.ok_or(Refused::Silent)?;
    if known["session"].as_str() != Some(session().as_str()) {
        return Err(Refused::Elsewhere);
    }
    let token = known["token"].as_str().filter(|t| !t.is_empty());
    let port = known["port"].as_u64().and_then(|p| u16::try_from(p).ok());
    let (token, port) = token.zip(port).ok_or(Refused::Silent)?;
    let hello = || {
        // Windows takes its time to refuse a port nobody listens on any more.
        let to = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let socket = TcpStream::connect_timeout(&to, Duration::from_millis(400)).ok()?;
        socket.set_write_timeout(Some(ANSWER)).ok()?;
        socket.set_read_timeout(Some(Duration::from_secs(1))).ok()?;
        let nonce = random_hex()?;
        (&socket)
            .write_all(format!("{HELLO} {nonce}\n").as_bytes())
            .ok()?;
        let said = read_line(&mut BufReader::new(&socket))?;
        (said == proof(token, &nonce)).then_some(socket)
    };
    let socket = hello().ok_or(Refused::Silent)?;
    let message = match request {
        Request::Show => json!({ "token": token }),
        Request::Link(link) => json!({ "token": token, "link": link }),
        Request::File(path) => json!({ "token": token, "file": crate::hex(&bytes_of(path)) }),
    };
    let hand_over = || {
        (&socket)
            .write_all(format!("{message}\n").as_bytes())
            .ok()?;
        socket.set_read_timeout(Some(patience)).ok()?;
        (read_line(&mut BufReader::new(&socket))? == "ok").then_some(())
    };
    hand_over().ok_or(Refused::Elsewhere)
}

// ---------------------------------------------------------------- the running copy

/// Where the listening threads leave the requests for the window.
#[derive(Default)]
struct Desk {
    state: Mutex<DeskState>,
    changed: Condvar,
}
#[derive(Default)]
struct DeskState {
    /// Each with a number of its own, the oldest first.
    requests: VecDeque<(u64, Request)>,
    last: u64,
    /// Wakes the window; there is none before its first frame.
    window: Option<egui::Context>,
    closed: bool,
    /// The lock on the data folder, for as long as this copy runs.
    held: Option<File>,
    /// What the file says while this copy can be asked.
    note: Option<(PathBuf, String)>,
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
        state.last += 1;
        let id = state.last;
        state.requests.push_back((id, request));
        let wait = match &state.window {
            Some(ctx) => {
                ctx.request_repaint();
                answer
            }
            None => answer_starting,
        };
        let waits = |s: &DeskState| s.requests.iter().any(|(i, _)| *i == id);
        let Ok((mut state, _)) = self
            .changed
            .wait_timeout_while(state, wait, |s| waits(s) && !s.closed)
        else {
            return false;
        };
        // Not taken: the other copy starts by itself now, so it must not be opened here later.
        let left = waits(&state);
        state.requests.retain(|(i, _)| *i != id);
        !left
    }

    fn take(&self, ctx: &egui::Context) -> Option<Request> {
        let mut state = self.state.lock().ok()?;
        if state.window.is_none() {
            state.window = Some(ctx.clone());
        }
        let (_, request) = state.requests.pop_front()?;
        self.changed.notify_all();
        Some(request)
    }

    fn hold(&self, lock: File) {
        if let Ok(mut state) = self.state.lock() {
            state.held = Some(lock);
        }
    }

    fn close(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.closed = true;
            // Nobody asks this copy any more, and the next start is the first.
            if let Some((path, _)) = &state.note {
                let _ = std::fs::remove_file(path);
            }
            state.held = None;
            self.changed.notify_all();
        }
    }

    fn open(&self) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        let was_closed = state.closed;
        (state.closed, state.window) = (false, None);
        if let Some((path, note)) = state.note.clone().filter(|_| was_closed) {
            if let Some(held) = path.parent().and_then(|dir| lock(dir).ok().flatten()) {
                state.held = Some(held);
                let _ = crate::backend::write_private_file(&path, note.as_bytes());
            }
        }
    }
}

/// So many starts are heard at once.
const MOST_CALLERS: usize = 8;

fn serve(listener: TcpListener, token: &str, desk: &Arc<Desk>) {
    let busy = Arc::new(());
    for socket in listener.incoming() {
        let Ok(socket) = socket else {
            std::thread::sleep(Duration::from_millis(200));
            continue;
        };
        // Each on a thread of its own: one that waits for the window does not keep the next from
        // hearing that somebody is here.
        if Arc::strong_count(&busy) > MOST_CALLERS {
            continue;
        }
        let (token, desk, busy) = (token.to_owned(), desk.clone(), busy.clone());
        let _ = std::thread::Builder::new()
            .name("instance-caller".into())
            .spawn(move || {
                let _ = answer(&socket, &token, &desk);
                drop(busy);
            });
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
    let message: Value = json::from_str(&read_line(&mut from)?).ok()?;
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

/// Takes the requests of later starts on `data_dir` from now on. Without a socket or its file this
/// copy just is not found.
fn listen(data_dir: &Path, desk: &Arc<Desk>) -> Option<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
    let port = listener.local_addr().ok()?.port();
    let token = random_hex()?;
    let note = json!({ "port": port, "token": token, "session": session() }).to_string();
    let (path, desk) = (file(data_dir), desk.clone());
    std::thread::Builder::new()
        .name("instance".into())
        .spawn(move || {
            if crate::backend::write_private_file(&path, note.as_bytes()).is_ok() {
                if let Ok(mut state) = desk.state.lock() {
                    state.note = Some((path, note));
                }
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
        assert!(first_with(dir, &Request::Show, &desk, Duration::ZERO));
        desk
    }
    /// Another start on `dir`, which waits no longer than a moment for a silent one.
    fn second(dir: &Path, request: &Request) -> bool {
        first_with(dir, request, &Arc::default(), Duration::from_secs(5))
    }
    /// A window that takes the next request.
    fn window(desk: &Arc<Desk>, ctx: &egui::Context) -> std::thread::JoinHandle<Request> {
        let (desk, ctx) = (desk.clone(), ctx.clone());
        std::thread::spawn(move || loop {
            if let Some(request) = desk.take(&ctx) {
                return request;
            }
            std::thread::sleep(Duration::from_millis(5));
        })
    }

    #[test]
    fn a_second_start_hands_its_link_to_the_running_copy() {
        let dir = veylo_base::temp::folder().unwrap();
        let link = Request::Link("veylo://install?url=https%3A%2F%2Fa.invalid%2Fkey".into());
        let ctx = egui::Context::default();
        let desk = running(dir.path(), Some(&ctx));
        for request in [
            link,
            Request::Show,
            Request::File("/films/a \"film\".mkv".into()),
            Request::File(path_of(b"/films/caff\xe8.mkv").unwrap_or_else(|| "/a.mkv".into())),
        ] {
            let window = window(&desk, &ctx);
            assert!(!second(dir.path(), &request));
            assert_eq!(window.join().unwrap(), request);
        }
        // Closing: the next start opens its own window, and asks nobody.
        desk.close();
        assert!(!file(dir.path()).exists());
        // Its window was only opened again: it is asked as before.
        desk.open();
        let taken = window(&desk, &egui::Context::default());
        assert!(!second(dir.path(), &Request::Show));
        assert_eq!(taken.join().unwrap(), Request::Show);
        // Another data folder is another Veylo.
        let other = veylo_base::temp::folder().unwrap();
        assert!(second(other.path(), &Request::Show));
        desk.close();
        assert!(second(dir.path(), &Request::Show));
    }

    /// The icon clicked twice, or three times, before anything of Veylo is on the screen: one copy
    /// opens, whatever the last run left there.
    #[test]
    fn of_many_starts_at_once_one_opens() {
        let dir = veylo_base::temp::folder().unwrap();
        let gone = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = gone.local_addr().unwrap().port();
        drop(gone);
        let note = json!({ "port": port, "token": "t", "session": session() });
        std::fs::write(file(dir.path()), note.to_string()).unwrap();
        let opened = Arc::new(Mutex::new(None::<Arc<Desk>>));
        let starts: Vec<_> = (0..4)
            .map(|i| {
                let (dir, opened) = (dir.path().to_owned(), opened.clone());
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(i * 40));
                    let desk = Arc::new(Desk::default());
                    let first = first_with(&dir, &Request::Show, &desk, PATIENCE);
                    if first {
                        assert!(opened.lock().unwrap().replace(desk.clone()).is_none());
                        // Its window takes a second to come.
                        std::thread::sleep(Duration::from_millis(1200));
                        for _ in 0..3 {
                            window(&desk, &egui::Context::default()).join().unwrap();
                        }
                    }
                    first
                })
            })
            .collect();
        let first = starts
            .into_iter()
            .filter_map(|s| s.join().unwrap().then_some(()));
        assert_eq!(first.count(), 1);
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
        let dir = veylo_base::temp::folder().unwrap();
        // Another program got the port of a Veylo that hangs.
        let _held = lock(dir.path()).unwrap().unwrap();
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
        let ask = |link| ask(dir.path(), link, Duration::from_secs(1));
        assert_eq!(ask(&link), Err(Refused::Silent));
        assert!(!foreign.join().unwrap().contains("SECRET"));
        // Nobody listens there any more, or the file is damaged.
        assert_eq!(ask(&link), Err(Refused::Silent));
        std::fs::write(file(dir.path()), "{").unwrap();
        assert_eq!(ask(&link), Err(Refused::Silent));
        // It never answers: this start opens after all.
        assert!(first_with(
            dir.path(),
            &link,
            &Arc::default(),
            Duration::from_millis(200)
        ));
    }
}
