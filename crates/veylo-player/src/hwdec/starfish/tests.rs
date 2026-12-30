use super::*;

fn track(codec: VideoCodec) -> VideoTrackInfo {
    VideoTrackInfo {
        track_id: 1,
        codec,
        width: 1440,
        height: 1080,
        fps: 23.976,
        timescale: 1000,
        duration_secs: 60.0,
        extra_data: Vec::new(),
        nal_length_size: 4,
        color_space: None,
        color_range: None,
        transfer: None,
        hdr_metadata: HdrMetadata::default(),
        sar: (4, 3),
        rotation_deg: 0,
        dolby_vision_profile: None,
        dolby_vision_base: None,
    }
}

#[test]
fn a_picture_is_measured_in_square_pixels() {
    let mut t = track(VideoCodec::H264);
    assert_eq!(square_pixels(&t), (1920, 1080));
    t.rotation_deg = 90;
    assert_eq!(square_pixels(&t), (1080, 1920));
}

#[test]
fn single_layer_dolby_vision_goes_to_the_television() {
    let mut t = track(VideoCodec::Hevc);
    assert_eq!(dolby_profile(&t), None);
    for (profile, taken) in [(5, true), (7, false), (8, true)] {
        t.dolby_vision_profile = Some(profile);
        assert_eq!(dolby_profile(&t), taken.then_some(profile));
    }
    t.codec = VideoCodec::Av1;
    assert_eq!(dolby_profile(&t), None);
}

#[test]
fn a_panel_without_dolby_vision_gets_the_base_layer() {
    let _tv = sim::television(sim::Plan::default());
    set_dolby_vision(false);
    let mut t = track(VideoCodec::Hevc);
    let mut open = |profile| {
        t.dolby_vision_profile = Some(profile);
        StarfishDecoder::new(&t)
    };
    assert_eq!(open(8).unwrap().dolby, None, "HDR10");
    assert!(open(7).unwrap().two_layers.is_none());
    // Nothing else shows the colours of this one.
    assert!(matches!(open(5), Err(PlayerError::UnsupportedCodec(_))));
    set_dolby_vision(true);
    assert_eq!(open(8).unwrap().dolby, Some(8));
}

#[test]
fn an_access_unit_carries_its_parameter_sets() {
    let mut s = NalStream {
        hevc: true,
        length_size: 4,
        parameter_sets: vec![0, 0, 0, 1, 0x42, 1, 9],
        ..NalStream::default()
    };
    // An IDR picture (type 19) and a Dolby Vision unit (type 62).
    let data = [0, 0, 0, 3, 19 << 1, 1, 7, 0, 0, 0, 3, 62 << 1, 1, 8];
    let nals = s.split(&data).unwrap();
    assert!(s.random_access(&nals));
    let mut out = Vec::new();
    s.access_unit(&nals, true, &mut out);
    assert_eq!(
        out,
        [0, 0, 0, 1, 0x42, 1, 9, 0, 0, 0, 1, 19 << 1, 1, 7],
        "the base layer alone"
    );
    s.keep_dolby = true;
    s.access_unit(&nals, false, &mut out);
    assert_eq!(out, [0, 0, 0, 1, 19 << 1, 1, 7, 0, 0, 0, 1, 62 << 1, 1, 8]);
}

#[test]
fn pictures_nothing_is_made_from_are_told_apart() {
    let mut s = NalStream::default();
    assert!(s.disposable(&[&[0x01, 9]]), "H.264 with nal_ref_idc 0");
    assert!(!s.disposable(&[&[0x41, 9]]));
    assert!(!s.disposable(&[&[0x67, 9]]), "no picture in it");
    s.hevc = true;
    s.layers = 1;
    assert!(s.disposable(&[&[0, 1, 9]]), "TRAIL_N in the only layer");
    assert!(!s.disposable(&[&[1 << 1, 1, 9]]), "TRAIL_R");
    s.layers = 2;
    assert!(!s.disposable(&[&[0, 1, 9]]), "a higher layer may use it");
    assert!(s.disposable(&[&[0, 2, 9]]));
}

#[test]
fn uneven_steps_are_told_from_pauses() {
    let mut p = Pace::default();
    // Four or five pictures of a film in 0.2 s, then two and seven.
    for moved in [0.167, 0.209, 0.083, 0.292] {
        p.note(moved, 0.2);
    }
    assert_eq!((p.steps, p.uneven), (4, 2));
    // A pause, a wait, a seek back.
    p.note(0.0, 0.2);
    p.note(0.2, 1.4);
    p.note(-7.0, 0.2);
    assert_eq!(p.steps, 4);
}

#[test]
fn events_are_read_by_their_words() {
    let e = Events::default();
    note_event(&e, 22, 0, "true");
    assert!(!e.failed.load(Ordering::Relaxed));
    note_event(&e, 9, 101, "Video Codec Not Supported");
    assert!(e.failed.load(Ordering::Relaxed) && !e.lost.load(Ordering::Relaxed));
    note_event(&e, 9, 0, "resource released by policy action[x]");
    assert!(e.lost.load(Ordering::Relaxed));
}

