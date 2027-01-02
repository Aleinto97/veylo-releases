//! The client against servers of our own, honest ones and others.

use crate::proxy::Proxies;
use crate::said::{heard_in, read_all};
use crate::wire::{read_head, Incoming};
use crate::{header, Client, ClientBuilder, Method, Redirects, StatusCode};
use rustls::crypto::ring;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use veylo_base::task;
use veylo_base::{all_of, async_test, base64};

fn ms(time: u64) -> Duration {
    Duration::from_millis(time)
}

/// What a server does with a request: how many connections there were before, how many requests on this one, and
/// the request itself. Nothing: it closes the connection.
type Answers = dyn Fn(usize, usize, &str) -> Option<Vec<u8>> + Send + Sync;
struct Server {
    port: u16,
    /// Every request, as it came.
    heard: Receiver<String>,
    connections: Arc<AtomicUsize>,
}
trait Line: Read + Write + Send {}
impl<T: Read + Write + Send> Line for T {}
fn serve(
    answers: impl Fn(usize, usize, &str) -> Option<Vec<u8>> + Send + Sync + 'static,
) -> Server {
    serve_over(|socket| Box::new(socket), answers)
}
fn serve_secret(
    answers: impl Fn(usize, usize, &str) -> Option<Vec<u8>> + Send + Sync + 'static,
) -> Server {
    serve_over(|socket| Box::new(secret(socket)), answers)
}
fn secret(socket: TcpStream) -> StreamOwned<ServerConnection, TcpStream> {
    #[allow(deprecated)]
    let provider = Arc::new(ring::default_provider());
    let certificate = CertificateDer::from(base64::decode(CERTIFICATE).unwrap());
    let key = PrivateKeyDer::try_from(base64::decode(KEY).unwrap()).unwrap();
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certificate], key)
        .unwrap();
    let session = ServerConnection::new(Arc::new(config)).unwrap();
    StreamOwned::new(session, socket)
}
fn serve_over(
    line: impl Fn(TcpStream) -> Box<dyn Line> + Send + 'static,
    answers: impl Fn(usize, usize, &str) -> Option<Vec<u8>> + Send + Sync + 'static,
) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, heard) = mpsc::channel();
    let connections = Arc::new(AtomicUsize::new(0));
    let (count, answers) = (
        connections.clone(),
        Arc::<Answers>::from(Box::new(answers) as Box<Answers>),
    );
    thread::spawn(move || {
        while let Ok((socket, _)) = listener.accept() {
            let before = count.fetch_add(1, Ordering::SeqCst);
            socket.set_nodelay(true).unwrap();
            let (mut line, tx, answers) = (line(socket), tx.clone(), answers.clone());
            thread::spawn(move || {
                for asked in 0.. {
                    let Some(request) = hear(&mut *line) else {
                        return;
                    };
                    let answer = answers(before, asked, &request);
                    let _ = tx.send(request);
                    let Some(answer) = answer else { return };
                    if line.write_all(&answer).and_then(|()| line.flush()).is_err() {
                        return;
                    }
                }
            });
        }
    });
    Server {
        port,
        heard,
        connections,
    }
}
/// One request with its body.
fn hear(line: &mut dyn Line) -> Option<String> {
    let (mut all, mut byte) = (Vec::new(), [0]);
    while !all.ends_with(b"\r\n\r\n") {
        match line.read(&mut byte) {
            Ok(1) => all.push(byte[0]),
            _ => return None,
        }
    }
    let head = String::from_utf8_lossy(&all).into_owned();
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "));
    let mut body = vec![0; length.map_or(0, |length| length.parse().unwrap())];
    line.read_exact(&mut body).ok()?;
    Some(head + &String::from_utf8_lossy(&body))
}
impl Server {
    fn at(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }
    fn secretly_at(&self, path: &str) -> String {
        format!("https://localhost:{}{path}", self.port)
    }
    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
    fn heard(&self) -> String {
        let request = self.heard.recv_timeout(Duration::from_secs(10)).unwrap();
        request.replace(&self.port.to_string(), "PORT")
    }
}
fn ok(body: &str) -> Option<Vec<u8>> {
    Some(
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .into_bytes(),
    )
}
fn said(answer: &str) -> Option<Vec<u8>> {
    Some(answer.as_bytes().to_vec())
}
/// (The system of whoever runs the tests may have a proxy.)
fn direct() -> ClientBuilder {
    Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(20))
}

