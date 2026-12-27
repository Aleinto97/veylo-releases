//! The small pictures a film leaves behind while it plays (`backend/trail.rs`): one every couple of
//! minutes, one where it is paused and one where it is left. They are its key pictures, made
//! beside it on a thread that steps back behind the film's own. With them goes how long nobody
//! had touched anything, for who falls asleep.
use super::*;
use std::sync::atomic::AtomicUsize;
use veylo_player::{
    render::VideoRenderSettings,
    stills::{step_back, StillSource},
    VideoFrame,
};

/// Seconds of film from one picture to the next.
const EVERY: f64 = 120.;
/// Nearer than this one was just taken here.
const HERE: f64 = 3.;
/// Columns of a picture.
const WIDTH: usize = 640;
/// Past this share of a film there is only what runs over its credits.
const CREDITS: f64 = 0.97;
/// Nobody touched anything for this long: whoever does now may just have woken up, until the film
/// has gone on for so long.
const LONG: f64 = 1200.;
const AWAKE: f64 = 180.;
/// At its end nobody touched anything for this long, nor in this much of the film before it:
/// nobody was there.
const LEFT_ALONE: Duration = Duration::from_secs(600);
const SLEPT: f64 = 1800.;
/// Asleep when the sleep timer stops the film: nobody touched anything in this much of it, nor
/// just before.
const DOZED: f64 = 600.;
const JUST: f64 = 240.;
/// Episodes that may go on by themselves with nobody there, once this much film has run so.
const IN_A_ROW: u32 = 3;
const TIRED: f64 = 5400.;

/// Pictures being made now, by any session.
static MAKING: AtomicUsize = AtomicUsize::new(0);

