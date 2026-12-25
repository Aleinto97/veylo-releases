//! The few words of D-Bus this takes, over the session's own socket: a bus library would come to
//! more than the rest of the feature.
//!
//! The screen saver is held off for as long as the connection that asked stays open, so nothing is
//! left behind by a crash.

use std::io::{Read, Write};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixStream};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub type Open = ();

/// The connection the request was made on, once it is there.
pub struct Hold(#[allow(dead_code)] Arc<OnceLock<UnixStream>>);

impl Hold {
    pub fn new() -> Self {
        let held = Arc::new(OnceLock::new());
        let slot = Arc::clone(&held);
        // On a thread of its own: a bus that does not answer must not hold the picture up. (Let go
        // before that, the connection goes with this thread.)
        let _ = std::thread::Builder::new()
            .name("veylo-awake".into())
            .spawn(move || ask().map(|bus| slot.set(bus)));
        Self(held)
    }
}

fn ask() -> Option<UnixStream> {
    let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap_or_else(|_| {
        // SAFETY: a plain system call.
        format!("unix:path=/run/user/{}/bus", unsafe { libc::getuid() })
    });
    let mut bus = address.split(';').find_map(connect)?;
    bus.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    bus.set_write_timeout(Some(Duration::from_secs(2))).ok()?;
    // SAFETY: as above.
    let uid = unsafe { libc::getuid() }.to_string();
    let id: String = uid.bytes().map(|b| format!("{b:02x}")).collect();
    write!(bus, "\0AUTH EXTERNAL {id}\r\n").ok()?;
    let mut answer = [0; 256];
    let n = bus.read(&mut answer).ok()?;
    if !answer[..n].starts_with(b"OK ") {
        return None;
    }
    let mut out = b"BEGIN\r\n".to_vec();
    out.extend(call(
        1,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "Hello",
        &[],
    ));
    out.extend(call(
        2,
        "org.freedesktop.ScreenSaver",
        "/org/freedesktop/ScreenSaver",
        "Inhibit",
        &["Veylo", "Playing a film"],
    ));
    bus.write_all(&out).ok()?;
    Some(bus)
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

/// A method call with strings for arguments (little endian; the interface is named as the service).
fn call(serial: u32, service: &str, path: &str, method: &str, args: &[&str]) -> Vec<u8> {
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
    field(2, b's', service);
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
        let inhibit = call(2, "a.b", "/a", "Inhibit", &["Veylo", "why"]);
        let body = u32::from_le_bytes(inhibit[4..8].try_into().unwrap()) as usize;
        assert_eq!(
            inhibit[inhibit.len() - body..],
            *b"\x05\0\0\0Veylo\0\0\0\x03\0\0\0why\0"
        );
        let two_strings = [8, 1, b'g', 0, 2, b's', b's', 0];
        assert!(inhibit.windows(8).any(|w| w == two_strings));
    }

    #[test]
    fn it_introduces_itself_and_asks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bus");
        let bus = UnixListener::bind(&path).unwrap();
        let served = std::thread::spawn(move || {
            let (s, _) = bus.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut line = Vec::new();
            r.read_until(b'\n', &mut line).unwrap();
            assert!(line.starts_with(b"\0AUTH EXTERNAL 3"), "digits in hex");
            (&s).write_all(b"OK 1234\r\n").unwrap();
            line.clear();
            r.read_until(b'\n', &mut line).unwrap();
            assert_eq!(line, b"BEGIN\r\n");
            let mut rest = vec![0; 200];
            r.read_exact(&mut rest).unwrap();
            assert!(rest.windows(5).any(|w| w == b"Hello"));
        });
        let address = format!("unix:path={},guid=1", path.display());
        let mut s = connect(&address).expect("there");
        write!(s, "\0AUTH EXTERNAL 31\r\n").unwrap();
        let mut ok = [0; 9];
        s.read_exact(&mut ok).unwrap();
        let mut out = b"BEGIN\r\n".to_vec();
        out.extend(call(
            1,
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "Hello",
            &[],
        ));
        out.extend(call(
            2,
            "x.y",
            "/x",
            "Inhibit",
            &["Veylo", "Playing a film"],
        ));
        s.write_all(&out).unwrap();
        served.join().unwrap();
        assert!(connect("tcp:host=localhost").is_none());
        assert!(connect("unix:path=/nowhere/at/all").is_none());
    }
}