#[async_test]
async fn a_request_is_written_as_ever() {
    let server = serve(|_, _, _| ok("hi"));
    let client = direct().build();
    let place = server.at("/a b?x=1#part");
    let body = client
        .get(&place)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(body, "hi");
    let plain = "GET /a%20b?x=1 HTTP/1.1\r\naccept: */*\r\nhost: 127.0.0.1:PORT\r\n\r\n";
    assert_eq!(server.heard(), plain);
    let request = client
        .get(&place)
        .header("X-One", "1")
        .header("Range", "bytes=0-1");
    let request = request
        .header("Accept", "a/b")
        .query(&[("k", "v w"), ("é", "&")]);
    request.send().await.unwrap();
    assert_eq!(
        server.heard(),
        "GET /a%20b?x=1&k=v+w&%C3%A9=%26 HTTP/1.1\r\nx-one: 1\r\nrange: bytes=0-1\r\naccept: a/b\r\n\
         host: 127.0.0.1:PORT\r\n\r\n"
    );
    client
        .post(&place)
        .form(&[("a", "b c"), ("d", "é&")])
        .send()
        .await
        .unwrap();
    assert_eq!(
        server.heard(),
        "POST /a%20b?x=1 HTTP/1.1\r\ncontent-type: application/x-www-form-urlencoded\r\naccept: */*\r\n\
         host: 127.0.0.1:PORT\r\ncontent-length: 17\r\n\r\na=b+c&d=%C3%A9%26"
    );
    let known = place.replace("127.0.0.1", "user:pa%20ss@127.0.0.1");
    client.delete(known).send().await.unwrap();
    let login = base64::encode("user:pa ss");
    let asked =
        format!("DELETE /a%20b?x=1 HTTP/1.1\r\nauthorization: Basic {login}\r\naccept: */*");
    assert!(server.heard().starts_with(&asked));
    let own = direct()
        .user_agent("Veylo/1")
        .default_header("accept-language", "it")
        .build();
    own.get(&place)
        .bearer_auth("key")
        .header("user-agent", "me")
        .send()
        .await
        .unwrap();
    assert_eq!(
        server.heard(),
        "GET /a%20b?x=1 HTTP/1.1\r\nauthorization: Bearer key\r\nuser-agent: me\r\naccept: */*\r\n\
         accept-language: it\r\nhost: 127.0.0.1:PORT\r\n\r\n"
    );
    assert_eq!(server.connections(), 2, "one for each client");
    // What cannot be sent is told, and is not sent.
    for bad in ["a\nb: c", "\0"] {
        let error = client
            .get(&place)
            .header("x", bad)
            .send()
            .await
            .unwrap_err();
        assert!(!error.is_request() && !error.is_timeout());
    }
    for bad in ["nothing", "ftp://a.example/", "file:///a", "http://"] {
        assert!(client.get(bad).send().await.is_err(), "{bad}");
    }
    assert!(server.heard.try_recv().is_err());
}