/// Waits until the last pictures are made and kept, at most so long: the app is closing.
pub fn settle(most: Duration) {
    let since = Instant::now();
    while MAKING.load(Relaxed) > 0 && since.elapsed() < most {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// How long the viewer has been gone, in seconds of film.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Alone {
    /// Where the film was when somebody last touched something, and how long nobody had when it
    /// began: the episodes before it went on by themselves, this many of them.
    touched: f64,
    before: f64,
    episodes: u32,
    /// Somebody did after a long time: how long that was, and where the film was then.
    roused: Option<(f64, f64)>,
}
impl Alone {
    fn begin(at: f64) -> Self {
        Self {
            touched: at,
            ..Self::default()
        }
    }
    /// How long nobody has touched anything, the film being at `at`.
    pub fn secs(&self, at: f64) -> f64 {
        match self.roused {
            Some((alone, from)) if just_roused(from, at) => (alone + at - from).max(0.),
            _ => (self.before + at - self.touched).max(0.),
        }
    }
    fn touch(&mut self, at: f64) {
        let alone = self.secs(at);
        if self.roused.is_none() && alone >= LONG {
            self.roused = Some((alone, at));
        }
        (self.touched, self.before, self.episodes) = (at, 0., 0);
    }
    /// The film was sent `by` seconds on or back: that way did not run with nobody there.
    fn sent(&mut self, by: f64) {
        self.touched += by;
    }
    /// The film goes on: whoever was roused is awake after a while, or has gone back to where
    /// they remember it.
    fn goes_on(&mut self, at: f64) {
        self.roused = self.roused.filter(|(_, from)| just_roused(*from, at));
    }
}
fn just_roused(from: f64, at: f64) -> bool {
    (from - 30. ..from + AWAKE).contains(&at)
}

/// A session's own part of it.
pub(super) struct Moments {
    pub alone: Alone,
    /// Where its last picture was taken, and where the next one was due last.
    last: f64,
    asked: f64,
    busy: Arc<AtomicBool>,
    /// Where the film stopped by itself with nobody there.
    asleep: Option<f64>,
    /// When it came to its end.
    ended: Option<Instant>,
    /// Where it stood when that was last noted, and whether with nobody there.
    noted: Option<(f64, bool)>,
    /// Who shows the pictures.
    ctx: Option<egui::Context>,
}
impl Moments {
    pub fn begin(at: f64) -> Self {
        Self {
            alone: Alone::begin(at),
            last: at,
            asked: at,
            busy: Arc::default(),
            asleep: None,
            ended: None,
            noted: None,
            ctx: None,
        }
    }
    /// This episode went on from `old`'s by itself, which stood at `at`.
    pub fn follow(&mut self, old: &Self, at: f64) {
        self.alone.before = old.alone.secs(at);
        self.alone.episodes = old.alone.episodes + 1;
    }
    /// Nobody has been there for a while: another episode would play to an empty room.
    pub fn tired(&self, at: f64) -> bool {
        self.alone.episodes >= IN_A_ROW && self.alone.secs(at) >= TIRED
    }
    /// The film goes to `to` from `from` now, by somebody's hand or over an intro.
    pub fn sent(&mut self, from: f64, to: f64) {
        self.alone.sent(to - from);
    }
    /// The sleep timer stops the film at `at`.
    pub fn dozed(&mut self, at: f64) {
        let long = self.alone.secs(at) >= DOZED && at - self.alone.touched >= JUST;
        self.asleep = self.asleep.or(long.then_some(at));
    }
    pub fn asleep(&self) -> bool {
        self.asleep.is_some()
    }
    /// Each frame, with the film at `at`: whether somebody touched anything, and whether the film
    /// stands at its end. Returns whether it was just found to have ended with nobody there.
    pub fn watch(&mut self, ctx: &egui::Context, at: f64, ended: bool) -> bool {
        self.ctx.get_or_insert_with(|| ctx.clone());
        self.goes_on(at, touched(ctx), ended)
    }
    fn goes_on(&mut self, at: f64, touched: bool, ended: bool) -> bool {
        if touched {
            self.alone.touch(at);
        }
        self.alone.goes_on(at);
        self.asleep = self.asleep.filter(|from| just_roused(*from, at));
        if !ended {
            self.ended = None;
            return false;
        }
        let since = *self.ended.get_or_insert_with(Instant::now);
        if touched {
            self.ended = Some(Instant::now());
        }
        let nobody = since.elapsed() >= LEFT_ALONE && self.alone.secs(at) >= SLEPT;
        if !nobody || touched || self.asleep.is_some() {
            return false;
        }
        self.asleep = Some(at);
        true
    }
    /// Whether there is anything to note of the film where it stands. One that is closed long
    /// after it was paused was left when it was paused.
    pub fn is_news(&mut self, at: f64) -> bool {
        let now = (at, self.asleep());
        let same = |was: (f64, bool)| (was.0 - at).abs() < 2. && was.1 == now.1;
        let news = !self.noted.is_some_and(same);
        if news {
            self.noted = Some(now);
        }
        news
    }
    /// Whether another picture is due while the film plays.
    pub fn due(&mut self, at: f64) -> bool {
        // Elsewhere: counted anew from there.
        if (at - self.last).abs() > EVERY + 30. || at < self.last {
            self.last = at;
        }
        let since = self.last.max(if self.asked > at { 0. } else { self.asked });
        let due = at - since >= EVERY;
        if due {
            // Once, whatever comes of it: a film may have no pictures to take.
            self.asked = at;
        }
        due
    }
    /// Whether the picture where the film stands is still to be taken.
    pub fn missing(&self, at: f64) -> bool {
        (at - self.last).abs() > HERE
    }
    /// Takes the film's picture at `place`, unless one is being made.
    pub fn take(&mut self, media: &Arc<Media>, place: &backend::Place, source: &StillSource) {
        let at = place.at as f64 / 1000.;
        if at < HERE || at > place.of as f64 / 1000. * CREDITS || self.busy.swap(true, Relaxed) {
            return;
        }
        self.last = at;
        let Some(file) = backend::trail_order(media) else {
            self.busy.store(false, Relaxed);
            return;
        };
        let (source, busy, ctx) = (source.clone(), self.busy.clone(), self.ctx.clone());
        let (media, place) = (media.clone(), place.clone());
        MAKING.fetch_add(1, Relaxed);
        let thread = std::thread::Builder::new()
            .name("veylo-moment".into())
            .spawn(move || {
                let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    make(&media, place, &source, file)
                }));
                busy.store(false, Relaxed);
                MAKING.fetch_sub(1, Relaxed);
                if let Some(ctx) = ctx.filter(|_| made.is_ok_and(|made| made)) {
                    ctx.request_repaint();
                }
            });
        if thread.is_err() {
            self.busy.store(false, Relaxed);
            MAKING.fetch_sub(1, Relaxed);
        }
    }
}

/// Whether somebody touched anything since the last frame.
fn touched(ctx: &egui::Context) -> bool {
    use egui::Event as E;
    let by_hand = |e: &E| {
        matches!(
            e,
            E::Key { pressed: true, .. }
                | E::PointerButton { pressed: true, .. }
                | E::MouseWheel { .. }
                | E::Touch { .. }
        )
    };
    // A table that shakes moves a mouse by a point or two.
    ctx.input(|i| i.pointer.delta().length_sq() > 9. || i.events.iter().any(by_hand))
}

