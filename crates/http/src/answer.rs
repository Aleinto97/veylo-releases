//! What came back.

use crate::client::{Request, Shared};
use crate::connect::Place;
use crate::connection::{Connection, Stop};
use crate::error::{At, Error, Result};
use crate::pool::Pool;
use crate::wire::{Frame, Head, Incoming};
use crate::{HeaderMap, StatusCode};
use std::future::Future;
use std::io::{self, ErrorKind};
use std::sync::Arc;
use veylo_base::channel::{self, Receiver, Sender};
use veylo_base::task::{self, Instant};
use veylo_base::url::Url;

/// An answer whose body is still on the line.
pub(crate) struct Answer {
    pub url: Url,
    pub head: Head,
    pub body: Body,
}
pub(crate) struct Body {
    frame: Frame,
    /// Gone when all is read, or when nothing more is to be had from it.
    connection: Option<Connection>,
    /// Where the connection goes then, if it can have another request.
    back: Option<(Arc<Pool>, Place)>,
    stop: Arc<Stop>,
}
impl Body {
    pub fn new(
        connection: Connection,
        frame: Frame,
        back: Option<(Arc<Pool>, Place)>,
        stop: Arc<Stop>,
    ) -> Self {
        let mut body = Self {
            frame,
            connection: Some(connection),
            back,
            stop,
        };
        if frame.is_done() {
            body.finish();
        }
        body
    }
    pub fn length(&self) -> Option<u64> {
        self.frame.length()
    }
    /// The next bytes. None: that was all.
    pub fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        let Some(connection) = &mut self.connection else {
            return match self.frame.is_done() || self.frame == Frame::Close {
                true => Ok(0),
                false => Err(ErrorKind::NotConnected.into()),
            };
        };
        let read = self.frame.read(connection, into);
        let is_over = match &read {
            Ok(0) => !into.is_empty(),
            Ok(_) => false,
            Err(_) => {
                self.connection = None;
                return read;
            }
        };
        if is_over || self.frame.is_done_by_now(connection) {
            self.finish();
        }
        read
    }
    fn finish(&mut self) {
        self.stop.is_done();
        let connection = self.connection.take();
        // (One that says more than its answer is not to be trusted with the next one.)
        let quiet = connection.filter(|connection| connection.here().is_empty());
        if let (Some(connection), Some((pool, place)), true) =
            (quiet, self.back.take(), self.frame.is_done())
        {
            pool.put(place, connection);
        }
    }
    /// Whether all of it is here, and nobody need wait for it.
    fn is_here(&self) -> bool {
        let connection = self.connection.as_ref();
        connection.is_none_or(|connection| self.frame.is_here(connection))
    }
    /// Nobody wants the rest. If it is here already, the connection can be used again.
    pub fn let_go(mut self) {
        while self.is_here() && matches!(self.read(&mut [0; 1024]), Ok(1..)) {}
    }
}

