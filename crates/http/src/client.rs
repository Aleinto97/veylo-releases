//! Asks servers for things, over connections it keeps for the next request.

use crate::answer::{Answer, Body, Response};
use crate::connect::{connect, Limits, Place};
use crate::connection::{Connection, Patience, Stop};
use crate::error::{At, Error, Result};
use crate::header::{self, HeaderMap, HeaderValue, IntoName, IntoValue};
use crate::pool::Pool;
use crate::proxy::Proxies;
use crate::wire::{read_head, Frame, Head};
use crate::{here, may_follow, Method};
use std::fmt;
use std::io::{self, ErrorKind};
use std::sync::Arc;
use std::time::Duration;
use veylo_base::base64;
use veylo_base::url::{form, unescaped, Url};

/// Its clones share the connections. It tells no server which address led to it: a picture's or an add-on's can
/// hold a key.
#[derive(Clone)]
pub struct Client(pub(crate) Arc<Shared>);
pub(crate) struct Shared {
    settings: Settings,
    pool: Arc<Pool>,
    proxies: Proxies,
}
#[derive(Clone)]
struct Settings {
    timeout: Option<Duration>,
    connect: Option<Duration>,
    read: Option<Duration>,
    keepalive: Option<Duration>,
    keep: Duration,
    most: usize,
    redirects: Redirects,
    headers: HeaderMap,
    is_https_only: bool,
    uses_proxies: bool,
    is_in_common: bool,
}
/// What becomes of an answer that sends one on to another address.
#[derive(Clone, Copy, Debug)]
pub enum Redirects {
    /// It is the answer.
    None,
    /// It is followed, this many times, where one address may lead to the other. All else is an error.
    Follow {
        most: usize,
        may: fn(&Url, &Url) -> bool,
    },
}

