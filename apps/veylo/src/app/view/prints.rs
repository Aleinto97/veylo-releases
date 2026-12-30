//! Moments of a film, told in the dark room to who comes back to it (`recall` says when): they
//! fall into it like photographs on a table, and the last one becomes the film. With an arrow, a
//! pointer or a finger the viewer goes on from another one, and who fell asleep is asked for it.
//! They lie on this device already, so they are there while the film is still being found.
use super::motion::{smooth, swift};
use super::*;
use crate::app::recall::{How, Recall};
use crate::backend::Print;
use egui::{
    emath::{Rot2, TSTransform},
    epaint::{RectShape, TextShape},
    TextureHandle,
};

/// Seconds the room has to get dark before the first one falls, that one takes to fall, until
/// the next one follows (a few of them, or many), and one takes to come up as in its bath.
const DUSK: f32 = 0.55;
const FALL: f32 = 0.56;
const FOLLOW: f32 = 0.44;
const FOLLOW_MANY: f32 = 0.2;
const DEVELOP: f32 = 1.3;
/// One that is not here by then is left out.
const MISSING: f32 = 1.5;
/// How long they lie there before the film goes on.
const TOLD: f32 = 1.;
/// A key means something from here on: the one that started the film may have been pressed twice.
const EARS: f32 = 0.5;
/// How long the last one takes to become the film, and to give way to it; the film is told to
/// play on this long before that, and at the latest this long after.
const GROW: f32 = 0.62;
const GIVE_WAY: f32 = 0.22;
const AHEAD: f32 = 0.12;
const PLAY_BY: f32 = 1.4;
/// It never covers the film for longer.
const COVER: f32 = 12.;
/// The film takes long: what is known of it is said.
const SLOW: f32 = 2.2;
/// A pointer means it once it has gone this far, and is still there this long after.
const STIR: f32 = 14.;
const LEFT: f32 = 2.;
/// The remote has rested: what OK does is said.
const RESTED: f32 = 1.6;
/// The paper of a photograph, and what is written on it.
const PAPER: C = C::from_rgb(243, 239, 231);
const INK: C = C::from_rgb(74, 69, 62);
/// Its border, and the one below, as shares of its width.
const EDGE: f32 = 0.027;
const FOOT: f32 = 0.085;

/// What becomes of them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) enum Told {
    /// The film goes on from this one.
    From(usize),
    /// It plays now.
    Play,
    /// They are done.
    Over,
}
/// Where the film is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) enum Stand {
    /// On its way.
    Coming,
    /// It stands where it goes on, its picture here on the screen.
    Here(Rect),
}

struct One {
    print: Print,
    url: String,
    picture: Option<TextureHandle>,
    light: C,
    /// Since it began to fall.
    fell: Option<f32>,
    /// How far it stands out of the others, and how much they stand back.
    lift: f32,
    back: f32,
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Fall,
    /// They all lie there, and nobody chose for so long.
    Lie(f32),
    /// The film goes on from this one, as soon as it is there; since when.
    Chosen(usize, f32),
    /// This one becomes it, for so long; since when the film stands under it.
    Grow(usize, f32, Option<f32>),
    /// They go: the film begins elsewhere.
    Go(f32),
}
pub(in crate::app) struct Prints {
    how: How,
    /// They are of the episode before.
    before: bool,
    all: Vec<One>,
    phase: Phase,
    age: f32,
    /// Since the last one fell.
    since: f32,
    /// The one the remote or the pointer is on; how long that has been so.
    on: Option<usize>,
    rested: f32,
    /// It is a pointer that is there, and how far it has gone until now.
    pointed: bool,
    stirred: f32,
    /// The film has been told to play.
    played: bool,
    presses: Vec<Press>,
    /// Columns of the last frame.
    columns: usize,
    /// There is a remote, which is always on something.
    remote: bool,
    /// The film is open: it will soon stand wherever it is sent.
    pub near: bool,
    /// They came over a film that was playing: Back returns to it.
    pub over: bool,
    /// How far the others are gone and the chosen one is in the middle, waiting (0..1).
    alone: f32,
}
#[derive(Clone, Copy, Debug, PartialEq)]
enum Press {
    Move(i32, i32),
    Take,
    Click(Pos2),
    Back,
}

