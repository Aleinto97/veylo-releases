//! One connection to a server: what goes over it, plain or encrypted.

use crate::secure;
use crate::wire::Incoming;
use rustls::pki_types::ServerName;
use rustls::ClientConnection;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How long one may wait.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Patience {
    /// Each time anew.
    pub each: Option<Duration>,
    /// In all.
    pub until: Option<Instant>,
}
impl Patience {
    /// How long the next wait may be. An error: it is over.
    fn now(self) -> io::Result<Option<Duration>> {
        let Some(until) = self.until else {
            return Ok(self.each);
        };
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        Ok(Some(self.each.map_or(left, |each| each.min(left))))
    }
}

pub(crate) struct Connection {
    socket: Arc<TcpStream>,
    way: Way,
    /// What came and nobody took yet, opened if it came encrypted.
    came: Kept,
    pub patience: Patience,
    /// How long the socket waits, as it was told last.
    told: Option<Duration>,
}
/// How the bytes go.
enum Way {
    Plain,
    Secure(Box<Secure>),
}
struct Secure {
    session: ClientConnection,
    /// What came, still closed.
    raw: Kept,
    /// (To a server behind a proxy that is spoken to in secret as well, there is one within the other.)
    under: Way,
}
impl Connection {
    pub fn new(socket: Arc<TcpStream>, patience: Patience) -> Self {
        Self {
            socket,
            way: Way::Plain,
            came: Kept::default(),
            patience,
            told: None,
        }
    }
    /// From here on it is encrypted, for this server and nobody else.
    pub fn secure(&mut self, name: &str) -> io::Result<()> {
        // (An address with a dot at its end is the same one.)
        let name = name
            .trim_matches(['[', ']'])
            .trim_end_matches('.')
            .to_owned();
        let name = ServerName::try_from(name).map_err(|_| odd("no name for a secure server"))?;
        let session = ClientConnection::new(secure::config(), name).map_err(odd)?;
        let under = std::mem::replace(&mut self.way, Way::Plain);
        let mut secure = Secure {
            session,
            raw: Kept::default(),
            under,
        };
        while secure.session.is_handshaking() {
            self.mind_the_time()?;
            secure.flush(&self.socket)?;
            if secure.session.is_handshaking() && secure.pull(&self.socket)? == 0 {
                return Err(ErrorKind::UnexpectedEof.into());
            }
        }
        secure.flush(&self.socket)?;
        self.way = Way::Secure(Box::new(secure));
        Ok(())
    }

