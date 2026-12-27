//! A film left paused becomes a quiet screen: its controls go, the picture darkens under a pool of
//! light that wanders over it, and the time stands large in a corner, with what is left of the
//! film. It looks well across a room, and nothing on it stays in one place, as a self-lit screen
//! needs. Any key, a pointer or a finger, and all is as before.
use super::*;
use crate::glass::display;
use egui::{pos2, vec2, Rect};

/// How long nobody touches anything before it begins: from the sofa, and with a device at hand.
const AFTER_TV: Duration = Duration::from_secs(14);
const AFTER: Duration = Duration::from_secs(30);
/// Seconds it takes to come, and to go.
const COMES: f32 = 2.2;
const GOES: f32 = 0.22;
/// After so long (seconds) nobody is expected back: it all but goes out.
const LATE: f32 = 1200.;
/// Seconds that takes.
const GONE: f32 = 30.;
/// Seconds between two of its pictures: nothing on it hurries. Once it has all but gone out, or
/// nothing on it is to move, only the time changes.
const PACE: Duration = Duration::from_millis(125);
/// How dark the picture is, where the light is and far from it.
const NEAR: f32 = 0.12;
const FAR: f32 = 0.74;

#[derive(Default)]
pub(super) struct Quiet {
    /// How far it has come (0..1), and for how long it has been there.
    up: f32,
    age: f32,
    /// Where the light began: another place each time.
    from: f32,
}
/// What the film stands at.
pub(super) struct Left {
    pub position: f64,
    pub duration: f64,
    pub speed: f64,
}

/// How long a paused film has to be left alone for it.
pub(super) fn after(tv: bool) -> Duration {
    if tv {
        AFTER_TV
    } else {
        AFTER
    }
}
/// Where the light is after so many seconds, in shares of the screen. It takes a quarter of an hour
/// to come by the same way again.
fn light(age: f32) -> (f32, f32) {
    let turn = |secs: f32, at: f32| (age * std::f32::consts::TAU / secs + at).sin();
    (0.54 + 0.36 * turn(89., 0.4), 0.44 + 0.28 * turn(61., 1.9))
}
fn smooth(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    t * t * (3. - 2. * t)
}
/// How dark the picture is at a place, with the light at `at`; `late` (0..1): long after.
fn dark(x: f32, y: f32, at: (f32, f32), late: f32) -> f32 {
    let (dx, dy) = ((x - at.0) * 1.6, y - at.1);
    let away = smooth((dx * dx + dy * dy).sqrt() / 0.85);
    // The time stands at the foot, on the left.
    let foot = 0.34 * smooth((y - 0.42) / 0.5) * smooth(1.15 - x);
    let a = (NEAR + (FAR - NEAR) * away + foot).min(0.94);
    a + (0.97 - a) * late
}