impl Prints {
    pub fn new(recall: Recall, film: &Media) -> Self {
        let one = |print: Print| One {
            url: backend::trail_url(film, &print),
            print,
            picture: None,
            light: MIST,
            fell: None,
            lift: 0.,
            back: 0.,
        };
        Self {
            how: recall.how,
            before: recall.before,
            all: recall.prints.into_iter().map(one).collect(),
            phase: Phase::Fall,
            age: 0.,
            since: f32::INFINITY,
            on: None,
            rested: 0.,
            pointed: false,
            stirred: 0.,
            played: false,
            presses: vec![],
            columns: 1,
            remote: crate::is_tv(),
            near: false,
            over: false,
            alone: 0.,
        }
    }
    pub fn print(&self, i: usize) -> Option<&Print> {
        self.all.get(i).map(|o| &o.print)
    }
    /// The videos that went by after moment `i`, its own among them, with nobody there: none
    /// where nobody slept, nor when the last one is remembered.
    pub fn slept_through(&self, i: usize) -> Vec<String> {
        if self.how == How::Tell || i >= self.last() {
            return vec![];
        }
        let mut videos: Vec<String> = vec![];
        for one in &self.all[i..] {
            if videos.last() != Some(&one.print.video) {
                videos.push(one.print.video.clone());
            }
        }
        videos
    }
    /// The pictures still to come: their addresses, and where each goes.
    pub fn missing(&self) -> Vec<(usize, String)> {
        let open = self
            .all
            .iter()
            .enumerate()
            .filter(|(_, o)| o.picture.is_none());
        open.map(|(i, o)| (i, o.url.clone())).collect()
    }
    pub fn here(&mut self, i: usize, picture: TextureHandle, light: Option<C>) {
        if let Some(one) = self.all.get_mut(i) {
            one.picture = Some(picture);
            one.light = light.unwrap_or(MIST);
        }
    }
    /// One was chosen: what was asked is answered.
    pub fn chosen(&self) -> bool {
        matches!(self.phase, Phase::Chosen(..))
    }
    /// How much of the dark room's own is left, once one of them becomes the film.
    pub fn room(&self) -> f32 {
        match self.phase {
            Phase::Grow(_, t, _) => 1. - smooth(t / GROW * 1.6),
            _ => 1.,
        }
    }
    /// The film stands under the one that became it, which is going: nothing else is left.
    pub fn gives_way(&self) -> bool {
        matches!(self.phase, Phase::Grow(_, _, Some(_)))
    }
    /// Whether the film is covered by one of them, or on the way to be.
    pub fn grows(&self) -> bool {
        matches!(self.phase, Phase::Grow(..))
    }
    /// They have the keys and the pointer: nothing under them hears of either. Back alone passes.
    pub fn hook(&mut self, events: &mut Vec<Event>) {
        let (ears, over) = (self.age >= EARS, self.over);
        let presses = &mut self.presses;
        events.retain(|e| {
            let press = match e {
                Event::Key {
                    key,
                    pressed,
                    repeat,
                    ..
                } => {
                    let press = match key {
                        Key::Escape if !over => return true,
                        Key::Escape => Press::Back,
                        Key::ArrowLeft => Press::Move(-1, 0),
                        Key::ArrowRight => Press::Move(1, 0),
                        Key::ArrowUp => Press::Move(0, -1),
                        Key::ArrowDown => Press::Move(0, 1),
                        Key::Enter | Key::Space => Press::Take,
                        k if *k == crate::MEDIA_PLAY => Press::Take,
                        _ => return false,
                    };
                    let again = *repeat && matches!(press, Press::Take | Press::Back);
                    (*pressed && !again).then_some(press)
                }
                Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    ..
                } => (*pressed).then_some(Press::Click(*pos)),
                Event::PointerButton { .. } | Event::Touch { .. } | Event::Text(_) => None,
                Event::Paste(_) | Event::MouseWheel { .. } => None,
                _ => return true,
            };
            presses.extend(press.filter(|_| ears));
            false
        });
    }
    /// The one the film goes on from by itself.
    fn last(&self) -> usize {
        self.all.len().saturating_sub(1)
    }
    fn press(&mut self, press: Press, at: &[Place]) -> Option<Told> {
        if !matches!(self.phase, Phase::Fall | Phase::Lie(_)) {
            return None;
        }
        let there = |i: usize| self.all.get(i).is_some_and(|o| o.fell.is_some());
        match press {
            Press::Move(x, y) => {
                let from = self.on.unwrap_or(self.last()) as i32;
                let to = from + x + y * self.columns as i32;
                (self.rested, self.pointed) = (0., false);
                let to = usize::try_from(to).ok().filter(|i| there(*i));
                self.on = to.or(self.on).or(Some(self.last()));
                None
            }
            Press::Take => self.choose(self.on),
            Press::Back => {
                self.phase = Phase::Go(0.);
                None
            }
            Press::Click(pos) => {
                let under = (0..at.len()).rev().find(|i| there(*i) && at[*i].holds(pos));
                // Beside them all: no need to tell any more of it.
                if under.is_none() && self.how == How::Ask {
                    return None;
                }
                self.on = under.or(self.on);
                self.choose(under)
            }
        }
    }
    /// The viewer chose this one, or that the film goes on.
    fn choose(&mut self, which: Option<usize>) -> Option<Told> {
        let last = self.last();
        let Some(i) = which.or((!self.before).then_some(last)) else {
            self.phase = Phase::Go(0.);
            return None;
        };
        if self.all[i].fell.is_none() {
            // Not even told yet: then without.
            self.phase = Phase::Go(0.);
            return None;
        }
        self.on = Some(i);
        self.phase = Phase::Chosen(i, 0.);
        Some(Told::From(i))
    }

    /// One moment of it. Returns what comes of it, the first thing first.
    fn step(&mut self, dt: f32, film: Stand, at: &[Place], calm: bool) -> Vec<Told> {
        self.age += dt;
        self.since += dt;
        self.rested += dt;
        let mut out: Vec<Told> = vec![];
        for press in std::mem::take(&mut self.presses) {
            out.extend(self.press(press, at));
        }
        let here = film != Stand::Coming;
        for one in &mut self.all {
            if let Some(t) = &mut one.fell {
                *t += dt;
            }
        }
        match &mut self.phase {
            // Where the film is now is not yet where it is sent.
            _ if !out.is_empty() => {}
            Phase::Fall => {
                let follow = if self.all.len() > 5 {
                    FOLLOW_MANY
                } else {
                    FOLLOW
                };
                let due = self.age >= DUSK && self.since >= follow;
                match self.all.iter().position(|o| o.fell.is_none()) {
                    Some(i) if due && self.all[i].picture.is_some() => {
                        self.all[i].fell = Some(if calm { FALL } else { 0. });
                        self.since = 0.;
                    }
                    Some(i) if self.age >= DUSK + MISSING && self.since >= MISSING => {
                        self.all.remove(i);
                        self.on = self.on.filter(|on| *on < i);
                    }
                    Some(_) => {}
                    None if self.since >= FALL => {
                        self.phase = Phase::Lie(0.);
                        if self.remote && self.how == How::Ask && self.on.is_none() {
                            self.on = Some(self.last());
                            self.rested = 0.;
                        }
                    }
                    None => {}
                }
                if self.all.is_empty() {
                    self.phase = Phase::Go(1.);
                }
            }
            Phase::Lie(t) => {
                // Whoever chooses has all the time; a pointer may just have been left there.
                let chooses = self.on.is_some() && !(self.pointed && self.rested > LEFT);
                if self.how == How::Ask || chooses {
                    *t = 0.;
                } else {
                    *t += dt;
                }
                if *t >= TOLD && here {
                    if self.before {
                        self.phase = Phase::Go(0.);
                    } else {
                        let last = self.last();
                        out.push(Told::From(last));
                        self.phase = Phase::Grow(last, 0., None);
                    }
                }
            }
            Phase::Chosen(i, _) if here || self.near => self.phase = Phase::Grow(*i, 0., None),
            Phase::Chosen(_, t) => *t += dt,
            Phase::Grow(_, t, there) => {
                *t += dt;
                let whole = calm || *t >= GROW;
                if !self.played && (here && (calm || *t >= GROW - AHEAD) || *t >= PLAY_BY) {
                    self.played = true;
                    out.push(Told::Play);
                }
                match there {
                    Some(since) => *since += dt,
                    None if here && whole => *there = Some(0.),
                    None => {}
                }
                let gone = there.is_some_and(|since| calm || since >= GIVE_WAY);
                if gone || *t >= COVER {
                    out.push(Told::Over);
                }
            }
            Phase::Go(t) => {
                *t += dt / 0.3;
                if *t >= 1. {
                    out.push(Told::Over);
                }
            }
        }
        if let Phase::Chosen(_, t) = self.phase {
            // Not for a film that is there at once.
            let t = (t - 0.12) / 0.7;
            self.alone = self.alone.max(if calm && t > 0. { 1. } else { swift(t) });
        }
        // Those not looked at stand back.
        let chosen = match self.phase {
            Phase::Chosen(i, _) | Phase::Grow(i, ..) => Some(i),
            _ => self.on,
        };
        for (i, one) in self.all.iter_mut().enumerate() {
            let up = f32::from(u8::from(chosen == Some(i)));
            let back = f32::from(u8::from(chosen.is_some_and(|c| c != i)));
            let k = if calm { 1. } else { 1. - (-14. * dt).exp() };
            one.lift += (up - one.lift) * k;
            one.back += (back - one.back) * k;
        }
        out
    }

    /// Lays them out and paints them. `under` is what the title leaves of the screen, `u` the
    /// size of its type, `left` how much of the room is seen.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ctx: &Context,
        p: &Painter,
        screen: Rect,
        under: f32,
        u: f32,
        tv: bool,
        dt: f32,
        film: Stand,
        left: f32,
    ) -> Vec<Told> {
        let calm = still(ctx);
        let shapes: Vec<f32> = self.all.iter().map(|o| o.aspect()).collect();
        let (columns, at) = lay(screen, under, &shapes);
        self.columns = columns;
        let pointer = ctx.input(|i| i.pointer.hover_pos().map(|p| (p, i.pointer.delta())));
        if let Some((pos, moved)) = pointer.filter(|_| !ctx.input(|i| i.any_touches())) {
            let on = (0..at.len()).rev().find(|i| at[*i].holds(pos));
            let lies = on.filter(|i| self.all[*i].fell.is_some_and(|t| t > FALL * 0.6));
            if matches!(self.phase, Phase::Fall | Phase::Lie(_)) {
                self.stirred += moved.length();
                if moved.length_sq() > 0. && self.stirred > STIR && (lies.is_some() || self.pointed)
                {
                    (self.on, self.pointed, self.rested) = (lies, true, 0.);
                }
                if lies.is_some() && self.pointed {
                    ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                }
            }
        }
        let out = self.step(dt, film, &at, calm);
        let choosing = self.how != How::Tell || self.on.is_some();
        // Chosen while the film is still on its way, one waits for it in the middle, alone.
        let mut at = at;
        let waits = self.waits();
        if let Some((i, e)) = waits {
            let area = Rect::from_min_max(
                pos2(screen.left(), screen.top() + under * screen.height()),
                screen.max,
            );
            if let Some(place) = at.get_mut(i) {
                let goal = area.center() - vec2(0., 0.03 * screen.height());
                let most = vec2(0.5 * screen.width(), 0.72 * area.height());
                let size = place.size * (most / place.size).min_elem();
                place.middle = place.middle.lerp(goal, e);
                place.size += (size - place.size) * e;
                place.tilt *= 1. - e;
            }
        }
        // The one looked at over the others, the one that becomes the film over everything.
        let mut order: Vec<usize> = (0..self.all.len()).collect();
        let grows = match self.phase {
            Phase::Grow(i, t, there) => Some((i, t, there)),
            _ => None,
        };
        let top = grows.map(|g| g.0).or(self.on);
        order.sort_by_key(|i| Some(*i) == top);
        for i in order {
            let (Some(one), Some(place)) = (self.all.get(i), at.get(i)) else {
                continue;
            };
            match grows {
                Some((it, t, there)) if it == i => {
                    let e = if calm { 1. } else { swift(t / GROW) };
                    let seen = there.map_or(1., |s| (1. - s / GIVE_WAY).max(0.));
                    let to = match film {
                        Stand::Here(r) => r,
                        // Its place is known once it is there: until then as large as it gets.
                        Stand::Coming => fitted(screen, one.aspect() * (1. - 2. * one.print.bars)),
                    };
                    one.paint_growing(p, screen, place, to, e, seen, t);
                }
                _ => {
                    let gone = match (grows, self.phase) {
                        (Some((_, t, _)), _) => smooth(t / GROW * 2.2).max(self.alone),
                        (_, Phase::Go(t)) => smooth(t),
                        _ if waits.is_some_and(|w| w.0 != i) => self.alone,
                        _ => 0.,
                    };
                    one.paint(p, place, left.max(0.) * (1. - gone), gone, choosing);
                }
            }
        }
        // ---- What the keys do, at the foot.
        if let Some((words, a)) = self.hint(tv) {
            let a = a * left * self.room();
            if a > 0.01 {
                let at = pos2(screen.center().x, screen.bottom() - 56. * u);
                let ink = white(0.72 * a);
                p.text(at, Align2::CENTER_CENTER, words, strong(26. * u), ink);
            }
        }
        out
    }
    /// The one chosen that waits for the film, and how far it has gone to the middle.
    fn waits(&self) -> Option<(usize, f32)> {
        match self.phase {
            Phase::Chosen(i, _) | Phase::Grow(i, ..) if self.alone > 0. => Some((i, self.alone)),
            _ => None,
        }
    }
    /// What is said at the foot of the room, and how strongly.
    fn hint(&self, tv: bool) -> Option<(&'static str, f32)> {
        let Phase::Lie(_) = self.phase else {
            return None;
        };
        let asked = self.how == How::Ask || self.on.is_some();
        let rested = self.rested.min(self.since) - RESTED;
        (tv && asked).then(|| (tr!("OK plays from here"), smooth(rested / 0.3)))
    }
    /// Whether anything of them moves; they may lie there for long.
    pub fn moves(&self) -> bool {
        let on_its_way = |v: f32| (0.005..0.995).contains(&v);
        let lifted = |o: &One| on_its_way(o.lift) || on_its_way(o.back);
        match self.phase {
            Phase::Lie(_) => self.since < DEVELOP || self.all.iter().any(lifted),
            Phase::Chosen(..) => self.alone < 1.,
            _ => true,
        }
    }
    /// The film takes its time, and nobody has anything to choose.
    pub fn waits_for_it(&self, film: Stand) -> bool {
        let long = match self.phase {
            Phase::Lie(t) => t >= SLOW,
            Phase::Chosen(_, t) => t >= SLOW,
            _ => false,
        };
        long && film == Stand::Coming
    }
}

