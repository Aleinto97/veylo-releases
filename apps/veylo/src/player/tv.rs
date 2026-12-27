//! The player on a television: a remote's model and its own controls.
//!
//! With the controls down one press is enough: OK pauses, Left and Right scrub at once, and
//! each brings the controls up; Up and Down only show them. They hide after [`IDLE`]. Then the
//! seek bar has the remote: Left/Right scrub (the steps grow while a key is held), OK plays or
//! pauses, Down goes to a row of orbs (Audio, Subtitles, Sources, Episodes, Speed, Sleep timer,
//! Picture) that each open their panel at the right, and Up goes to a prompt over the bar (Skip intro, Up Next,
//! Start over) or, with none, hides the controls. A series has the next episode in front of the
//! orbs, one press to the left of where Down lands. With the controls down OK takes the prompt and
//! Back puts Up Next away. Play/Pause works at any time. Back hides the panel, then the controls,
//! then leaves (see `Session::show`).
//!
//! A scrub holds the film and goes along its frames (`frames`): one press lands by itself, with
//! more the viewer is choosing and OK lands, Down and Up lay the frames closer or apart, and Back
//! leaves the film where it was. Where a film has no frames to show, the bar previews the place
//! and every scrub lands by itself.
use super::frames::{Frames, Places};
use super::*;
use std::time::Duration;
use veylo_player::stills::StillSource;