#[test]
fn a_time_told_twice_is_not_a_picture_that_moved() {
    let mut i = Inner::new(&track(VideoCodec::Hevc), Arc::default());
    i.loaded = true;
    i.set_playing(true);
    i.waiting = vec![1.0, 1.04];
    let ago = |secs: f64| Instant::now() - Duration::from_secs_f64(secs);
    i.video_end = 1.04;
    let tell = |i: &Inner, time: f64| *guard(&i.events.time) = Some((time, Instant::now()));
    tell(&i, 0.5);
    assert_eq!(i.trouble(), None);
    // The same again long after the next picture was due.
    i.moved_at = ago(0.5 + STUCK_SECS + 0.1);
    std::thread::sleep(Duration::from_millis(1));
    tell(&i, 0.5);
    assert_eq!(i.trouble(), Some("the picture stands still"));
    // Paused it may.
    i.playing = false;
    assert_eq!(i.trouble(), None);
    i.playing = true;
    // A film whose next picture is far off, or that has none left (the line).
    i.waiting = vec![30.0];
    assert_eq!(i.trouble(), None);
    i.waiting.clear();
    assert_eq!(i.trouble(), None);
    // All shown, and still no room for more.
    i.full_since = Some(Instant::now());
    assert_eq!(i.trouble(), None);
    i.full_since = Some(Instant::now() - FULL_LIMIT - Duration::from_millis(1));
    assert_eq!(i.trouble(), Some("no more pictures are taken"));
}

#[test]
fn a_minute_of_judder_is_told_from_a_hiccup() {
    let minute = |uneven: u32| {
        let mut p = Pace::default();
        for n in 0..PACE_STEPS {
            p.note(if n < uneven { 0.08 } else { 0.2 }, 0.2);
        }
        p.sum_up()
    };
    assert!(!minute(2) && !minute(20));
    assert!(minute(42), "one in seven, as measured");
    // Cut short (a pause, a seek) it says nothing.
    let mut p = Pace {
        steps: 60,
        uneven: 30,
    };
    assert!(!p.sum_up());
    assert_eq!(p, Pace::default());
    // Only Dolby Vision can be left for something better.
    for (dolby, better) in [(None, false), (Some(5), false), (Some(8), true)] {
        let mut i = Inner::new(&track(VideoCodec::Hevc), Arc::default());
        (i.loaded, i.dolby) = (true, dolby);
        i.events.judder.store(true, Ordering::Relaxed);
        assert_eq!(i.trouble().is_some(), better);
    }
}

/// An H.264 sequence parameter set for pictures of so many macroblocks.
fn sps(wide: u32, high: u32) -> Vec<u8> {
    let mut bits = String::new();
    let ue = |v: u32| {
        let v = format!("{:b}", v + 1);
        format!("{}{v}", "0".repeat(v.len() - 1))
    };
    for fixed in [66u8, 0, 30] {
        bits += &format!("{fixed:08b}");
    }
    // Its number, the frame numbers, no order counts, one reference, no gaps.
    bits += &(ue(0) + &ue(0) + &ue(2) + &ue(1) + "0");
    bits += &(ue(wide - 1) + &ue(high - 1));
    // Frames only, direct inference, no cropping, nothing more; the end.
    bits += "11001";
    while !bits.len().is_multiple_of(8) {
        bits.push('0');
    }
    let byte = |b: &[u8]| u8::from_str_radix(std::str::from_utf8(b).unwrap(), 2).unwrap();
    let mut out = vec![0x67];
    out.extend(bits.as_bytes().chunks(8).map(byte));
    out
}

#[test]
fn another_quality_of_the_film_is_shown_at_its_own_size() {
    let _tv = sim::television(sim::Plan::default());
    let mut t = track(VideoCodec::H264);
    (t.width, t.height, t.sar, t.nal_length_size) = (1280, 720, (1, 1), 0);
    let mut d = StarfishDecoder::new(&t).unwrap();
    let mut time = 0.0;
    let mut key = |d: &mut StarfishDecoder, wide: u32, high: u32| {
        let mut data = vec![0, 0, 0, 1];
        data.extend(sps(wide, high));
        data.extend([
            0, 0, 0, 1, 0x68, 0xce, 0x38, 0x80, 0, 0, 0, 1, 0x65, 0x88, 0x84,
        ]);
        time += 1.0;
        let packet = Packet {
            track_id: 1,
            kind: crate::TrackKind::Video,
            pts_secs: time,
            dts_secs: time,
            duration_secs: 1.0,
            is_keyframe: true,
            data,
        };
        d.decode_dmabuf(&packet).unwrap();
        let shown = d.frame(time).unwrap();
        (shown.display_width, shown.display_height)
    };
    assert_eq!(key(&mut d, 80, 45), (1280, 720));
    let first = showing().unwrap();
    // The line dips: the picture, and its place, become smaller.
    assert_eq!(key(&mut d, 40, 23), (640, 368));
    let now = showing().unwrap();
    assert_eq!((now.width, now.height), (640, 368));
    assert!(now.generation > first.generation, "the host places it anew");
    sim::report(|r| assert_eq!(r.loads.len(), 1));
    // It takes no more than it was loaded for: another one.
    assert_eq!(key(&mut d, 240, 135), (3840, 2160));
    sim::report(|r| {
        assert_eq!(r.loads.len(), 2);
        assert!(r.loads[1].contains("\"maxWidth\":3840"), "{}", r.loads[1]);
    });
}