/// Where one lies: its paper, and how it is turned.
#[derive(Clone, Copy, Debug)]
struct Place {
    middle: Pos2,
    /// The picture's size; the paper's is a little more.
    size: Vec2,
    tilt: f32,
}
impl Place {
    fn paper(&self) -> Vec2 {
        let w = self.size.x;
        self.size + vec2(2. * EDGE * w, (EDGE + FOOT) * w)
    }
    fn holds(&self, pos: Pos2) -> bool {
        let r = Rect::from_center_size(self.middle, self.paper());
        r.contains(pos)
    }
}
/// Lays photographs of these shapes under `top`, a share of the screen: a few in one row, over
/// each other's edges, more in two; on a narrow screen two by two. Returns the columns too.
fn lay(screen: Rect, top: f32, shapes: &[f32]) -> (usize, Vec<Place>) {
    const TILTS: [f32; 8] = [-6., 3.5, -2.5, 2., 2.6, -2., 3.2, -1.6];
    let n = shapes.len().max(1);
    let wide = screen.width() > screen.height() * 1.1;
    let columns = match n {
        _ if !wide => 2,
        5.. => n.div_ceil(2).max(4),
        _ => n,
    };
    let columns = columns.min(n);
    let rows = n.div_ceil(columns);
    let area = Rect::from_min_max(
        pos2(screen.left(), screen.top() + top * screen.height()),
        pos2(screen.right(), screen.top() + 0.905 * screen.height()),
    );
    let high = area.height() / rows as f32;
    let share = match (wide, rows, columns) {
        (false, ..) => 0.43,
        (_, 1, 1..=3) => 0.29,
        (_, 1, _) => 0.26,
        // Within what a television shows for certain.
        _ => 0.8 / columns as f32,
    };
    // A row of a few lies a little over each other, and up and down.
    let loose = wide && rows == 1;
    let step = if loose { 0.77 } else { 1.09 };
    let turn = if loose { 1. } else { 0.55 };
    let places = shapes.iter().enumerate().map(|(i, aspect)| {
        let (row, column) = (i / columns, i % columns);
        // The last row may be shorter: it stands in the middle.
        let here = columns.min(n - row * columns);
        let most = high * if loose { 0.8 } else { 0.92 } / (1. / aspect + EDGE + FOOT);
        let w = (share * screen.width()).min(most);
        let widest = (share * screen.width()).min(high / (1. / 1.78 + EDGE + FOOT));
        let x = (column as f32 - (here - 1) as f32 / 2.) * step * widest * (1. + 2. * EDGE);
        let bob = if loose && here > 2 {
            (column % 2) as f32 * 0.04 - 0.02
        } else {
            0.
        };
        let y = area.top() + (row as f32 + 0.5) * high + bob * screen.height();
        Place {
            middle: pos2(area.center().x + x, y),
            size: vec2(w, w / aspect),
            tilt: TILTS[i % TILTS.len()].to_radians() * turn,
        }
    });
    let places = places.collect();
    (columns, places)
}
/// The largest place of this shape on the screen.
fn fitted(screen: Rect, aspect: f32) -> Rect {
    let w = screen.width().min(screen.height() * aspect);
    Rect::from_center_size(screen.center(), vec2(w, w / aspect))
}
/// Past its place and back: how something light lands.
fn springy(t: f32) -> f32 {
    let t = t.clamp(0., 1.) - 1.;
    1. + 1.9 * t.powi(3) + 0.9 * t * t
}

