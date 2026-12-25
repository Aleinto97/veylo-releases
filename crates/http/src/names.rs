//! Finding a host's address where the system's own way may be stuck.
//!
//! An LG answers its apps' name lookups through a service of its own, on the set. After a restart
//! that was seen to answer nobody for minutes, with the network up and the router's name server
//! answering at once: no app reached anything. So there ([`ask_the_router_too`]) a lookup the
//! system leaves unanswered goes to the router as well, which is where the set was told to ask.
//! Everywhere else the system's lookup is the only one.

use std::collections::HashMap;
use std::future::Future;
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

/// The system gets this long before the router is asked too...
const PATIENCE: Duration = Duration::from_millis(2500);
/// ...and this long in all.
const SYSTEM_LIMIT: Duration = Duration::from_secs(12);
/// One question to a name server.
const ASK_LIMIT: Duration = Duration::from_millis(1500);
/// After it was stuck once, the router is asked first for this long.
const STUCK_FOR: Duration = Duration::from_secs(120);
/// An answer of the router's is good for this long at most.
const KEEP: Duration = Duration::from_secs(300);

static ROUTER_TOO: AtomicBool = AtomicBool::new(false);

/// From now on clients ask the router when the system does not answer. Before the first client.
pub fn ask_the_router_too() {
    ROUTER_TOO.store(true, Ordering::Release);
}

/// What clients look names up with; `None`: as the system does.
pub(crate) fn resolver() -> Option<Arc<impl Resolve>> {
    ROUTER_TOO.load(Ordering::Acquire).then(|| Arc::new(Lookup))
}

struct Lookup;

impl Resolve for Lookup {
    fn resolve(&self, name: Name) -> Resolving {
        let later = Later::default();
        let slot = later.clone();
        let host = name.as_str().to_owned();
        // The system's call blocks: on a thread of its own, as every client here does it.
        let spawned = std::thread::Builder::new()
            .name("veylo-names".into())
            .spawn(move || slot.set(look_up(&host)));
        if let Err(e) = spawned {
            later.set(Err(e));
        }
        Box::pin(async move {
            let found = later.await?;
            let addresses = found.into_iter().map(|ip| SocketAddr::new(ip, 0));
            Ok(Box::new(addresses.collect::<Vec<_>>().into_iter()) as Addrs)
        })
    }
}

type Found = io::Result<Vec<IpAddr>>;

/// A result that comes from another thread.
#[derive(Clone, Default)]
struct Later(Arc<Mutex<(Option<Found>, Option<Waker>)>>);

impl Later {
    fn set(&self, found: Found) {
        let mut slot = lock(&self.0);
        slot.0 = Some(found);
        if let Some(waker) = slot.1.take() {
            waker.wake();
        }
    }
}