/// How long the controls stay up after the last press.
pub(super) const IDLE: Duration = Duration::from_secs(5);
/// How long a moving pointer leaves the controls down once Back put them away.
pub(super) const PUT_AWAY: Duration = Duration::from_secs(3);
/// A scrub lands this long after its last step, one along the frames only after a single one.
const SETTLE: f64 = 0.9;
const HOP: f64 = 1.3;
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
/// Keys that follow each other faster than this run past the frames.
const RUN: f64 = 0.15;
impl Scrub {
    /// How long until its frames are worth looking for, 0 once they are.
    pub fn runs(&self, time: f64) -> f64 {
        if self.hop {
            0.
        } else {
            (self.last + RUN - time).max(0.)
        }
    }
}
impl Press {
    /// Whether it moves along the film, on the bar.
    pub fn scrubs(&self) -> bool {
        matches!(self, Self::Left { .. } | Self::Right { .. })
    }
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
    /// Seek to this frame, the one of [`Now::places`] at that time.
    Land(usize, f64),
    /// Hold the film while its frame is chosen, and let it go on.
    Hold,
    Go,
    /// Lay the frames closer together, or apart again.
    Closer(bool),
    /// Press button `n` of the row ([`Orb`]).
    Take(usize),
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
    /// Go back to what is remembered of the film.
    Asleep,
}
/// What Back does while no panel is open; it leaves the player when neither is set.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Back {
    /// Put the controls away.
    pub hide: bool,
    /// Put Up Next away: the next episode does not play by itself.
    pub dismiss: bool,
    /// Let the film go on that was held for a choice.
    pub go: bool,
}
/// A scrub on its way: the place the bar previews.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Scrub {
    pub target: f64,
    /// Where the film was when the scrub began.
    pub from: f64,
    dir: f64,
    since: f64,
    pub last: f64,
    /// The one of the film's places it stands on, where there are any ([`Now::places`]).
    pub cell: Option<usize>,
    /// Only one step so far.
    hop: bool,
    /// The film was playing.
    playing: bool,
}
/// The remote's place among the player's controls.
#[derive(Default)]
pub(super) struct Remote {
    /// `None`: the seek bar; else the orb with the remote.
    pub orb: Option<usize>,
    pub scrub: Option<Scrub>,
    /// The orbs drawn last frame, and where.
    pub orbs: Vec<(Orb, egui::Rect)>,
    /// The prompts' buttons on screen last frame, first the one OK takes.
    pub prompts: Vec<Prompt>,
    /// The prompt's button with the remote (`orb` is `None` then).
    pub lit: Option<Prompt>,
    /// The film had ended last frame.
    ended: bool,
}
/// What the player was doing when a press came.
#[derive(Clone, Copy)]
pub(super) struct Now<'a> {
    pub visible: bool,
    pub playing: bool,
    pub position: f64,
    pub duration: f64,
    /// The film's frames to choose from.
    pub places: Option<&'a Places>,
    /// Seconds (egui's clock).
    pub time: f64,
    /// The film ended and the episode after it is on offer: OK and Play go on to it, never
    /// back to the start of this one.
    pub next: bool,
    /// The film ended.
    pub ended: bool,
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
/// A button of the row under the bar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Orb {
    /// The next episode (or clip), at once.
    Next(NextKind),
    /// Its panel opens.
    Panel(Menu),
}
/// The orbs a television shows, in their order, for what this stream has.
pub(super) fn orbs(a: &Avail) -> Vec<Orb> {
    let panels = [
        (a.audio, Menu::Audio),
        (a.subtitles, Menu::Subtitles),
        (a.sources, Menu::Sources),
        (a.episodes, Menu::Episodes),
        (true, Menu::Speed),
        (true, Menu::Sleep),
        (a.picture, Menu::Picture),
    ];
    let panels = panels.into_iter().filter(|(has, _)| *has);
    let next = a.next.map(Orb::Next).into_iter();
    next.chain(panels.map(|(_, m)| Orb::Panel(m))).collect()
}
impl Remote {
    /// The row is these buttons now. The remote stays on the one it was on.
    pub fn show_orbs(&mut self, orbs: Vec<Orb>) {
        if self.orbs.iter().map(|o| o.0).eq(orbs.iter().copied()) {
            return;
        }
        let on = self.orb.and_then(|i| self.orbs.get(i)).map(|o| o.0);
        let last = orbs.len().saturating_sub(1);
        let place = orbs.iter().position(|o| Some(*o) == on);
        self.orb = self.orb.map(|i| place.unwrap_or(i.min(last)));
        let nowhere = |o| (o, egui::Rect::NOTHING);
        self.orbs = orbs.into_iter().map(nowhere).collect();
    }
    /// Where Down lands in the row. Not on the next episode: an OK meant for a panel would leave
    /// this one.
    fn first_panel(&self) -> Option<usize> {
        let panel = |(orb, _): &(Orb, _)| matches!(orb, Orb::Panel(_));
        self.orbs.iter().position(panel)
    }
    /// Whether Left and Right would begin a scrub now.
    pub fn may_scrub(&self, visible: bool) -> bool {
        self.scrub.is_none() && (!visible || self.orb.is_none() && self.lit.is_none())
    }
    /// One press. Pure: the caller applies what comes out.
    pub fn press(&mut self, p: Press, n: Now) -> Vec<Out> {
        let go_on = if n.next {
            Out::Prompt(Prompt::Next)
        } else {
            Out::Toggle
        };
        if self.scrub.is_some_and(|s| s.cell.is_some()) {
            return self.choose(p, n);
        }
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
            // A film paused or moved in one press, not two. (At its end that would start it over:
            // it only shows them.)
            match p {
                Press::Ok if !n.ended => return vec![Out::Toggle, Out::Show],
                Press::Left { repeat } | Press::Right { repeat } => {
                    let right = matches!(p, Press::Right { .. });
                    self.lit = None;
                    return self.scrub_step(if right { 1. } else { -1. }, repeat, n);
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
                self.scrub_step(dir, repeat, n)
            }
            (None, Press::Ok) => match self.scrub.take() {
                Some(s) => vec![Out::Seek(s.target), Out::Show],
                None => vec![go_on, Out::Show],
            },
            (None, Press::Down) => {
                let mut out = self.land();
                self.orb = self.first_panel();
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
            (Some(i), Press::Ok) if i < count => vec![Out::Take(i), Out::Show],
            _ => vec![Out::Show],
        }
    }
    /// A press while the viewer looks along the film's frames.
    fn choose(&mut self, p: Press, n: Now) -> Vec<Out> {
        match p {
            Press::Left { repeat } => self.scrub_step(-1., repeat, n),
            Press::Right { repeat } => self.scrub_step(1., repeat, n),
            Press::Up | Press::Down => {
                if let Some(s) = &mut self.scrub {
                    (s.hop, s.last) = (false, n.time);
                }
                vec![Out::Closer(p == Press::Down), Out::Show]
            }
            Press::Ok | Press::Play => self.land_on_frame(true),
        }
    }
    /// The frame in the middle is where the film goes on (`play`: also one that was paused).
    fn land_on_frame(&mut self, play: bool) -> Vec<Out> {
        let Some(s) = self.scrub.take() else {
            return vec![];
        };
        let mut out = vec![];
        if let Some(cell) = s.cell.filter(|_| (s.target - s.from).abs() > 0.01) {
            out.push(Out::Land(cell, s.target));
        }
        // One that stays paused keeps its controls.
        if s.playing || play {
            out.extend([Out::Go, Out::Hide]);
        } else {
            out.push(Out::Show);
        }
        out
    }
    /// The first step along the frames holds the film.
    fn frame_step(&mut self, dir: f64, repeat: bool, n: Now, places: &Places) -> Vec<Out> {
        let first = self.scrub.is_none();
        let s = self.scrub.get_or_insert(Scrub {
            target: n.position,
            from: n.position,
            dir,
            since: n.time,
            last: f64::NEG_INFINITY,
            cell: Some(places.home),
            hop: true,
            playing: n.playing,
        });
        if repeat && s.dir == dir && n.time - s.last < REPEAT {
            return vec![Out::Show];
        }
        // A fresh press after a rest starts slow again.
        if s.dir != dir || (!repeat && n.time - s.last > 0.6) {
            (s.dir, s.since) = (dir, n.time);
        }
        let count = (step_secs(n.time - s.since) / 10.) as usize;
        let at = s.cell.unwrap_or(places.home);
        let to = if dir > 0. {
            (at + count).min(places.times.len() - 1)
        } else {
            at.saturating_sub(count)
        };
        s.cell = Some(to);
        s.target = places.times[to];
        s.last = n.time;
        s.hop = first;
        if first && n.playing {
            vec![Out::Hold, Out::Show]
        } else {
            vec![Out::Show]
        }
    }
    fn scrub_step(&mut self, dir: f64, repeat: bool, n: Now) -> Vec<Out> {
        if let Some(places) = n.places {
            return self.frame_step(dir, repeat, n, places);
        }
        match &mut self.scrub {
            Some(s) if s.dir == dir => {
                if repeat && n.time - s.last < REPEAT {
                    return vec![Out::Show];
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
                    cell: None,
                    hop: false,
                    playing: n.playing,
                });
            }
        }
        vec![Out::Show]
    }
    /// A scrub in progress lands now.
    fn land(&mut self) -> Vec<Out> {
        self.scrub
            .take()
            .map(|s| Out::Seek(s.target))
            .into_iter()
            .collect()
    }
    /// A scrub the remote has rested on lands by itself, unless its frame is being chosen.
    pub fn settle(&mut self, time: f64) -> Vec<Out> {
        match self.scrub {
            Some(s) if s.cell.is_some() && s.hop && time - s.last >= HOP => {
                self.land_on_frame(false)
            }
            Some(s) if s.cell.is_none() && time - s.last >= SETTLE => self.land(),
            _ => vec![],
        }
    }
    /// The frames were laid out anew: the scrub stands on this one of them.
    pub fn stand_on(&mut self, cell: usize, target: f64) {
        if let Some(s) = &mut self.scrub {
            (s.cell, s.target) = (Some(cell), target);
        }
    }
    /// Back while scrubbing drops the scrub. Returns whether a film held for it is to go on.
    pub fn cancel(&mut self) -> bool {
        self.orb = None;
        self.lit = None;
        let scrub = self.scrub.take();
        scrub.is_some_and(|s| s.cell.is_some() && s.playing)
    }
    /// The prompt OK takes now: the lit one, or with the controls down the first. Those of a film
    /// just resumed are only taken lit: an OK meant for the controls would lose its place.
    pub fn ok_takes(&self, visible: bool) -> Option<Prompt> {
        if visible {
            self.lit
        } else {
            let first = self.prompts.first().copied();
            first.filter(|q| !matches!(q, Prompt::StartOver | Prompt::Asleep))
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
        let mut back = Back {
            hide: visible,
            // At the end there is nothing left to watch under the card: one press for both.
            dismiss: next && (!visible || ended),
            go: false,
        };
        if visible {
            back.go = self.cancel();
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
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs_f64();
    clock_at((now + secs_from_now.max(0.)) as i64)
}
/// The same at a moment given in unix seconds.
pub(super) fn clock_at(at: i64) -> Option<(u32, u32)> {
    #[cfg(unix)]
    {
        let at = at as libc::time_t;
        // SAFETY: `localtime_r` writes only into `tm`, which outlives the call.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        let ok = unsafe { !libc::localtime_r(&at, &mut tm).is_null() };
        ok.then_some((tm.tm_hour as u32, tm.tm_min as u32))
    }
    #[cfg(windows)]
    {
        // SAFETY: a plain system call.
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        let now = [(t.wHour, 3600), (t.wMinute, 60), (t.wSecond, 1)];
        let now: i64 = now.map(|(n, secs)| i64::from(n) * secs).iter().sum();
        let then = (now + at - backend::now_secs()).rem_euclid(86_400);
        Some(((then / 3600) as u32, (then / 60 % 60) as u32))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = at;
        None
    }
}
/// "Ends at 22:41" for what is left at this speed.
pub(super) fn ends_at(position: f64, duration: f64, speed: f64) -> Option<String> {
    if !(duration.is_finite() && duration > 0.) {
        return None;
    }
    let left = (duration - position).max(0.) / speed.max(0.1);
    clock_after(left).map(|(h, m)| tr!("Ends at {h:02}:{m:02}"))
}

/// What the controls were asked by a pointer.
pub(super) enum Click {
    /// Seek to this place on the bar.
    Seek(f64),
    /// This button of the row.
    Take(usize),
    /// This one of the frames.
    Frame(usize),
}
/// Everything the controls show.
pub(super) struct Show<'a> {
    pub title: &'a str,
    /// Which episode this is, and which one is next.
    pub meta: &'a str,
    pub next: &'a str,
    pub position: f64,
    pub duration: f64,
    pub speed: f64,
    pub paused: bool,
    /// Fade, 0..1.
    pub t: f32,
    pub lamp: C,
    /// The remote is on the page (not on a panel).
    pub keys: bool,
    pub chapters: &'a [ChapterInfo],
    /// The shape of the picture.
    pub aspect: f32,
    /// What the film's frames are made of, and whether its line has room for them while it plays.
    pub stills: Option<&'a StillSource>,
    pub spare: bool,
    pub shade: Shade,
}
/// Where the bottom block of [`paint`] begins: the bar, with what stands on it while scrubbing.
pub(super) fn bar_top(rect: egui::Rect) -> f32 {
    rect.top() + rect.height() * 800. / 1080.
}
/// The television's controls over `rect`: the title at the top left, a big seek bar, the
/// times, and the row of orbs; while a frame is chosen those frames instead. Sizes are 1080p
/// pixels.
pub(super) fn paint(
    ui: &egui::Ui,
    rect: egui::Rect,
    r: &mut Remote,
    frames: &mut Frames,
    v: &Show,
) -> Option<Click> {
    let k = rect.height() / 1080.;
    let at = |x: f32, y: f32| egui::pos2(rect.left() + x * k, rect.top() + y * k);
    let p = ui.painter();
    let t = v.t;
    let mut click = None;
    // Behind the title and the bottom block.
    let top = egui::Rect::from_min_max(rect.left_top(), at(1920., 220.));
    let bottom = egui::Rect::from_min_max(at(0., 700.), rect.right_bottom());
    v.shade.paint(p, (top, 0.62 * t), (bottom, 0.78 * t));
    let choosing = r.scrub.filter(|s| s.cell.is_some());
    if let Some(i) = frames.paint_row(ui, rect, choosing.as_ref(), v) {
        click = Some(Click::Frame(i));
    }
    // What only the frames need goes with them.
    let quiet = choosing.is_some() || frames.landing();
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
    let bubble = r.scrub.filter(|s| s.cell.is_none()).map(|s| {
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
        (text, b)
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
        // Paused is said in a word: the still picture says the rest.
        let paused = (v.paused && !quiet).then(|| tr!("Paused").to_owned());
        let line = [paused, Some(rest), ends_at(shown, v.duration, v.speed)];
        let line = line.into_iter().flatten().collect::<Vec<_>>().join("  ·  ");
        let g = clipped(ui, &line, strong(28. * k), soft, 900. * k, 0.);
        let from = x1 - g.size().x;
        if !covered(from, x1) {
            p.galley(egui::pos2(from, times_y - g.size().y / 2.), g, soft);
        }
    }
    if let Some((text, b)) = bubble {
        // The bubble over the knob: where it lands, and how far that is. The numbers roll there.
        p.rect_filled(b, b.height() / 2., tone(PEARL, t));
        crate::roll::paint(
            p,
            ui.scope_id().with("tv-scrub-time"),
            b.center(),
            Align2::CENTER_CENTER,
            &text,
            &strong(28. * k),
            C::BLACK,
        );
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
    let pointed = resp.hover_pos().filter(|_| !quiet && v.keys);
    if let Some(pos) = pointed.filter(|_| v.duration > 0.) {
        let f = f64::from(((pos.x - x0) / (x1 - x0)).clamp(0., 1.));
        frames.paint_pointed(ui, track, pos.x, f * v.duration, v);
    }
    if quiet {
        return click;
    }
    // ---- The orbs, and the name of the one in the light: a pointer's, else the remote's.
    const ORB: f32 = 76.;
    let cy = at(0., 970.).y;
    let mut x = x0;
    let pointed = ui.input(|i| i.pointer.hover_pos());
    let pointed = pointed.and_then(|at| r.orbs.iter().position(|(_, orb)| orb.contains(at)));
    let lit = pointed.or(r.orb).filter(|_| v.keys);
    for i in 0..r.orbs.len() {
        // The next episode is a word: of all of them it alone leaves this one.
        let word = match r.orbs[i].0 {
            Orb::Next(next) => Some(next.label(rect.width())),
            Orb::Panel(_) => None,
        };
        let word = word.map(|w| p.layout_no_wrap(w.to_owned(), strong(28. * k), C::WHITE));
        let wide = (word.as_ref()).map_or(ORB * k, |g| g.size().x + 2. * 36. * k);
        let orb =
            egui::Rect::from_min_size(egui::pos2(x, cy - ORB / 2. * k), egui::vec2(wide, ORB * k));
        let resp = ui.interact(orb, ui.scope_id().with(("tv-orb", i)), egui::Sense::click());
        let hot = lit == Some(i);
        let shape = orb.expand(if hot { 3. * k } else { 0. });
        let round = shape.height() / 2.;
        p.rect_filled(shape, round, tone(if hot { PEARL } else { white(0.16) }, t));
        if !hot {
            let rim = egui::Stroke::new(1.5 * k, tone(white(0.3), t));
            p.rect_stroke(shape, round, rim, egui::StrokeKind::Middle);
        }
        let ink = tone(if hot { C::BLACK } else { PEARL }, t);
        let c = orb.center();
        match (r.orbs[i].0, word) {
            (Orb::Panel(m), _) => {
                let icon = egui::Rect::from_center_size(c, egui::Vec2::splat(36. * k));
                icons::paint(p, icon, m.icon(), ink, false);
            }
            (_, Some(g)) => p.galley_with_override_text_color(c - g.size() / 2., g, ink),
            _ => {}
        }
        if resp.clicked_by(egui::PointerButton::Primary) {
            click = Some(Click::Take(i));
        }
        r.orbs[i].1 = orb;
        x = orb.right() + 24. * k;
    }
    if let Some((orb, _)) = lit.and_then(|i| r.orbs.get(i)) {
        let name = match orb {
            Orb::Next(_) => v.next,
            Orb::Panel(m) => m.title(),
        };
        let from = x + 4. * k;
        let g = clipped(ui, name, strong(28. * k), ink, x1 - from, 0.);
        p.galley(egui::pos2(from, cy - g.size().y / 2.), g, ink);
    }
    click
}

#[cfg(test)]
mod tests {
    use super::*;
    fn now(visible: bool, time: f64) -> Now<'static> {
        Now {
            visible,
            playing: true,
            position: 100.,
            duration: 1000.,
            places: None,
            time,
            next: false,
            ended: false,
        }
    }
    fn remote(orbs: usize) -> Remote {
        Remote {
            orbs: (0..orbs)
                .map(|_| (Orb::Panel(Menu::Speed), egui::Rect::NOTHING))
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
        assert_eq!(r.settle(2.), vec![Out::Seek(90.)]);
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
        assert_eq!(r.settle(1.5), vec![]);
        assert_eq!(r.settle(2.), vec![Out::Seek(90.)]);
    }
    /// A film's frames around 100 s: 0, 12, ... with the film itself at `home`.
    fn frames() -> Places {
        Places::of((0..80).map(|i| f64::from(i) * 12. + 4.).collect(), 8)
    }
    #[test]
    fn one_press_hops_and_more_choose_until_ok() {
        let places = frames();
        let at = |time| Now {
            places: Some(&places),
            ..now(true, time)
        };
        let right = Press::Right { repeat: false };
        // One press holds the film and lands by itself, playing on.
        let mut r = remote(3);
        assert_eq!(r.press(right, at(0.)), vec![Out::Hold, Out::Show]);
        assert_eq!(r.scrub.unwrap().target, 112.);
        assert_eq!(r.settle(1.), vec![]);
        let landed = vec![Out::Land(9, 112.), Out::Go, Out::Hide];
        assert_eq!(r.settle(1.4), landed);
        // With a second one the viewer is choosing: only OK lands.
        r.press(right, at(5.));
        assert_eq!(r.press(right, at(5.4)), vec![Out::Show]);
        assert_eq!(r.settle(60.), vec![]);
        let landed = vec![Out::Land(10, 124.), Out::Go, Out::Hide];
        assert_eq!(r.press(Press::Ok, at(61.)), landed);
        // Back lets the film go on where it was, and the frame it was held on needs no seek.
        r.press(right, at(70.));
        let back = r.back(true, false);
        assert!(back.go && back.hide && r.scrub.is_none());
        r.press(right, at(80.));
        r.press(Press::Left { repeat: false }, at(80.5));
        assert_eq!(r.press(Press::Play, at(81.)), vec![Out::Go, Out::Hide]);
        // A film that was paused stays so when it only hops, and Back leaves it paused.
        let paused = |time| Now {
            playing: false,
            ..at(time)
        };
        assert_eq!(r.press(right, paused(90.)), vec![Out::Show]);
        assert_eq!(r.settle(92.), vec![Out::Land(9, 112.), Out::Show]);
        r.press(right, paused(93.));
        assert!(!r.back(true, false).go);
    }
    #[test]
    fn held_keys_run_along_the_frames_and_down_lays_them_closer() {
        let places = frames();
        let at = |time| Now {
            places: Some(&places),
            ..now(true, time)
        };
        let mut r = remote(3);
        r.press(Press::Right { repeat: false }, at(0.));
        for i in 1..20 {
            r.press(Press::Right { repeat: true }, at(f64::from(i) * 0.1));
        }
        let cell = r.scrub.unwrap().cell.unwrap();
        assert!((16..40).contains(&cell), "{cell}");
        // The frames it runs past are not looked for, those where it stops are.
        let s = r.scrub.unwrap();
        assert!(s.runs(s.last + 0.1) > 0. && s.runs(s.last + 0.2) == 0.);
        for i in 1..60 {
            r.press(Press::Right { repeat: true }, at(2. + f64::from(i) * 0.2));
        }
        assert_eq!(r.scrub.unwrap().cell, Some(79));
        // Down after a single press: from now on the viewer chooses.
        let mut r = remote(3);
        r.press(Press::Left { repeat: false }, at(0.));
        let closer = vec![Out::Closer(true), Out::Show];
        assert_eq!(r.press(Press::Down, at(0.5)), closer);
        assert_eq!(r.settle(30.), vec![]);
        r.stand_on(3, 97.);
        assert_eq!(r.press(Press::Up, at(31.))[0], Out::Closer(false));
        assert_eq!(r.press(Press::Ok, at(32.))[0], Out::Land(3, 97.));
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
        assert_eq!(r.press(Press::Ok, now(true, 0.))[0], Out::Take(2));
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
        let only = |hide, dismiss| Back {
            hide,
            dismiss,
            go: false,
        };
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
        let panels = [
            Menu::Subtitles,
            Menu::Sources,
            Menu::Speed,
            Menu::Sleep,
            Menu::Picture,
        ];
        assert_eq!(orbs(&a), panels.map(Orb::Panel));
        // A series has the next episode in front of them.
        let series = Avail {
            episodes: true,
            next: Some(NextKind::Episode),
            ..a
        };
        let row = orbs(&series);
        assert_eq!(row[0], Orb::Next(NextKind::Episode));
        assert_eq!(row.len(), panels.len() + 2);
    }
    #[test]
    fn the_next_episode_is_one_press_before_the_panels() {
        let series = Avail {
            subtitles: true,
            episodes: true,
            next: Some(NextKind::Episode),
            ..Default::default()
        };
        let mut r = Remote::default();
        r.show_orbs(orbs(&series));
        // An OK right after Down opens a panel, as it does with a film.
        r.press(Press::Down, now(true, 0.));
        assert_eq!(r.press(Press::Ok, now(true, 0.))[0], Out::Take(1));
        r.press(Press::Left { repeat: false }, now(true, 0.));
        assert_eq!(r.press(Press::Ok, now(true, 0.))[0], Out::Take(0));
        assert!(matches!(r.orbs[0].0, Orb::Next(_)));
        // The list of episodes may come late, and the last one has none after it: the remote
        // stays where it is.
        r.orb = Some(2);
        let film = Avail {
            next: None,
            ..series
        };
        r.show_orbs(orbs(&film));
        assert_eq!((r.orb, r.orbs[1].0), (Some(1), Orb::Panel(Menu::Episodes)));
        r.show_orbs(orbs(&series));
        assert_eq!(r.orb, Some(2));
        r.orb = Some(0);
        r.show_orbs(orbs(&film));
        assert_eq!(r.orb, Some(0), "where the next episode was");
        // Without a panel or a next one there is nothing to go down to.
        let mut r = remote(0);
        r.press(Press::Down, now(true, 0.));
        assert_eq!(r.orb, None);
    }
}