impl One {
    /// Its picture's shape, without the film's own black.
    fn aspect(&self) -> f32 {
        let shape = self.picture.as_ref().map_or(16. / 9., |t| t.aspect_ratio());
        shape.clamp(0.7, 2.8)
    }
    /// How much of its bath is still on it.
    fn fresh(&self, p: &Painter) -> f32 {
        let since = self.fell.filter(|_| !still(p.ctx()));
        since.map_or(0., |t| 1. - smooth(t / DEVELOP))
    }
    fn paint(&self, p: &Painter, place: &Place, seen: f32, gone: f32, choosing: bool) {
        let Some(t) = self.fell else { return };
        let down = springy(t / FALL);
        // Still in the air it is larger, turned further and higher.
        let air = (1. - down).max(-0.2);
        let size = place.paper();
        let scale = (1. + 0.25 * air) * (1. + 0.09 * self.lift) * (1. - 0.08 * gone);
        let middle = place.middle
            + vec2(0., -0.62 * size.y * air)
            + vec2(0., 0.22 * size.y * gone - 0.012 * size.y * self.lift);
        let tilt = place.tilt * (1. + 2.2 * air + gone) * (1. - self.lift);
        let a = seen * smooth(t / FALL / 0.4);
        if a <= 0.004 {
            return;
        }
        let shade = 1. - 0.5 * self.back;
        let sheet = Sheet {
            middle,
            size: place.size * scale,
            tilt,
            paper: 1.,
        };
        let r = Rect::from_center_size(middle, size * scale);
        if self.lift > 0.02 {
            // It lights the table around it.
            let light = self.light.gamma_multiply(0.5 * self.lift * a);
            shadow(
                p,
                r,
                0.02 * r.width(),
                light,
                (0.24 * r.width()).min(255.) as u8,
                0,
            );
        }
        let high = 1. + 2.5 * air.max(0.) + 0.8 * self.lift;
        sheet.shadow(p, high, a);
        sheet.paint(p, self.picture.as_ref(), shade, a, self.fresh(p));
        if choosing {
            let a = a * shade * smooth((t - FALL) / 0.4);
            sheet.write(p, &self.when(), a, place.size.x);
        }
    }
    /// On its way to be the film: `to` is the film's picture, `e` how far it is.
    #[allow(clippy::too_many_arguments)]
    fn paint_growing(
        &self,
        p: &Painter,
        screen: Rect,
        place: &Place,
        to: Rect,
        e: f32,
        seen: f32,
        t: f32,
    ) {
        // What the picture is without of the film's: its black above and below.
        let to = to.shrink2(vec2(0., to.height() * self.print.bars));
        if seen >= 1. {
            p.rect_filled(screen, 0, C::from_black_alpha((255. * e) as u8));
        }
        let scale = 1. + 0.09 * self.lift * (1. - e);
        let sheet = Sheet {
            middle: place.middle.lerp(to.center(), e),
            size: (place.size * scale) + (to.size() - place.size * scale) * e,
            tilt: place.tilt * (1. - self.lift) * (1. - e),
            paper: 1. - e,
        };
        sheet.shadow(p, 1. + e, (1. - e) * seen);
        // The film is not there yet: it breathes, so that nobody thinks it stands.
        let late = smooth((t - 2.) / 0.6);
        let breath = 1. - 0.16 * late * (1. + ((t - 2.) * 2.4).sin()) / 2.;
        let fresh = self.fresh(p) * (1. - e);
        sheet.paint(p, self.picture.as_ref(), breath, seen, fresh);
        if late > 0. {
            p.ctx().request_repaint();
        }
    }
    /// The place in the film it is of, as written under it.
    fn when(&self) -> String {
        let secs = self.print.at / 1000;
        let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
        let time = if h > 0 {
            format!("{h}:{m:02}:{s:02}")
        } else {
            format!("{m}:{s:02}")
        };
        match backend::episode_label(&self.print.video) {
            Some(tag) => format!("{tag}  ·  {time}"),
            None => time,
        }
    }
}