    /// Tells the socket how long it may wait now.
    fn mind_the_time(&mut self) -> io::Result<()> {
        let now = self.patience.now()?;
        if now != self.told {
            // (None at all would be for ever.)
            let time = now.map(|time| time.max(Duration::from_millis(1)));
            self.socket.set_read_timeout(time)?;
            self.socket.set_write_timeout(time)?;
            self.told = now;
        }
        Ok(())
    }
    pub fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.mind_the_time()?;
        self.way.write(&self.socket, bytes)
    }
    /// Whether the server still waits for another request, and nothing came that nobody asked for.
    pub fn is_quiet(&mut self) -> bool {
        if !self.came.is_empty() || self.socket.set_nonblocking(true).is_err() {
            return false;
        }
        let said = self.way.read(&self.socket, &mut [0]);
        let is_quiet = matches!(said, Err(e) if e.kind() == ErrorKind::WouldBlock);
        is_quiet && self.socket.set_nonblocking(false).is_ok()
    }
    /// Gives back the room it took to read: it is not needed while it waits.
    pub fn rest(&mut self) {
        self.came = Kept::default();
        if let Way::Secure(secure) = &mut self.way {
            if secure.raw.is_empty() {
                secure.raw = Kept::default();
            }
        }
    }
}
impl Incoming for Connection {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        if self.came.is_empty() && into.len() >= SMALL {
            self.mind_the_time()?;
            return self.way.read(&self.socket, into);
        }
        if self.came.is_empty() {
            self.more()?;
        }
        Ok(self.came.take(into))
    }
    fn here(&self) -> &[u8] {
        self.came.rest()
    }
    fn took(&mut self, count: usize) {
        self.came.took(count);
    }
    fn more(&mut self) -> io::Result<usize> {
        self.mind_the_time()?;
        let (way, socket) = (&mut self.way, &self.socket);
        self.came.fill(|into| way.read(socket, into))
    }
}
impl Way {
    fn read(&mut self, mut socket: &TcpStream, into: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain => loop {
                match socket.read(into) {
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    done => return done,
                }
            },
            Self::Secure(secure) => secure.read(socket, into),
        }
    }
    fn write(&mut self, mut socket: &TcpStream, bytes: &[u8]) -> io::Result<()> {
        match self {
            Self::Plain => socket.write_all(bytes),
            Self::Secure(secure) => {
                // (It keeps no more than so much at a time.)
                for part in bytes.chunks(32 << 10) {
                    secure.session.writer().write_all(part)?;
                    secure.flush(socket)?;
                }
                Ok(())
            }
        }
    }
}
impl Secure {
    /// (All that is here already, as far as there is room; it waits only when that is nothing.)
    fn read(&mut self, socket: &TcpStream, into: &mut [u8]) -> io::Result<usize> {
        let mut count = 0;
        loop {
            match self.session.reader().read(&mut into[count..]) {
                Ok(0) => return Ok(count),
                Ok(more) => count += more,
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                // (It says so again the next time.)
                Err(_) if count > 0 => return Ok(count),
                Err(e) => return Err(e),
            }
            if count == into.len() || (count > 0 && self.raw.is_empty()) {
                return Ok(count);
            }
            match self.pull(socket) {
                Err(_) if count > 0 => return Ok(count),
                pulled => pulled?,
            };
        }
    }
    /// Takes in what came, or waits for it. None: that was all.
    fn pull(&mut self, socket: &TcpStream) -> io::Result<usize> {
        if self.raw.is_empty() {
            let under = &mut self.under;
            self.raw.fill(|into| under.read(socket, into))?;
        }
        let count = self.session.read_tls(&mut self.raw.rest())?;
        self.raw.took(count);
        let read = self.session.process_new_packets();
        // (Also what it has to say about an error.)
        self.flush(socket)?;
        read.map_err(odd)?;
        Ok(count)
    }
    fn flush(&mut self, socket: &TcpStream) -> io::Result<()> {
        while self.session.wants_write() {
            let mut out = Under(&mut self.under, socket);
            self.session.write_tls(&mut out)?;
        }
        Ok(())
    }
}
struct Under<'a>(&'a mut Way, &'a TcpStream);
impl Write for Under<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.write(self.1, bytes)?;
        Ok(bytes.len())
    }
    fn write_vectored(&mut self, parts: &[io::IoSlice<'_>]) -> io::Result<usize> {
        // (Many small parts are one packet on the line.)
        let all: Vec<u8> = parts.iter().flat_map(|part| part.iter().copied()).collect();
        self.write(&all)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn odd(why: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, why)
}

/// Whoever wants less than this at a time gets it from what is read ahead.
const SMALL: usize = 4 << 10;
/// So much is read at once at first, and at most.
const FIRST: usize = 16 << 10;
const MOST: usize = 128 << 10;
/// Bytes that came and wait to be used.
#[derive(Default)]
struct Kept {
    bytes: Vec<u8>,
    from: usize,
    to: usize,
    /// The last time more might have come than there was room for.
    was_full: bool,
}
impl Kept {
    fn is_empty(&self) -> bool {
        self.from == self.to
    }
    fn rest(&self) -> &[u8] {
        &self.bytes[self.from..self.to]
    }
    fn took(&mut self, count: usize) {
        self.from = (self.from + count).min(self.to);
        if self.is_empty() {
            (self.from, self.to) = (0, 0);
        }
    }
    fn take(&mut self, into: &mut [u8]) -> usize {
        let count = into.len().min(self.to - self.from);
        into[..count].copy_from_slice(&self.rest()[..count]);
        self.took(count);
        count
    }
    /// Reads more behind what is there. There is more room for it when all was needed the last time.
    fn fill(&mut self, read: impl FnOnce(&mut [u8]) -> io::Result<usize>) -> io::Result<usize> {
        if self.was_full || self.to == self.bytes.len() {
            let held = self.to - self.from;
            let size = (self.bytes.len() * 2).clamp(FIRST, MOST.max(held + FIRST));
            self.bytes.copy_within(self.from..self.to, 0);
            (self.from, self.to) = (0, held);
            self.bytes.resize(size, 0);
        }
        let count = read(&mut self.bytes[self.to..])?;
        self.to += count;
        self.was_full = self.to == self.bytes.len();
        Ok(count)
    }
}

/// Ends a request from another thread, wherever it stands.
#[derive(Default)]
pub(crate) struct Stop(Mutex<(bool, Option<Arc<TcpStream>>)>);
impl Stop {
    fn lock(&self) -> std::sync::MutexGuard<'_, (bool, Option<Arc<TcpStream>>)> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
    /// From now on this is what it waits for. False: it is not to go on.
    pub fn watches(&self, connection: &Connection) -> bool {
        self.watches_socket(&connection.socket)
    }
    pub fn watches_socket(&self, socket: &Arc<TcpStream>) -> bool {
        let mut state = self.lock();
        state.1 = Some(socket.clone());
        !state.0
    }
    /// It is done with the connection: that is somebody else's now.
    pub fn is_done(&self) {
        self.lock().1 = None;
    }
    pub fn is_over(&self) -> bool {
        self.lock().0
    }
    pub fn now(&self) {
        let mut state = self.lock();
        state.0 = true;
        // (Whoever reads from it hears that nothing more comes.)
        if let Some(socket) = state.1.take() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }
}