/// Makes and keeps the last key picture before `place`, or one a little earlier when that one
/// shows nothing.
fn make(media: &Media, place: backend::Place, source: &StillSource, file: u32) -> bool {
    step_back();
    let mut i = source.before(place.at as f64 / 1000.);
    for _ in 0..4 {
        let frame = match source.make(i, WIDTH) {
            Ok(frame) => frame,
            Err(_) => return false,
        };
        let seen = Seen::of(&frame);
        if seen.dark && i > 0 {
            i -= 1;
            continue;
        }
        let Some(jpeg) = seen.jpeg() else {
            return false;
        };
        let place = backend::Place {
            // Not a moment before it: a film sent there begins with this very picture.
            at: (source.times()[i] * 1000.).ceil() as i64,
            ..place
        };
        backend::trail_print(media, &place, seen.bars, &jpeg, file);
        return true;
    }
    false
}

/// A picture as it is kept: square pixels, and nothing of the black above and below it.
struct Seen {
    image: image::RgbImage,
    bars: f32,
    /// There is hardly anything to be seen in it.
    dark: bool,
}
impl Seen {
    fn of(frame: &VideoFrame) -> Self {
        let whole =
            crate::presenter::still_image(frame, WIDTH as u32 * 2, &VideoRenderSettings::default());
        let ([w, h], pixels) = (whole.resolution(), whole.pixels());
        let black = |y: usize| {
            let row = &pixels[y * w..(y + 1) * w];
            let lit = row.iter().filter(|p| p.r().max(p.g()).max(p.b()) > BLACK);
            lit.count() * 50 <= w
        };
        // As much above as below: a dark sky is no bar.
        let most = h / 4;
        let bar = (0..most)
            .take_while(|y| black(*y) && black(h - 1 - *y))
            .count();
        let bar = if bar == most { 0 } else { bar };
        let rows = &pixels[bar * w..(h - bar) * w];
        let mean = rows.iter().map(|p| u64::from(p.r().max(p.g()).max(p.b())));
        let dark = mean.sum::<u64>() < rows.len() as u64 * u64::from(DARK);
        let bytes = rows.iter().flat_map(|p| [p.r(), p.g(), p.b()]).collect();
        let mut image = image::RgbImage::from_raw(w as u32, (h - 2 * bar) as u32, bytes)
            .unwrap_or_else(|| image::RgbImage::new(1, 1));
        let (sx, sy) = (frame.sar.0.max(1), frame.sar.1.max(1));
        if sx != sy {
            let wide = (image.width() as f32 * sx as f32 / sy as f32)
                .round()
                .max(1.);
            image = image::imageops::thumbnail(&image, wide as u32, image.height());
        }
        Self {
            image,
            bars: bar as f32 / h.max(1) as f32,
            dark,
        }
    }
    fn jpeg(&self) -> Option<Vec<u8>> {
        let mut out = Vec::with_capacity(64 << 10);
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 86);
        encoder.encode_image(&self.image).ok()?;
        Some(out)
    }
}
/// The most a pixel of the black around a picture has, and the mean of one that shows nothing.
const BLACK: u8 = 26;
const DARK: u8 = 14;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_touches_something_after_a_long_time_may_just_have_woken_up() {
        let mut a = Alone::begin(300.);
        a.touch(900.);
        assert_eq!(a.secs(1000.), 100.);
        // An hour later somebody presses Back, twice.
        a.touch(4500.);
        a.touch(4503.);
        assert_eq!(a.secs(4505.), 3605.);
        a.goes_on(4505.);
        // They go on watching after all.
        a.goes_on(4800.);
        assert_eq!(a.secs(4800.), 297.);
        // Or go back by themselves to where they remember it.
        a.touch(8800.);
        assert!(a.secs(8800.) > 3600.);
        a.goes_on(6000.);
        assert_eq!(a.secs(6010.), 0.);
    }

    #[test]
    fn episodes_go_on_by_themselves_only_so_long() {
        let hour = 3600.;
        let mut m = Moments::begin(0.);
        m.goes_on(600., true, false);
        for (episode, tired) in [(1, false), (2, false), (3, true)] {
            let mut next = Moments::begin(0.);
            next.follow(&m, hour);
            assert_eq!(next.alone.episodes, episode);
            assert_eq!(next.tired(hour), tired, "{episode}");
            m = next;
        }
        assert_eq!(m.alone.secs(hour), 3000. + 3. * hour);
        // A key, and they go on.
        m.goes_on(100., true, false);
        assert!(!m.tired(hour));
        // Short ones: more of them.
        let mut m = Moments::begin(0.);
        for _ in 0..4 {
            let mut next = Moments::begin(0.);
            next.follow(&m, 1200.);
            m = next;
        }
        assert!(!m.tired(200.) && m.tired(1200.));
    }

    #[test]
    fn asleep_is_who_let_the_timer_stop_the_film_or_its_end_go_by() {
        // Set and still awake: the last key was a minute ago.
        let mut m = Moments::begin(0.);
        m.goes_on(3000., true, false);
        m.dozed(3060.);
        assert!(!m.asleep());
        m.dozed(4000.);
        assert!(m.asleep());
        // Roused, and out: it stays noted.
        m.goes_on(4000., true, false);
        assert!(m.asleep());
        // Or the film goes on.
        m.goes_on(4200., false, false);
        assert!(!m.asleep());
        // The end: not before ten minutes went by with nobody there.
        assert!(!m.goes_on(7000., false, true) && !m.asleep());
        m.ended = Instant::now().checked_sub(LEFT_ALONE);
        assert!(m.goes_on(7000., false, true) && m.asleep());
        assert!(!m.goes_on(7000., false, true), "said once");
        // Somebody was there for the last scene.
        let mut m = Moments::begin(0.);
        m.goes_on(6000., true, false);
        m.ended = Instant::now().checked_sub(LEFT_ALONE);
        assert!(!m.goes_on(7000., false, true));
    }

    #[test]
    fn a_film_was_left_when_it_was_paused() {
        let mut m = Moments::begin(0.);
        assert!(m.is_news(500.) && !m.is_news(500.4) && m.is_news(620.));
        // Unless it turns out that nobody was there.
        m.goes_on(4000., false, false);
        assert!(m.is_news(4000.));
        m.dozed(4000.);
        assert!(m.is_news(4000.) && !m.is_news(4000.));
    }

    #[test]
    fn a_picture_is_due_every_two_minutes_of_the_film_wherever_it_plays() {
        let mut m = Moments::begin(1000.);
        assert!(!m.due(1010.) && !m.due(1119.) && m.due(1120.));
        // Elsewhere: two minutes from there.
        assert!(!m.due(5000.) && !m.due(5100.) && m.due(5121.));
        assert!(!m.due(200.) && m.due(321.));
        assert!(!m.missing(202.) && m.missing(210.));
    }

    fn frame(width: usize, height: usize, sar: (u32, u32), y: impl Fn(usize) -> u8) -> VideoFrame {
        let luma: Vec<u8> = (0..height).flat_map(|r| vec![y(r); width]).collect();
        VideoFrame {
            width: width as u32,
            height: height as u32,
            pts_secs: 0.,
            format: veylo_player::PixelFormat::Nv12,
            color_space: veylo_player::ColorSpace::Bt709,
            transfer: veylo_player::TransferFunction::Sdr,
            color_range: veylo_player::ColorRange::Limited,
            hdr_metadata: Default::default(),
            sar,
            rotation_deg: 0,
            y_plane: luma,
            y_stride: width as u32,
            uv_plane: vec![128; width * height / 2],
            uv_stride: width as u32,
            chroma_location: Default::default(),
            dovi: None,
        }
    }
    #[test]
    fn the_black_around_a_picture_is_left_out_and_nothing_else() {
        let bars = |r: usize| if (20..160).contains(&r) { 140 } else { 16 };
        let seen = Seen::of(&frame(320, 180, (1, 1), bars));
        assert_eq!(seen.image.dimensions(), (320, 140));
        assert!((seen.bars - 20. / 180.).abs() < 1e-6 && !seen.dark);
        assert!(seen.jpeg().unwrap().starts_with(&[0xff, 0xd8]));
        // Dark above only: a night sky.
        let sky = |r: usize| if r < 40 { 16 } else { 140 };
        assert_eq!(Seen::of(&frame(320, 180, (1, 1), sky)).bars, 0.);
        // Nothing to be seen at all.
        let night = Seen::of(&frame(320, 180, (1, 1), |_| 18));
        assert!(night.dark && night.bars == 0.);
        // Pixels that are not square are made so.
        let wide = Seen::of(&frame(360, 288, (64, 45), |_| 120));
        assert_eq!(wide.image.dimensions(), (512, 288));
    }

    /// Regression: with a film that has no pictures to take, or in its credits, the trail was
    /// written anew every two seconds.
    #[test]
    fn a_picture_is_due_once_every_two_minutes() {
        let mut m = Moments::begin(0.);
        assert_eq!((0..600).filter(|s| m.due(f64::from(*s))).count(), 4);
        // Sent elsewhere it is counted anew from there.
        assert!(!m.due(3000.) && !m.due(3100.) && m.due(3120.));
    }

    /// Regression: a jump of forty minutes counted as forty minutes nobody had seen.
    #[test]
    fn a_jump_is_no_time_spent_alone() {
        let mut a = Alone::begin(0.);
        a.touch(600.);
        a.sent(2400.);
        assert_eq!(a.secs(3010.), 10.);
        // Back again too.
        a.sent(-2400.);
        assert_eq!(a.secs(620.), 20.);
        // Who was roused and goes back to what they remember is awake.
        let mut a = Alone::begin(0.);
        a.touch(LONG + 100.);
        assert!(a.roused.is_some());
        a.sent(-900.);
        a.goes_on(LONG - 800.);
        assert!(a.roused.is_none());
    }
}
