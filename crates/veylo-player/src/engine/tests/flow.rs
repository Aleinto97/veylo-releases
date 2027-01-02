//! What a film does when its source, its sound or its decoder does not do as it should.

use super::*;

/// The fake clip as a channel that is on the air: no length, and so much of it so far.
fn channel(secs: f64) -> FakeDemuxer {
    let mut demuxer = FakeDemuxer::new(secs, Arc::default());
    demuxer.live = true;
    demuxer.info.duration_secs = 0.0;
    demuxer
}

fn worker_of(demuxer: FakeDemuxer, config: EngineConfig) -> BuiltWorker {
    let decoder = Some(fake_decoder() as Box<dyn VideoDecoder>);
    build_worker(config, Box::new(demuxer), decoder, None).expect("build")
}

/// [`worker_with_audio`] on a clip whose sound is there too, changed by `with`.
#[cfg(not(target_os = "android"))]
fn worker_with_sound(secs: f64, with: impl FnOnce(&mut FakeDemuxer)) -> BuiltWorker {
    let mut b = worker_with_audio(secs);
    let mut clip = FakeDemuxer::new(secs, Arc::default());
    clip.add_audio_packets();
    clip.audio = 4;
    with(&mut clip);
    b.worker.demuxer = Box::new(clip);
    b.worker.seek_to(0.0);
    b
}

/// Runs `w` for `time`, as its thread would.
fn run_for(w: &mut Worker, time: Duration) {
    let until = Instant::now() + time;
    while Instant::now() < until {
        pump(w);
        w.poll_commands();
        thread::sleep(Duration::from_millis(1));
    }
}

/// [`pump_until`] at the pace of the film.
fn play_until(w: &mut Worker, what: &str, done: impl Fn(&Worker) -> bool) {
    let until = Instant::now() + TIMEOUT;
    while !done(w) {
        assert!(Instant::now() < until, "{what} never happened");
        pump(w);
        thread::sleep(Duration::from_millis(1));
    }
}

/// Regression: a channel opened again at the place it had reached (Retry, another source) waited for
/// that long before it showed anything, and a step past its newest second did too.
#[test]
fn a_channel_is_joined_at_its_edge_and_never_left_behind_it() {
    let config = EngineConfig {
        start_secs: 2400.0,
        ..plain_config()
    };
    let mut b = worker_of(channel(10.0), config);
    let w = &mut b.worker;
    pump_until(w, "a picture", |w| w.last_delivered_pts.is_some());
    assert!(w.position() < 1.0);
    assert_eq!(w.state.warning, None);
    w.seek_to(60.0);
    assert!(w.position() <= 10.0, "{}", w.position());
    pump_until(w, "a picture there", |w| w.last_delivered_pts.is_some());
    assert!(w.last_delivered_pts.unwrap() > 7.0);
    // Nothing goes back by a step forward.
    w.clock.set_time(9.5);
    w.seek_to(19.5);
    assert!(w.position() >= 9.5);
}

/// Regression: a sound track that decodes to nothing stopped the film twenty times a second.
#[cfg(not(target_os = "android"))]
#[test]
fn a_film_whose_sound_gives_nothing_plays_on_without() {
    let mut b = worker_with_sound(30.0, |clip| {
        for p in clip
            .packets
            .iter_mut()
            .filter(|p| p.kind == TrackKind::Audio)
        {
            p.data = vec![0x64, 0x58, 0x20, 0x25, 0, 0, 0, 0];
        }
    });
    let w = &mut b.worker;
    w.audio_dec =
        Some(AudioDecoder::new(&audio_track(4, AudioCodec::Unknown("A_DTS".into()))).unwrap());
    pump_until(w, "playback", |w| !w.buffering);
    let from = w.position();
    let began = Instant::now();
    run_for(w, Duration::from_millis(1500));
    let (went, took) = (w.position() - from, began.elapsed().as_secs_f64());
    assert!(went > took - 0.3, "{went} s of film in {took} s");
    assert!(w.diag.snap.rebuffer.count <= 1);
    assert_eq!(w.state.error, None);
}

/// Regression: while the source was opened again, up to a minute long, no press was answered.
#[test]
fn presses_are_answered_while_the_source_is_opened_again() {
    let (mut b, _, _, _) = manual_worker(10.0);
    let tx = b.cmd_tx.clone();
    let w = &mut b.worker;
    pump_until(w, "playback", |w| !w.buffering);
    let may_answer = Arc::new(AtomicBool::new(false));
    let gate = Arc::clone(&may_answer);
    w.reopen = Some(Arc::new(move |_, _| {
        while !gate.load(Ordering::Acquire) {
            thread::sleep(Duration::from_millis(5));
        }
        Ok((
            Box::new(FakeDemuxer::new(10.0, Arc::default())) as Box<dyn Demuxer>,
            None,
        ))
    }));
    w.connection_lost(&PlayerError::Network("connection reset".into()));
    w.reconnect.as_mut().unwrap().next_at = Instant::now();
    assert!(w.try_reconnect());
    assert!(w.reopening.is_some() && w.reconnect.is_some());
    assert!(!w.try_reconnect(), "one attempt at a time");
    tx.send(EngineCommand::Pause).unwrap();
    let _ = w.process_commands(None);
    assert!(w.paused);
    // Nobody answers for a while: the host may say so.
    w.refresh_state();
    assert!(!w.state.offline);
    w.reopening.as_mut().unwrap().1 -= NO_ANSWER;
    w.refresh_state();
    assert!(w.state.offline);
    may_answer.store(true, Ordering::Release);
    play_until(w, "the new connection", |w| w.reconnect.is_none());
    assert!(w.reopening.is_none());
    w.refresh_state();
    assert!(!w.state.offline && w.paused);
}