#[async_test]
async fn a_connection_is_used_again_when_it_can_be() {
    let server = serve(|_, _, request| match request.split(' ').nth(1).unwrap() {
        "/close" => said("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 1\r\n\r\na"),
        "/old" => said("HTTP/1.0 200 OK\r\nContent-Length: 1\r\n\r\na"),
        "/more" => said("HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\naHTTP/1.1 200 OK\r\n\r\n"),
        "/none" => said("HTTP/1.1 304 Not Modified\r\nContent-Length: 500\r\n\r\n"),
        "/pieces" => {
            said("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\na\r\n0\r\n\r\n")
        }
        _ => ok("a"),
    });
    let client = direct().build();
    let mut before = 0;
    for (path, comes_anew) in [
        ("/", 1),
        ("/", 0),
        ("/pieces", 0),
        ("/none", 0),
        ("/", 0),
        ("/close", 0),
        ("/", 1),
        ("/old", 0),
        ("/", 1),
        ("/more", 0),
        ("/", 1),
        ("/", 0),
    ] {
        let answer = client.get(server.at(path)).send().await.unwrap();
        let length = answer.content_length();
        let body = answer.text().await.unwrap();
        assert_eq!(body, if path == "/none" { "" } else { "a" });
        assert_eq!(
            length,
            match path {
                "/none" => Some(0),
                "/pieces" => None,
                _ => Some(1),
            }
        );
        assert_eq!(server.connections(), before + comes_anew, "{path}");
        before += comes_anew;
        // (It goes back a moment after the last byte.)
        thread::sleep(ms(10));
    }
    let head = client.head(server.at("/")).send().await.unwrap();
    assert_eq!(
        (
            head.content_length(),
            head.headers()["content-length"].to_str()
        ),
        (Some(0), Ok("1"))
    );
    drop(head);
    // Six at once need six, and one that keeps none asks anew every time.
    let ask = || async {
        client
            .get(server.at("/"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap()
    };
    all_of!(ask(), ask(), ask(), ask(), ask(), ask());
    assert!(server.connections() > before + 1);
    let (none, before) = (
        direct().pool_max_idle_per_host(0).build(),
        server.connections(),
    );
    for _ in 0..3 {
        none.get(server.at("/"))
            .send_here()
            .unwrap()
            .text()
            .unwrap();
    }
    assert_eq!(server.connections(), before + 3);
}
#[test]
fn a_connection_can_wait_for_its_first_request_and_be_had_in_common() {
    let server = serve(|_, _, _| ok("a"));
    let ask = |client: &Client| {
        let answer = client.get(server.at("/")).send_here().unwrap();
        assert_eq!(answer.text().unwrap(), "a");
        // (It goes back a moment after the last byte.)
        thread::sleep(ms(10));
    };
    let client = direct().build();
    assert_eq!(client.waiting(server.at("/film")), 0);
    client.warm(server.at("/film")).unwrap();
    assert_eq!(client.waiting(server.at("/another")), 1);
    ask(&client);
    assert_eq!(server.connections(), 1, "it was there already");
    // Who checks a film and who plays it, each with its own ways.
    let (checks, plays) = (
        direct().in_common().build(),
        direct()
            .in_common()
            .read_timeout(Duration::from_secs(5))
            .build(),
    );
    ask(&checks);
    ask(&plays);
    assert_eq!(server.connections(), 2);
    plays.forget_connections();
    ask(&checks);
    assert_eq!(server.connections(), 3);
    assert!(client.warm("http://127.0.0.1:1/").is_err());
}
#[test]
fn a_server_that_went_just_now_is_asked_once_more() {
    // Every connection is good for one request, and says nothing to the second one.
    let server = serve(|_, asked, _| if asked == 0 { ok("a") } else { None });
    let client = direct().build();
    for _ in 0..3 {
        assert_eq!(
            client
                .get(server.at("/"))
                .send_here()
                .unwrap()
                .text()
                .unwrap(),
            "a"
        );
    }
    assert_eq!(server.connections(), 3);
    // (What changes something there is not said twice.)
    let error = client
        .post(server.at("/"))
        .body("x")
        .send_here()
        .unwrap_err();
    assert!(error.is_request() && !error.is_connect());
    assert_eq!(
        client
            .post(server.at("/"))
            .body("x")
            .send_here()
            .unwrap()
            .text()
            .unwrap(),
        "a"
    );
    // One that closes while nobody asks is not asked.
    let server =
        serve(|_, _, _| said("HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\na").filter(|_| true));
    let quiet = serve_over(
        |socket| {
            let closes = socket.try_clone().unwrap();
            thread::spawn(move || {
                thread::sleep(ms(60));
                let _ = closes.shutdown(Shutdown::Both);
            });
            Box::new(socket)
        },
        |_, _, _| ok("b"),
    );
    client
        .post(quiet.at("/"))
        .send_here()
        .unwrap()
        .text()
        .unwrap();
    thread::sleep(ms(150));
    assert_eq!(
        client
            .post(quiet.at("/"))
            .send_here()
            .unwrap()
            .text()
            .unwrap(),
        "b"
    );
    drop(server);
}

#[test]
fn an_answer_is_read_wherever_it_is_cut() {
    let whole = b"\r\n\nHTTP/1.1 100 Continue\r\nx: y\r\n\r\nHTTP/1.1  206\r\nETag:a\r\n b \nTransfer-Encoding: gzip\r\n\
        transfer-encoding : x, Chunked\r\nno header\r\n: none\r\n\r\n4;ext=\"a\"\r\nhell\r\n00A  \r\no, 0123456\r\n0\r\n\
        Trailer: t\r\n\r\nleft";
    for cut in 1..whole.len() {
        let mut connection = heard_in(vec![whole[..cut].to_vec(), whole[cut..].to_vec()]);
        let room = [1, 3, 100, 5000][cut % 4];
        let read = read_all(&mut connection, Method::GET, room).unwrap();
        assert_eq!(read, (206, b"hello, 0123456".to_vec()), "cut at {cut}");
        while connection.here().len() < 4 {
            connection.more().unwrap();
        }
        assert_eq!(connection.here(), b"left");
    }
    let mut connection = heard_in(vec![whole.to_vec()]);
    let head = read_head(&mut connection).unwrap();
    assert_eq!(head.headers.get("ETAG").unwrap(), "a b");
    assert_eq!((head.headers.len(), head.keeps_open()), (3, true));
}
#[test]
fn an_answer_that_makes_no_sense_is_an_error() {
    let read = |text: &str| {
        read_all(
            &mut heard_in(vec![text.as_bytes().to_vec()]),
            Method::GET,
            100,
        )
    };
    for (text, body) in [
        ("HTTP/1.1 200 OK\r\n\r\nup to the end", "up to the end"),
        (
            "HTTP/1.0 404 Not Found\r\nContent-Length: 2, 2\r\nContent-Length: 2\r\n\r\nno",
            "no",
        ),
        ("HTTP/1.1 200 OK\nContent-Length: 2\n\nok", "ok"),
        ("HTTP/1.1 204 No Content\r\nContent-Length: 2\r\n\r\nno", ""),
        (
            "HTTP/1.1 200\r\nTransfer-Encoding: chunked\r\nContent-Length: 1\r\n\r\n2\nok\n0\n\n",
            "ok",
        ),
    ] {
        assert_eq!(read(text).unwrap().1, body.as_bytes(), "{text}");
    }
    for (text, kind) in [
        ("", ErrorKind::ConnectionAborted),
        ("HTTP/1.1 200 OK\r\nContent-Le", ErrorKind::UnexpectedEof),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nshor",
            ErrorKind::UnexpectedEof,
        ),
        (
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nshor",
            ErrorKind::UnexpectedEof,
        ),
        (
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n",
            ErrorKind::UnexpectedEof,
        ),
        (
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nokay\r\n",
            ErrorKind::InvalidData,
        ),
        (
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n+2\r\nok\r\n",
            ErrorKind::InvalidData,
        ),
        (
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n11111111111111111\r\n",
            ErrorKind::InvalidData,
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 3\r\n\r\nabc",
            ErrorKind::InvalidData,
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: -2\r\n\r\nabc",
            ErrorKind::InvalidData,
        ),
        ("HTTP/1.1 101 Go on\r\n\r\n", ErrorKind::InvalidData),
        ("HTTP/2 200 OK\r\n\r\n", ErrorKind::InvalidData),
        ("HTTP/1.1 20 OK\r\n\r\n", ErrorKind::InvalidData),
        ("<html>\r\n\r\n", ErrorKind::InvalidData),
    ] {
        assert_eq!(read(text).unwrap_err().kind(), kind, "{text}");
    }
    // One that never comes to an end does not fill the memory.
    for endless in ["\r\n", "a: b\r\n", "a", "HTTP/1.1 100 Go on\r\n\r\n"] {
        let begin = if endless.len() < 7 && endless != "\r\n" {
            "HTTP/1.1 200 OK\r\n"
        } else {
            ""
        };
        let error =
            read(&(begin.to_owned() + &endless.repeat(300_000 / endless.len()))).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidData, "{endless}");
    }
    let line =
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1;".to_owned() + &"x".repeat(20_000);
    assert_eq!(read(&line).unwrap_err().kind(), ErrorKind::InvalidData);
}
/// Whatever comes, it is an answer or an error, and soon.
#[test]
fn a_damaged_answer_does_no_harm() {
    let whole = b"HTTP/1.1 200 OK\r\nETag: \"a\"\r\nTransfer-Encoding: chunked\r\nConnection: close, x\r\n\r\n4\r\nhell\r\n\
        00a\r\no, 0123456\r\n0\r\nT: t\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabc".to_vec();
    let mut random = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next = |below: usize| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        (random >> 20) as usize % below
    };
    for _ in 0..200_000 {
        let mut bytes = whole.clone();
        for _ in 0..=next(4) {
            if bytes.is_empty() {
                break;
            }
            let (at, byte) = (next(bytes.len()), b"\r\n:; 0aF\0\xff,H"[next(12)]);
            match next(4) {
                0 => bytes.insert(at, byte),
                1 => drop(bytes.remove(at)),
                2 => bytes.truncate(at.max(1)),
                _ => bytes[at] = byte,
            }
        }
        let mut connection = heard_in(vec![bytes]);
        for _ in 0..3 {
            if read_all(&mut connection, Method::GET, 50).is_err() {
                break;
            }
        }
    }
}

