//! Streams made up segment by segment, on a server that changes its lists.

use std::sync::atomic::Ordering;

use super::*;
use crate::demux::hls;
use crate::demux::ts::test_mux::*;
use crate::io::test_server::{ServerOptions, TestServer};
use crate::io::HttpConfig;

const VIDEO: u16 = 0x100;
const AUDIO: u16 = 0x101;
/// Pictures of a second.
const FPS: u64 = 25;
/// How long a frame of the sound plays.
const FRAME: f64 = 1024.0 / 48_000.0;

#[derive(Clone, Copy, PartialEq)]
enum Tracks {
    Both,
    Picture,
    Sound,
}

/// A bare AAC frame that holds `mark`.
fn adts(mark: u8) -> Vec<u8> {
    let len = 7 + 20;
    let mut f = vec![
        0xFF,
        0xF1,
        0x4C,
        0x80,
        (len >> 3) as u8,
        ((len & 7) << 5) as u8 | 0x1F,
        0xFC,
    ];
    f.extend([mark; 20]);
    f
}

fn tables(tracks: Tracks) -> Vec<u8> {
    let mut streams = Vec::new();
    if tracks != Tracks::Sound {
        streams.push((0x1B, VIDEO, Vec::new()));
    }
    if tracks != Tracks::Picture {
        streams.push((0x0F, AUDIO, Vec::new()));
    }
    let clock = if tracks == Tracks::Sound {
        AUDIO
    } else {
        VIDEO
    };
    let mut m = Muxer::new();
    m.psi(0, &pat(0x1000));
    m.psi(0x1000, &pmt(clock, &streams));
    m.out
}

/// The pictures and the sound of a segment of `secs` seconds that begins at
/// `at` on the sender's clock, a key picture first and every second. Every
/// payload holds `mark`.
fn media(at: f64, secs: f64, mark: u8, tracks: Tracks) -> Vec<u8> {
    let raw = |t: f64| ((at + t) * 90_000.0).round() as u64 & 0x1_FFFF_FFFF;
    let mut units: Vec<(f64, u16, Vec<u8>)> = Vec::new();
    if tracks != Tracks::Sound {
        for i in 0..(secs * FPS as f64).round() as u64 {
            let t = i as f64 / FPS as f64;
            let nal = if i % FPS == 0 { 0x65 } else { 0x41 };
            let au = [
                0, 0, 0, 1, 9, 0xF0, 0, 0, 0, 1, nal, 0x88, mark, i as u8, 0x80,
            ];
            units.push((t, VIDEO, pes(0xE0, Some(raw(t)), None, &au, false)));
        }
    }
    if tracks != Tracks::Picture {
        // (Its frames lie where those of the whole stream do.)
        let mut n = (at / FRAME - 1e-6).ceil();
        while n * FRAME < at + secs - 1e-6 {
            let t = n * FRAME - at;
            units.push((t, AUDIO, pes(0xC0, Some(raw(t)), None, &adts(mark), true)));
            n += 1.0;
        }
    }
    units.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut m = Muxer::new();
    for (t, pid, unit) in units {
        if pid == VIDEO || tracks == Tracks::Sound {
            m.data_with_pcr(pid, &unit, raw(t), false);
        } else {
            m.data(pid, &unit);
        }
    }
    m.out
}

fn segment(at: f64, secs: f64, mark: u8, tracks: Tracks) -> Vec<u8> {
    [tables(tracks), media(at, secs, mark, tracks)].concat()
}

/// `count` segments of a second each, `/<name><n>.ts`, from 100 s on.
fn seconds(name: &str, count: u8, tracks: Tracks) -> Vec<(String, Vec<u8>)> {
    let one = |n: u8| {
        let at = 100.0 + f64::from(n);
        (format!("/{name}{n}.ts"), segment(at, 1.0, n, tracks))
    };
    (0..count).map(one).collect()
}

fn server(files: Vec<(String, Vec<u8>)>, options: ServerOptions) -> TestServer {
    let files = files.iter().map(|(p, d)| (p.as_str(), d.clone())).collect();
    TestServer::start(files, options)
}

/// A list of segments of a second, `from..to`.
fn list(name: &str, from: usize, to: usize) -> String {
    let mut text = format!("#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:{from}\n");
    for n in from..to {
        text.push_str(&format!("#EXTINF:1,\n{name}{n}.ts\n"));
    }
    text
}

fn config(stream: StreamHints) -> HttpConfig {
    HttpConfig {
        stream: StreamHints {
            line_bps: Some(1e9),
            ..stream
        },
        ..HttpConfig::default()
    }
}

fn open(server: &TestServer, path: &str) -> SegmentedDemuxer {
    hls::open_url(&server.url(path), &config(StreamHints::default())).unwrap()
}

fn rest(d: &mut SegmentedDemuxer) -> Vec<Packet> {
    std::iter::from_fn(|| d.next_packet().unwrap()).collect()
}

/// The mark of the segment a packet is from.
fn mark(p: &Packet) -> u8 {
    match p.kind {
        TrackKind::Video => p.data[p.data.len() - 3],
        _ => *p.data.last().unwrap(),
    }
}

/// Reads until a packet of segment `m` came: all up to it.
fn read_to(d: &mut SegmentedDemuxer, m: u8) -> Vec<Packet> {
    let mut all = Vec::new();
    loop {
        let p = d.next_packet().unwrap().expect("more");
        let there = mark(&p) == m;
        all.push(p);
        if there {
            return all;
        }
    }
}

