//! How one page gives way to the next, the same on every screen. A card pressed grows into the
//! page it opens, and Back folds that page into its card again; any other change is a short
//! dissolve. No page is drawn twice for it: the shapes a page painted in its last frame are kept
//! and painted for a few frames more, while the next page is already there and answers the remote.
use super::*;
use egui::{emath::TSTransform, epaint::ClippedShape, layers::ShapeIdx, TextureHandle};
use std::ops::Range;

/// Seconds a card takes to grow into its page, a page to fold into its card, one page to dissolve
/// into another, and one that comes by itself to rise.
const GROW: f32 = 0.52;
const FOLD: f32 = 0.46;
const DISSOLVE: f32 = 0.22;
const RISE: f32 = 0.34;
/// The most one frame moves it on: a page's first frame is its slowest, and what it skipped would
/// be the part to see.
const STEP: f64 = 0.034;
/// How much faster it ends once another key is pressed.
const HURRY: f32 = 5.;
/// How much larger the page left behind stands when it is gone.
const ZOOM: f32 = 1.12;
/// How long the picture that grows takes to come up over its card.
const UP: f32 = 0.05;
/// What a group of words waits for the one before it, and how far below its place it starts.
const TURN: f32 = 0.055;
const LOW: f32 = 22.;
/// Seconds the words over a page take to become another title's, and how far they travel.
const TOLD: f32 = 0.26;
const ALONG: f32 = 18.;

/// Whether this screen keeps up with the passages. One that does not (a small television, an old
/// tablet) goes without them: a page that is simply there is better than one that stumbles in.
#[derive(Default)]
struct Pace {
    /// Frames of the passage under way, and how many of them came late.
    frames: u32,
    late: u32,
    /// Passages in a row that stumbled.
    poor: u8,
}
impl Pace {
    /// A frame this long after the one before is late: half as fast as a television shows them.
    const LATE: f64 = 0.030;
    /// The first frames lay out a page and fetch its letters: no measure of what follows.
    const SKIP: u32 = 2;
    /// So many passages in a row are no accident.
    const ENOUGH: u8 = 3;
    fn frame(&mut self, since: f64) {
        self.frames += 1;
        if self.frames > Self::SKIP && since > Self::LATE {
            self.late += 1;
        }
    }
    /// The passage is over.
    fn done(&mut self) {
        let counted = self.frames.saturating_sub(Self::SKIP);
        if counted >= 4 {
            let poor = self.late * 2 > counted;
            self.poor = if poor { self.poor + 1 } else { 0 };
            if self.poor == Self::ENOUGH {
                eprintln!("motion: this screen is too slow for it; pages change at once");
            }
        }
        (self.frames, self.late) = (0, 0);
    }
    fn tired(&self) -> bool {
        // A review on a computer that draws without a graphics card wants to see them all the same.
        static ALWAYS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let always = || std::env::var_os("VEYLO_EFFECTS").is_some();
        self.poor >= Self::ENOUGH && !*ALWAYS.get_or_init(always)
    }
}

/// Quick to leave, long to land.
pub(super) fn swift(t: f32) -> f32 {
    1. - (1. - t.clamp(0., 1.)).powi(4)
}
/// Gentle at both ends.
pub(super) fn smooth(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    t * t * (3. - 2. * t)
}
pub(super) fn between(a: Rect, b: Rect, t: f32) -> Rect {
    Rect::from_min_max(a.min.lerp(b.min, t), a.max.lerp(b.max, t))
}
/// Fade a painted shape. A text keeps its letters shared: only its strength is written.
pub(super) fn fade(shape: &mut Shape, a: f32) {
    match shape {
        Shape::Text(t) => t.opacity_factor *= a,
        Shape::Vec(all) => all.iter_mut().for_each(|s| fade(s, a)),
        Shape::Ending(its) => fade(&mut its.0, a),
        s => egui::epaint::shape_transform::adjust_colors(s, move |c| {
            if *c != C::PLACEHOLDER {
                *c = c.gamma_multiply(a);
            }
        }),
    }
}
/// Move a painted shape. A text goes with the rest and keeps its size, for the same reason.
fn shift(shape: &mut Shape, to: TSTransform) {
    match shape {
        Shape::Text(t) => t.pos = to * t.pos,
        Shape::Vec(all) => all.iter_mut().for_each(|s| shift(s, to)),
        Shape::Ending(its) => {
            shift(&mut its.0, to);
            its.1.transform(to);
        }
        s => s.transform(to),
    }
}
/// `scale` about `c`.
fn about(c: Pos2, scale: f32) -> TSTransform {
    TSTransform::new(c.to_vec2() * (1. - scale), scale)
}
fn alter(s: &mut ClippedShape, a: f32, to: TSTransform) {
    if a < 1. {
        fade(&mut s.shape, a);
    }
    if to != TSTransform::IDENTITY {
        s.clip_rect = to * s.clip_rect;
        shift(&mut s.shape, to);
    }
}
/// The shapes `layer` holds so far this frame.
pub(super) fn painted(ctx: &Context, layer: LayerId) -> usize {
    ctx.graphics(|g| g.get(layer).map_or(0, |l| l.next_idx().0))
}

