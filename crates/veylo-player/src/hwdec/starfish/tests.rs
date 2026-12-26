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
            let source = ReadAhead::around(Box::new(self), cancel);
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
        frames: crossbeam_channel::Receiver<crate::engine::EngineFrame>,
        line: Arc<Line>,
        revive: Revive,
        /// Where the stream was asked for again.
        asked: Vec<f64>,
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
}