/// A decoder whose pipeline is up from 1.0 s on, with a way in for the sound.
fn sounding() -> (StarfishDecoder, AudioFeeder) {
    let mut t = track(VideoCodec::H264);
    t.nal_length_size = 0;
    let mut d = StarfishDecoder::new(&t).unwrap();
    let feeder = AudioFeeder::open().unwrap();
    d.start_at(1.0, 1.0).unwrap();
    guard(&d.shared.inner).video_first = Some(0.0);
    (d, feeder)
}

fn next_sound(d: &StarfishDecoder) -> f64 {
    guard(&d.shared.inner).audio_next.unwrap_or(f64::NAN)
}

#[test]
fn sound_from_before_the_first_picture_is_left_out() {
    let _tv = sim::television(sim::Plan::default());
    let (d, feeder) = sounding();
    let block = [0i16; 2048];
    let frame = 1.0 / f64::from(payload::PCM_RATE);
    // All of it before the picture, and then half of it.
    assert_eq!(feeder.feed(&block, 0.9), AudioFed::Taken);
    assert!(next_sound(&d).is_nan(), "nothing went in");
    assert_eq!(feeder.feed(&block, 1.0 - 512.0 * frame), AudioFed::Taken);
    assert!((next_sound(&d) - 512.0 * frame).abs() < frame);
    // From then on one follows the other.
    assert_eq!(feeder.feed(&block, 1.0 + 512.0 * frame), AudioFed::Taken);
    assert!((next_sound(&d) - 1536.0 * frame).abs() < frame);
}

#[test]
fn the_silence_that_brings_the_picture_up_does_not_push_the_sound_back() {
    let _tv = sim::television(sim::Plan::default());
    let (d, feeder) = sounding();
    feeder.prime();
    assert!((next_sound(&d) - PRIME_SECS).abs() < 1e-6);
    let block = [0i16; 9600];
    assert_eq!(feeder.feed(&block, 1.0), AudioFed::Taken);
    // It ends where it would have without the silence.
    assert!((next_sound(&d) - 0.1).abs() < 1e-4, "{}", next_sound(&d));
}

#[test]
fn the_sound_carries_the_time_where_there_is_no_picture() {
    let mut i = Inner::new(&track(VideoCodec::Hevc), Arc::default());
    (i.loaded, i.playing, i.moving) = (true, true, true);
    let ago = |secs: f64| Instant::now() - Duration::from_secs_f64(secs);
    (i.video_end, i.audio_next) = (5.0, Some(9.0));
    (i.reported, i.reported_at, i.moved_at) = (5.0, ago(0.1), ago(2.0));
    *guard(&i.events.time) = Some((5.0, i.reported_at));
    // The last picture was two seconds ago, and the sound went on.
    assert!((i.position() - 7.0).abs() < 0.05);
    // As far as there is some.
    i.audio_next = Some(6.0);
    assert!((i.position() - 6.0).abs() < 1e-9);
    // Up to a picture that is due, not past it.
    (i.audio_next, i.waiting) = (Some(9.0), vec![6.5]);
    assert!((i.position() - 6.5).abs() < 0.05);
    i.waiting = vec![5.04];
    assert!(i.position() < 5.2, "that one is late, not far off");
}

// ---------------------------------------------------------------------------
// The engine on the pipeline (`sim`)
// ---------------------------------------------------------------------------

mod whole {
    use super::super::sim::{self, Plan, Stops};
    use super::*;
    use crate::audio::AudioDspSettings;
    use crate::demux::ahead::ReadAhead;
    use crate::engine::{launch_with, EngineCommand, EngineConfig, EngineState, PlayerHandle};
    use crate::io::CancelToken;
    use crate::{AudioCodec, AudioTrackInfo, Demuxer, MediaInfo, TrackKind};

    const FPS: f64 = 24_000.0 / 1001.0;

    /// The line a film comes over; dead, nothing more does.
    #[derive(Default)]
    struct Line(AtomicBool);

    /// HEVC pictures with a keyframe a second, and Dolby Digital.
    struct Film {
        info: MediaInfo,
        packets: Vec<Packet>,
        next: usize,
        line: Arc<Line>,
        cancel: CancelToken,
    }