impl Future for Later {
    type Output = Found;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Found> {
        let mut slot = lock(&self.0);
        match slot.0.take() {
            Some(found) => Poll::Ready(found),
            None => {
                slot.1 = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// What the router said lately, and since when the system's lookup is known to be stuck.
#[derive(Default)]
struct Known {
    names: HashMap<String, (Vec<IpAddr>, Instant)>,
    stuck: Option<Instant>,
}

static KNOWN: Mutex<Option<Known>> = Mutex::new(None);

fn look_up(host: &str) -> Found {
    let system = |host: &str| -> Found {
        let found = (host, 0).to_socket_addrs()?;
        Ok(found.map(|a| a.ip()).collect())
    };
    let routes = std::fs::read_to_string("/proc/net/route").unwrap_or_default();
    let servers: Vec<SocketAddr> = gateways(&routes)
        .into_iter()
        .map(|ip| SocketAddr::new(ip.into(), 53))
        .collect();
    look_up_with(host, system, &servers, &KNOWN, PATIENCE)
}

fn look_up_with(
    host: &str,
    system: impl FnOnce(&str) -> Found + Send + 'static,
    servers: &[SocketAddr],
    known: &Mutex<Option<Known>>,
    patience: Duration,
) -> Found {
    let router = || -> Option<Vec<IpAddr>> {
        // A name on the home network, or an address, is not for a name server.
        if !host.contains('.') || host.parse::<IpAddr>().is_ok() {
            return None;
        }
        if let Some((found, until)) = lock(known).get_or_insert_default().names.get(host) {
            if Instant::now() < *until {
                return Some(found.clone());
            }
        }
        let (found, keep) = servers.iter().find_map(|s| ask(*s, host))?;
        let mut known = lock(known);
        let names = &mut known.get_or_insert_default().names;
        if names.len() >= 512 {
            names.clear();
        }
        names.insert(host.to_owned(), (found.clone(), Instant::now() + keep));
        Some(found)
    };
    let stuck = |now: Option<Instant>| lock(known).get_or_insert_default().stuck = now;
    let was_stuck = lock(known)
        .get_or_insert_default()
        .stuck
        .is_some_and(|since| since.elapsed() < STUCK_FOR);
    if was_stuck {
        if let Some(found) = router() {
            return Ok(found);
        }
    }
    let (tx, rx) = mpsc::channel();
    let name = host.to_owned();
    let began = Instant::now();
    std::thread::Builder::new()
        .name("veylo-names".into())
        .spawn(move || tx.send(system(&name)))?;
    let mut last = io::Error::new(io::ErrorKind::TimedOut, "no name server answers");
    match rx.recv_timeout(patience) {
        Ok(Ok(found)) if !found.is_empty() => {
            stuck(None);
            return Ok(found);
        }
        // (It gave up, or does not know the name.)
        Ok(Ok(_)) | Err(RecvTimeoutError::Disconnected) => {}
        Ok(Err(e)) => last = e,
        Err(RecvTimeoutError::Timeout) => {
            if let Some(found) = router() {
                if !was_stuck {
                    eprintln!("names: the system does not answer, the router does");
                }
                stuck(Some(Instant::now()));
                return Ok(found);
            }
            // Neither: the network is only just coming up, or gone.
            let left = SYSTEM_LIMIT.saturating_sub(began.elapsed());
            return match rx.recv_timeout(left) {
                Ok(found) => found,
                Err(_) => Err(last),
            };
        }
    }
    router().ok_or(last)
}

/// The addresses of the routers in Linux's `/proc/net/route`.
fn gateways(routes: &str) -> Vec<Ipv4Addr> {
    let mut found: Vec<(u32, Ipv4Addr)> = Vec::new();
    for line in routes.lines().skip(1) {
        let f: Vec<&str> = line.split_whitespace().collect();
        let (Some(&"00000000"), Some(gateway), metric) = (f.get(1), f.get(2), f.get(6)) else {
            continue;
        };
        let Ok(raw) = u32::from_str_radix(gateway, 16) else {
            continue;
        };
        // In the machine's own byte order, as it was in memory.
        let ip = Ipv4Addr::from(raw.to_ne_bytes());
        let metric = metric.and_then(|m| m.parse().ok()).unwrap_or(0);
        if !ip.is_unspecified() && !found.iter().any(|(_, known)| *known == ip) {
            found.push((metric, ip));
        }
    }
    found.sort_by_key(|(metric, _)| *metric);
    found.into_iter().map(|(_, ip)| ip).collect()
}

const A: u16 = 1;
const AAAA: u16 = 28;

/// Asks one name server for `host`'s addresses, and how long they are good for.
fn ask(server: SocketAddr, host: &str) -> Option<(Vec<IpAddr>, Duration)> {
    [A, AAAA].into_iter().find_map(|kind| {
        let id = std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish() as u16;
        let question = question(id, host, kind)?;
        let any: IpAddr = if server.is_ipv4() {
            Ipv4Addr::UNSPECIFIED.into()
        } else {
            Ipv6Addr::UNSPECIFIED.into()
        };
        let socket = UdpSocket::bind((any, 0)).ok()?;
        // Connected: nobody else's packets come in.
        socket.connect(server).ok()?;
        let until = Instant::now() + ASK_LIMIT;
        socket.send(&question).ok()?;
        let mut buf = [0; 1500];
        loop {
            let left = until.checked_duration_since(Instant::now())?;
            socket
                .set_read_timeout(Some(left.max(Duration::from_millis(1))))
                .ok()?;
            let n = socket.recv(&mut buf).ok()?;
            if let Some(answer) = answer(&buf[..n], id, kind) {
                return answer;
            }
        }
    })
}

/// The packet that asks for `host`'s records of `kind`.
fn question(id: u16, host: &str, kind: u16) -> Option<Vec<u8>> {
    let mut p = id.to_be_bytes().to_vec();
    // A plain question, to be followed up by the server; one of them.
    p.extend([1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in host.trim_end_matches('.').split('.') {
        let n = u8::try_from(label.len())
            .ok()
            .filter(|n| (1..=63).contains(n))?;
        p.push(n);
        p.extend(label.as_bytes());
    }
    p.push(0);
    p.extend(kind.to_be_bytes());
    p.extend([0, 1]);
    Some(p)
}

/// The addresses in the answer to question `id`. `None`: this is not it. `Some(None)`: it is, and
/// there are none.
#[allow(clippy::option_option)]
fn answer(p: &[u8], id: u16, kind: u16) -> Option<Option<(Vec<IpAddr>, Duration)>> {
    let word = |at: usize| Some(u16::from_be_bytes(p.get(at..at + 2)?.try_into().ok()?));
    if word(0)? != id || p.get(2)? & 0x80 == 0 {
        return None;
    }
    let read = || -> Option<(Vec<IpAddr>, Duration)> {
        if p.get(3)? & 0x0f != 0 {
            return None;
        }
        // Past a name: its labels, or the pointer that ends them.
        let past_name = |mut at: usize| loop {
            match *p.get(at)? {
                0 => return Some(at + 1),
                n if n & 0xc0 == 0xc0 => return Some(at + 2),
                n => at += usize::from(n) + 1,
            }
        };
        let mut at = 12;
        for _ in 0..word(4)? {
            at = past_name(at)? + 4;
        }
        let (mut found, mut keep) = (Vec::new(), KEEP);
        for _ in 0..word(6)? {
            at = past_name(at)?;
            let (of, ttl) = (word(at)?, p.get(at + 4..at + 8)?);
            let ttl = u32::from_be_bytes(ttl.try_into().ok()?);
            let data = p.get(at + 10..at + 10 + usize::from(word(at + 8)?))?;
            at += 10 + data.len();
            // (The others are the names it goes by.)
            if of != kind {
                continue;
            }
            found.push(match *data {
                [a, b, c, d] => Ipv4Addr::new(a, b, c, d).into(),
                _ => <[u8; 16]>::try_from(data).ok()?.into(),
            });
            keep = keep.min(Duration::from_secs(ttl.max(10).into()));
        }
        (!found.is_empty()).then_some((found, keep))
    };
    Some(read())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    const HOST: &str = "v3-cinemeta.strem.io";

    /// A name server that knows [`HOST`], by another name; what it was asked.
    fn server() -> (SocketAddr, Arc<AtomicUsize>) {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let at = socket.local_addr().unwrap();
        let asked = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&asked);
        std::thread::spawn(move || {
            let mut buf = [0; 512];
            while let Ok((n, from)) = socket.recv_from(&mut buf) {
                count.fetch_add(1, Ordering::AcqRel);
                let q = &buf[..n];
                let mut a = q.to_vec();
                (a[2], a[3]) = (0x81, 0x80);
                if q[12..].starts_with(b"\x0bv3-cinemeta\x05strem\x02io\0\0\x01") {
                    a[7] = 3;
                    // It goes by another name, which has two addresses.
                    a.extend([0xc0, 12, 0, 5, 0, 1, 0, 0, 0, 60, 0, 6, 3]);
                    a.extend(b"cdn\xc0\x18");
                    for last in [106, 107] {
                        a.extend([0xc0, 50, 0, 1, 0, 1, 0, 0, 0, 90, 0, 4, 104, 17, 89, last]);
                    }
                } else {
                    a[3] = 0x83;
                }
                // Somebody else's answer first.
                let mut other = a.clone();
                other[0] ^= 1;
                socket.send_to(&other, from).unwrap();
                socket.send_to(&a, from).unwrap();
            }
        });
        (at, asked)
    }

    fn addresses() -> Vec<IpAddr> {
        vec![
            "104.17.89.106".parse().unwrap(),
            "104.17.89.107".parse().unwrap(),
        ]
    }

    #[test]
    fn a_name_server_is_asked_and_understood() {
        let (at, _) = server();
        let (found, keep) = ask(at, HOST).unwrap();
        assert_eq!(found, addresses());
        assert_eq!(
            keep,
            Duration::from_secs(90),
            "the shortest of the addresses"
        );
        assert_eq!(ask(at, "nowhere.example"), None);
        assert_eq!(question(1, "a..b", A), None);
        // Cut anywhere, it is refused and nothing worse.
        let whole = {
            let mut p = question(7, HOST, A).unwrap();
            (p[2], p[7]) = (0x81, 1);
            p.extend([0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 1, 2, 3, 4]);
            p
        };
        assert!(answer(&whole, 7, A).unwrap().is_some());
        for n in 0..whole.len() {
            assert!(!matches!(answer(&whole[..n], 7, A), Some(Some(_))), "{n}");
        }
    }

    #[test]
    fn a_stuck_system_is_passed_by() {
        let (at, asked) = server();
        let known = Mutex::new(None);
        let patience = Duration::from_millis(60);
        let stuck = |_: &str| -> Found {
            std::thread::sleep(Duration::from_secs(30));
            unreachable!("nobody waits for it")
        };
        let began = Instant::now();
        let found = look_up_with(HOST, stuck, &[at], &known, patience).unwrap();
        assert_eq!(found, addresses());
        // From now on the router first; what it said is kept.
        let never = |_: &str| -> Found { panic!("not asked") };
        assert_eq!(
            look_up_with(HOST, never, &[at], &known, patience).unwrap(),
            addresses()
        );
        assert!(began.elapsed() < Duration::from_secs(10));
        assert_eq!(asked.load(Ordering::Acquire), 1);
        // A name it does not know: the system after all.
        let home = |_: &str| -> Found { Ok(vec!["192.0.2.9".parse().unwrap()]) };
        let nas = look_up_with("nas.lan", home, &[at], &known, patience).unwrap();
        assert_eq!(nas, home("").unwrap());
        assert!(
            lock(&known).as_ref().unwrap().stuck.is_none(),
            "it answers again"
        );
    }

    #[test]
    fn a_system_that_answers_is_the_only_one_asked() {
        let (at, asked) = server();
        let known = Mutex::new(None);
        let patience = Duration::from_secs(5);
        let one: IpAddr = "198.51.100.1".parse().unwrap();
        let answers = move |_: &str| -> Found { Ok(vec![one]) };
        assert_eq!(
            look_up_with(HOST, answers, &[at], &known, patience).unwrap(),
            [one]
        );
        assert_eq!(asked.load(Ordering::Acquire), 0);
        // It says no, and the router too; then what the system said counts.
        let no = |_: &str| -> Found { Err(io::Error::other("Name or service not known")) };
        let e = look_up_with("nowhere.example", no, &[at], &known, patience).unwrap_err();
        assert!(e.to_string().contains("not known"));
        // Names of the home and addresses go to nobody else.
        assert!(look_up_with("nas", no, &[at], &known, patience).is_err());
        assert!(look_up_with("198.51.100.7", no, &[at], &known, patience).is_err());
        assert_eq!(
            asked.load(Ordering::Acquire),
            2,
            "for the one name, its two kinds"
        );
    }

    #[test]
    fn the_router_is_where_the_default_route_goes() {
        let lan = u32::from_ne_bytes([192, 0, 2, 1]);
        let wifi = u32::from_ne_bytes([198, 51, 100, 1]);
        let table = format!(
            "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\n\
             wlan0\t00000000\t{wifi:08X}\t0003\t0\t0\t600\t00000000\n\
             eth0\t00000000\t{lan:08X}\t0003\t0\t0\t100\t00000000\n\
             eth0\t0001A8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\n"
        );
        assert_eq!(
            gateways(&table),
            [Ipv4Addr::new(192, 0, 2, 1), Ipv4Addr::new(198, 51, 100, 1)]
        );
        assert!(gateways("").is_empty() && gateways("x\ny z\n").is_empty());
    }
}
