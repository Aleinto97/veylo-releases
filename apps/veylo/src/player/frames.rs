//! The film's own frames, to choose where it goes on.
//!
//! On a television Left and Right hold the film and lay its key pictures over the bar, some ten
//! seconds apart: OK goes on from the one in the middle, Down lays them closer together. With a
//! pointer or a finger on the bar the picture there stands over it. The chosen one grows until it
//! is the whole picture, and covers the wait until the film itself is there.
use super::said::Lines;
use super::*;
use veylo_player::render::VideoRenderSettings;
use veylo_player::stills::{StillSource, Stills, Wish};
use veylo_player::VideoFrame;

/// Seconds from one frame to the next.
const STEP: f64 = 10.;
/// Nearer than this two frames are the same place.
const LEAST: f64 = 5.;
/// The same once they are laid closer.
const CLOSE: f64 = 0.4;
/// A frame that cuts nobody short may stand this much further from its place.
const UNCUT: f64 = 4.;
/// Columns of a still.
const WIDTH: usize = 640;
/// Stills kept, and those of them that stay on the graphics card.
const KEPT: usize = 8;
const SHOWN: usize = 16;
/// Frames looked for on each side of the middle one.
const BESIDE: usize = 3;
/// The remote has rested: what the keys do is said.
const SAY: f64 = 1.6;
/// How long the chosen frame takes to grow, and to give way to the film.
const GROW: f64 = 0.36;
const GIVE_WAY: f64 = 0.18;
/// The film is told to play on this long before its frame is whole, the time it takes to get
/// going; at the latest this long after the choice.
const AHEAD: f64 = 0.1;
const PLAY_BY: f64 = 1.2;
/// A pointer has rested on a place of the bar.
const POINTED: f64 = 0.09;
/// A still this far away still says something about a place, until its own is here.
const ABOUT: f64 = 20.;
/// The frame never covers the film for longer.
const COVER: f64 = 12.;

/// A still as the screen takes it.
struct Still {
    image: Arc<egui::ColorImage>,
    /// Its own light, thrown around it.
    light: C,
    aspect: f32,
}
impl Still {
    fn of(frame: &VideoFrame) -> Self {
        let settings = VideoRenderSettings::default();
        let image = crate::presenter::still_image(frame, WIDTH as u32 * 2, &settings);
        let (sx, sy) = frame.sar;
        Self {
            light: light_of(&image),
            image: Arc::new(image),
            aspect: frame.width as f32 * sx.max(1) as f32
                / (frame.height.max(1) as f32 * sy.max(1) as f32),
        }
    }
}
/// The colour a picture throws on the wall beside it: its mean, the bright and coloured parts
/// counting more.
fn light_of(image: &egui::ColorImage) -> C {
    let mut sum = [0f32; 4];
    for p in image.pixels().iter().step_by(37) {
        let v = [p.r(), p.g(), p.b()].map(|v| f32::from(v) / 255.);
        let (most, least) = (v[0].max(v[1]).max(v[2]), v[0].min(v[1]).min(v[2]));
        let w = most * most + 2. * (most - least) + 0.001;
        for (s, v) in sum.iter_mut().zip(v) {
            *s += v * w;
        }
        sum[3] += w;
    }
    let [r, g, b] = [sum[0], sum[1], sum[2]].map(|v| (v / sum[3].max(0.001) * 255.) as u8);
    C::from_rgb(r, g, b)
}

/// One on the graphics card.
#[derive(Clone)]
struct Shown {
    frame: usize,
    texture: egui::TextureHandle,
    light: C,
    aspect: f32,
    came: f64,
}