/// A photograph as it is painted: its picture's place, and how much of its paper is left.
struct Sheet {
    middle: Pos2,
    size: Vec2,
    tilt: f32,
    paper: f32,
}
impl Sheet {
    /// The whole of it, and where in it something `down` from its middle stands.
    fn rect(&self) -> Rect {
        let w = self.size.x * self.paper;
        let size = self.size + vec2(2. * EDGE * w, (EDGE + FOOT) * w);
        Rect::from_center_size(self.middle, size)
    }
    fn at(&self, down: f32) -> Pos2 {
        self.middle + Rot2::from_angle(self.tilt) * vec2(0., down)
    }
    fn round(&self) -> f32 {
        0.012 * self.size.x * self.paper
    }
    fn shadow(&self, p: &Painter, high: f32, a: f32) {
        if a <= 0.004 {
            return;
        }
        let r = self.rect().translate(vec2(0., 0.02 * self.size.x * high));
        let ink = C::from_black_alpha((150. * a / high.max(1.).sqrt()) as u8);
        let soft = 0.05 * self.size.x * high;
        p.add(
            RectShape::filled(r, self.round(), ink)
                .with_blur_width(soft)
                .with_angle(self.tilt),
        );
    }
    fn paint(&self, p: &Painter, picture: Option<&TextureHandle>, shade: f32, a: f32, fresh: f32) {
        let ink = |c: C| {
            let [r, g, b, _] = c.to_array();
            let dim = |v: u8| (f32::from(v) * shade) as u8;
            C::from_rgb(dim(r), dim(g), dim(b)).gamma_multiply(a)
        };
        if self.paper > 0.004 {
            let paper = RectShape::filled(self.rect(), self.round(), ink(PAPER));
            p.add(paper.with_angle(self.tilt));
        }
        // The paper is wider below: the picture stands above its middle.
        let up = (FOOT - EDGE) * self.size.x * self.paper / 2.;
        let r = Rect::from_center_size(self.at(-up), self.size);
        match picture {
            Some(tex) => p.add(
                RectShape::filled(r, 0., ink(C::WHITE))
                    .with_texture(tex.id(), art::full())
                    .with_angle(self.tilt),
            ),
            None => p.add(RectShape::filled(r, 0., ink(SEAT)).with_angle(self.tilt)),
        };
        if fresh > 0.004 {
            // Out of the bath: milky, and clearing.
            let milk = ink(C::from_rgb(214, 212, 200)).gamma_multiply(0.92 * fresh);
            p.add(RectShape::filled(r, 0., milk).with_angle(self.tilt));
        }
    }
    /// Under the picture. `rest`: how wide this is where it lies still: the words are written for that, and
    /// grow with it. (egui keeps every size they are written in.)
    fn write(&self, p: &Painter, words: &str, a: f32, rest: f32) {
        if a <= 0.01 {
            return;
        }
        let w = self.size.x * self.paper;
        let (g, by) = (
            p.layout_no_wrap(words.to_owned(), strong(0.05 * rest), INK),
            w / rest,
        );
        // In the middle of the lower border.
        let down = (self.size.y + EDGE * w) / 2.;
        let turn = Rot2::from_angle(self.tilt);
        let at = self.at(down) - turn * (g.size() * by / 2.);
        let mut words = TextShape::new(Pos2::ZERO, g, INK);
        words.transform(TSTransform::new(at.to_vec2(), by));
        let ink = INK.gamma_multiply(a);
        p.add(words.with_angle(self.tilt).with_override_text_color(ink));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TV: Rect = Rect::from_min_max(pos2(0., 0.), pos2(1920., 1080.));
    fn print(video: &str, secs: i64) -> Print {
        Print {
            video: video.into(),
            at: secs * 1000,
            ..Print::default()
        }
    }
    fn prints(how: How, videos: &[&str]) -> Prints {
        let film = Media::from_json(&serde_json::json!({"id": "tt1", "type": "series"}), "x");
        let all = videos.iter().enumerate();
        let recall = Recall {
            how,
            away: 0,
            prints: all.map(|(i, v)| print(v, 60 * i as i64)).collect(),
            before: false,
        };
        Prints::new(recall, &film.unwrap())
    }
    /// The room at sixty frames a second.
    struct Room {
        ctx: Context,
        p: Prints,
        at: f64,
        said: Vec<(f64, Told)>,
    }
    impl Room {
        fn new(p: Prints, pictures: bool) -> Self {
            let ctx = Context::default();
            setup(&ctx);
            let mut room = Self {
                ctx,
                p,
                at: 0.,
                said: vec![],
            };
            for (i, _) in room.p.missing().into_iter().filter(|_| pictures) {
                let image = egui::ColorImage::filled([64, 27], C::RED);
                let picture = room.ctx.load_texture("t", image, Default::default());
                room.p.here(i, picture, None);
            }
            room
        }
        fn run(&mut self, secs: f64, film: Stand) {
            for _ in 0..(secs * 60.).round() as usize {
                if self.said.last().is_some_and(|s| s.1 == Told::Over) {
                    return;
                }
                self.at += 1. / 60.;
                let input = egui::RawInput {
                    time: Some(self.at),
                    screen_rect: Some(TV),
                    ..Default::default()
                };
                let (p, mut told) = (&mut self.p, vec![]);
                crate::run_headless(&self.ctx, input, |ui| {
                    let painter = ui.painter().clone();
                    let ctx = ui.ctx().clone();
                    told = p.show(&ctx, &painter, TV, 0.28, 1., true, 1. / 60., film, 1.);
                });
                self.said.extend(told.into_iter().map(|t| (self.at, t)));
            }
        }
        fn key(&mut self, key: Key) {
            let mut events = vec![Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }];
            self.p.hook(&mut events);
            assert!(events.is_empty());
        }
        fn told(&self) -> Vec<Told> {
            self.said.iter().map(|s| s.1).collect()
        }
    }

