//! The way to a server: its addresses, a proxy if the system wants one, and the secret.

use crate::connection::{Connection, Patience, Stop};
use crate::names;
use crate::proxy::{Kind, Proxy};
use crate::wire::{self, Incoming};
use std::io::{self, ErrorKind};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};
use veylo_base::channel;

/// Where a connection leads: one can be used again for whatever is asked of the same place.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Place {
    pub is_secure: bool,
    pub host: String,
    pub port: u16,
    pub proxy: Option<Proxy>,
}
impl Place {
    /// Whether a proxy asks for us, and is told the whole address.
    pub fn is_asked_for_us(&self) -> Option<&Proxy> {
        let proxy = self.proxy.as_ref().filter(|_| !self.is_secure);
        proxy.filter(|proxy| !matches!(proxy.kind, Kind::Socks(_)))
    }
}

/// How long all of it may take, and how often one asks whether the other side is still there.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub connect: Option<Duration>,
    pub keepalive: Option<Duration>,
}

pub(crate) fn connect(
    to: &Place,
    limits: Limits,
    patience: Patience,
    stop: &Stop,
) -> io::Result<Connection> {
    let limit = limits.connect.map(|limit| Instant::now() + limit);
    let until = [limit, patience.until].into_iter().flatten().min();
    let (host, port) = match &to.proxy {
        Some(proxy) => (&proxy.host, proxy.port),
        None => (&to.host, to.port),
    };
    let addresses = names::find(host, port, left(until)?)?;
    let socket = Arc::new(reach(&addresses, until, stop)?);
    socket.set_nodelay(true)?;
    if let Some(time) = limits.keepalive {
        keepalive::set(&socket, time);
    }
    let each = patience.each;
    let mut connection = Connection::new(socket, Patience { each, until });
    if !stop.watches(&connection) {
        return Err(ErrorKind::Interrupted.into());
    }
    if let Some(proxy) = &to.proxy {
        match proxy.kind {
            Kind::Socks(looks_up) => through_socks(&mut connection, to, proxy, looks_up)?,
            Kind::Http if to.is_secure => through(&mut connection, to, proxy)?,
            Kind::Http => {}
            Kind::Https => {
                connection.secure(&proxy.host)?;
                if to.is_secure {
                    through(&mut connection, to, proxy)?;
                }
            }
        }
    }
    if to.is_secure {
        connection.secure(&to.host)?;
    }
    connection.patience = patience;
    Ok(connection)
}
/// How long it is until then. An error: it was before now.
fn left(until: Option<Instant>) -> io::Result<Option<Duration>> {
    let left = until.map(|until| until.saturating_duration_since(Instant::now()));
    match left {
        Some(Duration::ZERO) => Err(ErrorKind::TimedOut.into()),
        left => Ok(left),
    }
}

