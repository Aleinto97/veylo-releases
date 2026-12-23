//! The player on a television: a remote's model and its own controls.
//!
//! With the controls down one press is enough: OK pauses, Left and Right scrub at once, and
//! each brings the controls up; Up and Down only show them. They hide after [`IDLE`]. Then the
//! seek bar has the remote: Left/Right scrub (the steps grow while a key is held, and the
//! bar previews the place until the remote rests), OK plays or pauses, Down goes to a row of
//! orbs (Audio, Subtitles, Sources, Speed, Picture) that each open their panel at the right,
//! and Up goes to a prompt over the bar (Skip intro, Up Next, Start over) or, with none,
//! hides the controls. With the controls down OK takes the prompt and Back puts Up Next away.
//! Play/Pause works at any time. Back hides the panel, then the controls, then leaves (see
//! `Session::show`).
use super::*;
use std::time::Duration;

/// How long the controls stay up after the last press.
pub(super) const IDLE: Duration = Duration::from_secs(5);
/// How long a moving pointer leaves the controls down once Back put them away.
pub(super) const PUT_AWAY: Duration = Duration::from_secs(3);
/// A scrub lands this long after its last step.
const SETTLE: f64 = 0.9;
/// Held-key repeats step at most this often.
const REPEAT: f64 = 0.12;