fn marks(all: &[Packet]) -> Vec<u8> {
    let mut m: Vec<u8> = all.iter().map(mark).collect();
    m.dedup();
    m.sort_unstable();
    m.dedup();
    m
}

fn of(all: &[Packet], kind: TrackKind) -> Vec<&Packet> {
    all.iter().filter(|p| p.kind == kind).collect()
}

/// Times go on by one picture, and one frame of the sound, at a time.
fn check_even(all: &[Packet], pictures: usize) {
    let video = of(all, TrackKind::Video);
    assert_eq!(video.len(), pictures);
    for w in video.windows(2) {
        let step = w[1].pts_secs - w[0].pts_secs;
        assert!(
            (step - 0.04).abs() < 1e-3,
            "{} to {}",
            w[0].pts_secs,
            w[1].pts_secs
        );
    }
    for w in of(all, TrackKind::Audio).windows(2) {
        let step = w[1].pts_secs - w[0].pts_secs;
        assert!(
            (step - FRAME).abs() < 1e-3,
            "sound: {} to {}",
            w[0].pts_secs,
            w[1].pts_secs
        );
    }
}

fn wait_for(what: &str, mut there: impl FnMut() -> bool) {
    let began = Instant::now();
    while !there() {
        assert!(began.elapsed() < Duration::from_secs(20), "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Of a live channel the next segment is on its way before it is due: its
/// list is loaded again while the last one it had is played.
#[test]
fn a_live_channel_is_loaded_ahead_of_its_viewer() {
    let server = server(seconds("s", 8, Tracks::Both), ServerOptions::default());
    server.put("/live.m3u8", Some(list("s", 0, 3).into_bytes()));
    let mut d = open(&server, "/live.m3u8");
    assert!(d.is_live() && d.info().duration_secs == 0.0);
    assert_eq!((d.begins_at(), d.live_end()), (0.0, Some(3.0)));
    server.put("/live.m3u8", Some(list("s", 0, 5).into_bytes()));
    // Nobody has read anything yet.
    wait_for("the new segments are loaded", || {
        server.asked("/s4.ts") == 1
    });
    assert!(server.asked("/live.m3u8") >= 2);
    wait_for("and here", || d.main.lane.loader.news() >= 6);
    server.state.hang.store(true, Ordering::SeqCst);
    let mut all = read_to(&mut d, 4);
    assert_eq!(d.live_end(), Some(5.0));
    server.state.hang.store(false, Ordering::SeqCst);
    server.put(
        "/live.m3u8",
        Some((list("s", 2, 8) + "#EXT-X-ENDLIST\n").into_bytes()),
    );
    all.extend(rest(&mut d));
    assert_eq!(marks(&all), (0..8).collect::<Vec<u8>>());
    check_even(&all, 200);
    for n in 0..8 {
        assert_eq!(server.asked(&format!("/s{n}.ts")), 1, "{n}");
    }
}

/// The sender's clock minus the film's, by the mark of a packet of
/// [`seconds`] and its place in there.
fn clock_offset(all: &[Packet], kind: TrackKind) -> Vec<f64> {
    let mut offsets = Vec::new();
    for m in marks(all) {
        let first = of(all, kind).into_iter().find(|p| mark(p) == m);
        let Some(first) = first else { continue };
        let at = 100.0 + f64::from(m);
        let raw = match kind {
            TrackKind::Audio => (at / FRAME - 1e-6).ceil() * FRAME,
            _ => at,
        };
        offsets.push(raw - first.pts_secs);
    }
    offsets
}

/// A pause longer than the list of a channel is: picture and separate sound
/// go on together, though their lists do not end alike.
#[test]
fn picture_and_sound_stay_together_over_a_jump() {
    let mut files = seconds("v", 60, Tracks::Picture);
    files.extend(seconds("a", 60, Tracks::Sound));
    let master = "#EXTM3U\n\
        #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"x\",DEFAULT=YES,URI=\"a.m3u8\"\n\
        #EXT-X-STREAM-INF:BANDWIDTH=1000,AUDIO=\"a\"\nv.m3u8\n";
    files.push(("/m.m3u8".into(), master.into()));
    // The sound's list is a segment further on, or both are alike, or only
    // the sound's list ended a segment sooner before.
    for (known, v, a) in [
        (3, (40, 46), (41, 47)),
        (3, (40, 46), (40, 46)),
        (4, (4, 9), (4, 9)),
    ] {
        let server = server(files.clone(), ServerOptions::default());
        server.put("/v.m3u8", Some(list("v", 0, known).into_bytes()));
        server.put("/a.m3u8", Some(list("a", 0, 3).into_bytes()));
        let mut d = open(&server, "/m.m3u8");
        let before = read_to(&mut d, 2);
        assert!((clock_offset(&before, TrackKind::Video)[0] - 100.0).abs() < 1e-3);
        let ended = |l: String| Some((l + "#EXT-X-ENDLIST\n").into_bytes());
        server.put("/v.m3u8", ended(list("v", v.0, v.1)));
        server.put("/a.m3u8", ended(list("a", a.0, a.1)));
        let mut after = rest(&mut d);
        after.retain(|p| mark(p) as usize > known - 1);
        let video = clock_offset(&after, TrackKind::Video);
        let audio = clock_offset(&after, TrackKind::Audio);
        assert!(!video.is_empty() && !audio.is_empty(), "{v:?} {a:?}");
        for offset in video.iter().chain(&audio) {
            assert!(
                (offset - video[0]).abs() < 1e-3,
                "{v:?} {a:?}: {video:?} {audio:?}"
            );
        }
        // The film's time goes on where it was.
        let first = of(&after, TrackKind::Video)[0].pts_secs;
        assert!((2.9..=7.1).contains(&first), "{first}");
    }
}

/// Two qualities cut at different places: what was heard is not heard again.
#[test]
fn a_change_between_uneven_cuts_repeats_nothing() {
    for lengths in [5.0, 6.0] {
        let mut files = Vec::new();
        for n in 0..5u8 {
            let at = f64::from(n) * 4.0;
            files.push((
                format!("/hi{n}.ts"),
                segment(50.0 + at, 4.0, n, Tracks::Both),
            ));
        }
        let count = (20.0_f64 / lengths).ceil() as u8;
        for n in 0..count {
            let at = f64::from(n) * lengths;
            let secs = (20.0 - at).min(lengths);
            files.push((
                format!("/lo{n}.ts"),
                segment(50.0 + at, secs, 100 + n, Tracks::Both),
            ));
        }
        let list = |name: &str, count: u8, secs: f64| {
            let mut text = format!("#EXTM3U\n#EXT-X-TARGETDURATION:{secs}\n");
            for n in 0..count {
                let secs = (20.0 - f64::from(n) * secs).min(secs);
                text.push_str(&format!("#EXTINF:{secs},\n{name}{n}.ts\n"));
            }
            (text + "#EXT-X-ENDLIST\n").into_bytes()
        };
        files.push(("/hi.m3u8".into(), list("hi", 5, 4.0)));
        files.push(("/lo.m3u8".into(), list("lo", count, lengths)));
        let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=900000\nhi.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=300000\nlo.m3u8\n";
        files.push(("/m.m3u8".into(), master.into()));
        let server = server(files, ServerOptions::default());
        let small = HttpConfig {
            block_size: 1024,
            max_cached_blocks: 1,
            ..config(StreamHints::default())
        };
        let mut d = hls::open_url(&server.url("/m.m3u8"), &small).unwrap();
        d.settle();
        d.pin_throughput(Some(500_000.0));
        let next = || {
            d.settle();
            d.next_packet().unwrap()
        };
        let all: Vec<Packet> = std::iter::from_fn(next).collect();
        assert_eq!(d.variant_switches(), 1);
        let audio = of(&all, TrackKind::Audio);
        for w in audio.windows(2) {
            let step = w[1].pts_secs - w[0].pts_secs;
            assert!(
                (step - FRAME).abs() < 1e-3,
                "{} to {}",
                w[0].pts_secs,
                w[1].pts_secs
            );
        }
        assert!((audio.last().unwrap().pts_secs - 19.98).abs() < 0.03);
        // Every picture is there, those of the overlap to build on.
        let mut seen = [false; 500];
        for p in of(&all, TrackKind::Video) {
            seen[(p.pts_secs * 25.0).round() as usize] = true;
        }
        assert!(seen.iter().all(|s| *s));
        if lengths == 6.0 {
            // Both have a cut at 12 s: there it is.
            assert_eq!(of(&all, TrackKind::Video).len(), 500);
        }
    }
}

/// A segment that is gone, and one that the list says is: the film goes on
/// after them, with a hole.
#[test]
fn a_missing_segment_does_not_end_the_film() {
    let mut files = seconds("s", 8, Tracks::Both);
    files.retain(|f| f.0 != "/s2.ts");
    let text = list("s", 0, 8).replace("s5.ts", "#EXT-X-GAP\ns5.ts") + "#EXT-X-ENDLIST\n";
    files.push(("/f.m3u8".into(), text.into_bytes()));
    let server = server(files, ServerOptions::default());
    let mut d = open(&server, "/f.m3u8");
    let all = rest(&mut d);
    assert_eq!(marks(&all), [0, 1, 3, 4, 6, 7]);
    assert!(clock_offset(&all, TrackKind::Video)
        .iter()
        .all(|o| (o - 100.0).abs() < 1e-3));
    assert_eq!(server.asked("/s5.ts"), 0);
    // A jump right into it lands on the next one.
    d.seek(2.5).unwrap();
    assert_eq!(mark(&d.next_packet().unwrap().unwrap()), 3);
    // All of them gone (an expired link) is an error, and soon.
    for n in 3..8 {
        server.put(&format!("/s{n}.ts"), None);
    }
    let mut d = open(&server, "/f.m3u8");
    let e = loop {
        match d.next_packet() {
            Ok(p) => assert!(p.is_some(), "it does not just end"),
            Err(e) => break e,
        }
    };
    assert_eq!(http_status(&e), Some(404), "{e}");
}

/// The best quality is gone, or a segment of it: the others are there.
#[test]
fn a_dead_quality_gives_way_to_the_next() {
    let mut files = seconds("hi", 5, Tracks::Both);
    files.extend(seconds("lo", 5, Tracks::Both));
    for name in ["hi", "lo"] {
        let text = list(name, 0, 5) + "#EXT-X-ENDLIST\n";
        files.push((format!("/{name}.m3u8"), text.into_bytes()));
    }
    let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=9000000\nhi.m3u8\n\
        #EXT-X-STREAM-INF:BANDWIDTH=3000000\nlo.m3u8\n";
    files.push(("/m.m3u8".into(), master.into()));
    let server = server(files, ServerOptions::default());
    server.put("/hi3.ts", None);
    let mut d = open(&server, "/m.m3u8");
    assert_eq!(d.variant_bandwidth(), Some(9_000_000));
    let all = rest(&mut d);
    check_even(&all, 125);
    assert_eq!(d.variant_bandwidth(), Some(3_000_000), "it had the fourth");
    for gone in ["/hi0.ts", "/hi.m3u8"] {
        server.put(gone, None);
        let mut d = open(&server, "/m.m3u8");
        assert_eq!(d.variant_bandwidth(), Some(3_000_000), "{gone}");
        check_even(&rest(&mut d), 125);
    }
}

/// Pieces that were made one by one, each with a clock that begins at the
/// same place, and nothing in the list says so.
#[test]
fn a_clock_that_starts_over_is_followed() {
    let mut files: Vec<(String, Vec<u8>)> = (0..4)
        .map(|n| (format!("/s{n}.ts"), segment(10.0, 12.0, n, Tracks::Both)))
        .collect();
    let mut text = "#EXTM3U\n#EXT-X-TARGETDURATION:12\n".to_string();
    for n in 0..4 {
        text.push_str(&format!("#EXTINF:12,\ns{n}.ts\n"));
    }
    files.push(("/f.m3u8".into(), (text + "#EXT-X-ENDLIST\n").into_bytes()));
    let server = server(files, ServerOptions::default());
    let mut d = open(&server, "/f.m3u8");
    let all = rest(&mut d);
    let video = of(&all, TrackKind::Video);
    assert_eq!(video.len(), 1200);
    for w in video.windows(2) {
        let step = w[1].pts_secs - w[0].pts_secs;
        assert!(
            (step - 0.04).abs() < 0.03,
            "{} to {}",
            w[0].pts_secs,
            w[1].pts_secs
        );
    }
    d.seek(30.0).unwrap();
    let p = d.next_packet().unwrap().unwrap();
    assert!((29.0..=30.0).contains(&p.pts_secs), "{}", p.pts_secs);
    assert_eq!(mark(&p), 2);
}

/// Lengths rounded to whole seconds are seconds off after an hour: a jump
/// goes by what the segments say themselves.
#[test]
fn a_jump_does_not_land_after_its_place() {
    let secs = 1.04;
    let mut files: Vec<(String, Vec<u8>)> = (0..100u8)
        .map(|n| {
            let at = 10.0 + f64::from(n) * secs;
            (format!("/s{n}.ts"), segment(at, secs, n, Tracks::Picture))
        })
        .collect();
    files.push((
        "/f.m3u8".into(),
        (list("s", 0, 100) + "#EXT-X-ENDLIST\n").into_bytes(),
    ));
    let server = server(files, ServerOptions::default());
    let mut d = open(&server, "/f.m3u8");
    // (The first segments tell where the run begins.)
    d.next_packet().unwrap();
    for target in [80.0, 20.0, 99.0, 50.0] {
        d.seek(target).unwrap();
        let p = d.next_packet().unwrap().unwrap();
        assert!(p.is_keyframe);
        assert!(
            (target - 1.05..=target).contains(&p.pts_secs),
            "{target}: {}",
            p.pts_secs
        );
        assert_eq!(mark(&p), (target / secs) as u8, "{target}");
    }
}

/// What a channel lists before its edge can be gone back to, and a film that
/// is still being written begins at its beginning.
#[test]
fn all_that_a_live_list_has_is_within_reach() {
    let server = server(seconds("s", 30, Tracks::Both), ServerOptions::default());
    server.put("/live.m3u8", Some(list("s", 0, 20).into_bytes()));
    let mut d = open(&server, "/live.m3u8");
    assert_eq!(
        (d.begins_at(), d.live_begin(), d.live_end()),
        (17.0, Some(1.0), Some(20.0))
    );
    assert_eq!(mark(&d.next_packet().unwrap().unwrap()), 17);
    d.seek(d.live_begin().unwrap()).unwrap();
    let pictures = |p: &Packet| p.kind == TrackKind::Video;
    let p = std::iter::from_fn(|| d.next_packet().unwrap())
        .find(pictures)
        .unwrap();
    assert_eq!((mark(&p), p.pts_secs), (1, 1.0));
    // A place in the list that asks to be the start.
    let start = |at: &str| {
        let tag = format!("#EXTM3U\n#EXT-X-START:TIME-OFFSET={at}\n");
        Some(list("s", 0, 20).replace("#EXTM3U\n", &tag).into_bytes())
    };
    server.put("/live.m3u8", start("-10.5"));
    assert_eq!(open(&server, "/live.m3u8").begins_at(), 9.0);
    let event = "#EXTM3U\n#EXT-X-PLAYLIST-TYPE:EVENT\n";
    let text = list("s", 0, 20).replace("#EXTM3U\n", event);
    server.put("/live.m3u8", Some(text.into_bytes()));
    let mut d = open(&server, "/live.m3u8");
    assert!(!d.is_live(), "it is a film, though it grows");
    assert_eq!((d.begins_at(), d.live_end()), (0.0, Some(20.0)));
    let text = list("s", 0, 30).replace("#EXTM3U\n", event) + "#EXT-X-ENDLIST\n";
    server.put("/live.m3u8", Some(text.into_bytes()));
    check_even(&rest(&mut d), 750);
}

/// A tag that slid out of the list is not counted by every server: the runs
/// keep the numbers they had.
#[test]
fn runs_are_numbered_on_when_a_tag_slides_out() {
    let base = Location::Url(Url::parse("https://h.example/l.m3u8").unwrap());
    let parsed = |text: &str| match hls::parse_playlist(text, &base).unwrap() {
        hls::Playlist::Media(m) => m,
        hls::Playlist::Master(_) => unreachable!(),
    };
    let fetcher = Fetcher::new("HLS", &[], None);
    let common = Arc::<Common>::default();
    let lane = |list: MediaPlaylist| {
        let source = LaneSource {
            fetcher: &fetcher,
            common: &common,
            reserve: Arc::default(),
            room: room(1 << 20, 1),
        };
        Lane::new(list, Some(base.clone()), "h".into(), source).unwrap()
    };
    let tagged = |from: usize, to: usize, before: usize| {
        let name = format!("s{before}.ts");
        parsed(&list("s", from, to).replace(&name, &format!("#EXT-X-DISCONTINUITY\n{name}")))
    };
    let runs = |l: &Lane| -> Vec<u64> { l.list.segments.iter().map(|s| s.discontinuity).collect() };
    let mut l = lane(tagged(4, 7, 5));
    assert_eq!(runs(&l), [0, 1, 1]);
    // The tag is gone, and the count begins anew.
    assert!(l.merge(tagged(6, 8, 99)));
    assert_eq!(runs(&l), [0, 1, 1, 1]);
    // Nothing in common, but it follows on; with another run in it.
    assert!(l.merge(tagged(8, 11, 9)));
    assert_eq!(runs(&l), [0, 1, 1, 1, 1, 2, 2]);
    let starts: Vec<f64> = l.list.segments.iter().map(|s| s.start).collect();
    assert_eq!(starts, [0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    // An old copy of the list is nothing new; a hole is a jump, and so is a
    // count that starts over.
    assert!(l.merge(tagged(7, 10, 99)));
    assert_eq!(l.list.segments.len(), 7);
    assert!(!l.merge(tagged(20, 24, 99)));
    assert!(!l.merge(tagged(0, 3, 99)));
    // For hours: what the server no longer has is forgotten behind the reader.
    for n in 11..300 {
        assert!(l.merge(tagged(n - 3, n + 1, 999)));
        l.next_index = l.list.segments.len() - 1;
        l.trim(l.next_index);
    }
    assert!(
        l.list.segments.len() < LIVE_TRIM_SLACK + 6,
        "{}",
        l.list.segments.len()
    );
    assert_eq!(l.list.segments.last().unwrap().sequence, 299);
    assert_eq!(l.first_listed, 296);
}

/// The smaller qualities may name another group of sounds: the one that
/// plays goes with them.
#[test]
fn a_quality_of_another_sound_group_is_there_to_go_to() {
    let mut files = Vec::new();
    for name in ["hi", "lo"] {
        files.extend(seconds(name, 6, Tracks::Picture));
        files.extend(seconds(&format!("{name}-a"), 6, Tracks::Sound));
        let ended = |n: &str| (list(n, 0, 6) + "#EXT-X-ENDLIST\n").into_bytes();
        files.push((format!("/{name}.m3u8"), ended(name)));
        files.push((format!("/{name}-a.m3u8"), ended(&format!("{name}-a"))));
    }
    let master = "#EXTM3U\n\
        #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"h\",NAME=\"x\",DEFAULT=YES,URI=\"hi-a.m3u8\"\n\
        #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"l\",NAME=\"x\",DEFAULT=YES,URI=\"lo-a.m3u8\"\n\
        #EXT-X-STREAM-INF:BANDWIDTH=900000,AUDIO=\"h\"\nhi.m3u8\n\
        #EXT-X-STREAM-INF:BANDWIDTH=300000,AUDIO=\"l\"\nlo.m3u8\n";
    files.push(("/m.m3u8".into(), master.into()));
    let server = server(files, ServerOptions::default());
    let small = HttpConfig {
        block_size: 1024,
        max_cached_blocks: 1,
        ..config(StreamHints::default())
    };
    let mut d = hls::open_url(&server.url("/m.m3u8"), &small).unwrap();
    d.settle();
    d.pin_throughput(Some(400_000.0));
    let next = || {
        d.settle();
        d.next_packet().unwrap()
    };
    let all: Vec<Packet> = std::iter::from_fn(next).collect();
    check_even(&all, 150);
    assert_eq!(d.variant_bandwidth(), Some(300_000));
    assert_eq!(server.asked("/lo-a.m3u8"), 0, "the sound stays what it was");
}

/// Subtitles in a list of their own, timed by the clock of the picture.
#[test]
fn separate_subtitles_are_tracks() {
    let mut files = seconds("s", 6, Tracks::Both);
    files.push((
        "/s.m3u8".into(),
        (list("s", 0, 6) + "#EXT-X-ENDLIST\n").into_bytes(),
    ));
    let cue = |from: f64, text: &str| {
        let time = |t: f64| format!("00:00:{t:06.3}");
        format!(
            "{} --> {} line:10%\n{text}\n\n",
            time(from),
            time(from + 0.5)
        )
    };
    // Two seconds each. Their clock begins at 0 for the picture's 100 s.
    let head = "WEBVTT\nX-TIMESTAMP-MAP=LOCAL:00:00:00.000,MPEGTS:9000000\n\n";
    let texts = [
        [cue(0.5, "one"), cue(1.8, "two")].concat(),
        [cue(1.8, "two"), cue(2.5, "<i>three</i>")].concat(),
        cue(5.0, "four"),
    ];
    let mut text = "#EXTM3U\n#EXT-X-TARGETDURATION:2\n".to_string();
    for (n, t) in texts.iter().enumerate() {
        files.push((format!("/t{n}.vtt"), format!("{head}{t}").into_bytes()));
        text.push_str(&format!("#EXTINF:2,\nt{n}.vtt\n"));
    }
    files.push(("/t.m3u8".into(), (text + "#EXT-X-ENDLIST\n").into_bytes()));
    let master = "#EXTM3U\n\
        #EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"t\",NAME=\"English\",LANGUAGE=\"en\",URI=\"t.m3u8\"\n\
        #EXT-X-STREAM-INF:BANDWIDTH=900000,SUBTITLES=\"t\"\ns.m3u8\n";
    files.push(("/m.m3u8".into(), master.into()));
    let server = server(files, ServerOptions::default());
    let mut d = open(&server, "/m.m3u8");
    let track = d.info().subtitle_tracks[0].clone();
    assert_eq!(
        (&*track.lang, &*track.title, track.codec),
        ("en", "English", SubtitleCodec::WebVtt)
    );
    assert!(rest(&mut d).iter().all(|p| p.kind != TrackKind::Subtitle));
    assert_eq!(server.asked("/t.m3u8"), 0, "nobody chose them");
    d.select_subtitle_track(Some(track.track_id)).unwrap();
    let lines = |d: &mut SegmentedDemuxer| -> Vec<(f64, String)> {
        let texts = d.texts[0].as_ref().unwrap();
        texts.lane.loader.wait_settled();
        let all = rest(d);
        let lines = of(&all, TrackKind::Subtitle).into_iter().map(|p| {
            assert_eq!(p.track_id, track.track_id);
            let cue = crate::subs::decode_packet_styled(&SubtitleCodec::WebVtt, p, None).unwrap();
            assert_ne!(cue.placement, Default::default());
            ((cue.cue.start_secs * 1000.0).round() / 1000.0, cue.cue.text)
        });
        lines.collect()
    };
    let line = |at: f64, text: &str| (at, text.to_string());
    d.seek(0.0).unwrap();
    let all = [
        line(0.5, "one"),
        line(1.8, "two"),
        line(2.5, "three"),
        line(5.0, "four"),
    ];
    assert_eq!(lines(&mut d), all);
    d.seek(2.6).unwrap();
    assert_eq!(
        lines(&mut d),
        all[2..],
        "from the picture the jump lands on"
    );
    assert!(d.select_subtitle_track(Some(1)).is_err());
    d.select_subtitle_track(None).unwrap();
    d.seek(0.0).unwrap();
    assert!(rest(&mut d).iter().all(|p| p.kind != TrackKind::Subtitle));
}

/// What the standard allows, though few do it: the programme tables in a map
/// of their own, segments without padding, and titles in an old alphabet.
#[test]
fn unusual_segments_and_lists_open() {
    let key = [9u8; 16];
    let mut files = vec![
        ("/tables.ts".to_string(), tables(Tracks::Both)),
        ("/key.bin".into(), key.to_vec()),
    ];
    for n in 0..3u8 {
        let bytes = media(100.0 + f64::from(n), 1.0, n, Tracks::Both);
        files.push((format!("/bare{n}.ts"), bytes));
        // (Empty packets, until it fills its last block without padding.)
        let mut whole = segment(100.0 + f64::from(n), 1.0, n, Tracks::Both);
        while whole.len() % 16 != 0 {
            whole.extend(packet(0x1FFF, false, 0, &[0xFF; 184]));
        }
        let mut sealed = aes128::cbc_encrypt(&key, &[0; 16], &whole);
        sealed.truncate(whole.len());
        files.push((format!("/sealed{n}.ts"), sealed));
    }
    let map = "#EXTM3U\n#EXT-X-MAP:URI=\"tables.ts\"\n";
    let bare = list("bare", 0, 3).replace("#EXTM3U\n", map) + "#EXT-X-ENDLIST\n";
    files.push(("/bare.m3u8".into(), bare.into_bytes()));
    let tag = "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\",IV=0x0\n";
    let sealed = list("sealed", 0, 3).replace("#EXTM3U\n", tag) + "#EXT-X-ENDLIST\n";
    files.push(("/sealed.m3u8".into(), sealed.clone().into_bytes()));
    let old: Vec<u8> = (sealed.replacen("#EXTINF:1,", "#EXTINF:1,Citt~", 1).bytes())
        .map(|b| if b == b'~' { 0xE0 } else { b })
        .collect();
    files.push(("/old.m3u8".into(), old));
    let packed = {
        use std::io::Write;
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        e.write_all(sealed.as_bytes()).unwrap();
        e.finish().unwrap()
    };
    files.push(("/packed.m3u8".into(), packed.clone()));
    files.push(("/packed".into(), packed));
    let server = server(files, ServerOptions::default());
    for path in ["/bare.m3u8", "/sealed.m3u8", "/old.m3u8", "/packed.m3u8"] {
        let mut d = open(&server, path);
        check_even(&rest(&mut d), 75);
        d.seek(1.5).unwrap();
        assert_eq!(mark(&d.next_packet().unwrap().unwrap()), 1, "{path}");
    }
}

/// The key of the next segment does not hold up the one that is here.
#[test]
fn a_slow_key_holds_up_only_its_segment() {
    let mut files = Vec::new();
    let mut text = "#EXTM3U\n#EXT-X-TARGETDURATION:1\n".to_string();
    for n in 0..2u8 {
        let whole = segment(100.0 + f64::from(n), 1.0, n, Tracks::Both);
        files.push((format!("/k{n}"), vec![n; 16]));
        files.push((
            format!("/s{n}.ts"),
            aes128::cbc_encrypt(&[n; 16], &[0; 16], &whole),
        ));
        text.push_str(&format!(
            "#EXT-X-KEY:METHOD=AES-128,URI=\"k{n}\",IV=0x0\n#EXTINF:1,\ns{n}.ts\n"
        ));
    }
    files.push(("/f.m3u8".into(), (text + "#EXT-X-ENDLIST\n").into_bytes()));
    let server = server(files, ServerOptions::default());
    server.hold("/k1", true);
    let began = Instant::now();
    let mut d = open(&server, "/f.m3u8");
    let mut all = Vec::new();
    while of(&all, TrackKind::Video).len() < 25 {
        all.push(d.next_packet().unwrap().unwrap());
    }
    assert!(
        began.elapsed() < Duration::from_secs(5),
        "{:?}",
        began.elapsed()
    );
    server.hold("/k1", false);
    all.extend(rest(&mut d));
    check_even(&all, 50);
}

/// A playlist that sets a cookie, which everything after it has to bring.
#[test]
fn cookies_go_with_the_segments() {
    let mut files = seconds("s", 3, Tracks::Both);
    let text = (list("s", 0, 3) + "#EXT-X-ENDLIST\n").into_bytes();
    files.push(("/f.m3u8".into(), text.clone()));
    // (By its bytes alone it is known for a playlist.)
    files.push(("/link".into(), text));
    for (path, ignore_ranges, warm) in [
        ("/f.m3u8", false, false),
        ("/link", false, false),
        ("/link", true, false),
        ("/link", false, true),
    ] {
        let options = ServerOptions {
            cookie: Some((path.into(), "session=1".into())),
            ignore_ranges,
            ..ServerOptions::default()
        };
        let server = server(files.clone(), options);
        let url = server.url(path);
        if warm {
            crate::io::prewarm_head(&url, &HttpConfig::default(), 1 << 20).unwrap();
        }
        let d = crate::demux::open_url(&url, &[]);
        let case = format!("{path}, no ranges: {ignore_ranges}, warm: {warm}");
        let mut d = d.unwrap_or_else(|e| panic!("{case}: {e}"));
        let pictures = std::iter::from_fn(|| d.next_packet().unwrap());
        let pictures = pictures.filter(|p| p.kind == TrackKind::Video).count();
        assert_eq!(pictures, 75, "{case}");
    }
}

/// A connection that falls silent in the middle of a segment: another one
/// takes its place, and what was loaded meanwhile plays.
#[test]
fn a_silent_connection_is_replaced() {
    let mut files = seconds("s", 3, Tracks::Both);
    files.push((
        "/f.m3u8".into(),
        (list("s", 0, 3) + "#EXT-X-ENDLIST\n").into_bytes(),
    ));
    let server = server(files, ServerOptions::default());
    let mut d = open(&server, "/f.m3u8");
    d.settle();
    server.hold("/s1.ts", true);
    d.main.lane.loader.clear();
    d.main.lane.queue(1);
    let asked = server.asked("/s1.ts");
    wait_for("it is asked for again", || {
        server.asked("/s1.ts") >= asked + 2
    });
    server.hold("/s1.ts", false);
    check_even(&rest(&mut d), 75);
}

/// A device that does not decode the best of a list takes the one it does.
#[test]
fn a_quality_the_device_does_not_decode_is_not_chosen() {
    let mut files = seconds("s", 3, Tracks::Both);
    files.push((
        "/s.m3u8".into(),
        (list("s", 0, 3) + "#EXT-X-ENDLIST\n").into_bytes(),
    ));
    let master = "#EXTM3U\n\
        #EXT-X-STREAM-INF:BANDWIDTH=20000000,RESOLUTION=3840x2160,CODECS=\"hvc1.2.4.L153.b0\"\n\
        none.m3u8\n\
        #EXT-X-STREAM-INF:BANDWIDTH=6000000,RESOLUTION=1920x1080,CODECS=\"avc1.640028\"\n\
        s.m3u8\n";
    files.push(("/m.m3u8".into(), master.into()));
    let server = server(files, ServerOptions::default());
    let mut caps = crate::decoders::DecodeCaps::ALL_HARDWARE;
    caps.hevc = Default::default();
    let hints = StreamHints {
        decodes: Some(caps),
        ..StreamHints::default()
    };
    let d = hls::open_url(&server.url("/m.m3u8"), &config(hints)).unwrap();
    assert_eq!(d.variant_bandwidth(), Some(6_000_000));
    assert_eq!(server.asked("/none.m3u8"), 0);
}

/// A bad moment of the line does not strike a quality off for good; only what
/// a segment of it shows does.
#[test]
fn a_change_given_up_for_a_jump_may_come_later() {
    let mut files = seconds("hi", 12, Tracks::Both);
    files.extend(seconds("lo", 12, Tracks::Both));
    for name in ["hi", "lo"] {
        let text = list(name, 0, 12) + "#EXT-X-ENDLIST\n";
        files.push((format!("/{name}.m3u8"), text.into_bytes()));
    }
    let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=900000\nhi.m3u8\n\
        #EXT-X-STREAM-INF:BANDWIDTH=300000\nlo.m3u8\n";
    files.push(("/m.m3u8".into(), master.into()));
    let server = server(files, ServerOptions::default());
    let small = HttpConfig {
        block_size: 1024,
        max_cached_blocks: 1,
        ..config(StreamHints::default())
    };
    let mut d = hls::open_url(&server.url("/m.m3u8"), &small).unwrap();
    d.settle();
    server.hold("/lo.m3u8", true);
    d.pin_throughput(Some(400_000.0));
    d.next_packet().unwrap();
    assert!(d.main.lane.change.is_some());
    d.seek(5.5).unwrap();
    assert_eq!(d.blocked, [None, None]);
    server.hold("/lo.m3u8", false);
    let next = || {
        d.settle();
        d.next_packet().unwrap()
    };
    let all: Vec<Packet> = std::iter::from_fn(next).collect();
    check_even(&all, 175);
    assert_eq!(d.variant_bandwidth(), Some(300_000));
}

#[test]
fn parameter_sets_go_in_band() {
    // avcC: 1 SPS (4 bytes), 1 PPS (2 bytes), 4-byte lengths.
    let avcc = [
        1, 0x64, 0, 0x1F, 0xFF, 0xE1, 0, 4, 0x67, 1, 2, 3, 1, 0, 2, 0x68, 9,
    ];
    assert_eq!(
        avcc_parameter_sets(&avcc).unwrap(),
        vec![vec![0x67, 1, 2, 3], vec![0x68, 9]]
    );
    assert_eq!(
        parameter_set_nals(&VideoCodec::H264, &avcc, 2).unwrap(),
        vec![0, 4, 0x67, 1, 2, 3, 0, 2, 0x68, 9]
    );
    assert!(avcc_parameter_sets(&avcc[..10]).is_none());
    assert!(parameter_set_nals(&VideoCodec::Vp9, &avcc, 4).is_none());
    assert_eq!(
        relength_nals(&[0, 0, 0, 2, 0x65, 1, 0, 0, 0, 1, 0x41], 4, 2).unwrap(),
        vec![0, 2, 0x65, 1, 0, 1, 0x41]
    );
    assert!(relength_nals(&[0, 0, 0, 9, 1], 4, 2).is_none());
}

/// A live channel whose list goes on while its segments are gone is tried a few times, not for
/// ever; and one whose newest are there again goes on.
#[test]
fn a_live_channel_without_segments_ends() {
    let server = server(seconds("s", 30, Tracks::Both), ServerOptions::default());
    server.put("/live.m3u8", Some(list("s", 0, 3).into_bytes()));
    let mut d = open(&server, "/live.m3u8");
    read_to(&mut d, 2);
    for n in 3..20 {
        server.put(&format!("/s{n}.ts"), None);
    }
    server.put("/live.m3u8", Some(list("s", 2, 10).into_bytes()));
    let error = loop {
        match d.next_packet() {
            Ok(Some(_)) => {}
            Ok(None) => panic!("not the end of the channel"),
            Err(e) => break e,
        }
    };
    assert_eq!(http_status(&error), Some(404), "{error}");
    let asked: usize = (3..20).map(|n| server.asked(&format!("/s{n}.ts"))).sum();
    assert!((2..=20).contains(&asked), "{asked}");
    server.put(
        "/live.m3u8",
        Some((list("s", 20, 26) + "#EXT-X-ENDLIST\n").into_bytes()),
    );
    assert_eq!(marks(&rest(&mut d)), [23, 24, 25]);
}

/// Subtitles of a live channel go on after their list could not be loaded, and after it went on
/// without them.
#[test]
fn live_subtitles_outlive_their_list() {
    let mut files = seconds("s", 30, Tracks::Both);
    for n in 0..30 {
        let head = "WEBVTT\nX-TIMESTAMP-MAP=LOCAL:00:00:00.000,MPEGTS:9000000\n\n";
        let line = format!("{head}00:00:{n:02}.100 --> 00:00:{n:02}.900\nline {n}\n");
        files.push((format!("/t{n}.ts"), line.into_bytes()));
    }
    let master = "#EXTM3U\n\
        #EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"t\",NAME=\"x\",URI=\"t.m3u8\"\n\
        #EXT-X-STREAM-INF:BANDWIDTH=1000,SUBTITLES=\"t\"\ns.m3u8\n";
    files.push(("/m.m3u8".into(), master.into()));
    let server = server(files, ServerOptions::default());
    server.put("/s.m3u8", Some(list("s", 0, 3).into_bytes()));
    server.put("/t.m3u8", Some(list("t", 0, 3).into_bytes()));
    let mut d = open(&server, "/m.m3u8");
    let track = d.info().subtitle_tracks[0].track_id;
    d.select_subtitle_track(Some(track)).unwrap();
    let texts = |all: &[Packet]| -> Vec<String> {
        let text = |p: &Packet| {
            crate::subs::decode_packet_styled(&SubtitleCodec::WebVtt, p, None)
                .unwrap()
                .cue
                .text
        };
        of(all, TrackKind::Subtitle).into_iter().map(text).collect()
    };
    // Their list fails for a while.
    server.put("/t.m3u8", None);
    let mut all = read_to(&mut d, 2);
    let failed = |d: &SegmentedDemuxer| d.texts[0].as_ref().unwrap().lane.loader.news() >= 4;
    wait_for("the list of the subtitles fails", || failed(&d));
    server.put("/s.m3u8", Some(list("s", 0, 6).into_bytes()));
    server.put("/t.m3u8", Some(list("t", 0, 6).into_bytes()));
    all.extend(read_to(&mut d, 4));
    wait_for("it is loaded again", || {
        all.extend(d.next_line(5.0));
        texts(&all).len() == 6
    });
    assert_eq!(
        texts(&all),
        (0..6).map(|n| format!("line {n}")).collect::<Vec<_>>()
    );
    // It went on without them, though the picture's did not.
    server.put("/t.m3u8", Some(list("t", 9, 14).into_bytes()));
    server.put(
        "/s.m3u8",
        Some((list("s", 0, 14) + "#EXT-X-ENDLIST\n").into_bytes()),
    );
    let mut all = read_to(&mut d, 8);
    wait_for("the newest of them are read", || {
        all.extend(d.next_line(13.0));
        texts(&all).last().is_some_and(|l| l == "line 13")
    });
}