/// Makes a [`Client`]. Without a word it waits for as long as it takes, follows redirects as [`may_follow`] says,
/// and asks the proxy that is set in the system.
pub struct ClientBuilder(Settings);
impl Client {
    pub fn builder() -> ClientBuilder {
        ClientBuilder(Settings {
            timeout: None,
            connect: None,
            read: None,
            keepalive: Some(Duration::from_secs(15)),
            keep: Duration::from_secs(90),
            most: usize::MAX,
            redirects: Redirects::Follow {
                most: 10,
                may: may_follow,
            },
            headers: HeaderMap::new(),
            is_https_only: false,
            uses_proxies: true,
            is_in_common: false,
        })
    }
    /// How many connections to where this address leads wait for a request.
    pub fn waiting(&self, url: impl IntoUrl) -> usize {
        let place = url.url().and_then(|url| self.0.place(&url));
        place.map_or(0, |place| self.0.pool.waiting(&place))
    }
    /// One more of them, for whoever knows that there will be a request: a new one costs two ways to the server and
    /// back before it can be asked anything. Done once it is there.
    pub fn warm(&self, url: impl IntoUrl) -> Result<()> {
        self.0.warm(&url.url()?)
    }
    /// Closes the connections nobody uses now: they lead nowhere any more.
    pub fn forget_connections(&self) {
        self.0.pool.clear();
    }
    pub fn get(&self, url: impl IntoUrl) -> RequestBuilder {
        self.request(Method::GET, url)
    }
    pub fn head(&self, url: impl IntoUrl) -> RequestBuilder {
        self.request(Method::HEAD, url)
    }
    pub fn post(&self, url: impl IntoUrl) -> RequestBuilder {
        self.request(Method::POST, url)
    }
    pub fn patch(&self, url: impl IntoUrl) -> RequestBuilder {
        self.request(Method::PATCH, url)
    }
    pub fn delete(&self, url: impl IntoUrl) -> RequestBuilder {
        self.request(Method::DELETE, url)
    }
    pub fn request(&self, method: Method, url: impl IntoUrl) -> RequestBuilder {
        let request = url.url().map(|url| Request {
            method,
            url,
            headers: HeaderMap::new(),
            body: None,
            timeout: self.0.settings.timeout,
        });
        RequestBuilder {
            client: self.clone(),
            request,
        }
    }
}
impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Client")
    }
}
impl ClientBuilder {
    /// How long one request may take in all, up to the end of the answer. (Of [`RequestBuilder::send`] only.)
    pub fn timeout(mut self, time: Duration) -> Self {
        self.0.timeout = Some(time);
        self
    }
    /// How long it may take to reach a server: its address, the connection and the secret.
    pub fn connect_timeout(mut self, time: Duration) -> Self {
        self.0.connect = Some(time);
        self
    }
    /// How long a server may say nothing when it is its turn, each time anew.
    pub fn read_timeout(mut self, time: Duration) -> Self {
        self.0.read = Some(time);
        self
    }
    /// How long a connection is kept that nobody uses, and how many to the same place.
    pub fn pool_idle_timeout(mut self, time: Duration) -> Self {
        self.0.keep = time;
        self
    }
    pub fn pool_max_idle_per_host(mut self, most: usize) -> Self {
        self.0.most = most;
        self
    }
    /// Its connections are those of all clients that say so: whoever checks a film's link leaves a warm one to
    /// whoever plays it. (How long and how many are kept is the same for all of them.)
    pub fn in_common(mut self) -> Self {
        self.0.is_in_common = true;
        self
    }
    pub fn tcp_keepalive(mut self, time: Duration) -> Self {
        self.0.keepalive = Some(time);
        self
    }
    pub fn redirects(mut self, redirects: Redirects) -> Self {
        self.0.redirects = redirects;
        self
    }
    /// What every request says that does not say something else. (What cannot be said is left out.)
    pub fn default_header(mut self, name: impl IntoName, value: impl IntoValue) -> Self {
        if let (Ok(name), Ok(value)) = (name.name(), value.value()) {
            self.0.headers.insert(name, value);
        }
        self
    }
    pub fn user_agent(self, name: &str) -> Self {
        self.default_header(header::USER_AGENT, name)
    }
    pub fn https_only(mut self, is_so: bool) -> Self {
        self.0.is_https_only = is_so;
        self
    }
    /// Asks every server itself, whatever is set in the system.
    pub fn no_proxy(mut self) -> Self {
        self.0.uses_proxies = false;
        self
    }
    pub fn build(self) -> Client {
        let proxies = match self.0.uses_proxies {
            true => Proxies::of_the_system(),
            false => Proxies::default(),
        };
        self.with(proxies)
    }
    pub(crate) fn with(self, proxies: Proxies) -> Client {
        let pool = match self.0.is_in_common {
            true => Pool::in_common(),
            false => Arc::new(Pool::new(self.0.keep, self.0.most)),
        };
        Client(Arc::new(Shared {
            settings: self.0,
            pool,
            proxies,
        }))
    }
}

/// What can be given for an address.
pub trait IntoUrl {
    fn url(self) -> Result<Url>;
}
impl IntoUrl for Url {
    fn url(self) -> Result<Url> {
        Ok(self)
    }
}
impl IntoUrl for &Url {
    fn url(self) -> Result<Url> {
        Ok(self.clone())
    }
}
impl IntoUrl for &str {
    fn url(self) -> Result<Url> {
        Url::parse(self).map_err(|e| Error::new(At::Asking, e.to_string()))
    }
}
impl IntoUrl for String {
    fn url(self) -> Result<Url> {
        self.as_str().url()
    }
}
impl IntoUrl for &String {
    fn url(self) -> Result<Url> {
        self.as_str().url()
    }
}