    #[test]
    fn they_fall_in_turn_and_the_last_one_becomes_the_film() {
        let mut room = Room::new(prints(How::Tell, &["a"; 4]), true);
        room.run(1.2, Stand::Coming);
        let down = room.p.all.iter().filter(|o| o.fell.is_some()).count();
        assert!((1..4).contains(&down), "{down}");
        // The film takes its time: they lie there, and it is said once that is long.
        room.run(5., Stand::Coming);
        assert!(room.said.is_empty() && matches!(room.p.phase, Phase::Lie(_)));
        assert!(room.p.waits_for_it(Stand::Coming) && !room.p.moves());
        let from = room.at;
        room.run(2., Stand::Here(TV));
        assert_eq!(room.told(), [Told::From(3), Told::Play, Told::Over]);
        // It plays just before the photograph is all of the picture, which then goes.
        let when: Vec<f64> = room.said.iter().map(|s| s.0 - from).collect();
        assert!(when[0] < 0.05 && (0.4..0.65).contains(&when[1]), "{when:?}");
        assert!((0.7..1.).contains(&when[2]), "{when:?}");
    }

    #[test]
    fn a_film_that_is_there_at_once_waits_no_longer_than_they_take() {
        let mut room = Room::new(prints(How::Tell, &["a"; 4]), true);
        room.run(8., Stand::Here(TV));
        assert!(room.said[1].0 < 4.6, "{:?}", room.said);
    }