/// Regression: with the connection lost, a step back into what was loaded showed nothing until it
/// was back.
#[test]
fn a_seek_that_works_needs_no_new_connection() {
    let (mut b, _, _, _) = manual_worker(10.0);
    let w = &mut b.worker;
    let opened = reopen_as(w, |_| {});
    pump_until(w, "playback", |w| !w.buffering);
    w.connection_lost(&PlayerError::Network("connection reset".into()));
    assert!(w.seek_to(1.0));
    assert!(w.reconnect.is_none());
    pump_until(w, "a picture", |w| w.last_delivered_pts.is_some());
    assert_eq!(opened.load(Ordering::SeqCst), 0);
}

/// Regression: pausing while the film loaded after a stall counted as its end, and playing on as
/// another one, with a longer wait.
#[test]
fn a_pause_while_a_stall_loads_is_no_second_stall() {
    let (mut b, _, _, _) = manual_worker(10.0);
    let w = &mut b.worker;
    pump_until(w, "playback", |w| !w.buffering);
    w.start_rebuffering(RebufferCause::VideoStarved);
    w.queue.clear();
    w.pending_video.clear();
    assert_eq!(w.stalls, 1);
    w.set_paused(true);
    w.update_buffering();
    assert!(w.rebuffering && w.buffering);
    w.set_paused(false);
    w.update_buffering();
    assert_eq!(w.stalls, 1);
    pump_until(w, "its end", |w| !w.buffering);
}

/// Regression: a file with its rest missing counted as played to the end.
#[test]
fn a_file_that_breaks_off_is_no_film_that_ended() {
    let mut clip = FakeDemuxer::new(2.0, Arc::default());
    clip.info.duration_secs = 100.0;
    let mut b = worker_of(clip, plain_config());
    let w = &mut b.worker;
    play_until(w, "its end", |w| w.halted);
    w.refresh_state();
    let error = w.state.error.clone().expect("told");
    assert!(
        error.starts_with("the file breaks off at 2 s of 100"),
        "{error}"
    );
    assert!(!w.state.ended);
    assert!((1.5..2.5).contains(&w.state.position_secs));
    // Its last minute, or its last pictures, may be missing.
    let mut clip = FakeDemuxer::new(1.0, Arc::default());
    clip.info.duration_secs = 50.0;
    let mut b = worker_of(clip, plain_config());
    play_until(&mut b.worker, "its end", |w| w.ended);
    assert_eq!(b.worker.state.error, None);
}

/// Regression: the picture of a new place waited, decoded, until enough of the film was loaded.
#[cfg(not(target_os = "android"))]
#[test]
fn the_first_picture_of_a_place_is_shown_while_the_rest_loads() {
    // (No packet of the sound comes, so there is more to wait for.)
    let mut b = worker_with_audio(10.0);
    let w = &mut b.worker;
    w.seek_to(5.01);
    pump_until(w, "a picture", |w| w.last_delivered_pts.is_some());
    assert!(w.buffering && w.clock.is_paused());
    assert!((w.last_delivered_pts.unwrap() - 5.04).abs() < 0.03);
    // Only the first: the others come in their time.
    let shown = w.last_delivered_pts;
    w.present_due();
    assert_eq!(w.last_delivered_pts, shown);
}

/// A clip that takes a while over a seek and over another track, and what the clock did meanwhile.
struct Loads {
    clip: FakeDemuxer,
    clock: Arc<MasterClock>,
    stood: Arc<Mutex<Vec<bool>>>,
}
impl Loads {
    fn load(&self) {
        thread::sleep(Duration::from_millis(30));
        self.stood.lock().unwrap().push(self.clock.is_paused());
    }
}
impl Demuxer for Loads {
    fn info(&self) -> &MediaInfo {
        self.clip.info()
    }
    fn next_packet(&mut self) -> Result<Option<Packet>> {
        self.clip.next_packet()
    }
    fn seek(&mut self, time_secs: f64) -> Result<()> {
        self.load();
        self.clip.seek(time_secs)
    }
    fn select_audio_track(&mut self, track_id: u32) -> Result<()> {
        self.load();
        self.clip.select_audio_track(track_id)
    }
}

/// Regression: a web stream loads the new place inside its seek, and the old one went on sounding.
#[test]
fn the_old_place_is_silent_while_the_new_one_loads() {
    let (mut b, _, _, _) = manual_worker(10.0);
    let w = &mut b.worker;
    pump_until(w, "playback", |w| !w.buffering);
    let stood: Arc<Mutex<Vec<bool>>> = Arc::default();
    w.demuxer = Box::new(Loads {
        clip: FakeDemuxer::new(10.0, Arc::default()),
        clock: Arc::clone(&w.clock),
        stood: Arc::clone(&stood),
    });
    assert!(!w.clock.is_paused());
    w.seek_to(5.0);
    assert_eq!(take(&stood), [true]);
    pump_until(w, "playback", |w| !w.buffering);
    let at = w.position();
    w.select_audio_index(1);
    assert_eq!(take(&stood), [true]);
    assert!((w.position() - at).abs() < 0.02 && !w.clock.is_paused());
    // One that fails leaves everything as it was.
    pump_until(w, "playback", |w| !w.buffering);
    let mut clip = FakeDemuxer::new(10.0, Arc::default());
    clip.seek_fail = Some(SeekFail::Unseekable);
    w.demuxer = Box::new(clip);
    assert!(!w.seek_to(2.0));
    assert!(!w.buffering && !w.clock.is_paused());
}

