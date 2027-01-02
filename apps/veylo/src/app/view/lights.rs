//! The room goes dark while a film opens, as in a cinema: its title stands in the middle and
//! fills with light as the film comes, then the dark opens on the picture. The same on every
//! screen, from Play until the film moves, and nothing in it makes the film wait.
use super::motion::{between, fade, smooth, swift};
use super::prints::{Prints, Stand, Told};
use super::*;
use egui::{
    emath::TSTransform,
    epaint::{ClippedShape, TextShape},
    TextureHandle,
};

/// What is known of the film on its way.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::app) enum Step {
    /// Its sources are asked for.
    Looking,
    /// One was chosen and is being opened.
    Found,
    /// It is open: the first picture is on its way.
    Open,
    /// The picture is there.
    Shown,
}
impl Step {
    /// How much of the title is lit by the end of this step, and how slowly it gets there: none
    /// of them says how long it will take, so the light never stops and never arrives too early.
    fn fill(self) -> (f32, f32) {
        match self {
            Step::Looking => (0.46, 2.6),
            Step::Found => (0.88, 3.2),
            Step::Open => (0.98, 1.1),
            Step::Shown => (1., 0.06),
        }
    }
}
/// Seconds the room takes to go dark, the light to come back on the page, and the dark to open.
const DOWN: f32 = 0.5;
const UP: f32 = 0.35;
const OPEN: f32 = 0.95;
/// The black above and below, as a share of the height: a cinema's own shape.
const BARS: f32 = 0.13;
/// How soft the edge of the light is, as a share of the title.
const EDGE: f32 = 0.1;
/// Seconds before it is said how to go back.
const PATIENCE: f32 = 5.;
/// Seconds a film that is open may stand there with nothing to show before it plays all the same.
const BLANK: f32 = 7.;
/// Seconds a line stays at least: one nobody can read is only noise.
const READ: f32 = 0.9;