    fn nal(kind: u8, body: &[u8]) -> Vec<u8> {
        let mut n = (body.len() as u32 + 2).to_be_bytes().to_vec();
        n.extend([kind << 1, 1]);
        n.extend(body);
        n
    }

    impl Film {
        fn new(secs: f64, dolby: Option<u8>, sound: std::ops::Range<f64>) -> Self {
            let mut packets = Vec::new();
            for n in 0..(secs * FPS) as usize {
                // As a Matroska file has them: whole milliseconds.
                let time = (n as f64 / FPS * 1000.0).round() / 1000.0;
                let key = n % 24 == 0;
                let mut data = nal(39, &[4, 7, 0xb5, 0, 0x3c, 0, 1, 4, 1, 0x80]);
                data.extend(nal(if key { 19 } else { 1 }, &[0x80; 3000]));
                if dolby.is_some() {
                    data.extend(nal(62, &[0x19, 8, 9]));
                }
                packets.push(packet(1, TrackKind::Video, time, 1.0 / FPS, key, data));
            }
            let frame = Sound::Ac3.silence().unwrap();
            let mut time = sound.start;
            while time < sound.end.min(secs) {
                let data = frame.to_vec();
                packets.push(packet(2, TrackKind::Audio, time, 0.032, true, data));
                time += 0.032;
            }
            packets.sort_by(|a, b| a.pts_secs.total_cmp(&b.pts_secs));
            let mut video = track(VideoCodec::Hevc);
            video.dolby_vision_profile = dolby;
            video.transfer = Some(TransferFunction::Pq);
            video.fps = FPS;
            let audio = AudioTrackInfo {
                track_id: 2,
                codec: AudioCodec::Ac3,
                sample_rate: 48_000,
                channels: 6,
                extra_data: Vec::new(),
                duration_secs: secs,
                lang: String::new(),
                title: String::new(),
                default: true,
                forced: false,
                pcm_format: None,
            };
            Self {
                info: MediaInfo {
                    duration_secs: secs,
                    video: Some(video),
                    audio: Some(audio.clone()),
                    audio_tracks: vec![audio],
                    ..MediaInfo::default()
                },
                packets,
                next: 0,
                line: Arc::default(),
                cancel: CancelToken::new(),
            }
        }

        fn play(self) -> Playing {
            self.play_with(AudioDspSettings::default())
        }

        fn play_with(self, audio_dsp: AudioDspSettings) -> Playing {
            self.open(EngineConfig {
                audio_dsp,
                ..EngineConfig::default()
            })
        }

        fn open(self, config: EngineConfig) -> Playing {
            // (Everything else in the tests finds no such television.)
            let decoder = StarfishDecoder::new(self.info.video.as_ref().unwrap()).unwrap();
            let line = Arc::clone(&self.line);
            let cancel = self.cancel.clone();
            let config = EngineConfig {
                prefer_dmabuf: true,
                cancel: cancel.clone(),
                ..config
            };
            let source =
                ReadAhead::around(Box::new(self), cancel, crate::demux::ahead::Most::NETWORK);
            let (handle, frames, _) =
                launch_with(config, source, Some(Box::new(decoder)), true, None).expect("plays");
            Playing {
                handle,
                frames,
                line,
                revive: Revive::default(),
                asked: Vec::new(),
            }
        }
    }

    fn packet(id: u32, kind: TrackKind, time: f64, secs: f64, key: bool, data: Vec<u8>) -> Packet {
        Packet {
            track_id: id,
            kind,
            pts_secs: time,
            dts_secs: time,
            duration_secs: secs,
            is_keyframe: key,
            data,
        }
    }