/// Regression: a track of a web stream was loaded to its end before the next press was heard.
#[test]
fn choosing_a_track_gives_way_to_the_next_press() {
    /// Its tracks take for ever, until they are not waited for any more.
    struct Slow(FakeDemuxer, CancelToken, Arc<AtomicBool>);
    impl Demuxer for Slow {
        fn info(&self) -> &MediaInfo {
            self.0.info()
        }
        fn next_packet(&mut self) -> Result<Option<Packet>> {
            self.0.next_packet()
        }
        fn seek(&mut self, time_secs: f64) -> Result<()> {
            self.0.seek(time_secs)
        }
        fn select_audio_track(&mut self, track_id: u32) -> Result<()> {
            let began = Instant::now();
            while !self.2.load(Ordering::Acquire) {
                if self.1.gives_way(began) {
                    return Err(PlayerError::Network("cancelled".into()));
                }
                thread::sleep(Duration::from_millis(5));
            }
            self.0.select_audio_track(track_id)
        }
    }
    let (mut b, _, _, _) = manual_worker(10.0);
    let (tx, cancel) = (b.cmd_tx.clone(), b.cancel.clone());
    let w = &mut b.worker;
    pump_until(w, "playback", |w| !w.buffering);
    let loaded = Arc::new(AtomicBool::new(false));
    let selects = Arc::new(AtomicUsize::new(0));
    let clip = FakeDemuxer::new(10.0, Arc::clone(&selects));
    w.demuxer = Box::new(Slow(clip, cancel.clone(), Arc::clone(&loaded)));
    let pause = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        tx.send(EngineCommand::Pause).unwrap();
        cancel.interrupt();
    });
    let asked = Instant::now();
    w.select_audio_index(1);
    assert!(asked.elapsed() < Duration::from_secs(2));
    pause.join().unwrap();
    assert_eq!((w.audio_index, w.resume_track), (Some(0), Some(1)));
    assert_eq!(w.state.selected_audio_id, Some(4), "shown as chosen");
    let _ = w.process_commands(None);
    assert!(w.paused);
    // Then the track is chosen after all.
    loaded.store(true, Ordering::Release);
    let index = w.resume_track.take().unwrap();
    w.select_audio_index(index);
    assert_eq!(
        (w.audio_index, selects.load(Ordering::SeqCst)),
        (Some(1), 1)
    );
    assert_eq!(w.state.warning, None);
}

/// Regression: a place saved in a longer cut ended the film at once.
#[test]
fn a_place_past_the_end_of_this_file_starts_it_from_the_beginning() {
    let mut fake = Fake::new(10.0);
    fake.config.start_secs = 60.0;
    let ((handle, frames, _), _) = fake.start();
    let first = frame_where(&frames, "the first picture", |_| true);
    assert!(first.pts_secs() < 0.05, "{}", first.pts_secs());
    let st = handle.state();
    assert!(!st.ended);
    let warning = st.warning.clone().unwrap_or_default();
    assert!(warning.starts_with("seek to 60"), "{warning}");
    drop(handle);
}

/// Regression: the last word of a film was cut off by as much as the way to the ear takes.
#[cfg(not(target_os = "android"))]
#[test]
fn the_end_waits_for_the_sound_on_its_way() {
    let mut b = worker_with_audio(0.4);
    let w = &mut b.worker;
    pump_until(w, "playback", |w| !w.buffering);
    // As a device says it, 300 ms from the ear.
    w.clock.on_audio_callback(None, 0.3, 480, 48_000);
    play_until(w, "nothing left to hand over", |w| {
        w.drained_since.is_some()
    });
    assert!(!w.ended);
    let began = Instant::now();
    play_until(w, "the end", |w| w.ended);
    let took = began.elapsed();
    assert!(took >= Duration::from_millis(250), "{took:?}");
    assert!(took < MAX_LAST_SOUND, "{took:?}");
}

/// Regression: once the pictures were over, all the rest of the sound was read and decoded at once.
#[cfg(not(target_os = "android"))]
#[test]
fn a_track_of_pictures_that_ends_early_leaves_the_sound_its_time() {
    let mut b = worker_with_sound(120.0, |clip| {
        clip.packets
            .retain(|p| p.kind != TrackKind::Video || p.pts_secs < 1.0);
        for p in clip
            .packets
            .iter_mut()
            .filter(|p| p.kind == TrackKind::Audio)
        {
            // 40 ms of 48 kHz stereo.
            p.data = vec![0; 1_920 * 4];
        }
    });
    let w = &mut b.worker;
    pump_until(w, "playback", |w| !w.buffering);
    run_for(w, Duration::from_millis(1500));
    let held = w.audio_out.as_ref().unwrap().buffered_secs();
    assert!(held > 0.5 && held < 9.0, "{held} s decoded ahead");
    // A picture that stands is no stall. (A busy machine may bring one for a moment, and a sound
    // device that was asleep takes its time to begin: what counts is that it gets there.)
    let until = Instant::now() + Duration::from_secs(20);
    while w.buffering || w.position() <= 1.2 {
        let at = w.position();
        assert!(Instant::now() < until, "the sound alone stands at {at} s");
        run_for(w, Duration::from_millis(50));
    }
}