#[async_test]
async fn it_goes_where_it_is_sent_but_not_anywhere() {
    let last = serve(|_, _, _| ok("here"));
    let to = last.at("/last?x").replace("127.0.0.1", "localhost");
    let server = serve(move |_, _, request| {
        let path = request.split(' ').nth(1).unwrap();
        let (status, place) = match path.split_at(4) {
            ("/301", "") | ("/302", "") | ("/303", "") | ("/307", "") | ("/308", "") => {
                (&path[1..], to.clone())
            }
            ("/end", _) => return ok("end"),
            ("/for", _) => ("302", "/for/ever".to_owned()),
            ("/one", _) => ("302", " /end#x ".to_owned()),
            ("/bad", _) => ("302", "file:///etc/passwd".to_owned()),
            ("/non", _) => ("302", "http://[".to_owned()),
            _ => return said("HTTP/1.1 302 Found\r\nContent-Length: 2\r\n\r\nno"),
        };
        said(&format!(
            "HTTP/1.1 {status} Go\r\nLocation: {place}\r\nContent-Length: 0\r\n\r\n"
        ))
    });
    let client = direct().build();
    for (status, method, becomes) in [
        (301, Method::POST, "GET"),
        (302, Method::POST, "GET"),
        (303, Method::PUT, "GET"),
        (307, Method::POST, "POST"),
        (308, Method::PATCH, "PATCH"),
        (302, Method::PUT, "PUT"),
        (303, Method::HEAD, "HEAD"),
    ] {
        let request = client.request(method, server.at(&format!("/{status}")));
        let request = request
            .header("Authorization", "a")
            .header("Cookie", "b")
            .header("X", "c")
            .body("data");
        let answer = request.send().await.unwrap();
        assert_eq!(
            (answer.status(), answer.url().path()),
            (StatusCode::OK, "/last")
        );
        let first = server.heard();
        assert!(first.contains("authorization: a") && first.ends_with("\r\n\r\ndata"));
        let asked = last.heard();
        let has_body = asked.ends_with("\r\n\r\ndata");
        assert_eq!(
            (asked.split(' ').next().unwrap(), has_body),
            (becomes, status > 303 || becomes == "PUT")
        );
        assert!(
            asked.contains("x: c") && !asked.contains("cookie") && !asked.contains("authorization")
        );
    }
    // To the same place it may say who asks.
    let answer = client
        .get(server.at("/one"))
        .header("Authorization", "a")
        .send()
        .await
        .unwrap();
    assert_eq!(answer.url().path(), "/end");
    assert_eq!(answer.text().await.unwrap(), "end");
    assert!(
        server.heard().contains("authorization: a") && server.heard().contains("authorization: a")
    );
    for bad in ["/for/ever", "/bad"] {
        let error = client.get(server.at(bad)).send().await.unwrap_err();
        assert!(
            error.is_redirect() && !error.to_string().contains("127.0"),
            "{error}"
        );
    }
    // One that leads nowhere, or is not to be followed, is the answer.
    for (client, path) in [
        (&client, "/none"),
        (&client, "/what"),
        (&direct().redirects(Redirects::None).build(), "/one"),
    ] {
        assert_eq!(
            client.get(server.at(path)).send().await.unwrap().status(),
            StatusCode::FOUND
        );
    }
    let few = Redirects::Follow {
        most: 1,
        may: |_, to| to.path() == "/end",
    };
    let few = direct().redirects(few).build();
    assert!(few.get(server.at("/one")).send().await.is_ok());
    assert!(few
        .get(server.at("/302"))
        .send()
        .await
        .unwrap_err()
        .is_redirect());
}