/// The places to stop at along a film.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Places {
    pub times: Vec<f64>,
    /// The key picture of each.
    frames: Vec<usize>,
    /// The one where the film itself is.
    pub home: usize,
}
#[cfg(test)]
impl Places {
    pub fn of(times: Vec<f64>, home: usize) -> Self {
        let frames = (0..times.len()).collect();
        Self {
            times,
            frames,
            home,
        }
    }
}
/// The places on both sides of `from`: about [`STEP`] apart, rather where none of `lines` is being
/// said, or every one there is (`closer`).
fn places(keys: &[f64], from: f64, closer: bool, lines: &Lines) -> Places {
    let (step, least, about) = if closer {
        (CLOSE, CLOSE, 0.)
    } else {
        (STEP, LEAST, UNCUT)
    };
    let next = |at: f64, dir: f64| -> Option<usize> {
        let goal = at + dir * step;
        // The nearest on each side, and those not much further.
        let first = keys.partition_point(|k| *k < goal - about);
        let first = first.min(keys.partition_point(|k| *k < goal).saturating_sub(1));
        let near = keys.iter().enumerate().skip(first);
        let mut best: Option<(f64, usize)> = None;
        for (i, k) in near {
            let off = (k - goal).abs();
            if (k - at) * dir >= least {
                let off = off + if lines.cut_at(*k) { about } else { 0. };
                if best.is_none_or(|b| off < b.0) {
                    best = Some((off, i));
                }
            }
            if *k > goal + about {
                break;
            }
        }
        best.map(|b| b.1)
    };
    let walk = |dir: f64| {
        let mut at = from;
        std::iter::from_fn(move || {
            let i = next(at, dir)?;
            at = keys[i];
            Some(i)
        })
    };
    let mut frames: Vec<usize> = walk(-1.).collect();
    frames.reverse();
    let home = frames.len();
    let here = keys.partition_point(|k| *k <= from + 0.001);
    let mut times: Vec<f64> = frames.iter().map(|i| keys[*i]).collect();
    times.push(from);
    frames.push(here.saturating_sub(1));
    for i in walk(1.) {
        times.push(keys[i]);
        frames.push(i);
    }
    Places {
        times,
        frames,
        home,
    }
}

/// The frames laid over a television's bar.
struct Row {
    places: Places,
    lines: Arc<Lines>,
    closer: bool,
    /// What stands in the middle, on its way to `goal`.
    at: f32,
    goal: usize,
    /// How far the row is open.
    open: f32,
    drawn: f64,
    /// Which way it went last.
    ahead: bool,
}

/// The chosen frame on its way to becoming the film.
struct Landing {
    shown: Shown,
    from: egui::Rect,
    /// Those that stood beside it: it pushes them away.
    aside: Vec<(Shown, Card)>,
    since: f64,
    /// The jumps whose picture had been shown by then ([`EngineState::seeks_shown`]).
    shown_by_then: u64,
    /// The film is to play from there, and was not told so yet.
    play: bool,
    /// Since when it is there.
    there: Option<f64>,
}

/// Where a place was drawn, and how light.
#[derive(Clone, Copy)]
struct Card {
    place: usize,
    at: egui::Rect,
    shade: f32,
}

/// The frames of the film on screen.
#[derive(Default)]
pub(super) struct Frames {
    stills: Option<Stills<Still>>,
    /// Whether the film has any was looked at.
    asked: bool,
    shown: Vec<Shown>,
    row: Option<Row>,
    cards: Vec<Card>,
    landing: Option<Landing>,
    pointed: Option<Pointed>,
}
/// Where a pointer or a finger is along the bar.
struct Pointed {
    frame: usize,
    since: f64,
    last: f64,
}
/// The picture at a place of the bar.
pub(super) struct Peek {
    pub aspect: f32,
    /// The still, and how lit it is; none yet.
    pub still: Option<(egui::TextureId, C)>,
}
impl Frames {
    /// The film's stills, once somebody wants them.
    fn stills(&mut self, source: Option<&StillSource>, ctx: &egui::Context) -> bool {
        if !std::mem::replace(&mut self.asked, true) {
            let ctx = ctx.clone();
            self.stills = source.map(|source| {
                let wish = Wish {
                    width: WIDTH,
                    keep: KEPT,
                    make: Box::new(Still::of),
                    ready: Box::new(move || ctx.request_repaint()),
                };
                Stills::new(source, wish)
            });
        }
        self.stills.as_ref().is_some_and(|s| !s.hopeless())
    }