/// When the addresses of one kind do not answer within this, those of the other kind are tried beside them
/// (RFC 8305): a home whose line does not know IPv6 finds IPv6 addresses all the same.
const HEAD_START: Duration = Duration::from_millis(300);
fn reach(addresses: &[SocketAddr], until: Option<Instant>, stop: &Stop) -> io::Result<TcpStream> {
    let is_v4 = addresses.first().is_some_and(SocketAddr::is_ipv4);
    let (first, others): (Vec<_>, Vec<_>) = addresses.iter().partition(|a| a.is_ipv4() == is_v4);
    if others.is_empty() {
        return one_by_one(&first, until);
    }
    let (tx, rx) = channel::bounded(2);
    let go = |these: Vec<SocketAddr>| {
        let tx = tx.clone();
        // (Whoever comes second finds nobody there, and goes.)
        beside(move || drop(tx.send(one_by_one(&these, until))));
    };
    go(first);
    let mut came = rx.recv_timeout(HEAD_START).ok();
    if stop.is_over() {
        return Err(ErrorKind::Interrupted.into());
    }
    let mut running = usize::from(came.is_none());
    if !matches!(came, Some(Ok(_))) {
        go(others);
        running += 1;
    }
    drop(tx);
    while running > 0 && !matches!(came, Some(Ok(_))) {
        let next = rx
            .recv()
            .unwrap_or_else(|_| Err(ErrorKind::Interrupted.into()));
        // (Of two errors the first one says more.)
        if next.is_ok() || came.is_none() {
            came = Some(next);
        }
        running -= 1;
    }
    came.unwrap_or_else(|| Err(ErrorKind::NotConnected.into()))
}
/// Does it on a thread of its own: those that are shared may all be in use by whoever waits for this. (When the
/// system gives none, nothing comes of it.)
pub(crate) fn beside(work: impl FnOnce() + Send + 'static) {
    let thread = std::thread::Builder::new().name("veylo-way".into());
    drop(thread.spawn(work));
}
fn one_by_one(addresses: &[SocketAddr], until: Option<Instant>) -> io::Result<TcpStream> {
    let mut first_error = None;
    for (at, address) in addresses.iter().enumerate() {
        // (One that is silent leaves its share of the time to the others.)
        let shares = (addresses.len() - at) as u32;
        let came = match left(until) {
            Ok(Some(left)) => TcpStream::connect_timeout(address, left / shares),
            Ok(None) => TcpStream::connect(address),
            Err(e) => Err(e),
        };
        match came {
            Ok(socket) => return Ok(socket),
            Err(e) => drop(first_error.get_or_insert(e)),
        }
    }
    Err(first_error.unwrap_or_else(|| ErrorKind::NotFound.into()))
}

/// Asks a proxy for a way through to the server.
fn through(connection: &mut Connection, to: &Place, proxy: &Proxy) -> io::Result<()> {
    let place = format!("{}:{}", to.host, to.port);
    let mut ask = format!("CONNECT {place} HTTP/1.1\r\nHost: {place}\r\n").into_bytes();
    if let Some(login) = proxy.authorization() {
        ask.extend_from_slice(b"Proxy-Authorization: ");
        ask.extend_from_slice(login.as_bytes());
        ask.extend_from_slice(b"\r\n");
    }
    ask.extend_from_slice(b"\r\n");
    connection.write(&ask)?;
    let head = wire::read_head(connection)?;
    if !head.status.is_success() {
        let why = format!("the proxy says HTTP {}", head.status);
        return Err(io::Error::other(why));
    }
    // (The server speaks second.)
    match connection.here().is_empty() {
        true => Ok(()),
        false => Err(io::Error::other("the proxy says more than it was asked")),
    }
}
/// The same of a SOCKS 5 proxy (RFC 1928, and RFC 1929 for the login).
fn through_socks(
    connection: &mut Connection,
    to: &Place,
    proxy: &Proxy,
    looks_up: bool,
) -> io::Result<()> {
    let no = |why: &str| io::Error::other(format!("the proxy {why}"));
    let kinds: &[u8] = if proxy.login.is_some() {
        &[5, 2, 0, 2]
    } else {
        &[5, 1, 0]
    };
    connection.write(kinds)?;
    let short = |text: &str| {
        let length = u8::try_from(text.len()).map_err(|_| no("takes no text as long as that"))?;
        Ok::<_, io::Error>([&[length], text.as_bytes()].concat())
    };
    match (exactly(connection)?, &proxy.login) {
        ([5, 0], _) => {}
        ([5, 2], Some((name, password))) => {
            connection.write(&[vec![1], short(name)?, short(password)?].concat())?;
            if exactly::<2>(connection)?[1] != 0 {
                return Err(no("refuses the login"));
            }
        }
        ([5, _], _) => return Err(no("wants to know who asks")),
        _ => return Err(no("speaks something else")),
    }
    let bare = to.host.trim_matches(['[', ']']);
    let ip = match bare.parse::<IpAddr>() {
        Ok(ip) => Some(ip),
        Err(_) if looks_up => None,
        Err(_) => {
            let patience = connection.patience;
            names::find(bare, to.port, left(patience.until)?)?
                .first()
                .map(SocketAddr::ip)
        }
    };
    let address = match ip {
        Some(IpAddr::V4(ip)) => [&[1], &ip.octets()[..]].concat(),
        Some(IpAddr::V6(ip)) => [&[4], &ip.octets()[..]].concat(),
        None => [vec![3], short(bare)?].concat(),
    };
    connection.write(&[&[5, 1, 0], &address[..], &to.port.to_be_bytes()].concat())?;
    let [_, went, _, kind] = exactly(connection)?;
    if went != 0 {
        return Err(no("does not reach the server"));
    }
    // (By which address it went there: nobody needs that.)
    let length = match kind {
        1 => 4,
        4 => 16,
        _ => usize::from(exactly::<1>(connection)?[0]),
    };
    for _ in 0..length + 2 {
        exactly::<1>(connection)?;
    }
    Ok(())
}
fn exactly<const N: usize>(connection: &mut Connection) -> io::Result<[u8; N]> {
    while connection.here().len() < N {
        if connection.more()? == 0 {
            return Err(ErrorKind::UnexpectedEof.into());
        }
    }
    let mut bytes = [0; N];
    bytes.copy_from_slice(&connection.here()[..N]);
    connection.took(N);
    Ok(bytes)
}