/// So much of a body is handed over at once at most.
const PIECE: usize = 64 << 10;
/// So many pieces are read ahead of whoever takes them.
const AHEAD: usize = 4;
enum Came {
    Head(Box<Start>),
    Piece(Vec<u8>),
    End,
}
/// What is told first.
struct Start {
    status: StatusCode,
    headers: HeaderMap,
    url: Url,
    length: Option<u64>,
    /// The body, if all of it came along.
    whole: Option<Vec<u8>>,
}
/// An answer: what stands before the body, and the body as it comes. It ends with this.
pub struct Response {
    start: Box<Start>,
    body: Receiver<Result<Came>>,
    is_done: bool,
    until: Option<Instant>,
    _ends: Ends,
}
struct Ends(Arc<Stop>);
impl Drop for Ends {
    fn drop(&mut self) {
        self.0.now();
    }
}
impl Response {
    pub(crate) async fn to(request: Request, client: Arc<Shared>) -> Result<Self> {
        let until = request.timeout.map(|time| Instant::now() + time);
        let stop = Arc::<Stop>::default();
        let ends = Ends(stop.clone());
        let (tx, rx) = channel::bounded(AHEAD);
        task::on_a_thread(move || hand_over(client.run(request, &stop), &tx));
        match within(until, At::Answer, rx.next()).await? {
            Some(Ok(Came::Head(start))) => Ok(Self {
                start,
                body: rx,
                is_done: false,
                until,
                _ends: ends,
            }),
            Some(Err(e)) => Err(e),
            _ => Err(Error::new(At::Answer, "nobody asked")),
        }
    }
    pub fn status(&self) -> StatusCode {
        self.start.status
    }
    pub fn headers(&self) -> &HeaderMap {
        &self.start.headers
    }
    /// Where it came from in the end.
    pub fn url(&self) -> &Url {
        &self.start.url
    }
    /// How long the body is, if that is known. (Nothing, where none can come.)
    pub fn content_length(&self) -> Option<u64> {
        self.start.length
    }
    /// An answer that says no is an error.
    pub fn error_for_status(self) -> Result<Self> {
        let status = self.status();
        match status.is_client_error() || status.is_server_error() {
            true => Err(Error::of(status)),
            false => Ok(self),
        }
    }
    /// The next piece of the body. `None`: that was all.
    pub async fn chunk(&mut self) -> Result<Option<Vec<u8>>> {
        if self.is_done {
            return Ok(None);
        }
        if let Some(whole) = self.start.whole.take() {
            self.is_done = true;
            return Ok(Some(whole).filter(|whole| !whole.is_empty()));
        }
        let came = within(self.until, At::Body, self.body.next()).await;
        self.is_done = !matches!(came, Ok(Some(Ok(Came::Piece(_)))));
        match came? {
            Some(Ok(Came::Piece(piece))) => Ok(Some(piece)),
            Some(Ok(Came::End)) => Ok(None),
            Some(Err(e)) => Err(e),
            _ => Err(Error::new(At::Body, "nobody reads it")),
        }
    }
    /// All of the body. (Whoever does not know how much that may be takes the pieces, and counts.)
    pub async fn bytes(mut self) -> Result<Vec<u8>> {
        let Some(mut all) = self.chunk().await? else {
            return Ok(Vec::new());
        };
        while let Some(piece) = self.chunk().await? {
            if all.len() + piece.len() > all.capacity() {
                // (The server may say anything about the length: it is not believed beyond a point.)
                let whole = self
                    .start
                    .length
                    .map_or(0, |length| length.min(16 << 20) as usize);
                all.reserve(piece.len().max(whole.saturating_sub(all.len())));
            }
            all.extend_from_slice(&piece);
        }
        Ok(all)
    }
    /// The same as text. (What is no UTF-8 in it is replaced.)
    pub async fn text(self) -> Result<String> {
        let bytes = self.bytes().await?;
        Ok(String::from_utf8(bytes)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
    }
}
impl std::fmt::Debug for Response {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Response({})", self.status())
    }
}
async fn within<T>(until: Option<Instant>, at: At, what: impl Future<Output = T>) -> Result<T> {
    match until {
        None => Ok(what.await),
        Some(until) => {
            let came = task::timeout_at(until, what).await;
            came.map_err(|_| Error::late(at))
        }
    }
}
/// Reads the answer on a thread of its own, a little ahead of whoever waits for it.
fn hand_over(came: Result<Answer>, to: &Sender<Result<Came>>) {
    let Answer {
        url,
        head,
        mut body,
    } = match came {
        Ok(answer) => answer,
        Err(e) => return drop(to.send(Err(e))),
    };
    let length = body.length();
    let size = length.map_or(PIECE, |length| length.clamp(1, PIECE as u64) as usize);
    let mut piece = vec![0; size];
    // (A small one comes along, and its connection is free before anybody hears of it.)
    let mut whole = body.is_here().then(Vec::new);
    while let (Some(whole), true) = (&mut whole, body.connection.is_some()) {
        match body.read(&mut piece) {
            Ok(count) => whole.extend_from_slice(&piece[..count]),
            Err(_) => break,
        }
    }
    let is_whole = whole.is_some();
    let start = Start {
        status: head.status,
        headers: head.headers,
        url,
        length,
        whole,
    };
    if to.send(Ok(Came::Head(Box::new(start)))).is_err() || is_whole {
        return;
    }
    loop {
        let came = match body.read(&mut piece) {
            Ok(0) => return drop(to.send(Ok(Came::End))),
            Ok(count) => Ok(Came::Piece(piece[..count].to_vec())),
            Err(e) => Err(Error::io(At::Body, &e)),
        };
        let is_over = came.is_err();
        if to.send(came).is_err() || is_over {
            return;
        }
    }
}