    /// Lays the frames out around `from`, if the film has any to show. `lines`: what is said in it.
    pub fn lay(
        &mut self,
        source: Option<&StillSource>,
        ctx: &egui::Context,
        from: f64,
        lines: Arc<Lines>,
    ) {
        (self.row, self.landing) = (None, None);
        if !self.stills(source, ctx) {
            return;
        }
        let Some(stills) = &self.stills else { return };
        stills.film_waits(true);
        let places = places(stills.times(), from, false, &lines);
        self.row = Some(Row {
            at: places.home as f32,
            goal: places.home,
            places,
            lines,
            closer: false,
            open: 0.,
            drawn: ctx.input(|i| i.time),
            ahead: true,
        });
    }
    /// The row is gone, and what was kept for it.
    pub fn put_away(&mut self) {
        if self.row.take().is_some() {
            self.shown.clear();
            if let Some(stills) = &self.stills {
                stills.rest();
            }
        }
    }
    /// The places laid out.
    pub fn places(&self) -> Option<&Places> {
        self.row.as_ref().map(|r| &r.places)
    }

    /// Lays every frame there is, or ten seconds apart again. Returns the place that is at `target`
    /// now, and its time.
    pub fn closer(&mut self, closer: bool, target: f64) -> Option<(usize, f64)> {
        let row = self.row.as_mut().filter(|r| r.closer != closer)?;
        let from = row.places.times[row.places.home];
        let mut new = places(self.stills.as_ref()?.times(), from, closer, &row.lines);
        let near = |times: &[f64]| {
            let of = |i: &usize| (times[*i] - target).abs();
            (0..times.len()).min_by(|a, b| of(a).total_cmp(&of(b)))
        };
        let mut at = near(&new.times)?;
        if !closer && (new.times[at] - target).abs() > 0.01 {
            // The frame it stands on stays, though it is not one of the ten seconds.
            let after = usize::from(new.times[at] < target);
            at += after;
            let old = near(&row.places.times)?;
            new.times.insert(at, row.places.times[old]);
            new.frames.insert(at, row.places.frames[old]);
            new.home += usize::from(new.home >= at);
        }
        let time = new.times[at];
        (row.places, row.closer) = (new, closer);
        (row.at, row.goal) = (at as f32, at);
        Some((at, time))
    }

    /// The film goes to the frame at `place` now, which grows to be its picture. With `play` it is
    /// told when to play on ([`Self::paint_landing`]). `seeks`: the jumps shown so far. Returns
    /// false where that frame has not come yet: then the row folds.
    pub fn land(&mut self, ctx: &egui::Context, place: usize, play: bool, seeks: u64) -> bool {
        let Some(row) = &self.row else {
            return false;
        };
        let frame = row.places.frames[place];
        if let Some(stills) = &self.stills {
            stills.go_to(frame);
        }
        if !self.shown.iter().any(|s| s.frame == frame) {
            return false;
        }
        let Some(row) = self.row.take() else {
            return false;
        };
        let shown = std::mem::take(&mut self.shown);
        let on = |c: &Card| {
            let it = shown.iter().find(|s| s.frame == row.places.frames[c.place]);
            it.cloned().map(|s| (s, *c))
        };
        let (this, aside): (Vec<_>, Vec<_>) =
            (self.cards.iter().filter_map(on)).partition(|c| c.1.place == place);
        self.landing = this.into_iter().next().map(|(shown, card)| Landing {
            shown,
            from: card.at,
            aside,
            since: ctx.input(|i| i.time),
            shown_by_then: seeks,
            play,
            there: None,
        });
        self.landing.is_some()
    }
    pub fn landing(&self) -> bool {
        self.landing.is_some()
    }
    /// Whether the film, held now, plays on once the chosen frame is whole.
    pub fn will_play(&self) -> bool {
        self.landing.as_ref().is_some_and(|l| l.play)
    }
    /// Whether they have the screen: what belongs to the film where it was is out of place.
    pub fn on_screen(&self) -> bool {
        self.row.is_some() || self.landing.is_some()
    }
    /// The chosen frame says enough about a short wait.
    pub fn covers(&self, ctx: &egui::Context) -> bool {
        let now = ctx.input(|i| i.time);
        self.landing.as_ref().is_some_and(|l| now - l.since < SAY)
    }