/// A line that went dead says nothing: the system asks the other side now and then whether it is still there.
mod keepalive {
    use std::net::TcpStream;
    use std::time::Duration;

    /// The first question after so long, two more as far from each other. Where the system knows how, what was
    /// sent is given up after half a minute without a sign that it arrived.
    pub fn set(socket: &TcpStream, time: Duration) {
        let seconds = i32::try_from(time.as_secs().max(1)).unwrap_or(i32::MAX);
        let all: &[(i32, i32, i32)] = &options(seconds);
        for (level, name, value) in all {
            option(socket, *level, *name, *value);
        }
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn options(seconds: i32) -> [(i32, i32, i32); 5] {
        let (socket, tcp) = (1, 6);
        [
            (socket, 9, 1),
            (tcp, 4, seconds),
            (tcp, 5, seconds),
            (tcp, 6, 3),
            (tcp, 18, 30_000),
        ]
    }
    #[cfg(target_os = "macos")]
    fn options(seconds: i32) -> [(i32, i32, i32); 4] {
        let (socket, tcp) = (0xffff, 6);
        [
            (socket, 8, 1),
            (tcp, 0x10, seconds),
            (tcp, 0x101, seconds),
            (tcp, 0x102, 3),
        ]
    }
    #[cfg(windows)]
    fn options(seconds: i32) -> [(i32, i32, i32); 4] {
        let (socket, tcp) = (0xffff, 6);
        [
            (socket, 8, 1),
            (tcp, 3, seconds),
            (tcp, 17, seconds),
            (tcp, 16, 3),
        ]
    }
    #[cfg(unix)]
    fn option(socket: &TcpStream, level: i32, name: i32, value: i32) {
        use std::os::fd::AsRawFd;
        extern "C" {
            fn setsockopt(socket: i32, level: i32, name: i32, value: *const i32, size: u32) -> i32;
        }
        // SAFETY: the socket is open as long as it is borrowed, and the four bytes of the value are there. A
        // system that does not know the option says so and does nothing.
        unsafe { setsockopt(socket.as_raw_fd(), level, name, &value, 4) };
    }
    #[cfg(windows)]
    fn option(socket: &TcpStream, level: i32, name: i32, value: i32) {
        use std::os::windows::io::AsRawSocket;
        #[link(name = "ws2_32")]
        extern "system" {
            fn setsockopt(
                socket: usize,
                level: i32,
                name: i32,
                value: *const i32,
                size: i32,
            ) -> i32;
        }
        // SAFETY: as above.
        unsafe { setsockopt(socket.as_raw_socket() as usize, level, name, &value, 4) };
    }
}