/// One remote press, as the player reads it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Press {
    Left { repeat: bool },
    Right { repeat: bool },
    Up,
    Down,
    Ok,
    Play,
}
/// What a press asks of the player.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Out {
    /// Show the controls (or keep them up).
    Show,
    Hide,
    Toggle,
    /// Seek here.
    Seek(f64),
    /// Open the panel of orb `n`.
    Open(usize),
    /// Take this prompt.
    Prompt(Prompt),
}
/// A button of a prompt over the picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Prompt {
    /// Skip intro or recap, or Undo skip.
    Skip,
    /// Up Next's Play now.
    Next,
    /// Up Next's Dismiss.
    Dismiss,
    /// Resume's Start over.
    StartOver,
}
/// What Back does while no panel is open; it leaves the player when neither is set.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Back {
    /// Put the controls away.
    pub hide: bool,
    /// Put Up Next away: the next episode does not play by itself.
    pub dismiss: bool,
}
/// A scrub on its way: the place the bar previews.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Scrub {
    pub target: f64,
    /// Where the film was when the scrub began.
    pub from: f64,
    dir: f64,
    since: f64,
    last: f64,
}
/// The remote's place among the player's controls.
#[derive(Default)]
pub(super) struct Remote {
    /// `None`: the seek bar; else the orb with the remote.
    pub orb: Option<usize>,
    pub scrub: Option<Scrub>,
    /// The orbs drawn last frame, and where.
    pub orbs: Vec<(Menu, egui::Rect)>,
    /// The prompts' buttons on screen last frame, first the one OK takes.
    pub prompts: Vec<Prompt>,
    /// The prompt's button with the remote (`orb` is `None` then).
    pub lit: Option<Prompt>,
    /// The film had ended last frame.
    ended: bool,
}
/// What the player was doing when a press came.
#[derive(Clone, Copy)]
pub(super) struct Now {
    pub visible: bool,
    pub position: f64,
    pub duration: f64,
    /// Seconds (egui's clock).
    pub time: f64,
    /// The film ended and the episode after it is on offer: OK and Play go on to it, never
    /// back to the start of this one.
    pub next: bool,
}
/// Seconds one step moves once the key has been held this long.
fn step_secs(held: f64) -> f64 {
    if held < 1.2 {
        10.
    } else if held < 3. {
        30.
    } else {
        60.
    }
}
fn clamp(v: f64, duration: f64) -> f64 {
    if duration.is_finite() && duration > 0. {
        v.clamp(0., duration)
    } else {
        v.max(0.)
    }
}
/// The orbs a television shows, in their order, for what this stream has.
pub(super) fn orbs(a: &Avail) -> Vec<Menu> {
    let mut v = vec![];
    if a.audio {
        v.push(Menu::Audio);
    }
    if a.subtitles {
        v.push(Menu::Subtitles);
    }
    if a.sources {
        v.push(Menu::Sources);
    }
    if a.episodes {
        v.push(Menu::Episodes);
    }
    v.push(Menu::Speed);
    if a.picture {
        v.push(Menu::Picture);
    }
    v
}
impl Remote {
    /// One press. Pure: the caller applies what comes out.
    pub fn press(&mut self, p: Press, n: Now) -> Vec<Out> {
        let go_on = if n.next {
            Out::Prompt(Prompt::Next)
        } else {
            Out::Toggle
        };
        if p == Press::Play {
            return vec![go_on, Out::Show];
        }
        if !n.visible {
            self.orb = None;
            self.scrub = None;
            let next = n.next.then_some(Prompt::Next);
            if let Some(q) = self.ok_takes(false).or(next).filter(|_| p == Press::Ok) {
                return vec![Out::Prompt(q)];
            }
            // A film paused or moved in one press, not two.
            match p {
                Press::Ok => return vec![Out::Toggle, Out::Show],
                Press::Left { repeat } | Press::Right { repeat } => {
                    let right = matches!(p, Press::Right { .. });
                    self.lit = None;
                    self.scrub_step(if right { 1. } else { -1. }, repeat, n);
                    return vec![Out::Show];
                }
                _ => {}
            }
            // Down only shows them, on the bar, and Up on the prompt over it.
            let first = self.prompts.first().copied();
            self.lit = next.or(first.filter(|_| p == Press::Up));
            return vec![Out::Show];
        }
        if let Some(q) = self.lit {
            let at = self.prompts.iter().position(|x| *x == q).unwrap_or(0);
            let to = match p {
                Press::Left { .. } => at.saturating_sub(1),
                Press::Right { .. } => at + 1,
                Press::Down => {
                    self.lit = None;
                    return vec![Out::Show];
                }
                Press::Up => {
                    self.lit = None;
                    return vec![Out::Hide];
                }
                Press::Ok | Press::Play => {
                    self.lit = None;
                    // Up Next put away at the end: a second OK must not start the film over.
                    let end = q == Prompt::Dismiss && n.next;
                    return vec![Out::Prompt(q), if end { Out::Hide } else { Out::Show }];
                }
            };
            self.lit = self.prompts.get(to).copied().or(Some(q));
            return vec![Out::Show];
        }
        let count = self.orbs.len();
        match (self.orb, p) {
            (None, Press::Left { repeat } | Press::Right { repeat }) => {
                let dir = if matches!(p, Press::Right { .. }) {
                    1.
                } else {
                    -1.
                };
                self.scrub_step(dir, repeat, n);
                vec![Out::Show]
            }
            (None, Press::Ok) => match self.scrub.take() {
                Some(s) => vec![Out::Seek(s.target), Out::Show],
                None => vec![go_on, Out::Show],
            },
            (None, Press::Down) => {
                let mut out = self.land();
                if count > 0 {
                    self.orb = Some(0);
                }
                out.push(Out::Show);
                out
            }
            (None, Press::Up) => {
                let mut out = self.land();
                self.lit = self.prompts.first().copied();
                out.push(if self.lit.is_some() {
                    Out::Show
                } else {
                    Out::Hide
                });
                out
            }
            (Some(i), Press::Left { .. }) => {
                self.orb = Some(i.saturating_sub(1));
                vec![Out::Show]
            }
            (Some(i), Press::Right { .. }) => {
                self.orb = Some((i + 1).min(count.saturating_sub(1)));
                vec![Out::Show]
            }
            (Some(_), Press::Up) => {
                self.orb = None;
                vec![Out::Show]
            }
            (Some(i), Press::Ok) if i < count => vec![Out::Open(i), Out::Show],
            _ => vec![Out::Show],
        }
    }
    fn scrub_step(&mut self, dir: f64, repeat: bool, n: Now) {
        match &mut self.scrub {
            Some(s) if s.dir == dir => {
                if repeat && n.time - s.last < REPEAT {
                    return;
                }
                // A fresh press after a rest starts slow again.
                if !repeat && n.time - s.last > 0.6 {
                    s.since = n.time;
                }
                s.target = clamp(s.target + dir * step_secs(n.time - s.since), n.duration);
                s.last = n.time;
            }
            other => {
                let start = other.map_or(n.position, |s| s.target);
                let from = other.map_or(n.position, |s| s.from);
                *other = Some(Scrub {
                    target: clamp(start + dir * 10., n.duration),
                    from,
                    dir,
                    since: n.time,
                    last: n.time,
                });
            }
        }
    }
    /// A scrub in progress lands now.
    fn land(&mut self) -> Vec<Out> {
        self.scrub
            .take()
            .map(|s| Out::Seek(s.target))
            .into_iter()
            .collect()
    }
    /// A scrub the remote has rested on lands by itself.
    pub fn settle(&mut self, time: f64) -> Option<f64> {
        if self.scrub.is_some_and(|s| time - s.last >= SETTLE) {
            return self.scrub.take().map(|s| s.target);
        }
        None
    }
    /// Back while scrubbing drops the scrub.
    pub fn cancel(&mut self) {
        self.scrub = None;
        self.orb = None;
        self.lit = None;
    }
    /// The prompt OK takes now: the lit one, or with the controls down the first. Start over is
    /// only taken lit: an OK meant for the controls would lose the viewer's place.
    pub fn ok_takes(&self, visible: bool) -> Option<Prompt> {
        if visible {
            self.lit
        } else {
            let first = self.prompts.first().copied();
            first.filter(|q| *q != Prompt::StartOver)
        }
    }
    /// The prompts drawn this frame. A film that ends with Up Next up puts the remote on it.
    /// Returns whether the remote's place changed.
    pub fn offer(&mut self, prompts: Vec<Prompt>, ended: bool) -> bool {
        let was = self.lit;
        self.lit = self.lit.filter(|q| prompts.contains(q));
        if ended
            && !self.ended
            && self.orb.is_none()
            && self.scrub.is_none()
            && prompts.contains(&Prompt::Next)
        {
            self.lit = Some(Prompt::Next);
        }
        self.ended = ended;
        self.prompts = prompts;
        self.lit != was
    }
    /// Back, with no panel open.
    pub fn back(&mut self, visible: bool, ended: bool) -> Back {
        let next = self.prompts.contains(&Prompt::Dismiss);
        let back = Back {
            hide: visible,
            // At the end there is nothing left to watch under the card: one press for both.
            dismiss: next && (!visible || ended),
        };
        if visible {
            self.cancel();
        }
        back
    }
}
/// The presses of this frame, taken out of egui's input so nothing else reads them.
pub(super) fn take_presses(events: &mut Vec<egui::Event>) -> Vec<Press> {
    let mut out = vec![];
    events.retain(|e| match e {
        egui::Event::Key {
            key,
            pressed,
            repeat,
            modifiers,
            ..
        } if modifiers.is_none() => {
            let p = match *key {
                Key::ArrowLeft => Press::Left { repeat: *repeat },
                Key::ArrowRight => Press::Right { repeat: *repeat },
                Key::ArrowUp => Press::Up,
                Key::ArrowDown => Press::Down,
                Key::Enter | Key::Space => Press::Ok,
                k if k == crate::MEDIA_PLAY => Press::Play,
                _ => return true,
            };
            // Held Up, Down and OK do not repeat; Left and Right scrub on.
            if *pressed && (!*repeat || matches!(p, Press::Left { .. } | Press::Right { .. })) {
                out.push(p);
            }
            false
        }
        _ => true,
    });
    out
}