    /// The chosen frame over the picture, whose place is `picture`. `seeks`: the jumps shown so
    /// far, where the screen shows them; one more, and the film stands there. Returns whether it
    /// is to play on now: its first picture is the frame itself, which so begins to move without a
    /// jump.
    pub fn paint_landing(
        &mut self,
        ui: &egui::Ui,
        picture: egui::Rect,
        seeks: Option<u64>,
    ) -> bool {
        let ctx = ui.ctx();
        let now = ctx.input(|i| i.time);
        let Some(l) = &mut self.landing else {
            return false;
        };
        let still = unmoved(ui);
        let grown = if still {
            1.
        } else {
            ((now - l.since) / GROW).clamp(0., 1.) as f32
        };
        let there = seeks.is_some_and(|n| n > l.shown_by_then);
        if there && grown >= 1. && l.there.is_none() {
            l.there = Some(now);
        }
        let whole = still || now - l.since >= GROW - AHEAD;
        let play = l.play && (there && whole || now - l.since > PLAY_BY);
        l.play &= !play;
        let gone = l
            .there
            .map_or(0., |t| if still { 1. } else { (now - t) / GIVE_WAY });
        if gone >= 1. || now - l.since > COVER {
            self.landing = None;
            return play;
        }
        let e = crate::glass::ease_out(grown);
        let alpha = 1. - gone as f32;
        let mix = |a: f32, b: f32| a + (b - a) * e;
        let at = egui::Rect::from_min_max(
            egui::pos2(
                mix(l.from.left(), picture.left()),
                mix(l.from.top(), picture.top()),
            ),
            egui::pos2(
                mix(l.from.right(), picture.right()),
                mix(l.from.bottom(), picture.bottom()),
            ),
        );
        let p = ui.painter().with_clip_rect(ui.max_rect());
        if grown < 1. {
            p.rect_filled(
                ui.max_rect(),
                0.,
                C::from_black_alpha((mix(DIM, 1.) * 255.) as u8),
            );
        }
        let round = 0.026 * l.from.width();
        let left = 1. - 2.2 * grown;
        for (shown, card) in l.aside.iter().filter(|_| left > 0.) {
            let push = if card.at.center().x < l.from.center().x {
                at.left() - l.from.left()
            } else {
                at.right() - l.from.right()
            };
            let card = (card.at.translate(egui::vec2(push, 0.)), card.shade);
            p.add(textured(
                shown.texture.id(),
                card.0,
                round,
                lit(card.1, left),
            ));
        }
        p.add(textured(
            l.shown.texture.id(),
            at,
            round * (1. - e),
            lit(1., alpha),
        ));
        // Until the film is there nothing else asks for frames.
        ctx.request_repaint();
        play
    }

    /// The picture at `secs`, where a pointer is now; `None` where the film has none to show. It is
    /// loaded only once the pointer rests, and with `spare`: the film has enough ahead of itself.
    pub fn peek(
        &mut self,
        source: Option<&StillSource>,
        ctx: &egui::Context,
        secs: f64,
        spare: bool,
        aspect: f32,
    ) -> Option<Peek> {
        let now = ctx.input(|i| i.time);
        let on = self.pointed.as_ref().is_some_and(|p| now - p.last < 0.5);
        if !(on || spare) || !self.stills(source, ctx) {
            return None;
        }
        let keys = self.stills.as_ref()?.times();
        let frame = keys.partition_point(|k| *k <= secs).saturating_sub(1);
        let at = keys[frame];
        let about = |s: &&Shown| (keys[s.frame] - at).abs() <= ABOUT;
        let near = |s: &&Shown| ((keys[s.frame] - at).abs() * 1e3) as u64;
        let best = self.shown.iter().filter(about).min_by_key(near).cloned();
        let same = self.pointed.as_ref().filter(|p| on && p.frame == frame);
        let since = same.map_or(now, |p| p.since);
        self.pointed = Some(Pointed {
            frame,
            since,
            last: now,
        });
        if now - since >= POINTED {
            self.renew(ctx, &[frame]);
        } else {
            ctx.request_repaint_after(Duration::from_secs_f64(POINTED));
        }
        let own = self.shown.iter().find(|s| s.frame == frame).cloned();
        let came = own
            .as_ref()
            .map_or(0., |s| ((now - s.came) / 0.16).min(1.) as f32);
        if own.is_some() && came < 1. {
            ctx.request_repaint();
        }
        let shown = own.or(best);
        Some(Peek {
            aspect: shown.as_ref().map_or(aspect, |s| s.aspect),
            still: shown.map(|s| (s.texture.id(), lit(0.55 + 0.45 * came, 1.))),
        })
    }