/// Regression: a channel that had stopped repeated its last seconds without end.
#[test]
fn a_channel_with_nothing_new_is_given_up() {
    let mut first = channel(2.0);
    first.fail_after = Some(51);
    let mut b = worker_of(first, plain_config());
    let w = &mut b.worker;
    let opened = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&opened);
    w.reopen = Some(Arc::new(move |_, _| {
        count.fetch_add(1, Ordering::SeqCst);
        let mut again = channel(2.0);
        again.fail_after = Some(51);
        Ok((Box::new(again) as Box<dyn Demuxer>, None))
    }));
    let until = Instant::now() + Duration::from_secs(30);
    while w.state.error.is_none() {
        assert!(Instant::now() < until, "opened {opened:?} times");
        if let Some(r) = w.reconnect.as_mut() {
            r.next_at = Instant::now();
        }
        pump(w);
        thread::sleep(Duration::from_millis(1));
    }
    assert!(opened.load(Ordering::SeqCst) <= RECONNECT_BACKOFF.len() + 1);
}

#[test]
fn only_a_server_that_answers_costs_an_attempt() {
    let inside = |e: PlayerError| PlayerError::Io(std::io::Error::other(e));
    let net = |m: &str| PlayerError::Network(m.into());
    assert!(!server_answered(&inside(net("connect: no route"))));
    assert!(server_answered(&inside(net("a GET: HTTP 503 Busy"))));
    assert!(server_answered(&PlayerError::Io(
        std::io::ErrorKind::NotFound.into()
    )));
}

/// Regression: with no sound device left the film never ended.
#[cfg(not(target_os = "android"))]
#[test]
fn a_film_without_a_sound_device_ends_all_the_same() {
    let mut b = worker_with_sound(2.0, |_| {});
    let w = &mut b.worker;
    pump_until(w, "playback", |w| !w.buffering);
    let frame = crate::AudioFrame {
        pts_secs: 0.0,
        sample_rate: 48_000,
        channels: 2,
        samples: vec![0.1; 96_000 * 2],
    };
    w.audio_out.as_ref().unwrap().push_frame(&frame).unwrap();
    w.clock.set_time(10.0);
    play_until(w, "the end", |w| w.ended);
    assert_eq!(w.state.error, None);
}

/// Regression: a device far from the ear (AirPlay), or a sound set well ahead of its picture, was
/// taken for one that had stopped, and switched off after every seek.
#[cfg(not(target_os = "android"))]
#[test]
fn a_device_far_from_the_ear_is_not_a_stalled_one() {
    let mut b = worker_with_audio(60.0);
    let w = &mut b.worker;
    w.seek_to(10.0);
    pump_until(w, "playback", |w| !w.buffering);
    let window = AUDIO_CLOCK_STALL_WINDOW;
    w.clock_watch = None;
    w.check_audio_clock_stall();
    // The device takes over, two seconds from the ear: the clock goes back by that.
    w.clock.on_audio_callback(Some(10.0), 2.0, 1024, 48_000);
    assert!(w.clock.current_time() < 8.5);
    w.check_audio_clock_stall();
    w.clock_watch.as_mut().unwrap().since -= window;
    w.clock_watch.as_mut().unwrap().start -= window.as_secs_f64();
    w.check_audio_clock_stall();
    assert!(w.audio_out.is_some());
    // At the start of a film it stands at 0 for as long.
    w.seek_to(0.0);
    pump_until(w, "playback", |w| !w.buffering);
    for (way, stays) in [(2.0, true), (6.0, false)] {
        w.clock_watch = None;
        w.clock.set_time(0.0);
        w.check_audio_clock_stall();
        for _ in 0..2 {
            w.clock_watch.as_mut().unwrap().since -= window;
            w.clock.on_audio_callback(Some(0.0), way, 1024, 48_000);
            w.check_audio_clock_stall();
        }
        assert_eq!(w.audio_out.is_some(), stays, "{way} s from the ear");
    }
    assert!(w.state.audio_error.is_some());
}

/// Gives no picture whatever it is given, or an error with each packet.
struct Mute {
    fails: bool,
    decodes: Arc<AtomicUsize>,
}
impl VideoDecoder for Mute {
    fn name(&self) -> &str {
        "mute"
    }
    fn decode(&mut self, _: &Packet) -> Result<Vec<VideoFrame>> {
        self.decodes.fetch_add(1, Ordering::SeqCst);
        match self.fails {
            true => Err(PlayerError::Bitstream("corrupt slice".into())),
            false => Ok(Vec::new()),
        }
    }
    fn flush(&mut self) -> Result<Vec<VideoFrame>> {
        Ok(Vec::new())
    }
    fn reset(&mut self) -> Result<()> {
        Ok(())
    }
}

/// Regression: with a software decoder that gives no picture the whole film was read before
/// anything was said.
#[test]
fn a_decoder_that_shows_nothing_is_given_up_soon() {
    for fails in [false, true] {
        let decodes = Arc::new(AtomicUsize::new(0));
        let decoder = Box::new(Mute {
            fails,
            decodes: Arc::clone(&decodes),
        });
        let clip = Box::new(FakeDemuxer::new(60.0, Arc::default()));
        let (handle, _frames, _) = launch(plain_config(), clip, Some(decoder), None).unwrap();
        let st = wait_for(&handle, "the end of it", |s| !s.loaded);
        assert!(st.error.is_some());
        assert!(decodes.load(Ordering::SeqCst) < 100, "fails: {fails}");
        drop(handle);
    }
}