#[derive(Clone)]
pub(crate) struct Request {
    pub method: Method,
    pub url: Url,
    pub headers: HeaderMap,
    pub body: Option<Arc<[u8]>>,
    pub timeout: Option<Duration>,
}
/// A request that is not sent yet. What is wrong with it is told when it is.
#[must_use = "nothing is asked until it is sent"]
pub struct RequestBuilder {
    client: Client,
    request: Result<Request>,
}
impl RequestBuilder {
    fn change(mut self, how: impl FnOnce(&mut Request) -> Result<()>) -> Self {
        let done = self.request.as_mut().map(how);
        if let Ok(Err(e)) = done {
            self.request = Err(e);
        }
        self
    }
    /// Says this as well.
    pub fn header(self, name: impl IntoName, value: impl IntoValue) -> Self {
        let both = name.name().and_then(|name| Ok((name, value.value()?)));
        self.change(|request| {
            let (name, value) = both.map_err(|e| Error::new(At::Asking, e.to_string()))?;
            request.headers.append(name, value);
            Ok(())
        })
    }
    /// Says these, and not what was said by the same names before.
    pub fn headers(self, headers: HeaderMap) -> Self {
        self.change(|request| {
            headers.keys().for_each(|name| request.headers.remove(name));
            for (name, value) in headers.iter() {
                request.headers.append(name.clone(), value.clone());
            }
            Ok(())
        })
    }
    /// Whoever has this key.
    pub fn bearer_auth(self, key: impl fmt::Display) -> Self {
        let value = HeaderValue::from_str(&format!("Bearer {key}"));
        let value = value.map(|mut value| {
            value.set_sensitive(true);
            value
        });
        match value {
            Ok(value) => self.header(header::AUTHORIZATION, value),
            Err(e) => self.change(|_| Err(Error::new(At::Asking, e.to_string()))),
        }
    }
    /// Adds these to what stands behind the question mark.
    pub fn query<K: AsRef<str>, V: AsRef<str>>(self, pairs: &[(K, V)]) -> Self {
        self.change(|request| {
            request.url.push_query(pairs.iter().map(|(k, v)| (k, v)));
            Ok(())
        })
    }
    pub fn body(self, body: impl Into<Vec<u8>>) -> Self {
        let body = body.into();
        self.change(|request| {
            request.body = Some(body.into());
            Ok(())
        })
    }
    /// Sends these as a form of a web page would.
    pub fn form<K: AsRef<str>, V: AsRef<str>>(self, pairs: &[(K, V)]) -> Self {
        let body = form::written(pairs.iter().map(|(k, v)| (k, v)));
        let kind = HeaderValue::from_static("application/x-www-form-urlencoded");
        let with_kind = self.change(|request| {
            if !request.headers.contains_key(header::CONTENT_TYPE) {
                request.headers.append(header::CONTENT_TYPE, kind);
            }
            Ok(())
        });
        with_kind.body(body)
    }
    /// How long it may take in all, up to the end of the answer. (Of [`Self::send`] only.)
    pub fn timeout(self, time: Duration) -> Self {
        self.change(|request| {
            request.timeout = Some(time);
            Ok(())
        })
    }

    /// Sends it, and gives the answer as soon as its first lines are here. When this is dropped it ends, wherever
    /// it stands.
    pub async fn send(self) -> Result<Response> {
        Response::to(self.request?, self.client.0).await
    }
    /// The same on this thread, which reads the answer itself.
    pub fn send_here(self) -> Result<here::Response> {
        let answer = self.client.0.run(self.request?, &Arc::default())?;
        Ok(here::Response::new(answer))
    }
}