    /// The picture and the time where a television's own pointer is over the bar (`track`).
    pub fn paint_pointed(
        &mut self,
        ui: &egui::Ui,
        track: egui::Rect,
        x: f32,
        secs: f64,
        v: &tv::Show,
    ) {
        let Some(it) = self.peek(v.stills, ui.ctx(), secs, v.spare, v.aspect) else {
            return;
        };
        // The bar runs from margin to margin of the 1920 there are.
        let k = track.width() / 1728.;
        let p = ui.painter();
        let w = 420. * k * (it.aspect / 1.778).clamp(0.6, 1.2).sqrt();
        let (pad, line) = (8. * k, 44. * k);
        let size = egui::vec2(w + 2. * pad, w / it.aspect + pad + line);
        let x = x.clamp(track.left() + size.x / 2., track.right() - size.x / 2.);
        let min = egui::pos2(x - size.x / 2., track.center().y - 34. * k - size.y);
        let card = egui::Rect::from_min_size(min, size);
        p.rect_filled(card, 16. * k, tone(rgba(12, 12, 15, 0.9), v.t));
        let at = egui::Rect::from_min_size(
            card.min + egui::Vec2::splat(pad),
            egui::vec2(w, w / it.aspect),
        );
        match it.still {
            Some((id, ink)) => p.add(textured(id, at, 10. * k, tone(ink, v.t))),
            None => p.add(egui::Shape::rect_filled(
                at,
                10. * k,
                tone(white(0.06), v.t),
            )),
        };
        paint_figures(
            p,
            egui::pos2(card.center().x, card.bottom() - line / 2.),
            Align2::CENTER_CENTER,
            &clock(secs, v.duration >= 3600.),
            &strong(28. * k),
            tone(PEARL, v.t),
        );
    }

    /// Takes what came onto the graphics card and asks for what is missing around the middle.
    fn renew(&mut self, ctx: &egui::Context, wanted: &[usize]) {
        let Some(stills) = &self.stills else { return };
        let now = ctx.input(|i| i.time);
        // One in a frame: sending it takes a television a few milliseconds.
        let missing = |shown: &[Shown], i: &usize| !shown.iter().any(|s| s.frame == *i);
        for i in wanted {
            if !missing(&self.shown, i) {
                continue;
            }
            let Some(still) = stills.get(*i) else {
                continue;
            };
            let image = egui::ImageData::Color(still.image.clone());
            self.shown.push(Shown {
                frame: *i,
                texture: ctx.load_texture("frame", image, egui::TextureOptions::LINEAR),
                light: still.light,
                aspect: still.aspect,
                came: now,
            });
            ctx.request_repaint();
            break;
        }
        while self.shown.len() > SHOWN {
            let old = self.shown.iter().position(|s| !wanted.contains(&s.frame));
            self.shown.remove(old.unwrap_or(0));
        }
        let open: Vec<usize> = wanted
            .iter()
            .filter(|i| missing(&self.shown, i))
            .copied()
            .collect();
        stills.want(wanted.first().copied().unwrap_or(0), &open);
    }