/// What a frame of it asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) enum Out {
    /// Give the film up.
    Cancel,
    /// What the moments told ask for (see `prints`).
    Told(Told),
    /// It is over: nothing is left of it on screen.
    Gone,
}
pub(in crate::app) struct Lights {
    film: Option<Film>,
    name: String,
    mark: Option<TextureHandle>,
    /// Where the page had the title: it leaves from there.
    from: Option<Rect>,
    /// The page as it was, going dark.
    page: Vec<ClippedShape>,
    step: Step,
    clock: f64,
    /// Seconds since Play, and since the room began to open (on the film, or back on the page).
    age: f32,
    going: Option<(bool, f32)>,
    /// How dark the room is (0..1, linear in time), and how much of the title is lit.
    dark: f32,
    lit: f32,
    /// What is said under the title, the seconds it has been there, what was said before, and
    /// what comes next.
    line: (String, f32),
    before: String,
    next: Option<String>,
    /// Moments of the film, told before it goes on; its title stands above them.
    prints: Option<Prints>,
    aloft: bool,
    /// Where the film is being opened, in which video and at what time (ms), and the other place
    /// in it (seconds) it is to go to once it is there.
    pub opens: (String, i64),
    pub sent: Option<f64>,
    /// How long it has been open without showing anything.
    blank: f32,
    /// The pointer, which is the room's while it is dark: where it is, where a press began, and the
    /// click just made (from, to).
    pointer: Option<Pos2>,
    pressed: Option<Pos2>,
    clicked: Option<(Pos2, Pos2)>,
}
impl Lights {
    pub fn new(film: Option<Film>, name: String, line: String) -> Self {
        Self {
            film,
            name,
            mark: None,
            from: None,
            page: vec![],
            step: Step::Looking,
            clock: f64::NAN,
            age: 0.,
            going: None,
            dark: 0.,
            lit: 0.,
            line: (line, 0.),
            before: String::new(),
            next: None,
            prints: None,
            aloft: false,
            opens: Default::default(),
            sent: None,
            blank: 0.,
            pointer: None,
            pressed: None,
            clicked: None,
        }
    }
    /// Nothing under the dark is seen, so nothing there hears of the pointer: a click meant for
    /// "Cancel" pressed the seek bar of the player that was already open beneath it. (For
    /// `raw_input_hook`; the moments told have a hook of their own.)
    pub fn hook(&mut self, events: &mut Vec<Event>) {
        use egui::{PointerButton::Primary, TouchPhase};
        events.retain(|e| match e {
            Event::PointerMoved(at) => {
                self.pointer = Some(*at);
                false
            }
            Event::PointerButton {
                pos,
                button: Primary,
                pressed,
                ..
            } => {
                self.pointer = Some(*pos);
                if *pressed {
                    self.pressed = Some(*pos);
                    return false;
                }
                // A press from before the dark lets go where it began.
                let from = self.pressed.take();
                self.clicked = from.map(|from| (from, *pos));
                from.is_none()
            }
            Event::PointerGone => {
                self.pointer = None;
                true
            }
            Event::Touch { phase, .. } => matches!(phase, TouchPhase::End | TouchPhase::Cancel),
            Event::MouseWheel { .. } | Event::Zoom(_) => false,
            _ => true,
        });
    }
    /// Moments of the film are told before it goes on.
    pub fn tell(&mut self, prints: Prints) {
        self.prints = Some(prints);
        self.aloft = true;
    }
    /// The same over `video`, which was playing.
    pub fn over(&mut self, mut prints: Prints, video: String) {
        prints.over = true;
        self.tell(prints);
        (self.step, self.lit) = (Step::Shown, 1.);
        // Wherever it is by now: each of them is another place.
        self.opens = (video, i64::MIN);
    }
    pub fn prints(&mut self) -> Option<&mut Prints> {
        self.prints.as_mut()
    }
    /// The film waits for what is still told.
    pub fn tells(&self) -> bool {
        self.prints.is_some() && self.covers()
    }
    pub fn film(&self) -> Option<&Film> {
        self.film.as_ref()
    }
    /// Nothing of it was painted yet.
    pub fn fresh(&self) -> bool {
        self.clock.is_nan()
    }
    /// The page left behind (without its title, which stood at `from`) goes dark under it.
    pub fn leave(&mut self, page: Vec<ClippedShape>, from: Option<Rect>) {
        self.page = page;
        self.from = from;
    }
    /// Nothing painted under it is seen.
    pub fn covers(&self) -> bool {
        self.going.is_none()
    }
    /// The film came this far. It never goes back: another source tried goes on from here.
    pub fn at(&mut self, step: Step) {
        #[cfg(feature = "bench")]
        if step > self.step {
            crate::bench::note(&format!("{step:?}"));
        }
        self.step = self.step.max(step);
    }
    pub fn say(&mut self, line: String) {
        if !line.is_empty() {
            self.next = Some(line);
            self.turn();
        }
    }
    /// The next line takes its place once the one there was read.
    fn turn(&mut self) {
        // Under the title stands when the moments told were, or what is asked of them.
        let told = self.prints.as_ref().is_some_and(|p| !p.chosen());
        if told || self.line.1 < READ && !self.line.0.is_empty() {
            return;
        }
        if let Some(line) = self.next.take().filter(|l| *l != self.line.0) {
            self.before = std::mem::replace(&mut self.line.0, line);
            self.line.1 = 0.;
        }
    }
    /// A player has the film: what it shows from now on is this film's.
    pub fn arrived(&mut self) {
        self.at(Step::Open);
    }
    /// The film's picture is on screen, or it will not come: the room opens on what is there.
    pub fn open(&mut self, film: bool) {
        if self.going.is_none() {
            self.going = Some((film, 0.));
            #[cfg(feature = "bench")]
            crate::bench::note(if film { "Moves" } else { "Over" });
            if film {
                self.at(Step::Shown);
                // A line that only just came stays: what the film is says more than a wish.
                self.next = None;
                if self.line.1 >= READ && !self.aloft {
                    self.say(tr!("Enjoy the film").into());
                }
            }
        }
    }
    /// The film's title stands here once the room is dark.
    fn place(&self, screen: Rect, tv: bool) -> Rect {
        let room = if self.aloft {
            let wide = screen.width() * if tv { 0.34 } else { 0.62 };
            vec2(
                wide.min(if tv { f32::MAX } else { 460. }),
                screen.height() * 0.115,
            )
        } else if tv {
            vec2(screen.width() * 0.47, screen.height() * 0.235)
        } else {
            vec2(
                (screen.width() * 0.62).clamp(220., 620.),
                (screen.height() * 0.2).clamp(90., 190.),
            )
        };
        let size = match &self.mark {
            Some(tex) => tex.resolution_vec2() * (room / tex.resolution_vec2()).min_elem(),
            None => room,
        };
        let high = if self.aloft { 0.13 } else { 0.46 };
        let middle = pos2(screen.center().x, screen.top() + screen.height() * high);
        Rect::from_center_size(middle, size)
    }
    /// One frame of it. `bars` is the black the film itself has above and below, `film` where it
    /// is.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ctx: &Context,
        lamp: C,
        wash: Option<[[u8; 3]; 24]>,
        bars: f32,
        tv: bool,
        film: Stand,
    ) -> Vec<Out> {
        let calm = still(ctx);
        let now = ctx.input(|i| i.time);
        let dt = (now - self.clock).clamp(0., 0.05) as f32;
        let dt = if dt.is_finite() { dt } else { 0. };
        self.clock = now;
        self.age += dt;
        self.line.1 += dt;
        self.turn();
        self.dark = (self.dark + dt / DOWN).min(1.);
        let (goal, slow) = self.step.fill();
        self.lit += (goal - self.lit).max(0.) * (1. - (-dt / slow).exp());
        if calm {
            self.dark = 1.;
        }
        let (mut cover, mut left, mut on_film) = (smooth(self.dark), 1., 0.);
        if let Some((film, t)) = &mut self.going {
            *t += dt / if *film { OPEN } else { UP };
            if *t >= 1. || calm {
                return vec![Out::Gone];
            }
            if *film {
                on_film = *t;
                cover *= 1. - smooth(*t / 0.8);
                left = 1. - smooth((*t - 0.22) / 0.4);
            } else {
                cover *= 1. - smooth(*t);
                left = 1. - smooth(*t / 0.6);
            }
        }
        // One of the moments told becomes the film: of the room nothing is left.
        let room = self.prints.as_ref().map_or(1., Prints::room);
        left *= room;
        let screen = ctx.content_rect();
        let u = if tv { screen.height() / 1080. } else { 0.62 };
        let layer = LayerId::new(Order::Foreground, Id::unique("lights"));
        let p = ctx.layer_painter(layer).with_clip_rect(screen);
        if let Some(prints) = self.prints.as_mut().filter(|p| p.gives_way()) {
            let told = prints.show(ctx, &p, screen, 0.3, u, tv, dt, film, 1.);
            ctx.request_repaint();
            return told.into_iter().map(Out::Told).collect();
        }
        // ---- The page goes dark (or the episode before this one, which plays on under it), and
        // the film's own colours stay in the room.
        if self.covers() && self.dark < 1. && !self.page.is_empty() {
            p.rect_filled(screen, 0, C::BLACK);
            let gone = 1. - smooth(self.dark);
            ctx.graphics_mut(|g| {
                let list = g.entry(layer);
                for s in &self.page {
                    let mut s = s.clone();
                    fade(&mut s.shape, gone);
                    list.add(s.clip_rect, s.shape);
                }
            });
        } else {
            self.page = vec![];
            p.rect_filled(screen, 0, C::from_black_alpha((255. * cover) as u8));
        }
        let glow = cover * smooth((self.dark - 0.4) / 0.6) * room;
        if glow > 0.01 {
            let mut mesh = super::chrome::dusk(screen, lamp, wash);
            for v in &mut mesh.vertices {
                v.color = v.color.gamma_multiply(glow);
            }
            p.add(mesh);
        }
        // ---- The bars: in with the dark, then out to where the film's own are.
        let high = if self.covers() {
            BARS * swift(self.dark)
        } else {
            egui::lerp(BARS..=bars.clamp(0., 0.4), swift(on_film)) * smooth(self.dark)
        };
        if high > 0. && !self.aloft && self.going.is_none_or(|g| g.0) {
            let h = high * screen.height();
            let top = screen.with_max_y(screen.top() + h);
            let foot = screen.with_min_y(screen.bottom() - h);
            p.rect_filled(top, 0, C::BLACK);
            p.rect_filled(foot, 0, C::BLACK);
        }
        let mut out = vec![];
        // ---- The title, unlit and then lit from the left.
        let place = self.place(screen, tv);
        let travel = if calm { 1. } else { swift(self.age / 0.7) };
        let mut r = match self.from {
            Some(from) => between(from, place, travel),
            None => place,
        };
        r = Rect::from_center_size(r.center(), r.size() * (1. + 0.06 * on_film));
        // From the page it comes lit and goes out; from nowhere it comes up unlit.
        let up = |t: f32| if calm { 1. } else { smooth(t) };
        let seen = left
            * if self.from.is_some() {
                1.
            } else {
                up(self.age / 0.5)
            };
        let off = if self.from.is_some() {
            egui::lerp(1.0..=0.2, smooth(self.age / 0.45))
        } else {
            0.2
        };
        let on = up((self.age - 0.35) / 0.3);
        let edge = self.lit * (1. + 2. * EDGE) - EDGE;
        if on > 0. && !calm {
            // The lamp behind it, where the light has come to.
            let breath = 0.88 + 0.12 * (self.age * 2.1).sin();
            let at = pos2(egui::lerp(r.x_range(), edge.clamp(0., 1.)), r.center().y);
            let h = r.height().max(60. * u);
            // Once all of it is lit the lamp has nothing left to do.
            let done = 1. - smooth((self.lit - 0.985) / 0.015);
            let ink = lamp.gamma_multiply(0.27 * on * seen * breath * done);
            crate::glass::halo(&p, at, vec2(h * 1.6, h * 1.15), ink);
        }
        match &self.mark {
            Some(tex) => {
                let grey = (255. * off) as u8;
                let tint = C::from_gray(grey).gamma_multiply(seen);
                p.image(tex.id(), r, art::full(), tint);
                let stops = [0., edge - EDGE, edge + EDGE, 1.].map(|x| x.clamp(0., 1.));
                let its = Some((tex, art::full()));
                art::sheet(&p, r, &stops, &[0., 1.], its, |x, _| {
                    let a = 1. - smooth((x - edge + EDGE) / (2. * EDGE));
                    C::from_white_alpha((255. * a * on * seen) as u8)
                });
            }
            None => {
                // (Written as it comes to stand: on its way there the same words are larger or smaller.)
                let g = name_in(&p, &self.name, place.size());
                let by = (r.size() / place.size()).min_elem();
                let words = Rect::from_center_size(r.center(), g.size() * by);
                let mut name = TextShape::new(Pos2::ZERO, g, WHITE);
                name.transform(TSTransform::new(words.min.to_vec2(), by));
                let write = |p: &Painter, ink: C| {
                    p.add(name.clone().with_override_text_color(ink));
                };
                write(&p, WHITE.gamma_multiply(off * seen));
                // The same words lit, their edge in a few steps.
                const STEPS: usize = 7;
                let lamp = WHITE.lerp_to_gamma(lamp, 0.35);
                for i in 0..STEPS {
                    let a = 1. - i as f32 / STEPS as f32;
                    let x = |k: usize| edge - EDGE + 2. * EDGE * k as f32 / STEPS as f32;
                    let from = if i == 0 { 0. } else { x(i) };
                    let part = Rect::from_x_y_ranges(
                        egui::lerp(words.x_range(), from.clamp(0., 1.))
                            ..=egui::lerp(words.x_range(), x(i + 1).clamp(0., 1.)),
                        words.y_range(),
                    );
                    if part.width() > 0. {
                        let ink = lamp.gamma_multiply(a * on * seen);
                        write(&p.with_clip_rect(part.intersect(screen)), ink);
                    }
                }
            }
        }
        // ---- What is known, under it.
        let font = strong(if self.aloft { 34. } else { 28. } * u);
        let y = place.bottom() + if self.aloft { 48. } else { 74. } * u;
        let after = up((self.age - 0.45) / 0.3) * left;
        let words = |text: &str, a: f32, dy: f32| {
            if a > 0.01 && !text.is_empty() {
                let ink = white(0.78 * a);
                let at = pos2(screen.center().x, y + dy * u);
                p.text(at, Align2::CENTER_CENTER, text, font.clone(), ink);
            }
        };
        // One goes, then the other comes: never two over each other.
        let come = if calm { 1. } else { self.line.1 / 0.42 };
        let (old, new) = (come / 0.36, (come - 0.36) / 0.64);
        words(&self.before, (1. - smooth(old)) * after, -10. * swift(old));
        words(&self.line.0, smooth(new) * after, 12. * (1. - swift(new)));
        // ---- The moments told, and at their feet what is known of the film if it takes long.
        let mut slow = false;
        if let Some(prints) = &mut self.prints {
            let under = (y + 30. * u - screen.top()) / screen.height();
            let told = prints.show(
                ctx,
                &p,
                screen,
                under,
                u,
                tv,
                dt,
                film,
                left / room.max(0.01),
            );
            slow = prints.waits_for_it(film);
            out.extend(told.into_iter().map(Out::Told));
        }
        if slow {
            let words = self
                .next
                .as_deref()
                .unwrap_or(tr!("Finding the best source"));
            let at = pos2(screen.center().x, screen.bottom() - 56. * u);
            p.text(
                at,
                Align2::CENTER_CENTER,
                words,
                strong(24. * u),
                white(0.5 * left),
            );
        }
        // ---- How to go back, once it has taken a while.
        let click = self.clicked.take();
        if self.covers() && self.prints.is_none() {
            let a = smooth((self.age - if tv { PATIENCE } else { 1.2 }) / 0.6);
            // (Clear of a phone's own bar.)
            let foot = if tv { 0. } else { system_insets(ctx).bottom };
            let at = pos2(screen.center().x, screen.bottom() - 56. * u - foot);
            let text = if tv {
                tr!("Back to cancel")
            } else {
                tr!("Cancel")
            };
            if a > 0.01 {
                let g = p.layout_no_wrap(text.to_owned(), strong(24. * u), white(0.5 * a));
                let r = Rect::from_center_size(at, g.size());
                let on = |m: Pos2| !tv && r.expand(18.).contains(m);
                let hot = self.pointer.is_some_and(on);
                let ink = white(if hot { 0.95 } else { 0.5 } * a);
                p.galley_with_override_text_color(r.min, g, ink);
                if hot {
                    ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                // (A finger is gone by the time it has clicked.)
                if click.is_some_and(|(from, to)| on(from) && on(to)) {
                    out.push(Out::Cancel);
                }
            }
        }
        // Quick while something travels, then as slow as the light itself.
        let told = self.prints.as_ref().is_some_and(Prints::moves);
        if self.age < 1.2 || self.going.is_some() || self.line.1 < 0.4 || told {
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(Duration::from_millis(33));
        }
        out
    }
}
/// The title in the display face, as large as `room` allows on two lines.
fn name_in(p: &Painter, name: &str, room: Vec2) -> Arc<egui::Galley> {
    let written = |size: f32, wide: f32| {
        let mut job = heading(name, display(size), WHITE);
        job.wrap.max_width = wide;
        job.wrap.max_rows = 2;
        job.halign = Align::LEFT;
        job.sections[0].format.line_height = Some((size * 1.04).round());
        p.layout_job(job)
    };
    // (egui keeps an image of every letter in every size it was ever written in. So what fits is looked for
    // in one size, with more room instead of smaller letters.)
    const TRIED: f32 = 32.;
    let fits = |size: f32| {
        let g = written(TRIED, room.x * TRIED / size);
        !g.elided && g.rows.len() as f32 * (size * 1.04).round() <= room.y
    };
    let mut size = room.y * 0.62;
    loop {
        if size <= 18. || fits(size) {
            let g = written(size, room.x);
            // (By a hair it may be another line there.)
            if size <= 18. || (!g.elided && g.size().y <= room.y) {
                return g;
            }
        }
        size *= 0.92;
    }
}
impl App {
    /// Each frame, over the page or the player: where the film on its way is.
    pub(in crate::app) fn lights(&mut self, ctx: &Context) {
        if let Some(lights) = self.lights.take() {
            self.lights = self.lit(ctx, lights);
        }
        let tells = self.lights.as_ref().is_some_and(Lights::tells);
        let covers = self.lights.as_ref().is_some_and(Lights::covers);
        curtain(ctx, covers);
        if let Some(p) = self.player.as_mut() {
            p.veil(covers);
            if p.held() && !tells {
                // Nothing is told of it any more.
                p.begin();
            }
        }
    }
    /// One frame of `lights`; gives back what is left of them.
    fn lit(&mut self, ctx: &Context, mut lights: Lights) -> Option<Lights> {
        if lights.mark.is_none() && lights.age < 1. {
            if let Some(m) = lights.film.clone() {
                // The page's details are those of its own title: another one may be opened over it.
                let own = self.detail.as_ref().is_some_and(|d| same(d, &m));
                let meta = self.meta.clone().filter(|_| own);
                lights.mark = self.title_mark(ctx, &m, meta.as_deref()).0;
            }
        }
        if let Some(prints) = lights.prints() {
            for (i, url) in prints.missing() {
                if let Some((tex, _)) = self.art.get(ctx, &url, 640) {
                    let light = self.art.scene(&tex).lamp;
                    prints.here(i, tex, light);
                }
            }
        }
        // Not the film before, still on screen when the next one could not be opened.
        let opened = !self.opening && lights.step >= Step::Open;
        if let Some(p) = self.player.as_mut().filter(|_| opened) {
            if let Some(at) = lights.sent.take() {
                p.go_to(at);
            }
            if p.held() && !p.has_shown() {
                lights.blank += ctx.input(|i| i.stable_dt).min(0.1);
                if lights.blank > BLANK {
                    // It shows nothing while it stands: better heard than not seen.
                    p.begin();
                }
            }
        }
        let player = self.player.as_ref().filter(|_| opened);
        if lights.covers() && !self.opening {
            match player {
                Some(p) if p.has_shown() && lights.tells() => lights.at(Step::Shown),
                Some(p) if p.plays() => lights.open(true),
                // Its first picture is there and does not move yet.
                Some(p) if p.has_shown() => lights.at(Step::Shown),
                Some(p) if p.waits() => {}
                _ => lights.open(false),
            }
        }
        if let Some(prints) = lights.prints.as_mut() {
            prints.near = player.is_some_and(|p| p.has_shown());
        }
        let stands = player.and_then(|p| p.stands(ctx));
        let stand = stands.map_or(Stand::Coming, Stand::Here);
        // The remote's Back (the player answers it itself once it has the screen).
        let back = self.player.is_none()
            && lights.covers()
            && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        let film = lights.film.clone();
        let scene = film.as_ref().and_then(|m| {
            let (tex, _) = self.art.peek(m.backdrop())?;
            Some(self.art.scene(&tex))
        });
        let wash = scene.as_ref().map(|s| s.wash);
        if let Some(s) = scene.filter(|_| lights.covers()) {
            // The page left may have been lit by another film.
            self.accent = stage::ease(ctx, s.lamp.unwrap_or(MIST));
        }
        let bars = self.player.as_ref().map_or(0., |p| p.bars(ctx));
        let out = lights.show(ctx, self.accent, wash, bars, crate::is_tv(), stand);
        if back || out.contains(&Out::Cancel) {
            // It may be open already, with its first picture still to come.
            let given_up = opened && self.player.is_some();
            self.cancel_open();
            if given_up {
                self.give_up_film();
            } else if let Some(p) = self.player.as_mut() {
                p.open_cancelled();
            }
            lights.open(false);
        }
        for told in &out {
            match told {
                Out::Told(Told::From(i)) => {
                    if let Some(other) = self.go_on_from(ctx, &mut lights, *i) {
                        return Some(other);
                    }
                }
                Out::Told(Told::Play) => {
                    if let Some(p) = self.player.as_mut() {
                        p.begin();
                    }
                }
                Out::Told(Told::Over) => {
                    if lights.prints.take().is_some_and(|p| p.grows()) {
                        // The film stands under it already.
                        return None;
                    }
                }
                Out::Gone => return None,
                Out::Cancel => {}
            }
        }
        Some(lights)
    }
    /// The film goes on from moment `i` of those told. Returns another room when it is one of
    /// another episode.
    fn go_on_from(&mut self, ctx: &Context, lights: &mut Lights, i: usize) -> Option<Lights> {
        let film = lights.film.clone()?;
        let prints = lights.prints.as_ref()?;
        let print = prints.print(i)?.clone();
        self.unwatched(&film, prints.slept_through(i));
        if print.video == lights.opens.0 {
            let far = print.at.abs_diff(lights.opens.1) > 50;
            lights.sent = far.then_some(print.at as f64 / 1000.);
            return None;
        }
        self.play_moment(&film, &print);
        let mut other = self.lights.take()?;
        // The title stays where it is, to be lit again, and the moment chosen waits under it.
        other.from = Some(lights.place(ctx.content_rect(), crate::is_tv()));
        other.mark = lights.mark.take();
        other.prints = lights.prints.take();
        (other.aloft, other.dark, other.clock) = (true, 1., lights.clock);
        Some(other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(at: f64) -> egui::RawInput {
        egui::RawInput {
            time: Some(at),
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(960., 540.))),
            ..Default::default()
        }
    }
    #[test]
    fn the_light_only_grows_and_fills_the_title_with_the_picture() {
        let ctx = Context::default();
        setup(&ctx);
        let mut l = Lights::new(
            None,
            "Il gattopardo".into(),
            "Finding the best source".into(),
        );
        let mut lit = 0.;
        let mut at = 0.;
        let mut run = |l: &mut Lights, secs: f64| {
            let mut out = None;
            for _ in 0..(secs * 60.) as usize {
                at += 1. / 60.;
                let input = frame(at);
                crate::run_headless(&ctx, input, |ui| {
                    out = l
                        .show(ui.ctx(), MIST, None, 0.12, true, Stand::Coming)
                        .pop();
                });
                assert!(l.lit >= lit && l.lit <= 1.);
                lit = l.lit;
                if out.is_some() {
                    break;
                }
            }
            out
        };
        // A slow list of sources never fills it.
        run(&mut l, 30.);
        assert!(l.lit < Step::Looking.fill().0 && l.covers());
        l.at(Step::Found);
        run(&mut l, 2.);
        // Another source tried goes on from there.
        l.at(Step::Looking);
        assert_eq!(l.step, Step::Found);
        l.at(Step::Open);
        run(&mut l, 1.);
        assert!(l.lit < 1.);
        l.open(true);
        assert!(!l.covers());
        run(&mut l, 0.4);
        assert!(l.lit > 0.99, "{}", l.lit);
        assert_eq!(run(&mut l, 2.), Some(Out::Gone));
    }
    /// Regression: egui keeps an image of every letter in every size it was written in. A title on its way
    /// from the page was fitted anew in each frame, in up to 23 sizes, and that image grew to half a gigabyte.
    #[test]
    fn a_title_on_its_way_is_written_in_few_sizes() {
        let ctx = Context::default();
        setup(&ctx);
        let name = "The Lord of the Rings: The Fellowship of the Ring, Extended Edition";
        let mut l = Lights::new(None, name.into(), "Finding the best source".into());
        l.leave(
            vec![],
            Some(Rect::from_min_size(pos2(40., 300.), vec2(400., 120.))),
        );
        for i in 0..90 {
            if i == 60 {
                l.open(true);
            }
            let input = egui::RawInput {
                max_texture_side: Some(8192),
                ..frame(f64::from(i) / 60.)
            };
            crate::run_headless(&ctx, input, |ui| {
                l.show(ui.ctx(), MIST, None, 0.12, false, Stand::Coming);
            });
        }
        let used = ctx.fonts(|fonts| fonts.font_atlas_fill_ratio()) * 8192.;
        assert!(used < 300., "{used} lines of 8192 samples");
    }
    #[test]
    fn every_line_can_be_read() {
        let mut l = Lights::new(None, "Sud".into(), "S1 E1".into());
        l.say("4K".into());
        assert_eq!(l.line.0, "S1 E1", "just there");
        l.say("1080p".into());
        l.line.1 = READ;
        l.turn();
        assert_eq!((l.line.0.as_str(), l.before.as_str()), ("1080p", "S1 E1"));
        // The film is here before anyone read that: no wish on top of it.
        l.open(true);
        assert_eq!(l.line.0, "1080p");
        // A room that has said nothing yet speaks at once.
        let mut l = Lights::new(None, "Sud".into(), String::new());
        l.say("Trailer".into());
        assert_eq!(l.line.0, "Trailer");
    }
    #[test]
    fn a_film_given_up_gives_the_page_back() {
        let ctx = Context::default();
        setup(&ctx);
        let mut l = Lights::new(None, "Sud".into(), String::new());
        l.open(false);
        let mut out = None;
        for i in 0..60 {
            let input = frame(f64::from(i) / 60.);
            crate::run_headless(&ctx, input, |ui| {
                out = out.or(l.show(ui.ctx(), MIST, None, 0., false, Stand::Coming).pop());
            });
        }
        assert_eq!(out, Some(Out::Gone));
        // The picture that comes too late does not take the page away again.
        l.open(true);
        assert!(matches!(l.going, Some((false, _))));
    }

