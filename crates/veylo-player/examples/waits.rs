//! How long who watches a film waits for it: from Play to its first picture, and from a jump to the picture there.
//! `waits FILM [--away MS] [--line MBIT] [--from PART] [--times N] [--sound] [--tv] [--helped] [--asked]`
//!
//! The film comes from a server of this program's own that is as far away as a real one (`--away`: there and back,
//! 60 ms; a new connection costs two more of them, as TCP and TLS do, and begins slowly) over a line that is as fast (`--line`, 80 Mbit/s).
//! `--from` starts in the middle, as a film that is gone on with; `--sound` plays what it holds (on a device that is
//! none, please). `--tv` keeps what came in memory alone, as televisions do, `--helped` loads over several connections,
//! which is a setting. `--asked` names every request. What is asked for, and how much of it came before the picture,
//! says more than the time: that is the same on any machine. `--serve PORT` only plays the server, for the app.
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use veylo_base::channel::Receiver;
use veylo_player::engine::{EngineCommand, EngineConfig, EngineFrame, PlayerEngine};

/// What was waited for, how long, and what it took.
struct Wait {
    what: String,
    ms: f64,
    mib: f64,
    asked: usize,
}
struct Asked {
    at: Instant,
    what: String,
    /// The connection's number, and whether this was the first on it.
    on: usize,
    is_new: bool,
}
struct Line {
    film: PathBuf,
    size: u64,
    away: Duration,
    bytes_a_second: f64,
    /// When the line is free again.
    free: Mutex<Instant>,
    sent: AtomicU64,
    asked: Mutex<Vec<Asked>>,
}
impl Line {
    /// Waits for its turn on the line.
    fn carry(&self, bytes: usize) {
        let takes = Duration::from_secs_f64(bytes as f64 / self.bytes_a_second);
        let until = {
            let mut free = self.free.lock().unwrap();
            *free = (*free).max(Instant::now()) + takes;
            *free
        };
        std::thread::sleep(until.saturating_duration_since(Instant::now()));
        self.sent.fetch_add(bytes as u64, SeqCst);
    }
    fn serve(&self, stream: TcpStream, on: usize) -> std::io::Result<()> {
        let accepted = Instant::now();
        stream.set_nodelay(true)?;
        let mut answer = stream.try_clone()?;
        let mut words = BufReader::new(stream);
        let mut film = std::fs::File::open(&self.film)?;
        let mut is_new = true;
        // A connection begins slowly: so many bytes go with the first round, twice as many with each one after, until
        // the line is full. After a pause it begins again.
        const FIRST: usize = 10 * 1448;
        let full = (self.bytes_a_second * self.away.as_secs_f64()) as usize;
        let (mut round, mut last) = (FIRST, Instant::now());
        loop {
            let (mut range, mut is_head) = (None, false);
            let mut first = true;
            loop {
                let mut line = String::new();
                if words.read_line(&mut line)? == 0 {
                    return Ok(());
                }
                let line = line.trim();
                if line.is_empty() {
                    break;
                }
                if std::mem::take(&mut first) {
                    is_head = line.starts_with("HEAD");
                }
                if let Some(its) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                    range = Some(its.to_owned());
                }
            }
            let what = range.clone().unwrap_or_else(|| "all of it".into());
            self.asked.lock().unwrap().push(Asked {
                at: Instant::now(),
                what: if is_head {
                    "how long it is".into()
                } else {
                    what
                },
                on,
                is_new,
            });
            // (Who asks at once has two ways there and back behind it in truth.)
            let there = accepted + self.away * 2;
            std::thread::sleep(there.saturating_duration_since(Instant::now()) + self.away);
            is_new = false;
            let (from, to) = match range.as_deref().and_then(|its| its.split_once('-')) {
                Some(("", last)) => (self.size - last.parse::<u64>().unwrap_or(0), self.size - 1),
                Some((from, to)) => (
                    from.parse().unwrap_or(0),
                    to.parse::<u64>().unwrap_or(u64::MAX).min(self.size - 1),
                ),
                None => (0, self.size - 1),
            };
            let long = to + 1 - from;
            let status = match range {
                Some(_) => format!(
                    "206 Partial Content\r\nContent-Range: bytes {from}-{to}/{}",
                    self.size
                ),
                None => "200 OK".into(),
            };
            let kind = match self.film.extension().and_then(|its| its.to_str()) {
                Some("mp4") => "video/mp4",
                _ => "video/x-matroska",
            };
            write!(
                answer,
                "HTTP/1.1 {status}\r\nAccept-Ranges: bytes\r\nContent-Type: {kind}\r\nContent-Length: {long}\r\n\r\n"
            )?;
            if is_head {
                continue;
            }
            film.seek(SeekFrom::Start(from))?;
            let mut left = long;
            let mut piece = vec![0; 16 << 10];
            if last.elapsed() > Duration::from_secs(1) {
                round = FIRST;
            }
            let (mut left_over, mut round_began) = (round, Instant::now());
            while left > 0 {
                if left_over == 0 && round < full {
                    let next = round_began + self.away;
                    std::thread::sleep(next.saturating_duration_since(Instant::now()));
                    round *= 2;
                    (left_over, round_began) = (round, Instant::now());
                }
                let mut many = piece.len().min(left as usize);
                if round < full {
                    many = many.min(left_over);
                    left_over -= many;
                }
                last = Instant::now();
                std::io::Read::read_exact(&mut film, &mut piece[..many])?;
                self.carry(many);
                answer.write_all(&piece[..many])?;
                left -= many as u64;
            }
        }
    }
}