#[async_test]
async fn a_server_that_takes_too_long_is_given_up() {
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let place = format!("http://{}/", silent.local_addr().unwrap());
    let began = Instant::now();
    let error = direct()
        .timeout(ms(60))
        .build()
        .get(&place)
        .send()
        .await
        .unwrap_err();
    assert!(error.is_timeout() && error.is_request() && !error.is_connect());
    let error = direct()
        .read_timeout(ms(60))
        .build()
        .get(&place)
        .send()
        .await
        .unwrap_err();
    assert!(error.is_timeout());
    let error = direct()
        .read_timeout(ms(60))
        .build()
        .get(&place)
        .send_here()
        .unwrap_err();
    assert!(error.is_timeout() && error.is_request());
    // A secret that is never answered is a way that leads nowhere.
    let secret = place.replace("http:", "https:");
    let error = direct()
        .connect_timeout(ms(60))
        .build()
        .get(secret)
        .send()
        .await
        .unwrap_err();
    assert!(error.is_timeout() && error.is_connect());
    // The first half of a body, and then nothing.
    let half = serve(|_, _, _| said("HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nhalf"));
    let mut answer = direct()
        .timeout(ms(100))
        .build()
        .get(half.at("/"))
        .send()
        .await
        .unwrap();
    assert_eq!(answer.chunk().await.unwrap().unwrap(), b"half");
    let error = answer.chunk().await.unwrap_err();
    assert!(error.is_timeout() && error.is_body());
    assert_eq!(answer.chunk().await.unwrap(), None);
    let mut answer = direct()
        .read_timeout(ms(60))
        .build()
        .get(half.at("/"))
        .send_here()
        .unwrap();
    let mut some = [0; 10];
    assert_eq!(answer.read(&mut some).unwrap(), 4);
    assert_eq!(
        answer.read(&mut some).unwrap_err().kind(),
        ErrorKind::TimedOut
    );
    assert!(
        answer.read(&mut some).is_err(),
        "it does not look like the end"
    );
    assert!(began.elapsed() < Duration::from_secs(8));
}
/// Whoever waits no longer lets the server go at once, wherever it stands.
#[async_test]
async fn what_nobody_waits_for_ends() {
    let (tx, ended) = mpsc::channel();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let place = format!("http://{}/", listener.local_addr().unwrap());
    thread::spawn(move || {
        for begin in ["", "HTTP/1.1 200 OK\r\nContent-Length: 1000000\r\n\r\nsome"] {
            let (mut socket, _) = listener.accept().unwrap();
            socket.write_all(begin.as_bytes()).unwrap();
            let mut all = Vec::new();
            let _ = socket.read_to_end(&mut all);
            tx.send(Instant::now()).unwrap();
        }
    });
    let client = direct().build();
    let until = task::timeout(ms(50), client.get(&place).send()).await;
    let given_up = Instant::now();
    assert!(until.is_err());
    let heard = ended.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(heard.saturating_duration_since(given_up) < Duration::from_secs(1));
    let mut answer = client.get(&place).send().await.unwrap();
    assert_eq!(answer.chunk().await.unwrap().unwrap(), b"some");
    drop(answer);
    ended.recv_timeout(Duration::from_secs(5)).unwrap();
}
#[async_test]
async fn a_large_body_comes_whole_however_it_is_read() {
    let body: Vec<u8> = (0..3_000_000_u32)
        .map(|i| (i.wrapping_mul(i) >> 7) as u8)
        .collect();
    let make = |body: Vec<u8>| {
        move |_: usize, _: usize, request: &str| {
            let mut answer = match request.contains("/pieces") {
                false => format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len())
                    .into_bytes(),
                true => b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec(),
            };
            match request.contains("/pieces") {
                false => answer.extend_from_slice(&body),
                true => {
                    for (i, piece) in body.chunks(70_001).enumerate() {
                        answer.extend_from_slice(format!("{:x}\r\n", piece.len()).as_bytes());
                        answer.extend_from_slice(piece);
                        answer.extend_from_slice(if i == 3 { b"\n" } else { b"\r\n" });
                    }
                    answer.extend_from_slice(b"0\r\n\r\n");
                }
            }
            Some(answer)
        }
    };
    let (plain, secret) = (serve(make(body.clone())), serve_secret(make(body.clone())));
    let client = direct().build();
    for place in [
        plain.at("/"),
        plain.at("/pieces"),
        secret.secretly_at("/"),
        secret.secretly_at("/pieces"),
    ] {
        let answer = client.get(&place).send().await.unwrap();
        assert!(answer.bytes().await.unwrap() == body, "{place}");
        for room in [7, 4096, 50_000, 1 << 20] {
            let mut answer = client.get(&place).send_here().unwrap();
            let (mut all, mut some) = (Vec::new(), vec![0; room]);
            while all.len() < if room == 7 { 100_000 } else { usize::MAX } {
                match answer.read(&mut some).unwrap() {
                    0 => break,
                    count => all.extend_from_slice(&some[..count]),
                }
            }
            assert!(
                all == body[..all.len()] && (room == 7 || all.len() == body.len()),
                "{place} by {room}"
            );
        }
    }
    assert!(plain.connections() < 6 && secret.connections() < 6);
    // The other way round.
    let echo = serve_secret(|_, _, request| {
        let body = request.split_once("\r\n\r\n").unwrap().1;
        ok(&format!("{} {}", body.len(), body.ends_with("end")))
    });
    let long = "0123456789".repeat(100_000) + "end";
    let answer = client
        .post(echo.secretly_at("/"))
        .body(long)
        .send()
        .await
        .unwrap();
    assert_eq!(answer.text().await.unwrap(), "1000003 true");
}