/// The wall clock's hour and minute `secs_from_now` from now, where the platform can tell.
fn clock_after(secs_from_now: f64) -> Option<(u32, u32)> {
    #[cfg(unix)]
    {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs_f64();
        let at = (now + secs_from_now.max(0.)) as libc::time_t;
        // SAFETY: `localtime_r` writes only into `tm`, which outlives the call.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        let ok = unsafe { !libc::localtime_r(&at, &mut tm).is_null() };
        ok.then_some((tm.tm_hour as u32, tm.tm_min as u32))
    }
    #[cfg(not(unix))]
    {
        let _ = secs_from_now;
        None
    }
}
/// "Ends at 22:41" for what is left at this speed.
pub(super) fn ends_at(position: f64, duration: f64, speed: f64) -> Option<String> {
    if !(duration.is_finite() && duration > 0.) {
        return None;
    }
    let left = (duration - position).max(0.) / speed.max(0.1);
    clock_after(left).map(|(h, m)| format!("Ends at {h:02}:{m:02}"))
}

/// What the controls were asked by a pointer.
pub(super) enum Click {
    /// Seek to this place on the bar.
    Seek(f64),
    Open(usize),
}
/// Everything the controls show.
pub(super) struct Show<'a> {
    pub title: &'a str,
    pub meta: &'a str,
    pub position: f64,
    pub duration: f64,
    pub speed: f64,
    pub paused: bool,
    /// Fade, 0..1.
    pub t: f32,
    pub lamp: C,
    /// The remote is on the page (not on a panel).
    pub keys: bool,
}
/// Where the bottom block of [`paint`] begins: the bar, with what stands on it while scrubbing.
pub(super) fn bar_top(rect: egui::Rect) -> f32 {
    rect.top() + rect.height() * 800. / 1080.
}
/// The television's controls over `rect`: the title at the top left, a big seek bar, the
/// times, and the row of orbs. Sizes are 1080p pixels.
pub(super) fn paint(ui: &egui::Ui, rect: egui::Rect, r: &mut Remote, v: &Show) -> Option<Click> {
    let k = rect.height() / 1080.;
    let at = |x: f32, y: f32| egui::pos2(rect.left() + x * k, rect.top() + y * k);
    let p = ui.painter();
    let t = v.t;
    let mut click = None;
    // Scrims behind the title and the bottom block.
    scrim(
        p,
        egui::Rect::from_min_max(rect.left_top(), at(1920., 220.)),
        true,
        0.62 * t,
    );
    scrim(
        p,
        egui::Rect::from_min_max(at(0., 700.), rect.right_bottom()),
        false,
        0.78 * t,
    );
    let ink = tone(PEARL, t);
    let soft = tone(white(0.78), t);
    // ---- The title, top left.
    let title = clipped(ui, v.title, head(44. * k), ink, 1400. * k, -0.88 * k);
    let th = title.size().y;
    p.galley(at(96., 54.), title, ink);
    if !v.meta.is_empty() {
        let g = clipped(ui, v.meta, strong(24. * k), soft, 1400. * k, 0.);
        p.galley(at(96., 54.) + egui::vec2(0., th + 6. * k), g, soft);
    }
    // ---- Paused: a still play sign in the middle.
    if v.paused {
        let c = rect.center();
        p.circle_filled(c, 64. * k, tone(C::from_black_alpha(150), t));
        icons::paint(
            p,
            egui::Rect::from_center_size(c + egui::vec2(4. * k, 0.), egui::Vec2::splat(56. * k)),
            &icons::PLAY,
            ink,
            true,
        );
    }
    // ---- The seek bar and the times.
    let on_bar = v.keys && r.orb.is_none() && r.lit.is_none();
    let x0 = at(96., 0.).x;
    let x1 = at(1920. - 96., 0.).x;
    let bar_y = at(0., 880.).y;
    let thick = if on_bar { 12. } else { 8. } * k;
    let frac = |secs: f64| {
        if v.duration > 0. {
            (secs / v.duration).clamp(0., 1.) as f32
        } else {
            0.
        }
    };
    let x_of = |secs: f64| x0 + (x1 - x0) * frac(secs);
    let track = egui::Rect::from_min_max(
        egui::pos2(x0, bar_y - thick / 2.),
        egui::pos2(x1, bar_y + thick / 2.),
    );
    p.rect_filled(track, thick / 2., tone(white(0.28), t));
    let played = track.with_max_x(x_of(v.position));
    p.rect_filled(played, thick / 2., tone(v.lamp, t));
    if let Some(s) = r.scrub {
        // The place the remote is taking it to: a lighter run and a ghost knob.
        let (a, b) = if s.target >= v.position {
            (x_of(v.position), x_of(s.target))
        } else {
            (x_of(s.target), x_of(v.position))
        };
        p.rect_filled(
            egui::Rect::from_min_max(egui::pos2(a, track.top()), egui::pos2(b, track.bottom())),
            thick / 2.,
            tone(white(0.75), t),
        );
    }
    let knob_at = r.scrub.map_or(v.position, |s| s.target);
    let knob = egui::pos2(x_of(knob_at), bar_y);
    let knob_r = if on_bar { 16. } else { 11. } * k;
    p.circle_filled(knob, knob_r, ink);
    if on_bar {
        p.circle_stroke(
            knob,
            knob_r + 5. * k,
            egui::Stroke::new(3. * k, tone(v.lamp, t)),
        );
    }
    let long = v.duration >= 3600.;
    let times_y = at(0., 832.).y;
    let shown = r.scrub.map_or(v.position, |s| s.target);
    let bubble = r.scrub.map(|s| {
        let d = s.target - s.from;
        let sign = if d < 0. { "−" } else { "+" };
        let text = format!(
            "{}   {sign}{}",
            clock(s.target, long),
            clock(d.abs(), false)
        );
        let g = clipped(ui, &text, strong(28. * k), C::BLACK, 600. * k, 0.);
        let size = g.size() + egui::vec2(36. * k, 18. * k);
        let cx = knob.x.clamp(x0 + size.x / 2., x1 - size.x / 2.);
        let b = egui::Rect::from_center_size(egui::pos2(cx, bar_y - 34. * k - size.y / 2.), size);
        (g, b)
    });
    // A time the bubble would cover steps aside for it.
    let covered = |from: f32, to: f32| {
        let gap = 16. * k;
        bubble
            .as_ref()
            .is_some_and(|(_, b)| b.left() < to + gap && b.right() > from - gap)
    };
    let left = clipped(
        ui,
        &clock(v.position, long),
        strong(30. * k),
        ink,
        400. * k,
        0.,
    );
    if !covered(x0, x0 + left.size().x) {
        p.galley(egui::pos2(x0, times_y - left.size().y / 2.), left, ink);
    }
    // A panel stands over the right end of the bar.
    if v.duration > 0. && v.keys {
        let rest = format!("−{}", clock((v.duration - shown).max(0.), long));
        let line = match ends_at(shown, v.duration, v.speed) {
            Some(e) => format!("{rest}  ·  {e}"),
            None => rest,
        };
        let g = clipped(ui, &line, strong(28. * k), soft, 900. * k, 0.);
        let from = x1 - g.size().x;
        if !covered(from, x1) {
            p.galley(egui::pos2(from, times_y - g.size().y / 2.), g, soft);
        }
    }
    if let Some((g, b)) = bubble {
        // The bubble over the knob: where it lands, and how far that is.
        p.rect_filled(b, b.height() / 2., tone(PEARL, t));
        p.galley(b.center() - g.size() / 2., g, C::BLACK);
    }
    let bar_hit = egui::Rect::from_min_max(
        egui::pos2(x0, bar_y - 24. * k),
        egui::pos2(x1, bar_y + 24. * k),
    );
    let resp = ui.interact(bar_hit, ui.scope_id().with("tv-bar"), egui::Sense::click());
    if resp.clicked_by(egui::PointerButton::Primary) && v.duration > 0. {
        if let Some(pos) = resp.interact_pointer_pos() {
            let f = ((pos.x - x0) / (x1 - x0)).clamp(0., 1.) as f64;
            click = Some(Click::Seek(f * v.duration));
        }
    }
    // ---- The orbs, and the name of the one with the remote.
    const ORB: f32 = 76.;
    let cy = at(0., 970.).y;
    let mut x = x0 + ORB / 2. * k;
    let menus: Vec<Menu> = r.orbs.iter().map(|o| o.0).collect();
    r.orbs.clear();
    for (i, m) in menus.iter().enumerate() {
        let lit = v.keys && r.orb == Some(i);
        let c = egui::pos2(x, cy);
        let orb = egui::Rect::from_center_size(c, egui::Vec2::splat(ORB * k));
        let resp = ui.interact(orb, ui.scope_id().with(("tv-orb", i)), egui::Sense::click());
        let hot = lit || resp.hovered();
        let rad = ORB / 2. * k * if hot { 1.08 } else { 1. };
        p.circle_filled(c, rad, tone(if hot { PEARL } else { white(0.16) }, t));
        if !hot {
            p.circle_stroke(c, rad, egui::Stroke::new(1.5 * k, tone(white(0.3), t)));
        }
        icons::paint(
            p,
            egui::Rect::from_center_size(c, egui::Vec2::splat(36. * k)),
            m.icon(),
            tone(if hot { C::BLACK } else { PEARL }, t),
            false,
        );
        if resp.clicked_by(egui::PointerButton::Primary) {
            click = Some(Click::Open(i));
        }
        r.orbs.push((*m, orb));
        x += (ORB + 24.) * k;
    }
    if let Some((m, orb)) = r.orb.and_then(|i| r.orbs.get(i)).filter(|_| v.keys) {
        let g = clipped(ui, m.title(), strong(28. * k), ink, 600. * k, 0.);
        let last = r.orbs.last().map_or(orb.right(), |o| o.1.right());
        p.galley(egui::pos2(last + 28. * k, cy - g.size().y / 2.), g, ink);
    }
    click
}