/// Regression: with a decoder a little too slow no picture was shown any more after the first.
#[test]
fn a_decoder_that_cannot_keep_up_shows_a_picture_now_and_then() {
    struct Slow(Box<FakeDecoder>);
    impl VideoDecoder for Slow {
        fn name(&self) -> &str {
            "slow"
        }
        fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
            thread::sleep(Duration::from_millis(60));
            self.0.decode(packet)
        }
        fn flush(&mut self) -> Result<Vec<VideoFrame>> {
            Ok(Vec::new())
        }
        fn reset(&mut self) -> Result<()> {
            Ok(())
        }
    }
    let clip = Box::new(FakeDemuxer::new(30.0, Arc::default()));
    let decoder = Box::new(Slow(fake_decoder()));
    let (handle, frames, _) = launch(plain_config(), clip, Some(decoder), None).unwrap();
    frame_where(&frames, "the first picture", |_| true);
    collect_for(&frames, Duration::from_millis(1500));
    let shown = collect_for(&frames, Duration::from_millis(1500));
    assert!(shown.len() >= 5, "{} in a second and a half", shown.len());
    assert_increasing(&shown);
    drop(handle);
}

/// Regression: a file with its sound far behind its picture crawled: pictures were held up to a
/// count that did not reach to the sound.
#[cfg(not(target_os = "android"))]
#[test]
fn sound_far_behind_its_picture_is_read_for() {
    let mut b = worker_with_audio(60.0);
    let w = &mut b.worker;
    pump_until(w, "playback", |w| !w.buffering);
    let packet = |i: usize| Packet {
        track_id: 1,
        kind: TrackKind::Video,
        pts_secs: i as f64 / FPS,
        dts_secs: i as f64 / FPS,
        duration_secs: 1.0 / FPS,
        is_keyframe: false,
        data: vec![0; 10],
    };
    w.pending_video.clear();
    (0..MAX_PENDING_VIDEO_PACKETS).for_each(|i| w.pending_video.push_back(packet(i)));
    w.demux_eos = false;
    // The sound keeps up: enough is held.
    w.last_video_read_pts = Some(12.0);
    w.last_audio_read_pts = Some(11.9);
    assert!(!w.wants_packet());
    // It lies three seconds back in the file, and runs out.
    w.last_audio_read_pts = Some(9.0);
    assert!(w.wants_packet());
    // There is an end to that.
    (0..200).for_each(|i| w.pending_video.push_back(packet(i)));
    assert!(!w.wants_packet());
}

/// Regression: after a seek in a transport stream the sound from before the place was played, and
/// the picture waited for it.
#[cfg(not(target_os = "android"))]
#[test]
fn a_seek_begins_with_the_sound_of_its_place() {
    let mut b = worker_with_audio(60.0);
    let w = &mut b.worker;
    w.seek_to(10.0);
    pump_until(w, "the picture there", |w| w.seek_floor.is_none());
    let mut hear = |at: f64| {
        w.play_audio_packet(&Packet {
            track_id: 4,
            kind: TrackKind::Audio,
            pts_secs: at,
            dts_secs: at,
            duration_secs: 0.04,
            is_keyframe: true,
            data: vec![0; 1_920 * 4],
        });
        w.audio_out.as_ref().unwrap().buffered_secs()
    };
    assert_eq!(hear(9.5), 0.0);
    assert_eq!(hear(9.9), 0.0);
    assert!(hear(10.0) > 0.03);
}

#[test]
fn times_that_start_anew_go_on() {
    let mut rebase = Rebase::default();
    let mut at = |kind: TrackKind, pts: f64| {
        let mut packet = Packet {
            track_id: 1,
            kind,
            data: Vec::new(),
            pts_secs: pts,
            dts_secs: pts,
            duration_secs: 0.04,
            is_keyframe: true,
        };
        rebase.map(&mut packet);
        (packet.pts_secs * 100.0).round() / 100.0
    };
    use TrackKind::{Audio, Subtitle, Video};
    assert_eq!(at(Video, 3600.0), 3600.0);
    assert_eq!(at(Audio, 3599.9), 3599.9);
    // Pictures come out of their order, which is no jump.
    assert_eq!(at(Video, 3599.92), 3599.92);
    // The clock of the file is set back, the pictures first.
    assert_eq!(at(Video, 0.0), 3600.04);
    assert_eq!(at(Audio, 3599.94), 3599.94);
    assert_eq!(at(Audio, 0.0), 3599.98);
    assert_eq!(at(Video, 1.0), 3601.04);
    assert_eq!(at(Subtitle, 1.0), 3601.04);
    assert_eq!(at(Audio, 1.0), 3600.98);
}

/// The packets of a film with many sound tracks are less than what comes over the line.
#[test]
fn what_is_loaded_ahead_is_measured_by_the_whole_file() {
    let (length, secs) = (36_000_000_000, 7200.0);
    let need = |measured| start_lead_bytes(4.0, measured, length, secs, u64::MAX);
    assert_eq!(need(Some(3.5e6)), Some(20_000_000));
    // A costly scene counts for more.
    assert_eq!(need(Some(9e6)), Some(36_000_000));
    assert_eq!(need(None), Some(20_000_000));
}