#[async_test]
async fn only_the_server_that_was_meant_is_told_the_secret() {
    let server = serve_secret(|_, _, _| ok("a secret"));
    let client = direct().build();
    for name in ["localhost", "127.0.0.1", "localhost."] {
        let place = server.secretly_at("/").replace("localhost", name);
        let answer = client.get(&place).send().await;
        assert_eq!(answer.unwrap().text().await.unwrap(), "a secret", "{name}");
    }
    let other = server
        .secretly_at("/")
        .replace("localhost", "ip6-localhost");
    let error = client.get(&other).send().await.unwrap_err();
    assert!(error.is_connect() && !error.is_timeout(), "{error}");
    // Nobody speaks in secret there.
    let plain = serve(|_, _, _| ok("no"));
    let hasty = direct().connect_timeout(ms(100)).build();
    let error = hasty.get(plain.secretly_at("/")).send().await.unwrap_err();
    assert!(error.is_connect());
    let only = direct().https_only(true).build();
    assert!(only.get(plain.at("/")).send().await.is_err());
    assert!(only.get(server.secretly_at("/")).send().await.is_ok());
    // An answer that ends with the connection, and does not say that this is the end, may have been cut by anybody.
    let cut = serve_secret(|_, asked, _| {
        if asked == 0 {
            said("HTTP/1.1 200 OK\r\n\r\nall of it?")
        } else {
            None
        }
    });
    let mut answer = client.get(cut.secretly_at("/")).send_here().unwrap();
    let mut all = Vec::new();
    let socket_ends =
        thread::spawn(move || (answer.read_to_end(&mut all).map_err(|e| e.kind()), all));
    // (The server waits for another request. It never comes, and it goes without a word.)
    thread::sleep(ms(20));
    drop(cut);
    drop(socket_ends);
}