    /// The row over a television's bar, with `scrub` in the middle; it folds once there is none.
    /// Returns the place a pointer chose.
    pub fn paint_row(
        &mut self,
        ui: &egui::Ui,
        rect: egui::Rect,
        scrub: Option<&tv::Scrub>,
        v: &tv::Show,
    ) -> Option<usize> {
        let ctx = ui.ctx().clone();
        let goal = scrub.and_then(|s| s.cell);
        let still = unmoved(ui);
        let now = ctx.input(|i| i.time);
        let row = self.row.as_mut()?;
        let dt = ((now - row.drawn) as f32).clamp(0., 0.1);
        row.drawn = now;
        if let Some(goal) = goal.filter(|g| *g != row.goal) {
            row.ahead = goal > row.goal;
            row.goal = goal;
        }
        let to = row.goal as f32;
        if still {
            row.at = to;
            row.open = if goal.is_some() { 1. } else { 0. };
        } else {
            // Close behind the keys, however fast they go.
            row.at = row.at.clamp(to - 4., to + 4.);
            row.at += (to - row.at) * (1. - (-13. * dt).exp());
            if (row.at - to).abs() < 0.002 {
                row.at = to;
            }
            let (rate, end) = if goal.is_some() { (5., 1.) } else { (-7., 0.) };
            row.open = (row.open + rate * dt).clamp(0., 1.);
            if row.at != to || row.open != end {
                ctx.request_repaint();
            }
        }
        if goal.is_none() && row.open <= 0. {
            self.put_away();
            return None;
        }
        let (at, open, ahead) = (row.at, crate::glass::ease_out(row.open), row.ahead);
        let count = row.places.frames.len();
        let mut wanted = vec![];
        if goal.is_some() {
            let g = row.goal;
            wanted.push(row.places.frames[g]);
            for d in 1..=BESIDE {
                let sides = [g.checked_add(d), g.checked_sub(d)];
                let sides = if ahead { sides } else { [sides[1], sides[0]] };
                let there = sides.into_iter().flatten().filter(|i| *i < count);
                wanted.extend(there.map(|i| row.places.frames[i]));
            }
        }
        let runs = scrub.map_or(0., |s| s.runs(now));
        if runs > 0. {
            if let Some(stills) = &self.stills {
                stills.want(0, &[]);
            }
            ctx.request_repaint_after(Duration::from_secs_f64(runs));
        } else if !wanted.is_empty() {
            self.renew(&ctx, &wanted);
        }
        let row = self.row.as_ref()?;
        let k = rect.height() / 1080.;
        let t = v.t * open;
        let p = ui.painter();
        p.rect_filled(rect, 0., C::from_black_alpha((DIM * t * 255.) as u8));
        // As large as fits between the title and the times, whatever the film's shape.
        let aspect = self
            .shown
            .first()
            .map_or(v.aspect, |s| s.aspect)
            .clamp(1., 3.);
        let w = (576. * (aspect / 1.778).sqrt()).min(690.) * k;
        let size = egui::vec2(w, w / aspect);
        let middle = egui::pos2(rect.center().x, rect.top() + (590. + 26. * (1. - open)) * k);
        let gap = 30. * k;
        let near = (at.round() as usize).min(count.saturating_sub(1));
        let mut order: Vec<usize> =
            (near.saturating_sub(BESIDE + 1)..=(near + BESIDE + 1).min(count - 1)).collect();
        // The middle one last, over the light it throws.
        order.sort_by(|a, b| (*b as f32 - at).abs().total_cmp(&(*a as f32 - at).abs()));
        let mut clicked = None;
        self.cards.clear();
        for i in order {
            let d = i as f32 - at;
            let (side, far) = (d.abs().min(1.), (d.abs() - 1.).max(0.));
            let scale = 1. - 0.4 * side;
            let x = side * (0.8 * size.x + gap) + far * (0.6 * size.x + gap);
            let card = egui::Rect::from_center_size(
                egui::pos2(middle.x + x * d.signum(), middle.y),
                size * scale,
            );
            if card.right() < rect.left() || card.left() > rect.right() {
                continue;
            }
            let shade = (1. - 0.45 * side - 0.25 * far).max(0.);
            self.cards.push(Card {
                place: i,
                at: card,
                shade,
            });
            let round = 14. * k;
            let shown = self.shown.iter().find(|s| s.frame == row.places.frames[i]);
            // A still comes up as a print does in its bath.
            let came = shown.map_or(0., |s| {
                if still {
                    1.
                } else {
                    (now - s.came) as f32 / 0.24
                }
            });
            if let Some(s) = shown {
                let glow = (1. - side) * 0.8 * came.min(1.);
                if glow > 0.01 {
                    let light = tone(s.light, glow * t);
                    crate::glass::shadow(p, card, round, light, (170. * k).min(255.) as u8, 0);
                }
            }
            // Those aside stand in the dark, but nothing shows through them.
            if came < 1. {
                p.rect_filled(card, round, tone(C::from_gray((30. * shade) as u8), t));
                if shown.is_some() {
                    ctx.request_repaint();
                }
            }
            if let Some(s) = shown {
                let ink = lit(shade, t * came.clamp(0., 1.));
                p.add(textured(s.texture.id(), card, round, ink));
            }
            let edge =
                egui::Stroke::new(1.5 * k, tone(white(0.12 + 0.54 * (1. - side)), t * shade));
            p.rect_stroke(card, round, edge, egui::StrokeKind::Inside);
            let resp = ui.interact(card, ui.scope_id().with(("frame", i)), egui::Sense::click());
            if resp.clicked_by(egui::PointerButton::Primary) {
                clicked = Some(i);
            }
        }
        if let Some(s) = scrub {
            let under = middle.y + size.y / 2. + 40. * k;
            self.paint_time(ui, rect, under, s, v, t, now);
        }
        clicked
    }