/// A worker on a file of [`crate::demux::mkv::tests::talking_file`], with its text track chosen.
fn talking_film(name: &str, lines: &[(u64, u64, &str)]) -> (BuiltWorker, PathBuf) {
    let path = std::env::temp_dir().join(format!("veylo-{name}-{}.mkv", std::process::id()));
    std::fs::write(&path, crate::demux::mkv::tests::talking_file(lines, &[])).unwrap();
    let demuxer = crate::demux::open_file(&path).unwrap();
    let config = EngineConfig {
        source: path.to_string_lossy().into_owned(),
        ..plain_config()
    };
    let decoder = Some(fake_decoder() as Box<dyn VideoDecoder>);
    let mut b = build_worker(config, demuxer, decoder, None).expect("build");
    let i = (b.worker.subtitle_tracks.iter())
        .position(|t| t.track_id == 3)
        .unwrap();
    b.worker.set_subtitle_source(SubtitleSource::Track(i), true);
    (b, path)
}

/// What is said at `at`, once it is there.
fn said_soon(w: &mut Worker, at: f64) -> Option<String> {
    let until = Instant::now() + TIMEOUT;
    while Instant::now() < until {
        pump(w);
        if w.coming.is_none() {
            if let (Some(text), ..) = w.active_subtitle_all(at) {
                return Some(text);
            }
        }
        thread::sleep(Duration::from_millis(1));
    }
    None
}

/// Regression: in Matroska the line being said was away after a seek, until the next one began;
/// also after choosing the subtitles, which seeks to where the film is.
#[test]
fn the_line_being_said_is_there_after_a_seek() {
    let (mut b, path) = talking_film(
        "said",
        &[(8_500, 3_000, "Being said"), (12_000, 900, "Next")],
    );
    let w = &mut b.worker;
    w.set_paused(true);
    w.seek_to(10.9);
    assert_eq!(said_soon(w, 10.9).as_deref(), Some("Being said"));
    // The film brings the rest.
    w.set_paused(false);
    assert_eq!(said_soon(w, 12.5).as_deref(), Some("Next"));
    // Off and on again in the middle of it.
    w.set_paused(true);
    w.seek_to(10.9);
    w.set_subtitle_source(SubtitleSource::Off, true);
    assert_eq!(w.active_subtitle_all(10.9).0, None);
    let i = w
        .subtitle_tracks
        .iter()
        .position(|t| t.track_id == 3)
        .unwrap();
    w.set_subtitle_source(SubtitleSource::Track(i), true);
    assert_eq!(said_soon(w, 10.9).as_deref(), Some("Being said"));
    let _ = std::fs::remove_file(path);
}

/// Regression: subtitles set to come seconds earlier were cut short, or never came: the film was
/// not read that far yet.
#[test]
fn subtitles_set_to_come_much_earlier_are_read_ahead_of_the_film() {
    let lines: Vec<(u64, u64, String)> = (0..14)
        .map(|i| (i * 2_000 + 500, 1_000, format!("Line {i}")))
        .collect();
    let lines: Vec<_> = lines.iter().map(|l| (l.0, l.1, l.2.as_str())).collect();
    let (mut b, path) = talking_film("early", &lines);
    let w = &mut b.worker;
    pump_until(w, "playback", |w| !w.buffering);
    w.set_paused(true);
    w.seek_to(1.0);
    w.handle_command(EngineCommand::SetSubtitleDelay(-8.0));
    // Second 9 of the film's lines, long before it is read.
    assert_eq!(said_soon(w, 1.0).as_deref(), Some("Line 4"));
    assert!(w.scout.is_some());
    // Back to their time: they come with the film again, the first of them too.
    w.handle_command(EngineCommand::SetSubtitleDelay(0.0));
    assert_eq!(said_soon(w, 1.0).as_deref(), Some("Line 0"));
    assert!(w.scout.is_none());
    let _ = std::fs::remove_file(path);
}

/// A disc shows what is said in a foreign language without subtitles: the few pictures of a track
/// that are marked so.
#[test]
fn pictures_marked_as_forced_are_shown_with_subtitles_off() {
    use crate::subs::pgs::tests::{clear_display_set, white_display_set};
    let mut marked = white_display_set();
    // (The flags of its one object.)
    marked[3 + 11 + 3] = 0x40;
    let sets = [
        (1_000, white_display_set()),
        (2_000, clear_display_set()),
        (3_000, marked),
        (4_000, clear_display_set()),
    ];
    let path = std::env::temp_dir().join(format!("veylo-forced-{}.mkv", std::process::id()));
    std::fs::write(&path, crate::demux::mkv::tests::talking_file(&[], &sets)).unwrap();
    let demuxer = crate::demux::open_file(&path).unwrap();
    let decoder = Some(fake_decoder() as Box<dyn VideoDecoder>);
    let mut b = build_worker(plain_config(), demuxer, decoder, None).expect("build");
    let w = &mut b.worker;
    let shown = |w: &mut Worker, at: f64| {
        w.refresh_subtitles(at);
        w.state.subtitle_bitmap_id != 0
    };
    w.handle_command(EngineCommand::SelectForcedPictures(4));
    let sets = |w: &Worker| w.pending_video.len() > 8 && w.coming.is_none();
    play_until(w, "the sets", sets);
    assert!(!shown(w, 1.5) && shown(w, 3.5) && !shown(w, 4.5));
    w.refresh_state();
    assert_eq!(w.state.selected_subtitle_id, None, "as good as off");
    // All of them once the track is chosen, and none of them after that.
    w.handle_command(EngineCommand::SelectSubtitle(Some(4)));
    w.seek_to(0.0);
    play_until(w, "the sets", sets);
    assert!(shown(w, 1.5) && shown(w, 3.5));
    w.refresh_state();
    assert_eq!(w.state.selected_subtitle_id, Some(4));
    w.handle_command(EngineCommand::SelectForcedPictures(4));
    w.handle_command(EngineCommand::SelectSubtitle(None));
    play_until(w, "the sets", sets);
    assert!(!shown(w, 3.5));
    let _ = std::fs::remove_file(path);
}