#[cfg(test)]
mod tests {
    use super::*;
    fn now(visible: bool, time: f64) -> Now {
        Now {
            visible,
            position: 100.,
            duration: 1000.,
            time,
            next: false,
        }
    }
    fn remote(orbs: usize) -> Remote {
        Remote {
            orbs: (0..orbs)
                .map(|_| (Menu::Speed, egui::Rect::NOTHING))
                .collect(),
            ..Default::default()
        }
    }
    #[test]
    fn one_press_pauses_or_scrubs_and_up_and_down_only_show_the_controls() {
        let mut r = remote(3);
        assert_eq!(
            r.press(Press::Ok, now(false, 0.)),
            vec![Out::Toggle, Out::Show]
        );
        for p in [Press::Down, Press::Up] {
            assert_eq!(r.press(p, now(false, 0.)), vec![Out::Show]);
            assert!(r.scrub.is_none());
        }
        let back = Press::Left { repeat: false };
        assert_eq!(r.press(back, now(false, 0.)), vec![Out::Show]);
        assert_eq!(r.settle(2.), Some(90.));
        // A prompt on screen takes the OK instead.
        r.offer(vec![Prompt::Skip], false);
        let skip = vec![Out::Prompt(Prompt::Skip)];
        assert_eq!(r.press(Press::Ok, now(false, 0.)), skip);
        // Play/Pause works with the controls down.
        assert_eq!(r.press(Press::Play, now(false, 0.))[0], Out::Toggle);
    }
    #[test]
    fn ok_pauses_and_a_scrub_lands_on_ok_or_by_itself() {
        let mut r = remote(3);
        assert_eq!(r.press(Press::Ok, now(true, 0.))[0], Out::Toggle);
        r.press(Press::Right { repeat: false }, now(true, 0.));
        r.press(Press::Right { repeat: false }, now(true, 0.3));
        assert_eq!(r.scrub.unwrap().target, 120.);
        assert_eq!(r.press(Press::Ok, now(true, 0.4))[0], Out::Seek(120.));
        r.press(Press::Left { repeat: false }, now(true, 1.));
        assert_eq!(r.settle(1.5), None);
        assert_eq!(r.settle(2.), Some(90.));
    }
    #[test]
    fn a_held_key_scrubs_faster_and_stays_in_the_film() {
        let mut r = remote(0);
        r.press(Press::Right { repeat: false }, now(true, 0.));
        // Repeats closer than the step time are dropped.
        r.press(Press::Right { repeat: true }, now(true, 0.05));
        assert_eq!(r.scrub.unwrap().target, 110.);
        let mut t = 0.;
        while t < 4. {
            t += 0.15;
            r.press(Press::Right { repeat: true }, now(true, t));
        }
        let held = r.scrub.unwrap().target;
        assert!(held > 110. + 26. * 10., "{held}");
        for i in 0..200 {
            r.press(
                Press::Right { repeat: true },
                now(true, 4. + f64::from(i) * 0.2),
            );
        }
        assert_eq!(r.scrub.unwrap().target, 1000.);
    }
    #[test]
    fn down_reaches_the_orbs_and_up_hides() {
        let mut r = remote(3);
        r.press(Press::Down, now(true, 0.));
        assert_eq!(r.orb, Some(0));
        r.press(Press::Right { repeat: false }, now(true, 0.));
        r.press(Press::Right { repeat: false }, now(true, 0.));
        r.press(Press::Right { repeat: false }, now(true, 0.));
        assert_eq!(r.orb, Some(2));
        assert_eq!(r.press(Press::Ok, now(true, 0.))[0], Out::Open(2));
        r.press(Press::Up, now(true, 0.));
        assert_eq!(r.orb, None);
        assert_eq!(r.press(Press::Up, now(true, 0.)), vec![Out::Hide]);
    }
    #[test]
    fn up_reaches_the_prompt_and_every_button_of_it() {
        let mut r = remote(3);
        // Start over is never taken blind: that OK pauses.
        r.offer(vec![Prompt::StartOver], false);
        assert_eq!(r.press(Press::Ok, now(false, 0.))[0], Out::Toggle);
        assert_eq!(r.press(Press::Up, now(false, 0.)), vec![Out::Show]);
        let taken = r.press(Press::Ok, now(true, 0.));
        assert_eq!(taken[0], Out::Prompt(Prompt::StartOver));
        // From the bar, along Up Next's two buttons and back down.
        r.offer(vec![Prompt::Next, Prompt::Dismiss], false);
        r.press(Press::Up, now(true, 0.));
        r.press(Press::Right { repeat: false }, now(true, 0.));
        r.press(Press::Right { repeat: false }, now(true, 0.));
        assert_eq!(r.lit, Some(Prompt::Dismiss));
        r.press(Press::Down, now(true, 0.));
        assert_eq!(r.press(Press::Ok, now(true, 0.))[0], Out::Toggle);
        r.press(Press::Up, now(true, 0.));
        assert_eq!(r.press(Press::Up, now(true, 0.)), vec![Out::Hide]);
        // A prompt that goes gives the remote back to the bar.
        r.press(Press::Up, now(true, 0.));
        assert!(r.offer(vec![], false) && r.lit.is_none());
    }
    #[test]
    fn at_the_end_ok_and_play_go_on_and_never_start_over() {
        let end = |visible| Now {
            next: true,
            ..now(visible, 0.)
        };
        let up_next = || vec![Prompt::Next, Prompt::Dismiss];
        let next = Out::Prompt(Prompt::Next);
        for visible in [true, false] {
            for p in [Press::Ok, Press::Play] {
                // Also on the frame the film ends, before the card is up.
                assert_eq!(remote(3).press(p, end(visible))[0], next);
                let mut r = remote(3);
                r.offer(up_next(), true);
                assert_eq!(r.lit, Some(Prompt::Next));
                assert_eq!(r.press(p, end(visible))[0], next);
            }
        }
        // Put away, the controls go too: a second OK only shows them.
        let mut r = remote(3);
        r.offer(up_next(), true);
        r.press(Press::Right { repeat: false }, end(true));
        let away = vec![Out::Prompt(Prompt::Dismiss), Out::Hide];
        assert_eq!(r.press(Press::Ok, end(true)), away);
        // A scrub under way still lands where it was taken.
        let mut r = remote(3);
        r.offer(up_next(), false);
        r.press(Press::Left { repeat: false }, now(true, 0.));
        r.offer(up_next(), true);
        assert_eq!(r.press(Press::Ok, end(true))[0], Out::Seek(90.));
    }
    #[test]
    fn back_puts_the_controls_then_up_next_away_then_leaves() {
        let mut r = remote(3);
        r.offer(vec![Prompt::Next, Prompt::Dismiss], false);
        let (hide, dismiss) = (true, true);
        let only = |hide, dismiss| Back { hide, dismiss };
        assert_eq!(r.back(true, false), only(hide, false));
        assert_eq!(r.back(false, false), only(false, dismiss));
        assert_eq!(r.back(true, true), only(hide, dismiss));
        r.offer(vec![Prompt::Skip], false);
        assert_eq!(r.back(false, false), Back::default());
    }
    #[test]
    fn the_orbs_follow_what_the_stream_has() {
        let a = Avail {
            audio: false,
            subtitles: true,
            chapters: false,
            shortcuts: false,
            sources: true,
            episodes: false,
            clips: false,
            picture: true,
            pip: false,
            next: None,
        };
        assert_eq!(
            orbs(&a),
            vec![Menu::Subtitles, Menu::Sources, Menu::Speed, Menu::Picture]
        );
    }
}