    /// The time under the middle frame, how far that is, and what the keys do once they rest.
    #[allow(clippy::too_many_arguments)]
    fn paint_time(
        &self,
        ui: &egui::Ui,
        rect: egui::Rect,
        y: f32,
        s: &tv::Scrub,
        v: &tv::Show,
        t: f32,
        now: f64,
    ) {
        let Some(row) = &self.row else { return };
        let k = rect.height() / 1080.;
        let p = ui.painter();
        let long = v.duration >= 3600.;
        let (big, small) = (strong(40. * k), strong(26. * k));
        let time = clock(s.target, long);
        let off = s.target - s.from;
        let off = if off.abs() < 0.5 {
            String::new()
        } else {
            gestures::signed_clock(off)
        };
        let wide = figures(p, &time, &big).1.x;
        let more = if off.is_empty() {
            0.
        } else {
            figures(p, &off, &small).1.x + 16. * k
        };
        let x = rect.center().x - (wide + more) / 2.;
        let id = ui.scope_id().with("frame-time");
        let left = Align2::LEFT_CENTER;
        crate::roll::paint(p, id, egui::pos2(x, y), left, &time, &big, tone(PEARL, t));
        if !off.is_empty() {
            let at = egui::pos2(x + wide + 16. * k, y + 3. * k);
            let ink = tone(white(0.62), t);
            crate::roll::paint(p, id.with("off"), at, left, &off, &small, ink);
        }
        // The chapter it is in, where the film names them.
        let named = current_chapter(v.chapters, s.target).filter(|_| v.chapters.len() > 1);
        let name = named.map_or("", |i| v.chapters[i].title.trim());
        if !name.is_empty() {
            let g = clipped(
                ui,
                name,
                strong(22. * k),
                tone(white(0.62), t),
                760. * k,
                0.,
            );
            let at = egui::pos2(rect.center().x - g.size().x / 2., y + 26. * k);
            p.galley(at, g, PEARL);
        }
        let rested = now - s.last;
        if rested < SAY {
            ui.ctx()
                .request_repaint_after(Duration::from_secs_f64(SAY - rested));
            return;
        }
        let said = ((rested - SAY) / 0.3).min(1.) as f32;
        if said < 1. {
            ui.ctx().request_repaint();
        }
        let mut words = tr!("OK plays from here").to_owned();
        if row.closer {
            words = format!("{words}   ·   {}", tr!("Up: further apart"));
        } else if self.denser() {
            words = format!("{words}   ·   {}", tr!("Down: closer frames"));
        }
        let ink = tone(white(0.72), t * said);
        let g = p.layout_no_wrap(words, strong(26. * k), ink);
        let at = egui::pos2(rect.center().x - g.size().x / 2., rect.top() + 956. * k);
        p.galley(at, g, ink);
    }

    /// Whether there are frames between those laid out around the middle one.
    fn denser(&self) -> bool {
        let (Some(row), Some(stills)) = (&self.row, &self.stills) else {
            return false;
        };
        let last = row.places.frames.len() - 1;
        let (a, b) = (row.goal.saturating_sub(1), (row.goal + 1).min(last));
        let keys = stills.times();
        let between = |t: f64| keys.partition_point(|k| *k <= t);
        let there = between(row.places.times[b]) - between(row.places.times[a]);
        !row.closer && there > b - a + 1
    }
}