fn main() {
    let mut words = std::env::args().skip(1);
    let film = PathBuf::from(words.next().expect("which film?"));
    let (mut away, mut line, mut part, mut times, mut port) = (60., 80., 0., 1, 0.);
    let mut how = How::default();
    while let Some(word) = words.next() {
        let mut number = || -> f64 { words.next().and_then(|n| n.parse().ok()).expect("a number") };
        match word.as_str() {
            "--away" => away = number(),
            "--line" => line = number(),
            "--from" => part = number(),
            "--times" => times = number() as usize,
            "--serve" => port = number(),
            "--asked" => how.names = true,
            "--sound" => how.sounds = true,
            "--tv" => how.is_tv = true,
            "--helped" => how.is_helped = true,
            "--log" => veylo_base::log::print(veylo_base::log::Level::Debug),
            _ => panic!("{word}?"),
        }
    }
    if port > 0. {
        let _ = serve(&film, away, line, port as u16);
        loop {
            std::thread::park();
        }
    }
    let all: Vec<_> = (0..times)
        .map(|_| once(&film, away, line, part, how))
        .collect();
    for which in 0..all[0].len() {
        let mut waits: Vec<&Wait> = all.iter().filter_map(|run| run.get(which)).collect();
        waits.sort_by(|a, b| a.ms.total_cmp(&b.ms));
        let most = waits.last().map_or(0., |its| its.ms);
        let Wait {
            what,
            ms,
            mib,
            asked,
        } = waits[waits.len() / 2];
        println!("{what:<20} {ms:6.0} ms (at most {most:5.0})  {mib:6.1} MiB  {asked} asked");
    }
}
#[derive(Clone, Copy, Default)]
struct How {
    names: bool,
    sounds: bool,
    is_tv: bool,
    is_helped: bool,
}
/// The server, on this port or on any, and which it is then.
fn serve(film: &Path, away: f64, mbit: f64, port: u16) -> (Arc<Line>, u16) {
    let line = Arc::new(Line {
        film: film.to_owned(),
        size: std::fs::metadata(film).expect("the film").len(),
        away: Duration::from_secs_f64(away / 1e3),
        bytes_a_second: mbit * 1e6 / 8.,
        free: Mutex::new(Instant::now()),
        sent: AtomicU64::new(0),
        asked: Mutex::new(Vec::new()),
    });
    let listener = TcpListener::bind(("127.0.0.1", port)).expect("a port");
    let port = listener.local_addr().expect("its number").port();
    let its = Arc::clone(&line);
    std::thread::spawn(move || {
        for (number, stream) in listener.incoming().flatten().enumerate() {
            let its = Arc::clone(&its);
            std::thread::spawn(move || its.serve(stream, number));
        }
    });
    (line, port)
}
/// Opens the film and goes about in it.
fn once(film: &Path, away: f64, mbit: f64, part: f64, how: How) -> Vec<Wait> {
    let (line, port) = serve(film, away, mbit, 0);
    let name = film.file_name().and_then(|name| name.to_str());
    // (As the app opens one.)
    let config = |from: f64| EngineConfig {
        enable_audio_output: how.sounds,
        prefer_dmabuf: true,
        disk_cache_bytes: if how.is_tv { 0 } else { 256 << 20 },
        memory_cache_bytes: if how.is_tv { 96 << 20 } else { 0 },
        parallel_connections: if how.is_helped { 4 } else { 1 },
        start_lead_secs: 1.5,
        start_secs: from,
        ..EngineConfig::new(format!(
            "http://127.0.0.1:{port}/{}",
            name.unwrap_or("film")
        ))
    };
    let (mut waits, mut told) = (Vec::new(), 0);
    let mut note = |what: &str, begun: Instant, sent: u64, asked: usize| {
        let ms = begun.elapsed().as_secs_f64() * 1e3;
        let all = line.asked.lock().unwrap();
        waits.push(Wait {
            what: what.to_owned(),
            ms,
            mib: (line.sent.load(SeqCst) - sent) as f64 / f64::from(1 << 20),
            asked: all.len() - asked,
        });
        if how.names {
            println!("{what}: {ms:.0} ms");
            for its in &all[told.max(asked)..] {
                let at = its.at.saturating_duration_since(begun).as_secs_f64() * 1e3;
                let is_new = if its.is_new { ", a new one" } else { "" };
                println!(
                    "  {at:6.0} ms  {}  (connection {}{is_new})",
                    its.what, its.on
                );
            }
            told = all.len();
        }
    };
    let now = || {
        (
            Instant::now(),
            line.sent.load(SeqCst),
            line.asked.lock().unwrap().len(),
        )
    };
    let opens = |from: f64| PlayerEngine::start(config(from)).expect("it opens");

    let (begun, sent, asked) = now();
    let long;
    let handle;
    let frames;
    let mut at;
    {
        let (opened, its, _) = opens(0.);
        long = opened.state().duration_secs;
        if part > 0. {
            drop((opened, its));
            let (begun, sent, asked) = now();
            (handle, frames, _) = opens(part * long);
            note("open", begun, sent, asked);
            at = picture(&frames, part * long).expect("a picture");
            note("first picture", begun, sent, asked);
            runs(&frames, at);
            note("goes on", begun, sent, asked);
        } else {
            (handle, frames) = (opened, its);
            note("open", begun, sent, asked);
            at = picture(&frames, 0.).expect("a picture");
            note("first picture", begun, sent, asked);
            runs(&frames, at);
            note("goes on", begun, sent, asked);
        }
    }
    // How it goes on is not measured here: three seconds of it between one jump and the next.
    let plays = |from: f64| while picture(&frames, f64::NAN).is_some_and(|at| at < from + 3.) {};
    plays(at);
    for (what, to) in [
        ("10 s on", at + 13.),
        ("10 s back", at + 6.),
        ("to the middle", long * 0.5),
        ("10 s on, there", long * 0.5 + 13.),
        ("10 s back, there", long * 0.5 + 6.),
        ("to the last part", long * 0.85),
        ("back to the middle", long * 0.5),
        ("to 35 %, by the bar", long * 0.35),
        ("to 65 %, by the bar", long * 0.65),
    ] {
        // (A press on the bar goes to a key picture near there. As if this were a part of a whole film.)
        let keys = handle.still_source().filter(|_| what.ends_with("bar"));
        let to = keys
            .and_then(|keys| keys.about(to, 7200., |_| true))
            .unwrap_or(to);
        let (begun, sent, asked) = now();
        handle
            .send(EngineCommand::SeekAbsolute(to))
            .expect("it is there");
        at = picture(&frames, to).expect("a picture");
        note(what, begun, sent, asked);
        runs(&frames, at);
        note("  goes on", begun, sent, asked);
        plays(at);
    }
    let again = handle.diagnostics().rebuffer;
    if again.count > 0 {
        println!(
            "stood still {} times, {} ms in all",
            again.count, again.total_ms
        );
    }
    waits
}
/// The next picture that is near this place (or anywhere), and where it is.
fn picture(frames: &Receiver<EngineFrame>, near: f64) -> Option<f64> {
    let until = Instant::now() + Duration::from_secs(20);
    while let Ok(frame) = frames.recv_deadline(until) {
        if near.is_nan() || (frame.pts_secs() - near).abs() < 1.5 {
            return Some(frame.pts_secs());
        }
    }
    None
}
/// Until the film moves from there.
fn runs(frames: &Receiver<EngineFrame>, from: f64) {
    while picture(frames, f64::NAN).is_some_and(|at| at < from + 0.2) {}
}