#[async_test]
async fn a_proxy_is_asked_in_place_of_the_server() {
    let proxy = serve(|_, _, request| match request.starts_with("CONNECT") {
        true => said("HTTP/1.1 407 No\r\n\r\n"),
        false => ok("from the proxy"),
    });
    let place = format!("http://me:pw@127.0.0.1:{}", proxy.port);
    let client = Client::builder().with(Proxies::all(&place, ".direct.example,127.0.0.0/8"));
    let answer = client
        .get("http://some.example:81/x?y")
        .send()
        .await
        .unwrap();
    assert_eq!(answer.text().await.unwrap(), "from the proxy");
    let login = base64::encode("me:pw");
    assert_eq!(
        proxy.heard(),
        format!(
            "GET http://some.example:81/x?y HTTP/1.1\r\naccept: */*\r\nproxy-authorization: Basic {login}\r\n\
             host: some.example:81\r\n\r\n"
        )
    );
    let error = client
        .get("https://some.example/x?y")
        .send()
        .await
        .unwrap_err();
    assert!(
        error.is_connect() && error.to_string().contains("407"),
        "{error}"
    );
    let asked = format!(
        "CONNECT some.example:443 HTTP/1.1\r\nHost: some.example:443\r\nProxy-Authorization: Basic {login}\r\n\r\n"
    );
    assert_eq!(proxy.heard(), asked);
    let near = serve(|_, _, _| ok("itself"));
    let answer = client.get(near.at("/")).send().await.unwrap();
    assert_eq!(answer.text().await.unwrap(), "itself");
}
/// Reads and writes between the two until one of them goes.
fn join(a: TcpStream, b: TcpStream) {
    let go = |mut from: TcpStream, mut to: TcpStream| {
        let _ = std::io::copy(&mut from, &mut to);
        let _ = to.shutdown(Shutdown::Both);
    };
    let (back, forth) = (b.try_clone().unwrap(), a.try_clone().unwrap());
    thread::spawn(move || go(back, forth));
    go(a, b);
}
#[async_test]
async fn a_secret_goes_through_a_proxy_unread() {
    let server = serve_secret(|_, _, _| ok("through"));
    let port = server.port;
    // One of each kind: both lead to the server, whatever name they are told.
    let web = TcpListener::bind("127.0.0.1:0").unwrap();
    let socks = TcpListener::bind("127.0.0.1:0").unwrap();
    let places = [
        format!("http://{}", web.local_addr().unwrap()),
        format!("socks5h://me:pw@{}", socks.local_addr().unwrap()),
    ];
    thread::spawn(move || {
        while let Ok((mut socket, _)) = web.accept() {
            assert!(hear(&mut socket)
                .unwrap()
                .starts_with("CONNECT server.example:443 "));
            socket.write_all(b"HTTP/1.1 200 Connected\r\n\r\n").unwrap();
            join(socket, TcpStream::connect(("127.0.0.1", port)).unwrap());
        }
    });
    thread::spawn(move || {
        while let Ok((mut socket, _)) = socks.accept() {
            let mut hears = |what: &[u8], says: &[u8]| {
                let mut heard = vec![0; what.len()];
                socket.read_exact(&mut heard).unwrap();
                assert_eq!(heard, what);
                socket.write_all(says).unwrap();
            };
            hears(b"\x05\x02\x00\x02", b"\x05\x02");
            hears(b"\x01\x02me\x02pw", b"\x01\x00");
            hears(
                b"\x05\x01\x00\x03\x0eserver.example\x01\xbb",
                b"\x05\x00\x00\x03\x03abc\x00\x01",
            );
            join(socket, TcpStream::connect(("127.0.0.1", port)).unwrap());
        }
    });
    for place in &places {
        let client = Client::builder().with(Proxies::all(place, ""));
        for _ in 0..2 {
            let answer = client.get("https://server.example/").send().await.unwrap();
            assert_eq!(answer.text().await.unwrap(), "through", "{place}");
        }
    }
    assert_eq!(server.connections(), 2);
}
#[test]
fn an_answer_that_says_no_can_be_an_error() {
    let server = serve(|_, _, _| {
        said("HTTP/1.1 429 Too Many Requests\r\nRetry-After: 7\r\nContent-Length: 0\r\n\r\n")
    });
    let answer = direct().build().get(server.at("/")).send_here().unwrap();
    let wait = answer.headers().get(header::RETRY_AFTER).unwrap().to_str();
    assert_eq!(
        (wait, answer.status().to_string().as_str()),
        (Ok("7"), "429 Too Many Requests")
    );
    let error = answer.error_for_status().unwrap_err();
    assert_eq!(error.status(), Some(StatusCode::TOO_MANY_REQUESTS));
    assert_eq!(error.to_string(), "HTTP 429 Too Many Requests");
}