    #[test]
    fn one_that_never_comes_is_left_out() {
        let mut room = Room::new(prints(How::Tell, &["a"; 4]), true);
        room.p.all[1].picture = None;
        room.run(9., Stand::Here(TV));
        assert_eq!(room.p.all.len(), 3);
        assert_eq!(room.told()[0], Told::From(2));
        // None at all: the film begins without.
        let mut room = Room::new(prints(How::Tell, &["a"; 3]), false);
        room.run(9., Stand::Here(TV));
        assert_eq!(room.told()[0], Told::Over);
    }

    #[test]
    fn the_viewer_goes_on_from_another_one() {
        let mut room = Room::new(prints(How::Tell, &["a"; 4]), true);
        // The key that started the film, pressed twice, means nothing here.
        room.key(Key::Enter);
        room.run(3.5, Stand::Coming);
        assert!(room.said.is_empty());
        room.key(Key::ArrowLeft);
        room.run(20., Stand::Here(TV));
        assert!(room.said.is_empty(), "who chooses has all the time");
        assert_eq!(room.p.on, Some(2));
        room.key(Key::ArrowLeft);
        room.key(Key::Enter);
        room.run(1. / 60., Stand::Here(TV));
        assert_eq!(room.told(), [Told::From(1)]);
        // Sent there, the film is not there yet; the photograph is.
        room.p.near = true;
        room.run(1., Stand::Coming);
        assert_eq!(room.told(), [Told::From(1)]);
        room.run(1., Stand::Here(TV));
        assert_eq!(room.told()[1..], [Told::Play, Told::Over]);
    }