/// A picture where it stands: on a card, or at the head of the page the card opens.
#[derive(Clone)]
pub(in crate::app) struct Pane {
    pub rect: Rect,
    pub radius: f32,
    pub picture: Option<TextureHandle>,
    /// What its crop keeps (see `art::cover_uv`): the place across, and the share of the spare
    /// height left above.
    pub keep: Vec2,
    /// It dissolves into its page instead of ending at an edge.
    pub soft: bool,
}
impl Pane {
    /// The picture over `rect`, cropped to it as on its own page.
    fn paint(&self, p: &Painter, rect: Rect, radius: f32, a: f32) {
        let Some(tex) = &self.picture else { return };
        if a <= 0.004 {
            return;
        }
        let uv = art::cover_uv(
            tex.aspect_ratio(),
            rect.aspect_ratio(),
            self.keep.x,
            self.keep.y,
        );
        let tint = C::from_white_alpha((a.min(1.) * 255.).round() as u8);
        p.add(egui::epaint::RectShape::filled(rect, radius, tint).with_texture(tex.id(), uv));
    }
}
/// Where the viewer is.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct Seat {
    /// The screen on show: a section has several (its shelves, or that there are none yet).
    pub screen: &'static str,
    pub page: Page,
    /// A genre's or a person's page: its number, and whose it is.
    pub place: Option<(u64, String)>,
    pub title: Option<String>,
}
impl Seat {
    /// What was opened to be here: a title, else a genre or a person.
    fn opened(&self) -> Option<&str> {
        let place = self.place.as_ref().map(|p| p.1.as_str());
        self.title.as_deref().or(place)
    }
}
/// The parts of a page, in the order they are painted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) enum Part {
    /// The picture behind everything.
    Room,
    /// The dark over it that lets words be read.
    Shade,
    /// The picture the page opens with, where that is not the room: it comes out of its card.
    Hero,
    /// Something the page before may show too (see [`Motion::stay`]), by its place in the list.
    Stay(usize),
    /// Words and controls, in the order they arrive.
    Words(u8),
}
/// What the viewer asked for that waits until the page on show has been drawn a last time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) enum Then {
    Back,
    Go(Page),
}
/// A card on the page: what it opens, how it stands, and which of the page's shapes it is.
struct Card {
    opens: String,
    pane: Pane,
    shapes: Range<usize>,
}
/// A page as it was left.
struct Left {
    seat: Seat,
    card: Option<Card>,
    hero: Option<Pane>,
    page: Kept,
    /// The first of the shapes past the page's picture, and the first of the light's.
    past: usize,
    light: usize,
    back: bool,
}
/// What a page painted in its last frame.
#[derive(Default)]
struct Kept {
    shapes: Vec<ClippedShape>,
    /// What the next page may show too: its name, where it stood, and which shapes it is.
    stays: Vec<(String, Pos2, Range<usize>)>,
    /// What left for the next page by itself: the card that opened it, or the picture that folds.
    gone: Range<usize>,
}
impl Kept {
    /// Paint it again, but for what stays on the page after it: over what `layer` holds, or in
    /// the places kept under it from `under` on.
    fn replay(
        &self,
        ctx: &Context,
        layer: LayerId,
        under: Option<usize>,
        stays: &[(String, Pos2)],
        a: f32,
        to: TSTransform,
    ) {
        if a <= 0.004 {
            return;
        }
        let skip: Vec<_> = self
            .stays
            .iter()
            .filter(|(name, _, _)| stays.iter().any(|(n, _)| n == name))
            .map(|(_, _, range)| range)
            .chain([&self.gone])
            .collect();
        ctx.graphics_mut(|g| {
            let list = g.entry(layer);
            for (i, s) in self.shapes.iter().enumerate() {
                if skip.iter().any(|r| r.contains(&i)) {
                    continue;
                }
                let mut s = s.clone();
                alter(&mut s, a, to);
                match under {
                    Some(at) => list.set(ShapeIdx(at + i), s.clip_rect, s.shape),
                    None => {
                        list.add(s.clip_rect, s.shape);
                    }
                }
            }
        });
    }
    /// Drop the shapes before `at`.
    fn past(&mut self, at: usize) {
        let at = at.min(self.shapes.len());
        self.shapes.drain(..at);
        let less = |r: &Range<usize>| r.start.saturating_sub(at)..r.end.saturating_sub(at);
        for (_, _, r) in &mut self.stays {
            *r = less(r);
        }
        self.gone = less(&self.gone);
    }
}
enum Way {
    /// Out of a card.
    Grow(Pane),
    /// Into the card of what was open. `whole`: its picture was all there was behind the page;
    /// else the rest of that page goes under it.
    Fold {
        of: String,
        from: Pane,
        whole: bool,
    },
    Dissolve,
    /// The page changed by itself: nothing of the last one was kept.
    Rise,
}
impl Way {
    fn takes(&self) -> f32 {
        match self {
            Way::Grow(_) => GROW,
            Way::Fold { .. } => FOLD,
            Way::Dissolve => DISSOLVE,
            Way::Rise => RISE,
        }
    }
    /// The way from the page left to the one on show.
    fn from(left: &mut Left, seat: &Seat) -> Self {
        let opened = seat.opened();
        if left.back {
            let of = left.seat.opened().map(str::to_owned);
            if let (Some(of), Some(from)) = (of, left.hero.take()) {
                let whole = left.page.gone.is_empty() && !from.soft;
                if whole {
                    left.page.past(left.past);
                }
                return Way::Fold { of, from, whole };
            }
        } else if opened != left.seat.opened() {
            let card = left.card.take();
            if let Some(card) = card.filter(|c| Some(c.opens.as_str()) == opened) {
                left.page.gone = card.shapes;
                left.page.shapes.truncate(left.light);
                return Way::Grow(card.pane);
            }
        }
        left.page.gone = 0..0;
        Way::Dissolve
    }
}
struct Passage {
    way: Way,
    t: f32,
    old: Kept,
    /// The first of the places kept for it under the page on show.
    under: Option<usize>,
}
/// Where the picture a page opens with stands this frame.
#[derive(Clone)]
pub(in crate::app) struct Flight {
    pub rect: Rect,
    pub radius: f32,
    /// It begins this frame, with the card's picture.
    pub card: Option<Pane>,
    /// The card's picture has it to itself for a moment, before the page's comes up over it.
    pub alone: bool,
    /// The first moments: it comes up over the card, whose words go under it.
    pub up: f32,
    /// How much of the way is done.
    pub way: f32,
}
impl Flight {
    /// What is under the picture while it flies.
    pub fn ground(&self, p: &Painter) {
        let ink = C::from_black_alpha((150. * (1. - self.way) * self.up) as u8);
        shadow(p, self.rect, self.radius, ink, 40, 12);
        let ink = C::from_black_alpha((255. * self.up) as u8);
        p.rect_filled(self.rect, self.radius, ink);
    }
}
/// The words over a page, which say another thing when the remote moves on.
#[derive(Default)]
struct Told {
    what: Option<Id>,
    /// As they were painted last, and as they were before they changed.
    now: Vec<ClippedShape>,
    before: Vec<ClippedShape>,
    since: f64,
    /// Which way the remote went, to follow it.
    way: Vec2,
}
/// What moves between the pages, and the page's own account of itself from frame to frame.
#[derive(Default)]
pub(in crate::app) struct Motion {
    seat: Option<Seat>,
    left: Option<Left>,
    passage: Option<Passage>,
    clock: f64,
    hurry: bool,
    pace: Pace,
    /// The card with the remote, or the one Back lands on.
    card: Option<Card>,
    /// The picture the page opens with.
    hero: Option<Pane>,
    marks: Vec<(usize, Part)>,
    /// What stays where the last page had it too, and where it stands on this one.
    stays: Vec<(String, Pos2)>,
    /// The title's name, its facts and what it is about.
    told: [Told; 3],
    /// The first shape after the page's own: the light's.
    light: usize,
    /// The title named over the page: whose it is, where its name stands and which shapes it is.
    name: Option<(String, Rect, Range<usize>)>,
    pub then: Option<Then>,
}
impl Motion {
    /// Before a page is painted: where the viewer is now.
    pub fn begin(&mut self, ui: &Ui, seat: Seat) {
        let ctx = ui.ctx();
        let now = ctx.input(|i| i.time);
        self.card = None;
        self.hero = None;
        self.marks.clear();
        self.stays.clear();
        self.name = None;
        let left = self.left.take();
        let before = self.seat.replace(seat);
        if still(ctx) || self.pace.tired() {
            self.passage = None;
            return;
        }
        let seat = self.seat.as_ref().expect("just seated");
        if before.as_ref().is_some_and(|b| b != seat) {
            let left = left.filter(|l| Some(&l.seat) == before.as_ref());
            let (way, old) = match left {
                Some(mut left) => (Way::from(&mut left, seat), left.page),
                None => (Way::Rise, Kept::default()),
            };
            self.passage = Some(Passage {
                way,
                t: 0.,
                old,
                under: None,
            });
            self.pace.done();
            self.hurry = false;
            self.clock = now;
        }
        let Some(p) = &mut self.passage else { return };
        let since = now - self.clock;
        let dt = since.clamp(0., STEP) as f32;
        self.clock = now;
        if p.t > 0. || dt > 0. {
            self.pace.frame(since);
        }
        p.t += dt * if self.hurry { HURRY } else { 1. };
        if p.t >= p.way.takes() {
            self.passage = None;
            self.pace.done();
            return;
        }
        ctx.request_repaint();
        // The page left goes on under the picture that grows out of it: its places are kept here,
        // and painted once it is known what stays (see `finish`).
        p.under = matches!(p.way, Way::Grow(_)).then(|| {
            let at = painted(ctx, ui.layer_id());
            let none = std::iter::repeat_n(Shape::Noop, p.old.shapes.len());
            ctx.graphics_mut(|g| g.entry(ui.layer_id()).extend(Rect::NOTHING, none));
            at
        });
    }
    /// Another key: what is still moving ends at once, or nearly.
    pub fn hurry(&mut self) {
        self.hurry = self.passage.is_some();
    }
    /// What is painted from here on is `part`.
    pub fn mark(&mut self, p: &Painter, part: Part) {
        self.marks.push((painted(p.ctx(), p.layer_id()), part));
    }
    /// What is painted from here on until the next mark, called `name` and standing at `at`: where
    /// the last page had it too it does not go and come back, it only moves to its new place.
    pub fn stay(&mut self, p: &Painter, name: String, at: Pos2) {
        self.mark(p, Part::Stay(self.stays.len()));
        self.stays.push((name, at));
    }
    /// The name (or the logo) of the title `of`, painted since shape `from`, stands in `rect`.
    pub fn name(&mut self, p: &Painter, of: String, rect: Rect, from: usize) {
        let to = painted(p.ctx(), p.layer_id());
        self.name = Some((of, rect, from..to));
    }
    /// The page as it was just painted, for the dark room a film opens in. When it names that
    /// film (`of`) its name is left out: where it stood comes with it.
    pub fn page(&self, ui: &Ui, of: Option<&str>) -> (Vec<ClippedShape>, Option<Rect>) {
        let (ctx, layer) = (ui.ctx(), ui.layer_id());
        if still(ctx) {
            return (vec![], None);
        }
        let name = self.name.as_ref().filter(|n| Some(n.0.as_str()) == of);
        let shapes = ctx.graphics(|g| {
            let all = g.get(layer).map(|l| l.all_entries().enumerate());
            let all = all.into_iter().flatten();
            all.filter(|(i, _)| name.is_none_or(|n| !n.2.contains(i)))
                .map(|(_, s)| s.clone())
                .collect()
        });
        (shapes, name.map(|n| n.1))
    }
    /// The words painted since shape `from`, the `slot`th over the page, say `what`: when that is
    /// another thing than in the last frame they take the place of the old ones, along `way`,
    /// where the remote went.
    pub fn tell(&mut self, p: &Painter, slot: usize, from: usize, what: Id, way: Vec2, u: f32) {
        let (ctx, layer) = (p.ctx(), p.layer_id());
        let told = &mut self.told[slot];
        let now = ctx.input(|i| i.time);
        let words = ctx.graphics(|g| {
            let list = g.get(layer);
            list.map_or(vec![], |l| l.all_entries().skip(from).cloned().collect())
        });
        let was = std::mem::replace(&mut told.now, words);
        let changed = told.what.replace(what).is_some_and(|w| w != what);
        if still(ctx) || self.passage.is_some() {
            // A page on its way brings its own words.
            told.before.clear();
            return;
        }
        if changed {
            told.before = was;
            told.since = now;
            told.way = way;
        }
        if told.before.is_empty() {
            return;
        }
        let t = (now - told.since) as f32 / TOLD;
        if t >= 1. {
            told.before.clear();
            return;
        }
        ctx.request_repaint();
        let along = told.way * ALONG * u;
        let coming = TSTransform::from_translation(along * (1. - swift(t)));
        let going = TSTransform::from_translation(along * -swift(t));
        let end = painted(ctx, layer);
        ctx.graphics_mut(|g| {
            let list = g.entry(layer);
            for i in from..end {
                list.mutate_shape(ShapeIdx(i), |s| alter(s, smooth((t - 0.1) / 0.8), coming));
            }
            for s in &told.before {
                let mut s = s.clone();
                alter(&mut s, 1. - smooth(t / 0.55), going);
                list.add(s.clip_rect, s.shape);
            }
        });
    }
    /// The card a page is opened from, or folds back into: the one with the remote, else the one
    /// of what was just left. It was painted on `p`, from shape `from` on.
    pub fn card(&mut self, p: &Painter, opens: &str, pane: Pane, from: usize) {
        self.card = Some(Card {
            opens: opens.to_owned(),
            pane,
            shapes: from..painted(p.ctx(), p.layer_id()),
        });
    }
    /// Whether the page being left folds into the card that opens this.
    pub fn awaits(&self, opens: impl FnOnce() -> String) -> bool {
        match &self.passage {
            Some(Passage {
                way: Way::Fold { of, .. },
                ..
            }) => *of == opens(),
            _ => false,
        }
    }
    /// The picture this page opens with, where it stands at rest.
    pub fn hero(&mut self, pane: Pane) {
        self.hero = Some(pane);
    }
    /// Where that picture is on its way out of the card it was opened from.
    pub fn flight(&self, home: Rect, radius: f32) -> Option<Flight> {
        let Some(Passage {
            way: Way::Grow(card),
            t,
            ..
        }) = &self.passage
        else {
            return None;
        };
        let e = swift(t / GROW);
        Some(Flight {
            rect: between(card.rect, home, e),
            radius: egui::lerp(card.radius..=radius, e),
            way: e,
            card: (*t == 0.).then(|| card.clone()),
            alone: *t < 0.1 && card.picture.is_some(),
            up: smooth(t / UP),
        })
    }
    /// How far the page has arrived, for what is painted over it (the light).
    pub fn settled(&self) -> f32 {
        match &self.passage {
            Some(Passage {
                way: Way::Grow(_),
                t,
                ..
            }) => smooth((t - 0.26) / 0.2),
            Some(Passage {
                way: Way::Fold { .. },
                t,
                ..
            }) => smooth((t - 0.3) / 0.14),
            Some(Passage {
                way: Way::Rise, t, ..
            }) => smooth((t - 0.1) / 0.2),
            Some(Passage { t, .. }) => smooth((t - 0.08) / 0.12),
            None => 1.,
        }
    }
    /// After the page has been painted: its parts take their places, and what is left of the last
    /// page goes.
    pub fn finish(&mut self, ui: &Ui, u: f32) {
        let (ctx, layer) = (ui.ctx(), ui.layer_id());
        let end = painted(ctx, layer);
        self.light = end;
        let Some(passage) = &mut self.passage else {
            return;
        };
        let t = passage.t;
        let still_there = TSTransform::IDENTITY;
        let own = self.marks.iter().any(|m| m.1 == Part::Hero);
        let landing = match &passage.way {
            Way::Fold { of, .. } => self.card.as_ref().filter(|c| c.opens == *of),
            _ => None,
        };
        // How much of the picture that folds is left: at the end the card itself takes over.
        let left = match landing {
            Some(_) => 1. - smooth((t / FOLD - 0.72) / 0.28),
            None => 1. - smooth(t / 0.24),
        };
        let place = |v: Vec2| TSTransform::from_translation(v);
        // What both pages have, as this one painted it.
        let mut held = vec![];
        for (i, (from, part)) in self.marks.iter().enumerate() {
            let to = self.marks.get(i + 1).map_or(end, |m| m.0);
            // Something the last page had too comes from where it stood there.
            let was = match part {
                Part::Stay(n) => {
                    let (name, at) = &self.stays[*n];
                    let was = passage.old.stays.iter().find(|s| s.0 == *name);
                    was.map(|s| (s.1 - *at) * (1. - swift(t / passage.way.takes())))
                }
                _ => None,
            };
            let part = match part {
                Part::Stay(_) => &Part::Words(0),
                part => part,
            };
            if was.is_some() {
                held.push(*from..to);
            }
            let (a, place) = match (&passage.way, part) {
                _ if was.is_some() => (1., place(was.unwrap_or_default())),
                (Way::Grow(_), Part::Words(k)) => {
                    let since = t - 0.14 - TURN * f32::from(*k);
                    let low = LOW * u * (1. - swift(since / 0.32));
                    (smooth(since / 0.24), place(vec2(0., low)))
                }
                // Where the page opens with a picture of its own, the room only comes up.
                (Way::Grow(_), Part::Room | Part::Shade) if own => (smooth(t / 0.28), still_there),
                (Way::Grow(_), Part::Shade) => (smooth((t - 0.1) / 0.3), still_there),
                (Way::Fold { .. }, Part::Words(_) | Part::Hero) => {
                    let near = landing.map_or(still_there, |c| {
                        let e = swift(t / FOLD);
                        about(c.pane.rect.center(), 1. + (ZOOM - 1.) * (1. - e))
                    });
                    (smooth((t - 0.03) / 0.22), near)
                }
                (Way::Rise, Part::Words(k)) => {
                    let since = t - TURN * 0.6 * f32::from(*k);
                    let low = 0.5 * LOW * u * (1. - swift(since / 0.24));
                    (smooth(since / 0.2), place(vec2(0., low)))
                }
                (Way::Rise, _) => (smooth(t / 0.24), still_there),
                _ => (1., still_there),
            };
            if a >= 1. && place == still_there {
                continue;
            }
            ctx.graphics_mut(|g| {
                if let Some(list) = g.get_mut(layer) {
                    for i in *from..to {
                        // The card a page folds into is not there twice.
                        let folded = landing.is_some_and(|c| c.shapes.contains(&i));
                        let a = if folded { a * (1. - left) } else { a };
                        list.mutate_shape(ShapeIdx(i), |s| alter(s, a, place));
                    }
                }
            });
        }
        let old = &mut passage.old;
        // The page that grows is already over the one it leaves.
        let over = !matches!(passage.way, Way::Grow(_));
        match &passage.way {
            Way::Dissolve => {
                let a = 1. - smooth(t / DISSOLVE);
                old.replay(ctx, layer, None, &self.stays, a, still_there);
            }
            Way::Grow(card) => {
                if !own {
                    // The card stays until the picture that grows out of it covers it.
                    old.gone = 0..0;
                }
                // It comes nearer as it goes.
                let to = about(card.rect.center(), 1. + (ZOOM - 1.) * swift(t / GROW));
                let a = 1. - smooth(t / 0.3);
                old.replay(ctx, layer, passage.under, &self.stays, a, to);
            }
            Way::Fold { from, whole, .. } => {
                let p = ui.painter().with_clip_rect(ctx.content_rect());
                let words = |out: f32| {
                    let a = 1. - smooth(t / out);
                    old.replay(ctx, layer, None, &self.stays, a, still_there);
                };
                if !whole {
                    words(0.24);
                }
                let part = t / FOLD;
                let (rect, radius, card) = match landing.map(|c| &c.pane) {
                    Some(c) => (
                        between(from.rect, c.rect, swift(part)),
                        egui::lerp(from.radius..=c.radius, swift(part)),
                        smooth((part - 0.04) / 0.4),
                    ),
                    // With no card to land on it only goes.
                    None => (from.rect, from.radius, 0.),
                };
                // One with no edges of its own comes up as its page goes, and has a shadow once it
                // is there to cast it.
                let (up, cast) = if from.soft {
                    (smooth(t / 0.09), smooth((t - 0.09) / 0.08))
                } else {
                    (1., 1.)
                };
                if landing.is_some() && cast > 0. {
                    let ink = C::from_black_alpha((150. * left * cast) as u8);
                    shadow(&p, rect, radius, ink, 40, 12);
                }
                if card < 1. {
                    from.paint(&p, rect, radius, left * up);
                }
                if let Some(c) = landing {
                    c.pane.paint(&p, rect, radius, card * left);
                }
                if *whole {
                    words(0.13);
                }
            }
            Way::Rise => {}
        }
        // What was there before and is there after is over all that goes: nothing hides it, nor
        // dims it, on its way.
        for r in held.into_iter().filter(|_| over) {
            let at = painted(ctx, layer);
            ctx.graphics_mut(|g| {
                let list = g.entry(layer);
                for i in r.clone() {
                    let mut taken = None;
                    list.mutate_shape(ShapeIdx(i), |s| {
                        taken = Some((s.clip_rect, std::mem::replace(&mut s.shape, Shape::Noop)));
                    });
                    if let Some((clip, shape)) = taken {
                        list.add(clip, shape);
                    }
                }
            });
            if let Some((_, _, name)) = &mut self.name {
                if r.start <= name.start && name.end <= r.end {
                    *name = at + name.start - r.start..at + name.end - r.start;
                }
            }
        }
    }
    /// The viewer goes somewhere else: the page as it was just painted is kept for the way there.
    pub fn leave(&mut self, ui: &Ui, back: bool) {
        let (ctx, layer) = (ui.ctx(), ui.layer_id());
        let rests = still(ctx) || self.pace.tired();
        let Some(seat) = self.seat.clone().filter(|_| !rests) else {
            return;
        };
        let shapes = ctx.graphics(|g| {
            g.get(layer)
                .map(|l| l.all_entries().cloned().collect::<Vec<_>>())
                .unwrap_or_default()
        });
        let past = self.marks.iter().find(|m| m.1 != Part::Room);
        let past = past.map_or(0, |m| m.0);
        let end = |i: usize| self.marks.get(i + 1).map_or(shapes.len(), |m| m.0);
        let stays = self.marks.iter().enumerate();
        let stays = stays.filter_map(|(i, (from, part))| match part {
            Part::Stay(n) => {
                let (name, at) = self.stays[*n].clone();
                Some((name, at, *from..end(i)))
            }
            _ => None,
        });
        let own = self.marks.iter().position(|m| m.1 == Part::Hero);
        let page = Kept {
            stays: stays.collect(),
            gone: own.map_or(0..0, |i| self.marks[i].0..end(i)),
            shapes,
        };
        self.left = Some(Left {
            seat,
            card: self.card.take(),
            hero: self.hero.take(),
            page,
            past,
            light: self.light,
            back,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect::from_min_max(Pos2::ZERO, pos2(960., 540.));
    const CARD: Rect = Rect::from_min_max(pos2(40., 400.), pos2(240., 512.));

    /// Shows pages frame after frame, each a sixtieth of a second (or `step`) after the last.
    struct Show {
        ctx: Context,
        motion: Motion,
        at: f64,
        step: f64,
        /// What the last frame left on the page's layer.
        shapes: Vec<ClippedShape>,
    }
    impl Show {
        fn new() -> Self {
            let ctx = Context::default();
            setup(&ctx);
            Self {
                ctx,
                motion: Motion::default(),
                at: 0.,
                step: 1. / 60.,
                shapes: vec![],
            }
        }
        /// A frame of Home (its card opens "film"), or of that film's page. Both name the film, in
        /// their own place. `then`: the viewer leaves it, one way or the other.
        fn frame(&mut self, title: bool, then: Option<Then>) {
            self.at += self.step;
            let input = egui::RawInput {
                time: Some(self.at),
                screen_rect: Some(SCREEN),
                ..Default::default()
            };
            let (motion, mut shapes) = (&mut self.motion, vec![]);
            crate::run_headless(&self.ctx, input, |ui| {
                let p = ui.painter().clone();
                let seat = Seat {
                    screen: if title { "title" } else { "home" },
                    page: Page::Home,
                    place: None,
                    title: title.then(|| "film".to_owned()),
                };
                let pane = |rect| Pane {
                    rect,
                    radius: 0.,
                    picture: None,
                    keep: vec2(0.5, 0.5),
                    soft: false,
                };
                motion.begin(ui, seat);
                motion.mark(&p, Part::Room);
                p.rect_filled(SCREEN, 0, C::DARK_GRAY);
                if title {
                    motion.hero(pane(SCREEN));
                }
                motion.mark(&p, Part::Shade);
                p.rect_filled(SCREEN, 0, C::from_black_alpha(200));
                let at = pos2(40., if title { 60. } else { 70. });
                motion.stay(&p, "title film".into(), at);
                p.rect_filled(Rect::from_min_size(at, vec2(300., 40.)), 0, C::RED);
                motion.mark(&p, Part::Words(0));
                if !title {
                    let from = painted(ui.ctx(), p.layer_id());
                    p.rect_filled(CARD, 0, C::BLUE);
                    motion.card(&p, "film", pane(CARD), from);
                }
                motion.finish(ui, 1.);
                if let Some(then) = then {
                    motion.leave(ui, then == Then::Back);
                }
                let layer = p.layer_id();
                shapes = ui.ctx().graphics(|g| {
                    let list = g.get(layer);
                    list.map_or(vec![], |l| l.all_entries().cloned().collect())
                });
            });
            self.shapes = shapes;
        }
        /// The red name as it is painted: how strong, where, and what is painted after it.
        fn name(&self) -> (C, Pos2, usize) {
            let mut found = self.shapes.iter().enumerate().filter_map(|(i, s)| {
                let Shape::Rect(r) = &s.shape else {
                    return None;
                };
                (r.fill.r() > 0 && r.fill.g() == 0 && r.fill.b() == 0).then_some((i, r))
            });
            let (i, r) = found.next().expect("a name");
            assert!(found.next().is_none(), "one name, not two");
            let real = |s: &ClippedShape| !matches!(s.shape, Shape::Noop);
            let after = self.shapes[i + 1..].iter().filter(|s| real(s)).count();
            (r.fill, r.rect.min, after)
        }
    }

    #[test]
    fn a_card_opens_its_page_and_back_folds_it_into_its_card() {
        let mut s = Show::new();
        s.frame(false, None);
        s.frame(false, Some(Then::Go(Page::Home)));
        s.frame(true, None);
        let flight = s.motion.flight(SCREEN, 0.).expect("out of its card");
        assert_eq!(flight.rect, CARD);
        for _ in 0..40 {
            s.frame(true, None);
        }
        assert!(s.motion.flight(SCREEN, 0.).is_none() && s.motion.settled() == 1.);
        s.frame(true, Some(Then::Back));
        s.frame(false, None);
        assert!(s.motion.awaits(|| "film".into()) && !s.motion.awaits(|| "other".into()));
        for _ in 0..40 {
            s.frame(false, None);
        }
        assert!(s.motion.passage.is_none());
        // A page that comes by itself only rises.
        s.frame(true, None);
        assert!(matches!(
            s.motion.passage,
            Some(Passage { way: Way::Rise, .. })
        ));
    }

    /// Regression: on the way back the picture that folds and the dark of the page left were painted
    /// over the title both pages show, which went and came back.
    #[test]
    fn what_both_pages_show_neither_goes_nor_dims() {
        let mut s = Show::new();
        s.frame(true, None);
        for _ in 0..40 {
            s.frame(true, None);
        }
        s.frame(true, Some(Then::Back));
        let mut last = s.name().1;
        for _ in 0..40 {
            s.frame(false, None);
            let (ink, at, after) = s.name();
            assert_eq!(ink, C::RED);
            assert!(at.y >= last.y && at.y <= 70., "it only moves to its place");
            last = at;
            let passing = s.motion.passage.is_some();
            assert!(!passing || after == 0, "{after} shapes over it");
        }
        assert_eq!(last, pos2(40., 70.));
    }

    #[test]
    fn a_screen_that_cannot_keep_up_goes_without_the_passages() {
        let mut s = Show::new();
        s.frame(false, None);
        let there_and_back = |s: &mut Show| {
            for title in [true, false] {
                s.frame(!title, Some(Then::Back));
                for _ in 0..40 {
                    s.frame(title, None);
                }
            }
        };
        there_and_back(&mut s);
        assert!(!s.motion.pace.tired() && s.motion.pace.poor == 0);
        // Fifteen frames a second, twice there and back.
        s.step = 1. / 15.;
        there_and_back(&mut s);
        assert!(!s.motion.pace.tired(), "once may be an accident");
        there_and_back(&mut s);
        assert!(s.motion.pace.tired());
        s.frame(false, Some(Then::Go(Page::Home)));
        s.frame(true, None);
        assert!(s.motion.passage.is_none() && s.motion.settled() == 1.);
    }

    #[test]
    fn other_words_take_the_place_of_the_old_ones() {
        let mut s = Show::new();
        let mut said = |what: &str, frames: usize| {
            let mut most = 0;
            for _ in 0..frames {
                s.at += s.step;
                let input = egui::RawInput {
                    time: Some(s.at),
                    screen_rect: Some(SCREEN),
                    ..Default::default()
                };
                let motion = &mut s.motion;
                crate::run_headless(&s.ctx, input, |ui| {
                    let p = ui.painter().clone();
                    let from = painted(ui.ctx(), p.layer_id());
                    p.rect_filled(CARD, 0, C::RED);
                    motion.tell(&p, 0, from, Id::unique(what), vec2(1., 0.), 1.);
                    most = most.max(painted(ui.ctx(), p.layer_id()) - from);
                });
            }
            most
        };
        assert_eq!(said("one", 3), 1);
        assert_eq!(said("two", 3), 2, "the old ones go while the new ones come");
        assert_eq!(said("two", 30), 2);
        assert_eq!(said("two", 3), 1);
    }
}