/// Regression: a film in segments went on after a stall with whatever had come, to stop again at
/// once: nobody knew how much of it was here.
#[test]
fn a_stream_waits_for_its_reserve_too() {
    let (mut b, _, _, _) = manual_worker(60.0);
    let w = &mut b.worker;
    w.start_lead_secs = 1.5;
    pump_until(w, "playback", |w| !w.buffering);
    let picture = Arc::<Reserve>::default();
    let sound = Arc::<Reserve>::default();
    w.reserves = vec![Arc::clone(&picture), Arc::clone(&sound)];
    let read = w.last_video_read_pts.expect("pictures were read");
    let ready = |w: &mut Worker| {
        w.lead_wait_since = None;
        w.start_lead_ready()
    };
    assert!(ready(w), "nobody loads it by itself");
    picture.set(read + 1.0, true);
    assert!(!ready(w), "a second is less than what a start takes");
    assert!((w.stream_ahead().unwrap().0 - 1.0).abs() < 1e-9);
    picture.set(read + 2.0, true);
    assert!(ready(w));
    // The sound in files of its own counts as much.
    sound.set(read + 0.5, true);
    assert!(!ready(w));
    sound.set(read + 0.5, false);
    picture.set(read + 2.0, false);
    assert!(ready(w), "a live channel has no more yet");
    // After a stall it takes more.
    sound.set(read + 3.0, true);
    picture.set(read + 3.0, true);
    assert!(ready(w));
    (w.rebuffering, w.stalls) = (true, 1);
    assert!(!ready(w));
    assert!(w.buffered_ahead(w.position(), 0) >= 3.0);
}

/// Where a recording had a part cut out, playback goes on without a gap; the
/// place in the film, and every jump from there, count what is missing.
#[test]
fn a_cut_moves_the_place_not_the_clock() {
    let (mut b, seeks, _, _) = manual_worker(10.0);
    let w = &mut b.worker;
    pump_until(w, "playback", |w| !w.buffering);
    let mut demuxer = FakeDemuxer::new(10.0, Arc::default());
    demuxer.holes = vec![(1.0, 300.0), (50.0, 7.0)];
    demuxer.info.duration_secs = 310.0;
    demuxer.seeks = Arc::clone(&seeks);
    w.demuxer = Box::new(demuxer);
    pump_until(w, "the length", |w| w.duration == 310.0);
    w.paused = true;
    w.apply_clock();
    w.clock.set_time(0.5);
    assert_eq!((w.position(), w.place()), (0.5, 0.5));
    w.clock.set_time(1.5);
    assert_eq!((w.position(), w.place()), (1.5, 301.5));
    w.refresh_state();
    assert_eq!(
        (w.state.position_secs, w.state.duration_secs),
        (301.5, 310.0)
    );
    let _ = w.handle_command(EngineCommand::SeekRelative(-3.0));
    assert_eq!(seeks.lock().unwrap().last().copied(), Some(298.5));
}

/// A film that is watched while another program still loads it ended where the file ended when it
/// was opened.
#[test]
fn a_file_that_grew_meanwhile_goes_on() {
    let path = std::env::temp_dir().join(format!("veylo-grows-{}.mkv", std::process::id()));
    std::fs::write(&path, b"short").unwrap();
    let (mut b, _, _, _) = manual_worker(1.0);
    let w = &mut b.worker;
    let opened = Arc::<Mutex<Vec<f64>>>::default();
    let places = Arc::clone(&opened);
    w.growing = Some(Growing {
        path: path.clone(),
        len: 5,
        reopen: Arc::new(move |at, _| {
            places.lock().unwrap().push(at);
            Ok((
                Box::new(FakeDemuxer::new(3.0, Arc::default())) as Box<dyn Demuxer>,
                None,
            ))
        }),
    });
    std::fs::write(&path, vec![0u8; GROWN_BY as usize + 5]).unwrap();
    pump_until(w, "more of the film", |w| w.duration == 3.0 && !w.buffering);
    assert!(!w.ended && w.state.error.is_none());
    pump_until(w, "its end", |w| w.demux_eos);
    assert!(w.last_video_read_pts.is_some_and(|t| t > 2.5));
    let opened = opened.lock().unwrap().clone();
    assert!(opened.len() == 1 && opened[0] <= 1.0, "{opened:?}");
    std::fs::remove_file(&path).unwrap();
}