    /// Whoever chooses for long leaves no more letters behind than one who does not: egui keeps an image of
    /// each in every size.
    #[test]
    fn the_words_under_them_are_written_in_one_size() {
        let mut room = Room::new(prints(How::Tell, &["a"; 4]), true);
        room.run(3.5, Stand::Coming);
        room.key(Key::ArrowLeft);
        room.run(1., Stand::Coming);
        let used = |room: &Room| room.ctx.fonts(|fonts| fonts.font_atlas_fill_ratio());
        let first = used(&room);
        for key in [Key::ArrowLeft, Key::ArrowRight].repeat(20) {
            room.key(key);
            room.run(0.4, Stand::Coming);
        }
        assert_eq!(used(&room), first);
    }

    #[test]
    fn a_question_waits_for_its_answer() {
        let videos = ["e1", "e1", "e2", "e2", "e2", "e3", "e3", "e3"];
        let mut room = Room::new(prints(How::Ask, &videos), true);
        room.p.remote = true;
        room.run(60., Stand::Here(TV));
        assert!(room.said.is_empty());
        assert_eq!(room.p.on, Some(7), "the remote is on where it was left");
        room.key(Key::ArrowUp);
        room.run(0.1, Stand::Here(TV));
        assert_eq!(room.p.on, Some(3));
        assert_eq!(room.p.slept_through(3), ["e2", "e3"]);
        assert!(room.p.slept_through(7).is_empty());
        room.key(crate::MEDIA_PLAY);
        room.run(1. / 60., Stand::Here(TV));
        assert_eq!(room.told(), [Told::From(3)]);
        // Of another episode, which has to be opened first: it waits in the middle.
        room.run(2., Stand::Coming);
        assert!(room.p.chosen() && room.p.alone > 0.9);
    }

    #[test]
    fn those_of_the_episode_before_only_go() {
        let mut p = prints(How::Tell, &["e4"; 4]);
        p.before = true;
        let mut room = Room::new(p, true);
        room.run(8., Stand::Here(TV));
        assert_eq!(room.told()[0], Told::Over);
        assert!(!room.p.grows());
    }

    #[test]
    fn nothing_under_them_hears_a_key_or_a_click() {
        let mut p = prints(How::Ask, &["a"; 3]);
        p.age = 1.;
        let key = |key| Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let click = Event::PointerButton {
            pos: pos2(5., 5.),
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        };
        let moved = Event::PointerMoved(pos2(5., 5.));
        let mut events = vec![key(Key::M), click, key(Key::Escape), moved.clone()];
        p.hook(&mut events);
        assert_eq!(events, [key(Key::Escape), moved]);
        assert_eq!(p.presses, [Press::Click(pos2(5., 5.))]);
        // Over a film that was playing Back returns to it.
        p.over = true;
        p.hook(&mut events);
        assert_eq!(events.len(), 1);
        assert_eq!(p.presses.last(), Some(&Press::Back));
    }

    #[test]
    fn they_lie_within_every_screen() {
        for (w, h) in [
            (1920., 1080.),
            (1280., 720.),
            (430., 930.),
            (930., 430.),
            (820., 1180.),
        ] {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(w, h));
            for n in 1..=8 {
                for aspect in [1.33, 1.78, 2.39] {
                    let (columns, places) = lay(screen, 0.28, &vec![aspect; n]);
                    assert!(columns <= n && places.len() == n);
                    for (i, p) in places.iter().enumerate() {
                        let r = Rect::from_center_size(p.middle, p.paper());
                        let inside = screen.shrink2(vec2(0.01 * w, 0.));
                        assert!(inside.contains_rect(r), "{w}x{h} {n} {aspect}: {i} {r:?}");
                        assert!(
                            r.top() > 0.27 * h && r.bottom() < 0.93 * h,
                            "{w}x{h} {n} {aspect}: {r:?}"
                        );
                        assert!(p.size.x > 0.15 * w, "{w}x{h} {n} {aspect}: {:?}", p.size);
                    }
                }
            }
        }
    }
}
