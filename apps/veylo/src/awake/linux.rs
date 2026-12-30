//! The few words of D-Bus this takes, over the session's own socket: a bus library would come to
//! more than the rest of the feature.
//!
//! The screen saver is held off for as long as the connection that asked stays open, so nothing is
//! left behind by a crash. Where nobody answers for a screen saver (Sway and its like, whose
//! swayidle counts the minutes) the system's login service is asked not to call it idle: that lasts
//! as long as the file it hands out is open.

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixStream};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

pub type Open = ();

/// What keeps the request up, once it was granted.
#[allow(dead_code)] // (held, and let go)
enum Granted {
    Bus(UnixStream),
    Lock(OwnedFd),
}

pub struct Hold(#[allow(dead_code)] Arc<OnceLock<Granted>>);

impl Hold {
    pub fn new() -> Self {
        let held = Arc::new(OnceLock::new());
        let slot = Arc::clone(&held);
        // On a thread of its own: a bus that does not answer must not hold the picture up. (Let go
        // before that, the connection goes with this thread.)
        let _ = std::thread::Builder::new()
            .name("veylo-awake".into())
            .spawn(move || ask().map(|granted| slot.set(granted)));
        Self(held)
    }
}

/// How long an answer may take.
const PATIENCE: Duration = Duration::from_secs(2);

/// Asks for the screen to stay on, of whoever minds that here.
fn ask() -> Option<Granted> {
    let session = std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap_or_else(|_| {
        // SAFETY: a plain system call.
        format!("unix:path=/run/user/{}/bus", unsafe { libc::getuid() })
    });
    let system = std::env::var("DBUS_SYSTEM_BUS_ADDRESS");
    let system = system.unwrap_or_else(|_| "unix:path=/run/dbus/system_bus_socket".into());
    screen_saver(&session).or_else(|| login_service(&system))
}

fn screen_saver(address: &str) -> Option<Granted> {
    let bus = greet(address, false)?;
    let ask = call(
        2,
        "org.freedesktop.ScreenSaver",
        "/org/freedesktop/ScreenSaver",
        "org.freedesktop.ScreenSaver",
        "Inhibit",
        &["Veylo", "Playing a film"],
    );
    (&bus).write_all(&ask).ok()?;
    answer(&bus, 2)?.ok()?;
    Some(Granted::Bus(bus))
}

fn login_service(address: &str) -> Option<Granted> {
    let bus = greet(address, true)?;
    let ask = call(
        2,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
        "Inhibit",
        &["idle", "Veylo", "Playing a film", "block"],
    );
    (&bus).write_all(&ask).ok()?;
    answer(&bus, 2)?.ok()?.map(Granted::Lock)
}

/// A connection to the bus at `address` that has introduced itself. `files`: answers may bring
/// open files along.
fn greet(address: &str, files: bool) -> Option<UnixStream> {
    let bus = address.split(';').find_map(connect)?;
    bus.set_read_timeout(Some(PATIENCE)).ok()?;
    bus.set_write_timeout(Some(PATIENCE)).ok()?;
    // SAFETY: a plain system call.
    let uid = unsafe { libc::getuid() }.to_string();
    let id: String = uid.bytes().map(|b| format!("{b:02x}")).collect();
    let say = |words: String, yes: &[u8]| {
        (&bus).write_all(words.as_bytes()).ok()?;
        let mut reply = [0; 256];
        let n = (&bus).read(&mut reply).ok()?;
        reply[..n].starts_with(yes).then_some(())
    };
    say(format!("\0AUTH EXTERNAL {id}\r\n"), b"OK ")?;
    if files {
        say("NEGOTIATE_UNIX_FD\r\n".into(), b"AGREE_UNIX_FD")?;
    }
    let mut out = b"BEGIN\r\n".to_vec();
    out.extend(call(
        1,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "Hello",
        &[],
    ));
    (&bus).write_all(&out).ok()?;
    Some(bus)
}

/// What came of call `serial`: the file it brought along, if any, or an error. `None` when nobody
/// answered in time.
fn answer(bus: &UnixStream, serial: u32) -> Option<Result<Option<OwnedFd>, ()>> {
    let until = Instant::now() + PATIENCE;
    let mut have: Vec<u8> = Vec::new();
    let mut file = None;
    while Instant::now() < until {
        while let Some((length, reply)) = read_head(&have) {
            if have.len() < length {
                break;
            }
            have.drain(..length);
            match reply {
                Some((to, failed)) if to == serial => {
                    return Some(if failed { Err(()) } else { Ok(file) });
                }
                _ => {}
            }
        }
        // (No message of these is longer.)
        if have.len() > 64 * 1024 {
            return None;
        }
        file = receive(bus, &mut have)?.or(file);
    }
    None
}

/// The length of the message `have` begins with, once so much of it is there, and which call it
/// answers, and whether with an error.
#[allow(clippy::type_complexity)]
fn read_head(have: &[u8]) -> Option<(usize, Option<(u32, bool)>)> {
    let head = have.get(..16)?;
    let number = |b: &[u8]| {
        let b = [b[0], b[1], b[2], b[3]];
        if head[0] == b'B' {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        }
    };
    let (body, fields) = (number(&head[4..]) as usize, number(&head[12..]) as usize);
    let end = 16usize.checked_add(fields)?;
    let length = end.checked_next_multiple_of(8)?.checked_add(body)?;
    // Fields begin at a multiple of eight: their code, then the type of what follows. The number of
    // the call this answers is the fifth kind.
    let field = |at: usize| match have.get(at..at + 8)? {
        [5, 1, b'u', 0, value @ ..] => Some(number(value)),
        _ => None,
    };
    let to = (16..end).step_by(8).find_map(field);
    let kind = head[1];
    Some((
        length,
        to.filter(|_| matches!(kind, 2 | 3))
            .map(|to| (to, kind == 3)),
    ))
}

/// More of what the bus says, and the file that came with it.
fn receive(bus: &UnixStream, have: &mut Vec<u8>) -> Option<Option<OwnedFd>> {
    let mut data = [0u8; 4096];
    let mut control = [0u64; 8];
    let mut part = libc::iovec {
        iov_base: data.as_mut_ptr().cast(),
        iov_len: data.len(),
    };
    // SAFETY: a zeroed header is a valid one; it points at the buffers above, which outlive the
    // call. The control messages are walked with the system's own macros, and each file taken once.
    unsafe {
        let mut message: libc::msghdr = std::mem::zeroed();
        message.msg_iov = &mut part;
        message.msg_iovlen = 1;
        message.msg_control = control.as_mut_ptr().cast();
        message.msg_controllen = std::mem::size_of_val(&control) as _;
        let n = libc::recvmsg(bus.as_raw_fd(), &mut message, libc::MSG_CMSG_CLOEXEC);
        let n = usize::try_from(n).ok().filter(|n| *n > 0)?;
        have.extend_from_slice(&data[..n]);
        let mut file = None;
        let mut c = libc::CMSG_FIRSTHDR(&message);
        while !c.is_null() {
            if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS {
                let fd = std::ptr::read_unaligned(libc::CMSG_DATA(c).cast::<libc::c_int>());
                file = Some(OwnedFd::from_raw_fd(fd));
            }
            c = libc::CMSG_NXTHDR(&message, c);
        }
        Some(file)
    }
}

/// The first way in of `unix:path=...` or `unix:abstract=...` that works.
fn connect(address: &str) -> Option<UnixStream> {
    let options = address.strip_prefix("unix:")?;
    options.split(',').find_map(|o| match o.split_once('=')? {
        ("path", path) => UnixStream::connect(path).ok(),
        ("abstract", name) => {
            let to = SocketAddr::from_abstract_name(name).ok()?;
            UnixStream::connect_addr(&to).ok()
        }
        _ => None,
    })
}

/// A method call with strings for arguments (little endian).
fn call(
    serial: u32,
    service: &str,
    path: &str,
    interface: &str,
    method: &str,
    args: &[&str],
) -> Vec<u8> {
    fn align(b: &mut Vec<u8>, to: usize) {
        b.resize(b.len().next_multiple_of(to), 0);
    }
    fn text(b: &mut Vec<u8>, t: &str) {
        align(b, 4);
        b.extend((t.len() as u32).to_le_bytes());
        b.extend(t.as_bytes());
        b.push(0);
    }
    let mut body = Vec::new();
    for a in args {
        text(&mut body, a);
    }
    // Its place in the message is at a multiple of 8: so are the paddings.
    let mut fields = Vec::new();
    let mut field = |code: u8, kind: u8, value: &str| {
        align(&mut fields, 8);
        fields.extend([code, 1, kind, 0]);
        if kind == b'g' {
            fields.push(value.len() as u8);
            fields.extend(value.as_bytes());
            fields.push(0);
        } else {
            text(&mut fields, value);
        }
    };
    field(1, b'o', path);
    field(2, b's', interface);
    field(3, b's', method);
    field(6, b's', service);
    if !args.is_empty() {
        field(8, b'g', &"s".repeat(args.len()));
    }
    let mut out = vec![b'l', 1, 0, 1];
    out.extend((body.len() as u32).to_le_bytes());
    out.extend(serial.to_le_bytes());
    out.extend((fields.len() as u32).to_le_bytes());
    out.extend(fields);
    align(&mut out, 8);
    out.extend(body);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixListener;

    #[test]
    fn a_call_is_laid_out_as_the_bus_reads_it() {
        let hello = call(
            1,
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "Hello",
            &[],
        );
        assert_eq!(hello[..4], [b'l', 1, 0, 1]);
        assert_eq!(hello[4..12], [0, 0, 0, 0, 1, 0, 0, 0], "no body, serial 1");
        assert_eq!(hello.len() % 8, 0);
        // The path: code 1, a variant of type `o`, then its length at a multiple of four.
        assert_eq!(hello[16..24], [1, 1, b'o', 0, 21, 0, 0, 0]);
        assert_eq!(&hello[24..46], b"/org/freedesktop/DBus\0");
        // The next field begins at a multiple of eight.
        assert_eq!(hello[48..52], [2, 1, b's', 0]);
        let inhibit = call(2, "a.b", "/a", "a.b", "Inhibit", &["Veylo", "why"]);
        let body = u32::from_le_bytes(inhibit[4..8].try_into().unwrap()) as usize;
        assert_eq!(
            inhibit[inhibit.len() - body..],
            *b"\x05\0\0\0Veylo\0\0\0\x03\0\0\0why\0"
        );
        let two_strings = [8, 1, b'g', 0, 2, b's', b's', 0];
        assert!(inhibit.windows(8).any(|w| w == two_strings));
    }

    /// A bus that answers the second call as told (with an open file, if any), and says which
    /// methods it was asked for.
    fn bus(
        kind: u8,
        file: Option<std::fs::File>,
    ) -> (
        String,
        std::thread::JoinHandle<Vec<u8>>,
        veylo_base::temp::Folder,
    ) {
        let dir = veylo_base::temp::folder().unwrap();
        let path = dir.path().join("bus");
        let listener = UnixListener::bind(&path).unwrap();
        let served = std::thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut line = Vec::new();
            r.read_until(b'\n', &mut line).unwrap();
            assert!(line.starts_with(b"\0AUTH EXTERNAL 3"), "digits in hex");
            (&s).write_all(b"OK 1234\r\n").unwrap();
            line.clear();
            r.read_until(b'\n', &mut line).unwrap();
            if line.starts_with(b"NEGOTIATE") {
                (&s).write_all(b"AGREE_UNIX_FD\r\n").unwrap();
                line.clear();
                r.read_until(b'\n', &mut line).unwrap();
            }
            assert_eq!(line, b"BEGIN\r\n");
            let mut calls = Vec::new();
            for _ in 0..2 {
                let mut head = [0; 16];
                r.read_exact(&mut head).unwrap();
                let (length, _) = read_head(&head).unwrap();
                let mut rest = vec![0; length - 16];
                r.read_exact(&mut rest).unwrap();
                calls.extend(rest);
            }
            // First the answer to the greeting, then to the question, in pieces.
            let reply = |kind: u8, to: u8| {
                let head = [b'l', kind, 0, 1, 0, 0, 0, 0, 9, 0, 0, 0, 8, 0, 0, 0];
                [&head[..], &[5, 1, b'u', 0, to, 0, 0, 0]].concat()
            };
            (&s).write_all(&reply(2, 1)).unwrap();
            let last = reply(kind, 2);
            (&s).write_all(&last[..10]).unwrap();
            std::thread::sleep(Duration::from_millis(20));
            match file {
                Some(file) => send_with(&s, &last[10..], &file),
                None => (&s).write_all(&last[10..]).unwrap(),
            }
            calls
        });
        (format!("unix:path={},guid=1", path.display()), served, dir)
    }
    fn send_with(to: &UnixStream, data: &[u8], file: &std::fs::File) {
        let mut control = [0u64; 4];
        let mut part = libc::iovec {
            iov_base: data.as_ptr().cast_mut().cast(),
            iov_len: data.len(),
        };
        // SAFETY: as in `receive`, the other way round.
        let sent = unsafe {
            let mut message: libc::msghdr = std::mem::zeroed();
            message.msg_iov = &mut part;
            message.msg_iovlen = 1;
            message.msg_control = control.as_mut_ptr().cast();
            message.msg_controllen = libc::CMSG_SPACE(4) as _;
            let c = libc::CMSG_FIRSTHDR(&message);
            (*c).cmsg_level = libc::SOL_SOCKET;
            (*c).cmsg_type = libc::SCM_RIGHTS;
            (*c).cmsg_len = libc::CMSG_LEN(4) as _;
            std::ptr::write_unaligned(libc::CMSG_DATA(c).cast(), file.as_raw_fd());
            libc::sendmsg(to.as_raw_fd(), &message, 0)
        };
        assert_eq!(sent, data.len() as isize);
    }
    fn says(calls: &[u8], word: &str) -> bool {
        calls.windows(word.len()).any(|w| w == word.as_bytes())
    }

    #[test]
    fn it_introduces_itself_and_asks() {
        let (address, served, _dir) = bus(2, None);
        assert!(matches!(screen_saver(&address), Some(Granted::Bus(_))));
        let calls = served.join().unwrap();
        for word in [
            "Hello",
            "org.freedesktop.ScreenSaver",
            "Inhibit",
            "Playing a film",
        ] {
            assert!(says(&calls, word), "{word}");
        }
        assert!(connect("tcp:host=localhost").is_none());
        assert!(connect("unix:path=/nowhere/at/all").is_none());
    }

    /// Regression: under Sway nobody answers for a screen saver, and the screen went off in the
    /// middle of a film.
    #[test]
    fn where_no_screen_saver_answers_the_login_service_is_asked() {
        let (session, refused, _a) = bus(3, None);
        assert!(screen_saver(&session).is_none());
        refused.join().unwrap();
        let lock = veylo_base::temp::file("")
            .unwrap()
            .as_file()
            .try_clone()
            .unwrap();
        let (system, served, _b) = bus(2, Some(lock));
        let Some(Granted::Lock(held)) = login_service(&system) else {
            panic!("no lock");
        };
        assert!(std::fs::File::from(held).metadata().is_ok(), "an open file");
        let calls = served.join().unwrap();
        for word in ["org.freedesktop.login1.Manager", "Inhibit", "idle", "block"] {
            assert!(says(&calls, word), "{word}");
        }
        // One that grants without a file grants nothing.
        let (system, _served, _c) = bus(2, None);
        assert!(login_service(&system).is_none());
    }
}