impl Shared {
    /// Sends it, and all that follows from it, until there is an answer.
    pub fn run(&self, mut request: Request, stop: &Arc<Stop>) -> Result<Answer> {
        let mut followed = 0;
        loop {
            let answer = self.ask(&request, stop)?;
            match self.next(&request, &answer.head, followed)? {
                None => return Ok(answer),
                Some(next) => request = next,
            }
            // (What the first server says besides is not read; the connection may be used again.)
            answer.body.let_go();
            followed += 1;
        }
    }
    fn ask(&self, request: &Request, stop: &Arc<Stop>) -> Result<Answer> {
        let place = self.place(&request.url)?;
        let lines = self.first_lines(request, &place);
        let patience = Patience {
            each: self.settings.read,
            until: None,
        };
        let answer = |connection: Connection, head: Head| {
            let frame = Frame::of(request.method, &head).map_err(|e| Error::io(At::Answer, &e))?;
            let stays = says_so(&request.headers) && head.keeps_open();
            let back = stays.then(|| (self.pool.clone(), place.clone()));
            Ok(Answer {
                url: request.url.clone(),
                head,
                body: Body::new(connection, frame, back, stop.clone()),
            })
        };
        let body = request.body.as_deref().unwrap_or_default();
        if let Some(mut connection) = self.pool.take(&place) {
            connection.patience = patience;
            match exchange(&mut connection, &lines, body, stop) {
                Ok(head) => return answer(connection, head),
                // The server went just now, without a word to this. Asking once more does no harm.
                Err(e) if is_gone(&e) && request.method.only_looks() && !stop.is_over() => {}
                Err(e) => return Err(Error::io(At::Answer, &e)),
            }
        }
        let new = connect(&place, self.limits(), patience, stop);
        let mut connection = new.map_err(|e| Error::io(At::Way, &e))?;
        match exchange(&mut connection, &lines, body, stop) {
            Ok(head) => answer(connection, head),
            Err(e) => Err(Error::io(At::Answer, &e)),
        }
    }
    fn limits(&self) -> Limits {
        Limits {
            connect: self.settings.connect,
            keepalive: self.settings.keepalive,
        }
    }
    fn warm(&self, url: &Url) -> Result<()> {
        let place = self.place(url)?;
        let patience = Patience {
            each: self.settings.read,
            until: None,
        };
        let new = connect(&place, self.limits(), patience, &Stop::default());
        let connection = new.map_err(|e| Error::io(At::Way, &e))?;
        self.pool.put(place, connection);
        Ok(())
    }
    fn place(&self, url: &Url) -> Result<Place> {
        let is_secure = match url.scheme() {
            "https" => true,
            "http" if self.settings.is_https_only => {
                return Err(Error::new(At::Asking, "only https is spoken here"));
            }
            "http" => false,
            _ => return Err(Error::new(At::Asking, "no address of the web")),
        };
        let host = url.host_str().unwrap_or_default().to_owned();
        let port = url.port_or_known_default().unwrap_or(80);
        let proxy = self.proxies.of(url).cloned();
        Ok(Place {
            is_secure,
            host,
            port,
            proxy,
        })
    }
    /// All that stands before the body.
    fn first_lines(&self, request: &Request, place: &Place) -> Vec<u8> {
        let (url, mut out) = (&request.url, Vec::with_capacity(512));
        let mut say = |parts: &[&[u8]]| parts.iter().for_each(|part| out.extend_from_slice(part));
        let host = match url.port() {
            Some(port) => format!("{}:{port}", place.host),
            None => place.host.clone(),
        };
        let via = place.is_asked_for_us();
        say(&[request.method.as_str().as_bytes(), b" "]);
        if via.is_some() {
            say(&[b"http://", host.as_bytes()]);
        }
        say(&[url.path().as_bytes()]);
        if let Some(query) = url.query() {
            say(&[b"?", query.as_bytes()]);
        }
        say(&[b" HTTP/1.1\r\n"]);

        let mut line = |name: &header::HeaderName, value: &HeaderValue| {
            say(&[name.as_str().as_bytes(), b": ", value.as_bytes(), b"\r\n"]);
        };
        // (How long the body is, is said below, and by nobody else.)
        let own = |name: &header::HeaderName| {
            *name == header::CONTENT_LENGTH || *name == header::TRANSFER_ENCODING
        };
        let said = &request.headers;
        for (name, value) in said.iter().filter(|(name, _)| !own(name)) {
            line(name, value);
        }
        let is_known = !(url.username().is_empty() && url.password().is_none());
        if is_known && !said.contains_key(header::AUTHORIZATION) {
            let mut login = unescaped(url.username());
            login.push(b':');
            login.extend(unescaped(url.password().unwrap_or_default()));
            if let Ok(value) = HeaderValue::from_str(&format!("Basic {}", base64::encode(login))) {
                line(&header::AUTHORIZATION, &value);
            }
        }
        if !said.contains_key(header::ACCEPT) {
            line(&header::ACCEPT, &HeaderValue::from_static("*/*"));
        }
        let usual = self.settings.headers.iter();
        for (name, value) in usual.filter(|(name, _)| !said.contains_key(name) && !own(name)) {
            line(name, value);
        }
        if let Some(login) = via.and_then(|proxy| proxy.authorization()) {
            line(&header::PROXY_AUTHORIZATION, &login);
        }
        if !said.contains_key(header::HOST) {
            if let Ok(host) = HeaderValue::from_str(&host) {
                line(&header::HOST, &host);
            }
        }
        if let Some(body) = &request.body {
            if let Ok(length) = HeaderValue::from_str(&body.len().to_string()) {
                line(&header::CONTENT_LENGTH, &length);
            }
        }
        say(&[b"\r\n"]);
        out
    }
    /// The request that follows from an answer, if it sends one on.
    fn next(&self, request: &Request, head: &Head, followed: usize) -> Result<Option<Request>> {
        let Redirects::Follow { most, may } = self.settings.redirects else {
            return Ok(None);
        };
        let status = head.status.as_u16();
        if !matches!(status, 301 | 302 | 303 | 307 | 308) {
            return Ok(None);
        }
        let place = head.headers.get(header::LOCATION);
        let place = place.and_then(|place| std::str::from_utf8(place.as_bytes()).ok());
        let Some(url) = place.and_then(|place| request.url.join(place.trim()).ok()) else {
            return Ok(None);
        };
        if followed >= most {
            return Err(Error::new(
                At::Redirect,
                "from one place to the next and on",
            ));
        }
        if !may(&request.url, &url) {
            return Err(Error::new(At::Redirect, "to a place it may not name"));
        }
        let mut next = request.clone();
        // (A form that was sent is not sent again, unless the server says so.)
        let looks_now = match status {
            303 => request.method != Method::HEAD,
            301 | 302 => request.method == Method::POST,
            _ => false,
        };
        if looks_now {
            next.method = Method::GET;
        }
        if looks_now || status == 303 {
            next.body = None;
            next.headers.remove(header::CONTENT_TYPE);
        }
        if !request.url.is_same_origin(&url) {
            // What tells the first server who asks is not for another one.
            for secret in ["authorization", "cookie", "cookie2", "proxy-authorization"] {
                next.headers.remove(secret);
            }
        }
        next.url = url;
        Ok(Some(next))
    }
}
/// Whether whoever asks wants the connection to stay.
fn says_so(headers: &HeaderMap) -> bool {
    let said = headers
        .get(header::CONNECTION)
        .and_then(|value| value.to_str().ok());
    !said.is_some_and(|said| said.eq_ignore_ascii_case("close"))
}
fn exchange(
    connection: &mut Connection,
    lines: &[u8],
    body: &[u8],
    stop: &Stop,
) -> io::Result<Head> {
    if !stop.watches(connection) {
        return Err(ErrorKind::Interrupted.into());
    }
    let sent = match body.len() {
        0 => connection.write(lines),
        // (A small one goes in the same packet.)
        1..=16_384 => connection.write(&[lines, body].concat()),
        _ => connection
            .write(lines)
            .and_then(|()| connection.write(body)),
    };
    let head = read_head(connection);
    match (sent, head) {
        // (A server that has heard enough says so, and goes.)
        (_, Ok(head)) => Ok(head),
        (Err(e), _) | (_, Err(e)) => Err(e),
    }
}
/// The connection was closed before there was a word of an answer.
fn is_gone(e: &io::Error) -> bool {
    use ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset, NotConnected};
    matches!(
        e.kind(),
        BrokenPipe | ConnectionAborted | ConnectionReset | NotConnected
    )
}