impl Quiet {
    /// Whether anything of it is on the screen.
    pub fn is_up(&self) -> bool {
        self.up > 0.
    }
    /// One frame, `dt` seconds after the last: `on` while the film stands and nobody touches
    /// anything. Returns when the next one is due.
    pub fn step(&mut self, on: bool, dt: f32, calm: bool) -> Option<Duration> {
        let since = backend::now_secs().rem_euclid(60) as u64;
        self.step_at(on, dt, calm, Duration::from_secs(60 - since))
    }
    /// The same, with the minute changing in so long.
    fn step_at(&mut self, on: bool, dt: f32, calm: bool, minute: Duration) -> Option<Duration> {
        if on && self.up <= 0. {
            // (A light that always began in the same place would wear it out.)
            self.age = 0.;
            self.from = (backend::now_secs() % 5000) as f32;
        }
        // (The pictures may be far apart; what comes and goes is not to jump for that.)
        let step = dt.min(0.1) / if on { COMES } else { -GOES };
        self.up = if calm {
            f32::from(u8::from(on))
        } else {
            (self.up + step).clamp(0., 1.)
        };
        self.age += dt;
        let moves = !on && self.up > 0. || on && self.up < 1.;
        match (on, moves) {
            (_, true) => Some(Duration::ZERO),
            (true, _) if calm || self.age > LATE + GONE => Some(minute),
            (true, _) => Some(PACE),
            _ => None,
        }
    }
    pub fn paint(&self, ui: &egui::Ui, rect: Rect, left: &Left) {
        let up = smooth(self.up);
        if up <= 0. {
            return;
        }
        #[cfg(feature = "webos")]
        if self.age < LATE {
            crate::webos::awake::quiet();
        }
        let p = ui.painter();
        let t = self.from + self.age;
        let late = smooth((self.age - LATE) / GONE);
        // ---- The dark, and the light that wanders in it.
        const GRID: (u32, u32) = (24, 14);
        let at = light(t);
        let mut mesh = egui::Mesh::default();
        for j in 0..=GRID.1 {
            for i in 0..=GRID.0 {
                let (x, y) = (i as f32 / GRID.0 as f32, j as f32 / GRID.1 as f32);
                let ink = C::from_black_alpha((255. * up * dark(x, y, at, late)) as u8);
                mesh.colored_vertex(rect.lerp_inside(vec2(x, y)), ink);
                if i < GRID.0 && j < GRID.1 {
                    let (a, row) = (j * (GRID.0 + 1) + i, GRID.0 + 1);
                    mesh.add_triangle(a, a + 1, a + row + 1);
                    mesh.add_triangle(a, a + row + 1, a + row);
                }
            }
        }
        p.add(mesh);
        // ---- The time, never quite where it was.
        let k = (rect.height() / 1080.).min(rect.width() / 1500.).max(0.36);
        let sway = |secs: f32, far: f32| (t * std::f32::consts::TAU / secs).sin() * far * k;
        let corner = pos2(
            rect.left() + 0.072 * rect.width() + sway(83., 22.),
            rect.bottom() - 0.1 * rect.height() + sway(59., 14.),
        );
        // It comes after the dark, from a little lower.
        let words = smooth((self.up - 0.35) / 0.65) * (1. - 0.6 * late);
        let corner = corner + vec2(0., 18. * k * (1. - smooth(self.up)));
        let mut line = vec![tr!("Paused").to_owned()];
        line.extend(backend::minutes_left(left.duration - left.position));
        line.extend(tv::ends_at(left.position, left.duration, left.speed));
        let line = line.join("  ·  ");
        let font = strong(30. * k);
        let ink = white(0.66 * words);
        let g = p.layout_no_wrap(line, font, ink);
        let high = g.size().y;
        p.galley(corner - vec2(0., high), g, ink);
        if let Some(time) = tv::clock_at(backend::now_secs()) {
            let time = format!("{:02}:{:02}", time.0, time.1);
            let foot = corner - vec2(4. * k, high + 14. * k);
            let (id, ink) = (ui.scope_id().with("quiet-time"), white(0.92 * words));
            let anchor = Align2::LEFT_BOTTOM;
            crate::roll::paint(p, id, foot, anchor, &time, &display(190. * k), ink);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_comes_slowly_stays_and_goes_at_once() {
        let mut q = Quiet::default();
        let mut frames = 0;
        while q.step(true, 1. / 60., false) == Some(Duration::ZERO) {
            frames += 1;
            assert!(frames < 200);
        }
        assert!(frames > 100 && q.is_up());
        assert_eq!(q.step(true, 0.066, false), Some(PACE));
        for _ in 0..14 {
            q.step(false, 1. / 60., false);
        }
        assert!(!q.is_up());
        assert_eq!(q.step(false, 1. / 60., false), None);
        // Where nothing moves it is simply there.
        assert!(q.step(true, 1. / 60., true) >= Some(PACE));
        assert!(q.up >= 1.);
    }

    #[test]
    fn no_part_of_the_picture_is_lit_for_long() {
        // Over ten minutes every place has been in the dark for most of the time.
        for (x, y) in [(0.1, 0.1), (0.5, 0.5), (0.9, 0.2), (0.2, 0.9), (0.95, 0.95)] {
            let shades: Vec<f32> = (0..600).map(|s| dark(x, y, light(s as f32), 0.)).collect();
            let lit = shades.iter().filter(|a| **a < 0.35).count();
            assert!(lit < 240, "{x} {y}: {lit} of 600 s");
            assert!(shades.iter().all(|a| (NEAR - 0.001..=0.94).contains(a)));
        }
        // And long after hardly anything is left of it.
        assert!(dark(0.5, 0.5, (0.5, 0.5), 1.) > 0.96);
    }

    /// Regression: a paused film was drawn fifteen times a second for as long as nobody came.
    #[test]
    fn a_screen_that_has_gone_out_is_drawn_once_a_minute() {
        let minute = Duration::from_secs(42);
        let mut q = Quiet::default();
        while q.step_at(true, 0.05, false, minute) == Some(Duration::ZERO) {}
        assert_eq!(q.step_at(true, 0.125, false, minute), Some(PACE));
        q.age = LATE + 10.;
        assert_eq!(
            q.step_at(true, 0.125, false, minute),
            Some(PACE),
            "it goes out by degrees"
        );
        q.age = LATE + 31.;
        assert_eq!(q.step_at(true, 0.125, false, minute), Some(minute));
        // Its age is told by the time that passed, however few pictures that were.
        q.step_at(true, 42., false, minute);
        assert!(q.age > LATE + 72.);
        // Without motion there is nothing else to draw.
        let mut q = Quiet::default();
        assert_eq!(q.step_at(true, 0.05, true, minute), Some(minute));
    }
}