    impl Demuxer for Film {
        fn info(&self) -> &MediaInfo {
            &self.info
        }
        fn next_packet(&mut self) -> Result<Option<Packet>> {
            let began = Instant::now();
            while self.line.0.load(Ordering::Acquire) {
                if self.cancel.is_cancelled() || self.cancel.gives_way(began) {
                    return Err(PlayerError::Network("read interrupted".into()));
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            self.next += 1;
            Ok(self.packets.get(self.next - 1).cloned())
        }
        fn seek(&mut self, time: f64) -> Result<()> {
            let key = |p: &Packet| p.kind == TrackKind::Video && p.is_keyframe;
            let before = |p: &Packet| key(p) && p.pts_secs <= time + 0.001;
            self.next = self.packets.iter().rposition(before).unwrap_or(0);
            Ok(())
        }
    }

    /// The player as the app has it.
    struct Playing {
        handle: PlayerHandle,
        frames: veylo_base::channel::Receiver<crate::engine::EngineFrame>,
        line: Arc<Line>,
        revive: Revive,
        /// Where the stream was asked for again.
        asked: Vec<f64>,
    }

    impl Film {
        /// A second track, Dolby Digital Plus.
        fn in_two_languages(mut self) -> Self {
            let mut other = self.info.audio_tracks[0].clone();
            (other.track_id, other.codec, other.default) = (3, AudioCodec::Eac3, false);
            self.info.audio_tracks.push(other);
            let frame = Sound::Eac3 { channels: 6 }.silence().unwrap();
            let first = self.packets.iter().filter(|p| p.track_id == 2);
            let second: Vec<Packet> = first
                .map(|p| packet(3, TrackKind::Audio, p.pts_secs, 0.032, true, frame.to_vec()))
                .collect();
            self.packets.extend(second);
            self.packets
                .sort_by(|a, b| a.pts_secs.total_cmp(&b.pts_secs));
            self
        }

        /// Without the pictures of these seconds.
        fn without(mut self, gap: std::ops::Range<f64>) -> Self {
            let gone = |p: &Packet| p.kind == TrackKind::Video && gap.contains(&p.pts_secs);
            self.packets.retain(|p| !gone(p));
            self
        }
    }

    impl Playing {
        /// Until `done`, or it is taking too long.
        fn until(&mut self, what: &str, mut done: impl FnMut(&EngineState) -> bool) {
            let limit = Instant::now() + Duration::from_secs(20);
            loop {
                while self.frames.try_recv().is_ok() {}
                let s = self.handle.state();
                if let Some(at) = showing().and_then(|on| self.revive.at(&on, &s)) {
                    self.asked.push(at);
                    self.handle.send(EngineCommand::SeekAbsolute(at)).unwrap();
                }
                if done(&s) {
                    return;
                }
                assert!(Instant::now() < limit, "{what}: {s:?}");
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        fn for_secs(&mut self, secs: f64) {
            let end = Instant::now() + Duration::from_secs_f64(secs);
            self.until("time", |_| Instant::now() >= end);
        }
    }

    fn shown(load: usize) -> Vec<sim::Shown> {
        sim::report(|r| r.shown.iter().filter(|s| s.load == load).copied().collect())
    }

    /// Every picture once, in turn and in its time.
    fn assert_even(pictures: &[sim::Shown]) {
        for pair in pictures.windows(2) {
            let step = pair[1].time - pair[0].time;
            assert!(
                (step - 1.0 / FPS).abs() < 0.002,
                "{step} at {}",
                pair[0].time
            );
        }
        let late = pictures.iter().map(|s| s.late).fold(0.0, f64::max);
        let stood = sim::report(|r| r.stood);
        assert!(late < 0.06 + stood, "{late} s late ({stood} s stood)");
    }

    #[test]
    fn a_film_plays_evenly_and_its_unshown_metadata_stays_out() {
        let _tv = sim::television(Plan::default());
        let mut p = Film::new(20.0, Some(8), 0.0..20.0).play();
        p.for_secs(2.5);
        assert!(p.asked.is_empty());
        let pictures = shown(1);
        assert!(pictures.len() > 35, "{}", pictures.len());
        assert_even(&pictures);
        sim::report(|r| {
            assert_eq!((r.loads.len(), r.holes, r.full), (1, 0, 0));
            for unit in &r.units {
                let kinds: Vec<u8> = bitstream::split_annexb_nals(unit)
                    .iter()
                    .map(|n| n[0] >> 1)
                    .collect();
                assert!(matches!(kinds[..], [1 | 19, 62]), "{kinds:?}");
            }
        });
        // In the middle of a tick of 90 kHz.
        let ns = (pictures[1].time * 1e9).round() as i64;
        assert_eq!(ns, timeline::mid_tick(42_000_000));
    }

    #[test]
    fn a_picture_that_stops_is_set_going_from_there() {
        for how in [Stops::Repeated, Stops::Quiet, Stops::Unnoticed] {
            let _tv = sim::television(Plan {
                stops: Some((1.0, how, 1)),
                // (Else it would take all there is without a word.)
                max_bytes: Some(120_000),
                ..Plan::default()
            });
            let mut p = Film::new(40.0, None, 0.0..40.0).play();
            p.until("a second start", |_| shown(2).len() > 20);
            assert_eq!(p.asked.len(), 1, "{how:?}");
            let (last, first) = (shown(1).last().unwrap().time, shown(2)[0]);
            // As near as what was told last: that is up to 0.2 s old.
            let off = match how {
                Stops::Repeated => 0.05,
                Stops::Quiet => 0.25,
                Stops::Unnoticed => f64::INFINITY,
            };
            let from = p.asked[0];
            assert!((from - last).abs() < off, "{how:?}: {from}, not {last}");
            // (The pipeline that starts there counts from the keyframe.)
            let seconds = first.time - (p.asked[0] % 1.001);
            assert!(seconds.abs() < 0.06, "{how:?}: {}", first.time);
            assert_even(&shown(2));
        }
    }

    #[test]
    fn dolby_vision_that_stops_goes_on_without_it() {
        for (stops, dolby) in [
            (Some((1.0, Stops::Repeated, 9)), Some(8)),
            // It never comes up.
            (None, Some(8)),
        ] {
            let _tv = sim::television(Plan {
                stops,
                dolby_only: true,
                ..Plan::default()
            });
            let mut p = Film::new(40.0, dolby, 0.0..40.0).play();
            p.until("a second start", |_| shown(2).len() > 20);
            assert_even(&shown(2));
            sim::report(|r| {
                let dolby: Vec<bool> = r.loads.iter().map(|l| l.contains("Dolby")).collect();
                assert_eq!(dolby, [true, false]);
            });
            // A jump does not bring it back.
            p.handle.send(EngineCommand::SeekAbsolute(20.0)).unwrap();
            p.until("a third", |_| shown(3).len() > 5);
            sim::report(|r| assert!(!r.loads[2].contains("Dolby")));
        }
    }

    #[test]
    fn a_stream_that_never_goes_is_given_up() {
        let _tv = sim::television(Plan {
            stops: Some((0.2, Stops::Repeated, 99)),
            ..Plan::default()
        });
        let mut p = Film::new(40.0, Some(5), 0.0..40.0).play();
        // For another decoder, or an error where there is none.
        let ours = |s: &EngineState| s.error.is_none() && s.hwdec == "starfish";
        p.until("it plays", |s| s.loaded && ours(s));
        p.until("another decoder", |s| !ours(s));
        let loads = sim::report(|r| r.loads.len());
        assert_eq!(
            loads,
            1 + STOOD_LIMIT as usize,
            "profile 5 is nothing without it"
        );
    }

    #[test]
    fn a_line_that_dies_stops_the_film_before_its_last_picture() {
        let _tv = sim::television(Plan::default());
        let mut p = Film::new(40.0, None, 0.0..40.0).play();
        p.for_secs(1.5);
        p.line.0.store(true, Ordering::Release);
        p.until("it stops", |s| s.buffering);
        let left = shown(1).last().unwrap().time;
        p.for_secs(1.0);
        // It stands there, sound and all.
        assert!(shown(1).last().unwrap().time - left < 0.1);
        p.line.0.store(false, Ordering::Release);
        let before = shown(1).len();
        p.until("it goes on", |_| shown(1).len() > before + 30);
        assert_even(&shown(1));
        assert!(p.asked.is_empty());
        // Once, with some pictures to go (it takes the television a moment),
        // but not while there is sound and picture for most of a second.
        sim::report(|r| {
            let stood = (r.stood * FPS) as usize;
            assert_eq!((r.loads.len(), r.pauses.len()), (1, 1));
            let left = r.pauses[0];
            assert!((3..=13 + stood).contains(&left), "{left} ({stood} stood)");
        });
    }

    /// As when its frame is chosen: held, sent there, and told to go on once that one shows.
    #[test]
    fn a_held_film_shows_the_picture_it_is_sent_to_and_goes_on_from_it() {
        let _tv = sim::television(Plan::default());
        let mut p = Film::new(40.0, None, 0.0..40.0).play();
        p.until("it plays", |_| shown(1).len() > 12);
        p.handle.send(EngineCommand::Pause).unwrap();
        p.until("it is held", |s| s.paused);
        let there = 24.0 * 20.0 / FPS;
        p.handle.send(EngineCommand::SeekAbsolute(there)).unwrap();
        // It comes up on that picture although it is held.
        p.until("it is there", |s| {
            let near = (s.position_secs - there).abs() < 0.1;
            near && s.seeks_shown == 1 && showing().is_some_and(|on| on.visible)
        });
        p.for_secs(0.3);
        assert!(p.handle.state().paused && shown(2).is_empty());
        p.handle.send(EngineCommand::Play).unwrap();
        p.until("it goes on", |s| !s.paused && shown(2).len() > 40);
        // (The pipeline that starts there counts from the keyframe.)
        assert!(shown(2)[0].time < 0.06, "{}", shown(2)[0].time);
        assert_even(&shown(2));
        assert!(p.asked.is_empty());
        sim::report(|r| assert_eq!((r.loads.len(), r.holes), (2, 0)));
    }

    #[test]
    fn a_film_held_as_it_opens_comes_up_and_waits_there() {
        for from in [0.0, 24.0 * 20.0 / FPS] {
            let _tv = sim::television(Plan::default());
            let film = Film::new(40.0, None, 0.0..40.0);
            let mut p = film.open(EngineConfig {
                start_secs: from,
                ..EngineConfig::default()
            });
            p.handle.send(EngineCommand::Pause).unwrap();
            p.until("its first picture is there", |s| {
                s.paused && showing().is_some_and(|on| on.visible)
            });
            p.for_secs(0.8);
            let s = p.handle.state();
            assert!(s.paused && (s.position_secs - from).abs() < 0.1, "{s:?}");
            assert!(shown(1).len() <= 1, "{:?}", shown(1));
            // The sound is Dolby as it is in the file: there is nothing to bring up slowly.
            p.handle.send(EngineCommand::FadeIn(1.8)).unwrap();
            p.handle.send(EngineCommand::Play).unwrap();
            p.until("it goes on", |s| !s.paused && shown(1).len() > 60);
            assert!(shown(1)[0].time < 0.06, "{}", shown(1)[0].time);
            assert_even(&shown(1));
            assert!(p.asked.is_empty());
            sim::report(|r| assert_eq!((r.loads.len(), r.holes), (1, 0)));
        }
    }

    #[test]
    fn a_film_plays_where_it_has_no_sound() {
        // A track that begins late, one that ended before the place sought.
        for (sound, from) in [(2.5..40.0, 0.0), (0.0..3.0, 20.0)] {
            let _tv = sim::television(Plan::default());
            let mut p = Film::new(40.0, None, sound).play();
            let mut load = 1;
            if from > 0.0 {
                p.until("it plays", |_| shown(1).len() > 5);
                p.handle.send(EngineCommand::SeekAbsolute(from)).unwrap();
                load = 2;
            }
            p.until("it goes on", |_| shown(load).len() > 90);
            assert_eq!(p.asked.len(), 0);
            assert_even(&shown(load));
            let time = p.handle.state().position_secs - from;
            assert!(
                (3.4..5.0).contains(&time),
                "{time}: the time goes with the picture"
            );
        }
    }

    #[test]
    fn a_full_pipeline_is_not_asked_all_the_time() {
        let _tv = sim::television(Plan {
            max_bytes: Some(60_000),
            ..Plan::default()
        });
        let began = Instant::now();
        let mut p = Film::new(40.0, None, 0.0..40.0).play();
        p.for_secs(2.0);
        assert!(p.asked.is_empty());
        assert_even(&shown(1));
        // Some 70 times a second, not a thousand.
        let full = sim::report(|r| r.full);
        let secs = began.elapsed().as_secs_f64();
        assert!(full >= 10, "{full}");
        assert!((full as f64) < 200.0 * secs, "{full} in {secs} s");
    }

    /// Not for Dolby first, and again a tenth of a second later for the sound
    /// it is changed to.
    #[test]
    fn a_film_with_its_sound_changed_from_the_start_loads_once() {
        let _tv = sim::television(Plan::default());
        let dsp = AudioDspSettings {
            spatial_audio: true,
            ..AudioDspSettings::default()
        };
        let mut p = Film::new(40.0, None, 0.0..40.0).play_with(dsp);
        p.until("it plays", |_| shown(1).len() > 24);
        assert!(p.handle.state().audio_dsp.spatial_audio);
        sim::report(|r| assert!(r.loads.len() == 1 && r.loads[0].contains("\"PCM\"")));
    }

    #[test]
    fn another_sound_loads_again_and_goes_on() {
        let _tv = sim::television(Plan::default());
        let mut p = Film::new(40.0, None, 0.0..40.0).play();
        p.for_secs(1.0);
        let night = AudioDspSettings {
            night_mode: true,
            ..AudioDspSettings::default()
        };
        p.handle.send(EngineCommand::SetAudioDsp(night)).unwrap();
        p.until("a second start", |_| shown(2).len() > 24);
        assert_even(&shown(2));
        sim::report(|r| {
            assert!(r.loads[0].contains("\"AC3\"") && r.loads[1].contains("\"PCM\""));
            assert_eq!(r.holes, 0);
        });
    }

    /// As the app opens a film while another one is on, and leaves it at that: a service's own
    /// clip came in its place, or the viewer went back.
    #[test]
    fn a_film_that_never_gets_its_turn_leaves_the_other_one_alone() {
        let _tv = sim::television(Plan::default());
        let mut p = Film::new(40.0, None, 0.0..40.0).play();
        p.until("it plays", |_| shown(1).len() > 12);
        p.handle.send(EngineCommand::Pause).unwrap();
        p.until("it is held", |s| s.paused);
        let other = Film::new(40.0, None, 0.0..40.0).open(EngineConfig {
            at_rest: true,
            ..EngineConfig::default()
        });
        p.for_secs(0.3);
        assert!(other.handle.state().paused);
        drop(other);
        p.for_secs(0.3);
        sim::report(|r| assert_eq!(r.loads.len(), 1, "it touched nothing"));
        let before = shown(1).len();
        p.handle.send(EngineCommand::Play).unwrap();
        p.until("it goes on", |_| shown(1).len() > before + 40);
        assert!(showing().is_some_and(|on| on.visible && !on.lost));
        assert_even(&shown(1));
        assert!(p.asked.is_empty());
        // Its turn, for one that does get it.
        let mut q = Film::new(40.0, None, 0.0..40.0).open(EngineConfig {
            at_rest: true,
            ..EngineConfig::default()
        });
        drop(p);
        q.handle.send(EngineCommand::Rest(false)).unwrap();
        q.handle.send(EngineCommand::Play).unwrap();
        q.until("the next film", |_| shown(2).len() > 12);
        assert_even(&shown(2));
    }

    #[test]
    fn a_film_whose_sound_outlasts_its_picture_comes_to_its_end() {
        let _tv = sim::television(Plan::default());
        let mut p = Film::new(6.0, None, 0.0..6.0).without(2.0..9.0).play();
        p.until("the end", |s| s.ended);
        assert!(p.asked.is_empty());
        sim::report(|r| assert_eq!(r.loads.len(), 1));
    }

    #[test]
    fn a_film_goes_on_past_a_hole_in_its_pictures() {
        let _tv = sim::television(Plan::default());
        let film = Film::new(9.0, None, 0.0..9.0).without(2.0..4.0);
        let mut p = film.play();
        p.until("the pictures after it", |_| {
            shown(1).iter().any(|s| s.time > 5.0)
        });
        assert!(p.asked.is_empty(), "{:?}", p.asked);
        let shown = shown(1);
        let (before, after): (Vec<_>, Vec<_>) = shown.into_iter().partition(|s| s.time < 3.0);
        assert_even(&before);
        assert_even(&after);
    }

    #[test]
    fn two_changes_of_the_sound_in_a_row_are_both_answered() {
        let _tv = sim::television(Plan::default());
        let mut p = Film::new(40.0, None, 0.0..40.0).play();
        p.for_secs(1.0);
        let night = |on| {
            EngineCommand::SetAudioDsp(AudioDspSettings {
                night_mode: on,
                ..AudioDspSettings::default()
            })
        };
        p.handle.send(night(true)).unwrap();
        p.until("a second load", |_| sim::report(|r| r.loads.len() == 2));
        p.handle.send(night(false)).unwrap();
        let since = Instant::now();
        p.until("a third", |_| shown(3).len() > 12);
        assert!(since.elapsed() < Duration::from_secs(4));
        sim::report(|r| assert!(r.loads[2].contains("\"AC3\"")));
    }

    #[test]
    fn another_track_of_another_kind_loads_the_pipeline_once() {
        let _tv = sim::television(Plan::default());
        let mut p = Film::new(40.0, None, 0.0..40.0).in_two_languages().play();
        p.for_secs(1.0);
        p.handle.send(EngineCommand::SelectAudio(3)).unwrap();
        p.until("it goes on", |_| shown(2).len() > 24);
        p.handle.send(EngineCommand::SetSpeed(1.5)).unwrap();
        p.until("faster", |_| shown(3).len() > 24);
        assert!(p.asked.is_empty(), "nobody else asked for it");
        sim::report(|r| {
            assert_eq!(r.loads.len(), 3);
            assert!(r.loads[1].contains("\"AC3 PLUS\"") && r.loads[2].contains("\"PCM\""));
        });
    }

    #[test]
    fn an_error_in_mid_film_goes_on_from_the_picture_on_the_screen() {
        let _tv = sim::television(Plan {
            breaks: Some((1.0, 1)),
            ..Plan::default()
        });
        let mut p = Film::new(40.0, None, 0.0..40.0).play();
        p.until("a second start", |_| shown(2).len() > 20);
        assert_eq!(p.asked.len(), 1);
        let last = shown(1).last().unwrap().time;
        assert!((p.asked[0] - last).abs() < 0.3, "{} for {last}", p.asked[0]);
        assert_even(&shown(2));
        assert!(p.handle.state().error.is_none());
        drop(p);
        drop(_tv);
        // One that breaks every time is given up.
        let _tv = sim::television(Plan {
            breaks: Some((0.3, 99)),
            ..Plan::default()
        });
        let mut p = Film::new(40.0, None, 0.0..40.0).play();
        p.until("it is given up", |s| {
            s.error.is_some() || s.hwdec != "starfish"
        });
        sim::report(|r| assert!(r.loads.len() <= 5, "{}", r.loads.len()));
    }

    #[test]
    fn a_television_that_takes_nothing_is_not_asked_for_ever() {
        let _tv = sim::television(Plan {
            refuses: true,
            ..Plan::default()
        });
        let mut p = Film::new(40.0, None, 0.0..40.0).play();
        p.until("an error", |s| s.error.is_some() || s.hwdec != "starfish");
        sim::report(|r| assert!(r.loads.len() <= 3, "{}", r.loads.len()));
    }
}

/// HLG as DVB has it: the parameter sets name a transfer old sets know, and a
/// message behind them the one that is meant.
#[test]
fn a_broadcast_says_in_a_message_that_it_is_hlg() {
    let mut s = NalStream {
        hevc: true,
        transfer: Some(TransferFunction::Sdr),
        ..NalStream::default()
    };
    let (sps, sei) = (
        [HEVC_SPS << 1, 1, 0],
        [HEVC_PREFIX_SEI << 1, 1, 147, 1, 18, 0x80],
    );
    s.note_light(&[&sps, &sei]);
    assert_eq!(s.light.preferred_transfer, Some(TransferFunction::Hlg));
    // It is said again with every sequence, or holds no more.
    s.note_light(&[&sei[..2]]);
    assert_eq!(s.light.preferred_transfer, Some(TransferFunction::Hlg));
    s.note_light(&[&sps]);
    assert_eq!(s.light.preferred_transfer, None);
}