    /// Regression: with a finger, "Cancel" lit up and did nothing, for the pointer is gone in the
    /// very frame it clicks; and a click on it reached the player underneath.
    #[test]
    fn a_finger_gives_the_film_up_and_nothing_under_the_dark_hears_of_it() {
        let ctx = Context::default();
        setup(&ctx);
        let mut l = Lights::new(None, "Sud".into(), String::new());
        let show = |l: &mut Lights, at: f64| {
            let mut out = vec![];
            crate::run_headless(&ctx, frame(at), |ui| {
                out.extend(l.show(ui.ctx(), MIST, None, 0., false, Stand::Coming));
            });
            out
        };
        for i in 0..120 {
            assert!(show(&mut l, f64::from(i) / 60.).is_empty());
        }
        let word = pos2(480., 540. - 56. * 0.62);
        let press = |pos: Pos2, pressed: bool| Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        for (at, wanted) in [(pos2(200., 200.), false), (word, true)] {
            let mut down = vec![Event::PointerMoved(at), press(at, true)];
            l.hook(&mut down);
            assert!(down.is_empty(), "{down:?}");
            show(&mut l, 2.1);
            let mut up = vec![press(at, false), Event::PointerGone];
            l.hook(&mut up);
            assert_eq!(up, [Event::PointerGone]);
            assert_eq!(show(&mut l, 2.2).contains(&Out::Cancel), wanted);
        }
        // The press that asked for the film was made on the page, and lets go there.
        let mut up = vec![press(word, false)];
        l.hook(&mut up);
        assert_eq!(up.len(), 1);
        assert!(show(&mut l, 2.3).is_empty());
    }
}