/// Regression: a film on a drive was read by the thread that hands the pictures over, so all stood
/// still while the drive woke up.
#[test]
fn a_file_is_read_on_a_thread_of_its_own() {
    let path = std::env::temp_dir().join(format!("veylo-sleeps-{}.mkv", std::process::id()));
    std::fs::write(&path, b"a film").unwrap();
    let mut demuxer = FakeDemuxer::new(5.0, Arc::default());
    demuxer.slow_read = Some(Duration::from_millis(800));
    let decoder = Box::new(FakeDecoder {
        dmabuf: false,
        fail: None,
        fail_msg: "",
        decodes: Arc::default(),
        floors: Arc::default(),
    });
    let config = EngineConfig {
        enable_audio_output: false,
        ..EngineConfig::new(path.to_string_lossy())
    };
    let mut b = build_worker(config, Box::new(demuxer), Some(decoder), None).unwrap();
    let w = &mut b.worker;
    let began = Instant::now();
    assert!(!w.read_packet(), "none is there yet");
    assert!(
        began.elapsed() < Duration::from_millis(400),
        "{:?}",
        began.elapsed()
    );
    play_until(w, "playback", |w| !w.buffering);
    std::fs::remove_file(&path).unwrap();
}

/// Regression: until its first picture was decoded a film said "SDR": the shaders were built for
/// that, and the HDR ones while the first picture waited.
#[test]
fn the_colours_are_known_before_the_first_picture() {
    let mut clip = FakeDemuxer::new(5.0, Arc::default());
    clip.info.video.as_mut().unwrap().transfer = Some(TransferFunction::Pq);
    let b = worker_of(clip, plain_config());
    assert!(b.worker.last_delivered_pts.is_none());
    assert_eq!(b.worker.state.transfer, TransferFunction::Pq);
    // Dolby Vision 5 says nothing in its headers: its pictures are PQ in colours of its own.
    let mut clip = FakeDemuxer::new(5.0, Arc::default());
    let track = clip.info.video.as_mut().unwrap();
    (track.codec, track.dolby_vision_profile) = (VideoCodec::Hevc, Some(5));
    let b = worker_of(clip, plain_config());
    let st = &b.worker.state;
    assert_eq!(st.transfer, TransferFunction::Pq);
    assert_eq!(st.color_space, ColorSpace::DolbyVisionIpt);
}

/// Regression: pictures the graphics chip decodes went to the screen as they were, and television
/// channels in 1080i kept the comb lines of their two fields.
#[test]
fn a_stream_with_fields_hands_out_copies() {
    let record = crate::render::deinterlace::tests::avcc;
    for (fields, forced) in [
        (true, None),
        (false, None),
        (true, Some(DeinterlaceMode::Off)),
    ] {
        let mut b = hw_worker((90.0, 91.0), "", open_sw_fake);
        let w = &mut b.worker;
        let mut clip = FakeDemuxer::new(5.0, Arc::default());
        let track = clip.info.video.as_mut().unwrap();
        (track.codec, track.extra_data) = (VideoCodec::H264, record(!fields));
        w.video_track = clip.info.video.clone();
        w.demuxer = Box::new(clip);
        if let Some(mode) = forced {
            w.handle_command(EngineCommand::SetDeinterlace(mode));
        }
        pump_until(w, "a picture", |w| !w.queue.is_empty());
        let copied = matches!(w.queue[0], EngineFrame::Cpu(_));
        assert_eq!(
            copied,
            fields && forced.is_none(),
            "fields: {fields}, {forced:?}"
        );
        assert!(w.using_hwdec);
    }
}

/// A decoder that hands its pictures out `depth` packets later, what lies before the seek floor
/// never, and lets them be shown on the way there: macOS's.
struct Late {
    depth: usize,
    held: std::collections::VecDeque<VideoFrame>,
    floor: Option<f64>,
}
impl Late {
    fn out(&mut self, keep: usize) -> Vec<VideoFrame> {
        let count = self.held.len().saturating_sub(keep);
        let mut out: Vec<_> = self.held.drain(..count).collect();
        out.retain(|f| self.floor.is_none_or(|floor| f.pts_secs >= floor - 0.001));
        out
    }
}
impl VideoDecoder for Late {
    fn name(&self) -> &str {
        "late"
    }
    fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
        self.held.push_back(cpu_frame(packet.pts_secs));
        Ok(self.out(self.depth))
    }
    fn flush(&mut self) -> Result<Vec<VideoFrame>> {
        Ok(self.out(0))
    }
    fn reset(&mut self) -> Result<()> {
        self.held.clear();
        Ok(())
    }
    fn set_seek_floor(&mut self, floor: Option<f64>) {
        self.floor = floor;
    }
    fn previews_seeks(&self) -> bool {
        true
    }
}

/// A paused film moved to its end stands at its last picture and is over, whenever its decoder
/// hands that out.
#[test]
fn a_paused_film_is_over_at_its_end_with_a_late_decoder() {
    for depth in [0, 1, 4, 16, 40] {
        let clip = Box::new(FakeDemuxer::new(30.0, Arc::default()));
        let decoder = Box::new(Late {
            depth,
            held: Default::default(),
            floor: None,
        });
        let (handle, frames, _) = launch(plain_config(), clip, Some(decoder), None).unwrap();
        frame_where(&frames, "the first picture", |_| true);
        handle.send(EngineCommand::Pause).unwrap();
        handle.send(EngineCommand::SeekAbsolute(30.0)).unwrap();
        let st = wait_for(&handle, &format!("the end, {depth} late"), |s| s.ended);
        assert!(st.paused && st.error.is_none(), "{:?}", st.error);
        let last = std::iter::from_fn(|| frames.try_recv().ok()).last();
        let last = last.map_or(0.0, |f| f.pts_secs());
        assert!(last > 29.9, "{depth} late: {last}");
    }
}