#[cfg(test)]
impl Frames {
    /// The still in the middle is on the screen.
    pub fn shows_middle(&self) -> bool {
        let middle = self.row.as_ref().map(|r| r.places.frames[r.goal]);
        self.shown.iter().any(|s| Some(s.frame) == middle)
    }
}

/// Whether nothing moves here: Reduce motion, or a computer that draws without a graphics card.
fn unmoved(ui: &egui::Ui) -> bool {
    crate::glass::still(ui.ctx()) || ui.style().animation_time == 0.
}

/// How dark the film stands behind its frames.
const DIM: f32 = 0.58;

/// The tint of a picture this light, faded to `alpha`.
fn lit(shade: f32, alpha: f32) -> C {
    tone(C::from_gray((255. * shade) as u8), alpha)
}
/// A picture with round corners.
pub(super) fn textured(
    texture: egui::TextureId,
    at: egui::Rect,
    round: f32,
    ink: C,
) -> egui::Shape {
    let whole = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.));
    egui::epaint::RectShape::filled(at, round, ink)
        .with_texture(texture, whole)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Key pictures every `gap` seconds of a film of 1000.
    fn keys(gap: f64) -> Vec<f64> {
        (0..=(1000. / gap) as usize)
            .map(|i| i as f64 * gap)
            .collect()
    }
    #[test]
    fn frames_lie_some_ten_seconds_apart_with_the_film_among_them() {
        let quiet = Lines::default();
        let p = places(&keys(2.), 101., false, &quiet);
        assert_eq!(p.times[p.home], 101.);
        assert_eq!(p.frames[p.home], 50);
        assert_eq!(
            p.times[p.home - 2..=p.home + 2],
            [80., 90., 101., 110., 120.]
        );
        assert!(p.times.windows(2).all(|w| w[1] - w[0] >= LEAST));
        assert_eq!(
            (p.times[0] <= 10., *p.times.last().unwrap() >= 990.),
            (true, true)
        );
        // Few key pictures: each is a place, none twice.
        let p = places(&keys(12.), 100., false, &quiet);
        assert_eq!(p.times[p.home - 1..=p.home + 2], [84., 100., 108., 120.]);
        // Closer: every one of them.
        let p = places(&keys(2.), 101., true, &quiet);
        assert_eq!(p.times[p.home - 1..=p.home + 1], [100., 101., 102.]);
        assert_eq!(p.times.len(), 502);
    }
    #[test]
    fn a_long_gap_is_stepped_over() {
        let keys = [0., 5., 9., 90., 91., 200.];
        let quiet = Lines::default();
        let p = places(&keys, 6., false, &quiet);
        assert_eq!(p.times, [0., 6., 90., 200.]);
        // At the ends there is nothing more.
        assert_eq!(places(&keys, 0., false, &quiet).home, 0);
        let p = places(&keys, 200., false, &quiet);
        assert_eq!(p.times.last(), Some(&200.));
    }
    #[test]
    fn frames_cut_nobody_short_where_another_is_near() {
        // Somebody speaks from 88 to 91 s and from 109 to 121 s but for a breath at 113.
        let lines = [(88., 91.), (109., 112.9), (113.1, 117.), (117., 121.)];
        let lines = Lines::told(&lines);
        let p = places(&keys(1.), 100., false, &lines);
        assert_eq!(p.times[p.home - 1..=p.home + 1], [91., 100., 109.]);
        assert!(p.times[1..].windows(2).all(|w| w[1] - w[0] >= LEAST));
        // Every frame is there when they are laid closer.
        let p = places(&keys(1.), 100., true, &lines);
        assert_eq!(p.times[p.home - 1..=p.home + 1], [99., 100., 101.]);
    }
    #[test]
    fn a_picture_throws_its_own_light() {
        let mut pixels = vec![C::from_rgb(12, 12, 12); 64 * 36];
        pixels[..64 * 9].fill(C::from_rgb(230, 120, 40));
        let light = light_of(&egui::ColorImage::new([64, 36], pixels));
        assert!(light.r() > 2 * light.b() && light.r() > 120, "{light:?}");
    }
}