/// Whom the tests trust.
pub(crate) fn authority() -> CertificateDer<'static> {
    CertificateDer::from(base64::decode(AUTHORITY).unwrap())
}
/// Whom the tests trust, and nobody else does: its key is gone.
const AUTHORITY: &str = "\
    MIIBYjCCAQigAwIBAgIUUgXaEn7HZojIF8EiFWraUBDMNbAwCgYIKoZIzj0EAwIwFjEUMBIGA1UEAwwLVmV5bG8gdGVz\
    dHMwIBcNMjYxMjMwMTU1NDQ1WhgPMjEyNjEyMDYxNTU0NDVaMBYxFDASBgNVBAMMC1ZleWxvIHRlc3RzMFkwEwYHKoZI\
    zj0CAQYIKoZIzj0DAQcDQgAEf5CepsyI3QBg/LoY2hew1kQFp4KMUSyMQRkD6JvN0/rkAECyQTxgzBWu8uisOJccvTeE\
    7wQ5kdKx/LhS1Td0N6MyMDAwHQYDVR0OBBYEFOniHgeoYtgORdGOysT6EEtzrPpEMA8GA1UdEwEB/wQFMAMBAf8wCgYI\
    KoZIzj0EAwIDSAAwRQIgN2PWoxaTQdJf+TEF5SaBck5vJcdYbME+1x8EvS9GWlACIQDHih1nR6W2dmbLjMDQIiM6zX8g\
    q+SEQGnAB+EvTQSRRw==";
/// What it says of the server of the tests, called localhost, server.example and 127.0.0.1.
const CERTIFICATE: &str = "\
    MIIBYzCCAQigAwIBAgIUZGZIESbaDTqX+cpBAAQYSPoJU2kwCgYIKoZIzj0EAwIwFjEUMBIGA1UEAwwLVmV5bG8gdGVz\
    dHMwIBcNMjYxMjMwMTU1NDQ1WhgPMjEyNjEyMDYxNTU0NDVaMA8xDTALBgNVBAMMBGhlcmUwWTATBgcqhkjOPQIBBggq\
    hkjOPQMBBwNCAATqmDXGnZVxnDffJONZq8xqZdyGIQ6aWTHUhESmSz71DjZr25ietz0TqKlRFnf76MQwSzAPX5WTSrTk\
    TfHYFftBozkwNzAqBgNVHREEIzAhgglsb2NhbGhvc3SCDnNlcnZlci5leGFtcGxlhwR/AAABMAkGA1UdEwQCMAAwCgYI\
    KoZIzj0EAwIDSQAwRgIhAOH74TCzP2kGWn3eECP9kzSL1Qaie4JjnGUX6R6w2fcpAiEAhRCKxbyhM44rks1yehk9R5KJ\
    sm1pmS0M4qzwMWkvmcg=";
/// That server's key.
const KEY: &str = "\
    MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQg1EByA2x91Ms9mAAkWSugUxmvjMTLUDu8jBmo5jhRDPih\
    RANCAATqmDXGnZVxnDffJONZq8xqZdyGIQ6aWTHUhESmSz71DjZr25ietz0TqKlRFnf76MQwSzAPX5WTSrTkTfHYFftB";
