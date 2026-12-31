//! The frame around the window, where the compositor draws none (GNOME's does not): a bar with the window's name and
//! what closes it, and a soft shadow, by which the window is made larger.

use std::io::Write;
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

use egui::{Color32, CursorIcon, FontId, PointerButton};

use super::link::{file, new, number, object, size, Link, Proxy};
use super::protocol::*;

unsafe extern "C" {
    fn memfd_create(name: *const std::ffi::c_char, how: std::ffi::c_uint) -> std::os::fd::RawFd;
}

/// How high the bar is, and how far the shadow goes, in points.
pub const BAR: i32 = 36;
const SHADOW: i32 = 24;
/// So near to the window one takes hold of its edge, and so near to its corner of that.
const EDGE: i32 = 10;
const CORNER: f32 = 24.0;
const ROUND: f32 = 10.0;
/// The buttons: how far they are from each other, and half as wide as they are.
const STEP: f32 = 37.0;
const HALF: f32 = 12.0;
/// Two presses are one after the other within this.
const DOUBLE: Duration = Duration::from_millis(400);

/// What there is under the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Spot {
    Bar,
    Close,
    Large,
    Small,
    /// By the number the protocol has for it: 1 above, 2 below, 4 on the left, 8 on the right.
    Edge(u32),
}
/// What is to be done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Move,
    Resize(u32),
    Menu([i32; 2]),
    Close,
    Large,
    Small,
}
/// How the window stands, as far as its frame shows it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    /// Of what is within, in points.
    pub size: [i32; 2],
    pub scale: f32,
    pub is_active: bool,
    /// As large as the screen, or at one of its sides: without a shadow.
    pub is_large: bool,
    /// What can be done with it: made as large as the screen, and put away.
    pub can_large: bool,
    pub can_small: bool,
}
/// The surfaces: the bar, and the shadow above, below, on the left and on the right.
pub struct Frame {
    parts: [Part; 5],
    memory: Proxy,
    compositor: Proxy,
    shown: Option<(Look, Option<Spot>)>,
    under: Option<Spot>,
    held: Option<Spot>,
    last: Option<Instant>,
    word: Option<(f32, Word)>,
}
struct Part {
    surface: Proxy,
    place: Proxy,
    viewport: Option<Proxy>,
}
/// The window's name as it is written: how much of each point is covered.
struct Word {
    wide: usize,
    high: usize,
    cover: Vec<u8>,
}

impl Frame {
    /// `parts`: who puts a surface next to another; `scaler`: who makes it fit.
    pub fn new(
        link: &Link,
        window: Proxy,
        [compositor, parts, memory]: [Proxy; 3],
        scaler: Option<Proxy>,
    ) -> Self {
        let part = |_| {
            let code = wl_compositor::ask::create_surface;
            let surface = link.make(compositor, code, &[new()], Kind::wl_surface);
            let code = wl_subcompositor::ask::get_subsurface;
            let with = [new(), object(surface), object(window)];
            let place = link.make(parts, code, &with, Kind::wl_subsurface);
            let viewport = scaler.map(|scaler| {
                let code = wp_viewporter::ask::get_viewport;
                let with = [new(), object(surface)];
                link.make(scaler, code, &with, Kind::wp_viewport)
            });
            Part {
                surface,
                place,
                viewport,
            }
        };
        Self {
            parts: std::array::from_fn(part),
            memory,
            compositor,
            shown: None,
            under: None,
            held: None,
            last: None,
            word: None,
        }
    }
    /// Shows it as the window stands (none: it has no frame now), if that is not how it is shown. It is seen with the
    /// window's next picture.
    pub fn show(&mut self, link: &Link, look: Option<Look>, ctx: &egui::Context) {
        let now = look.map(|look| {
            (
                look,
                self.under.filter(|spot| !matches!(spot, Spot::Edge(_))),
            )
        });
        if self.shown == now {
            return;
        }
        let before = std::mem::replace(&mut self.shown, now);
        let Some((look, under)) = now else {
            self.parts.iter().for_each(|part| part.hide(link));
            return;
        };
        if self
            .word
            .as_ref()
            .is_none_or(|(scale, _)| *scale != look.scale)
        {
            self.word = Word::of(ctx, "Veylo", look.scale).map(|word| (look.scale, word));
        }
        let word = self.word.as_ref().map(|(_, word)| word);
        let [wide, high] = look.size;
        self.parts[0].draw(
            link,
            self.memory,
            look.scale,
            [0, -BAR, wide, BAR],
            |picture| {
                draw_bar(picture, &look, under, word);
            },
        );
        // (Only what is around it: nothing changes there when the pointer is over a button.)
        let same = |(before, _): (Look, _)| before == look;
        if before.is_some_and(same) {
            return;
        }
        if look.is_large {
            self.parts[1..].iter().for_each(|part| part.hide(link));
            return;
        }
        let across = wide + 2 * SHADOW;
        let places = [
            [-SHADOW, -BAR - SHADOW, across, SHADOW],
            [-SHADOW, high, across, SHADOW],
            [-SHADOW, -BAR, SHADOW, high + BAR],
            [wide, -BAR, SHADOW, high + BAR],
        ];
        for (part, place) in self.parts[1..].iter().zip(places) {
            // One takes hold of what is near to the window, and not of all of the shadow.
            let hold = |at: i32, long: i32, inside: i32| {
                let (from, to) = (at.max(-EDGE), (at + long).min(inside + EDGE));
                [from - at, (to - from).max(0)]
            };
            let [x, y, w, h] = place;
            let ([left, w], [top, h]) = (hold(x, w, wide), hold(y + BAR, h, high + BAR));
            part.take_hold(link, self.compositor, [left, top, w, h]);
            part.draw(link, self.memory, look.scale, place, |picture| {
                draw_shadow(picture, &look, [f32::MIN, f32::MIN, f32::MAX, f32::MAX]);
            });
        }
    }
    fn spot(&self, surface: Proxy, at: [f32; 2]) -> Option<Spot> {
        let (look, _) = self.shown?;
        let which = self.parts.iter().position(|part| part.surface == surface)?;
        let [wide, high] = look.size.map(|side| side as f32);
        let bar = BAR as f32;
        if which == 0 {
            let button = |(spot, x): (Spot, f32)| {
                let is_there = (at[0] - x).abs() < STEP / 2.0;
                is_there.then_some(spot)
            };
            return Some(buttons(&look).find_map(button).unwrap_or(Spot::Bar));
        }
        let shadow = SHADOW as f32;
        let origin = [
            [-shadow, -bar - shadow],
            [-shadow, high],
            [-shadow, -bar],
            [wide, -bar],
        ][which - 1];
        let (x, y) = (at[0] + origin[0], at[1] + origin[1] + bar);
        let near = |at: f32, long: f32, [first, last]: [u32; 2]| match at {
            at if at < CORNER => first,
            at if at > long - CORNER => last,
            _ => 0,
        };
        let edge = match which {
            1 => 1 | near(x, wide, [4, 8]),
            2 => 2 | near(x, wide, [4, 8]),
            3 => 4 | near(y, high + bar, [1, 2]),
            _ => 8 | near(y, high + bar, [1, 2]),
        };
        Some(Spot::Edge(edge))
    }
    /// The pointer is there: how it is to look, and whether the frame looks different for it.
    pub fn point(&mut self, over: Option<(Proxy, [f32; 2])>) -> (CursorIcon, bool) {
        let under = over.and_then(|(surface, at)| self.spot(surface, at));
        let is_new = under != self.under;
        self.under = under;
        let icon = match under {
            Some(Spot::Edge(edge)) => match edge {
                1 => CursorIcon::ResizeNorth,
                2 => CursorIcon::ResizeSouth,
                4 => CursorIcon::ResizeWest,
                8 => CursorIcon::ResizeEast,
                5 => CursorIcon::ResizeNorthWest,
                9 => CursorIcon::ResizeNorthEast,
                6 => CursorIcon::ResizeSouthWest,
                _ => CursorIcon::ResizeSouthEast,
            },
            _ => CursorIcon::Default,
        };
        (icon, is_new)
    }
    /// A button was pressed or let go of there.
    pub fn press(
        &mut self,
        surface: Proxy,
        at: [f32; 2],
        button: PointerButton,
        is_down: bool,
    ) -> Option<Act> {
        let spot = self.spot(surface, at)?;
        if !is_down {
            let is_same = self.held.take() == Some(spot);
            return match spot {
                Spot::Close if is_same => Some(Act::Close),
                Spot::Large if is_same => Some(Act::Large),
                Spot::Small if is_same => Some(Act::Small),
                _ => None,
            };
        }
        match (button, spot) {
            (PointerButton::Primary, Spot::Edge(edge)) => Some(Act::Resize(edge)),
            (PointerButton::Primary, Spot::Bar) => {
                let last = self.last.replace(Instant::now());
                if last.is_some_and(|last| last.elapsed() < DOUBLE) {
                    self.last = None;
                    return Some(Act::Large);
                }
                Some(Act::Move)
            }
            (PointerButton::Primary, _) => {
                self.held = Some(spot);
                None
            }
            (PointerButton::Secondary, Spot::Bar) => {
                Some(Act::Menu([at[0] as i32, at[1] as i32 - BAR]))
            }
            _ => None,
        }
    }
}
/// The buttons there are, and the middle of each, from the right.
fn buttons(look: &Look) -> impl Iterator<Item = (Spot, f32)> {
    let wide = look.size[0] as f32;
    let can = [
        Some(Spot::Close),
        look.can_large.then_some(Spot::Large),
        look.can_small.then_some(Spot::Small),
    ];
    let there = can.into_iter().flatten().enumerate();
    there.map(move |(at, spot)| (spot, wide - 22.0 - STEP * at as f32))
}
impl Part {
    fn hide(&self, link: &Link) {
        let nothing = [object(None), number(0), number(0)];
        link.ask(self.surface, wl_surface::ask::attach, &nothing);
        link.ask(self.surface, wl_surface::ask::commit, &[]);
    }
    /// Of the rest of it the pointer knows nothing.
    fn take_hold(&self, link: &Link, compositor: Proxy, part: [i32; 4]) {
        let code = wl_compositor::ask::create_region;
        let region = link.make(compositor, code, &[new()], Kind::wl_region);
        link.ask(region, wl_region::ask::add, &part.map(number));
        link.ask(
            self.surface,
            wl_surface::ask::set_input_region,
            &[object(region)],
        );
        link.end(region, Some(wl_region::ask::destroy));
    }
    /// Draws it anew at this place next to the window: left, top, and how wide and high, in points.
    fn draw(
        &self,
        link: &Link,
        memory: Proxy,
        scale: f32,
        [x, y, w, h]: [i32; 4],
        paint: impl FnOnce(&mut Picture),
    ) {
        // (Without anybody who makes it fit there are only whole steps.)
        let scale = match self.viewport {
            Some(_) => scale,
            None => scale.ceil().max(1.0),
        };
        let long = |side: i32| ((side.max(1) as f32 * scale).round() as usize).max(1);
        let mut picture = Picture {
            origin: [x as f32, y as f32],
            scale,
            wide: long(w),
            points: vec![0; long(w) * long(h)],
        };
        paint(&mut picture);
        let Some(buffer) = picture.share(link, memory) else {
            return;
        };
        let surface = self.surface;
        link.ask(
            self.place,
            wl_subsurface::ask::set_position,
            &[number(x), number(y)],
        );
        match self.viewport {
            Some(viewport) => {
                let sides = [number(w.max(1)), number(h.max(1))];
                link.ask(viewport, wp_viewport::ask::set_destination, &sides);
            }
            None => {
                let scale = [number(scale as i32)];
                link.ask(surface, wl_surface::ask::set_buffer_scale, &scale);
            }
        }
        let with = [object(buffer), number(0), number(0)];
        link.ask(surface, wl_surface::ask::attach, &with);
        let all = [0, 0, i32::MAX, i32::MAX].map(number);
        link.ask(surface, wl_surface::ask::damage_buffer, &all);
        link.ask(surface, wl_surface::ask::commit, &[]);
    }
}

/// A picture that is drawn point by point.
struct Picture {
    /// Where its corner is, seen from the window's.
    origin: [f32; 2],
    scale: f32,
    wide: usize,
    /// Each with its transparency worked in: alpha, red, green, blue.
    points: Vec<u32>,
}
type Color = [f32; 3];
impl Picture {
    /// Puts a color on all points within a part of it (left, top, right, bottom, in the window's points), as much of it as
    /// `cover` says for the middle of each.
    fn fill(&mut self, part: [f32; 4], color: Color, cover: impl Fn(f32, f32) -> f32) {
        let (wide, high) = (self.wide, self.points.len() / self.wide);
        let to = |at: f32, origin: f32, most: usize| {
            (((at - origin) * self.scale).max(0.0) as usize).min(most)
        };
        let [ox, oy] = self.origin;
        let (left, right) = (to(part[0], ox, wide), to(part[2] + 1.0, ox, wide));
        let (top, bottom) = (to(part[1], oy, high), to(part[3] + 1.0, oy, high));
        for row in top..bottom {
            let y = (row as f32 + 0.5) / self.scale + oy;
            for (at, point) in self.points[row * wide..][left..right]
                .iter_mut()
                .enumerate()
            {
                let x = ((left + at) as f32 + 0.5) / self.scale + ox;
                *point = over(*point, color, cover(x, y));
            }
        }
    }
    /// The compositor gets it.
    fn share(&self, link: &Link, memory: Proxy) -> Option<Proxy> {
        // SAFETY: a plain call with a name; what it gives is ours alone.
        let shared = unsafe {
            /// `MFD_CLOEXEC`
            const OURS_ALONE: std::ffi::c_uint = 1;
            let shared = memfd_create(c"veylo-frame".as_ptr(), OURS_ALONE);
            (shared >= 0).then(|| OwnedFd::from_raw_fd(shared))
        }?;
        let bytes: Vec<u8> = self
            .points
            .iter()
            .flat_map(|point| point.to_ne_bytes())
            .collect();
        let mut shared = std::fs::File::from(shared);
        shared.write_all(&bytes).ok()?;
        let long = i32::try_from(bytes.len()).ok()?;
        let with = [new(), file(&shared.as_fd()), number(long)];
        let pool = link.make(memory, wl_shm::ask::create_pool, &with, Kind::wl_shm_pool);
        let (wide, high) = (self.wide as i32, (self.points.len() / self.wide) as i32);
        // (Format 0: alpha, red, green, blue.)
        let with = [
            new(),
            number(0),
            number(wide),
            number(high),
            number(wide * 4),
            size(0),
        ];
        let buffer = link.make(
            pool,
            wl_shm_pool::ask::create_buffer,
            &with,
            Kind::wl_buffer,
        );
        link.end(pool, Some(wl_shm_pool::ask::destroy));
        Some(buffer)
    }
}
/// A color on a point, as much of it as there is.
fn over(point: u32, color: Color, cover: f32) -> u32 {
    if cover <= 0.0 {
        return point;
    }
    let mix = |shift: u32, new: f32| {
        let old = (point >> shift & 0xff) as f32;
        ((new * cover + old * (1.0 - cover)).round() as u32).min(255) << shift
    };
    mix(24, 255.0) | mix(16, color[0]) | mix(8, color[1]) | mix(0, color[2])
}
/// How far it is to a box with round corners, from its middle. (Less than nothing: one is within.)
fn to_box(x: f32, y: f32, [half_wide, half_high]: [f32; 2], round: f32) -> f32 {
    let (x, y) = (x.abs() - half_wide + round, y.abs() - half_high + round);
    x.max(0.0).hypot(y.max(0.0)) + x.max(y).min(0.0) - round
}
/// How far it is to a line.
fn to_line(x: f32, y: f32, [ax, ay]: [f32; 2], [bx, by]: [f32; 2]) -> f32 {
    let (dx, dy) = (bx - ax, by - ay);
    let along = ((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy);
    let along = along.clamp(0.0, 1.0);
    (x - ax - along * dx).hypot(y - ay - along * dy)
}
/// How far it is to the window with its bar.
fn to_window(look: &Look, x: f32, y: f32) -> f32 {
    let half = [look.size[0] as f32 / 2.0, (look.size[1] + BAR) as f32 / 2.0];
    let middle = [half[0], look.size[1] as f32 - half[1]];
    // (What is below is the app's, whose corners are not round.)
    let round = if y < 0.0 { ROUND } else { 0.0 };
    to_box(x - middle[0], y - middle[1], half, round)
}
/// Everything around the window, as far as it is in this part (left, top, right, bottom).
fn draw_shadow(picture: &mut Picture, look: &Look, part: [f32; 4]) {
    let reach = SHADOW as f32;
    let most = if look.is_active { 0.42 } else { 0.26 };
    picture.fill(part, [0.0; 3], |x, y| {
        // (Light comes from above.)
        let far = to_window(look, x, y - 2.0).max(0.0) / (reach - 2.0);
        let left = (1.0 - far).max(0.0);
        most * left * left * left
    });
    // One line around it, as thin as one can see.
    let scale = picture.scale;
    let line = |x, y| (1.5 - to_window(look, x, y) * scale).clamp(0.0, 1.0);
    picture.fill(part, [58.0; 3], line);
}
fn draw_bar(picture: &mut Picture, look: &Look, under: Option<Spot>, word: Option<&Word>) {
    let (wide, bar) = (look.size[0] as f32, BAR as f32);
    let scale = picture.scale;
    let edge = move |distance: f32| (0.5 - distance * scale).clamp(0.0, 1.0);
    let (ground, ink) = match look.is_active {
        true => ([24.0, 24.0, 27.0], 244.0),
        false => ([18.0, 18.0, 20.0], 140.0),
    };
    let round = if look.is_large { 0.0 } else { ROUND };
    if !look.is_large {
        // (Behind its round corners one sees that, too.)
        for left in [0.0, wide - ROUND] {
            draw_shadow(picture, look, [left, -bar, left + ROUND, -bar + ROUND]);
        }
    }
    let half = [wide / 2.0, bar];
    picture.fill([0.0, -bar, wide, 0.0], ground, |x, y| {
        // (Twice as high as it is: only its upper corners are round.)
        edge(to_box(x - half[0], y, half, round))
    });
    if let Some(word) = word {
        let row = picture.wide;
        let high = picture.points.len() / row;
        let left = row.saturating_sub(word.wide) / 2;
        let top = high.saturating_sub(word.high) / 2;
        for (y, line) in word
            .cover
            .chunks_exact(word.wide)
            .enumerate()
            .take(high - top)
        {
            let line = line.iter().take(row - left);
            for (point, cover) in picture.points[(top + y) * row + left..]
                .iter_mut()
                .zip(line)
            {
                *point = over(*point, [ink; 3], f32::from(*cover) / 255.0);
            }
        }
    }
    let middle = -bar / 2.0;
    for (spot, x) in buttons(look) {
        let part = [x - HALF, middle - HALF, x + HALF, middle + HALF];
        let ground = if under == Some(spot) { 74.0 } else { 46.0 };
        picture.fill(part, [ground; 3], |px, py| {
            edge((px - x).hypot(py - middle) - HALF)
        });
        let line = |px: f32, py: f32, from: [f32; 2], to: [f32; 2]| {
            to_line(px - x, py - middle, from, to) - 0.65
        };
        picture.fill(part, [ink; 3], |px, py| match spot {
            Spot::Close => {
                let one = line(px, py, [-4.0, -4.0], [4.0, 4.0]);
                edge(one.min(line(px, py, [-4.0, 4.0], [4.0, -4.0])))
            }
            Spot::Large => {
                let half = if look.is_large { 3.0 } else { 4.0 };
                edge(to_box(px - x, py - middle, [half; 2], 0.5).abs() - 0.65)
            }
            _ => edge(line(px, py, [-4.0, 4.0], [4.0, 4.0])),
        });
    }
}
impl Word {
    /// Written by the app's own typeface.
    fn of(ctx: &egui::Context, text: &str, scale: f32) -> Option<Self> {
        let points = ctx.pixels_per_point();
        let font = FontId::proportional(13.5 * scale / points);
        let (galley, letters) = ctx.fonts_mut(|fonts| {
            let galley = fonts.layout_no_wrap(text.to_owned(), font, Color32::WHITE);
            (galley, fonts.image())
        });
        let [wide, high] = [galley.size().x, galley.size().y].map(|s| (s * points).ceil() as usize);
        let mut word = Self {
            wide,
            high,
            cover: vec![0; wide * high],
        };
        let atlas = letters.width();
        for row in &galley.rows {
            // Each letter is a box of four corners: here, and in the picture that holds all letters.
            for letter in row.mesh.vertices.chunks_exact(4) {
                let least = |of: &dyn Fn(&egui::epaint::Vertex) -> f32| {
                    letter
                        .iter()
                        .map(of)
                        .fold(f32::MAX, f32::min)
                        .round()
                        .max(0.0) as usize
                };
                let most = |of: &dyn Fn(&egui::epaint::Vertex) -> f32| {
                    letter.iter().map(of).fold(0.0, f32::max).round() as usize
                };
                let x = least(&|v| (v.pos.x + row.pos.x) * points);
                let y = least(&|v| (v.pos.y + row.pos.y) * points);
                let (u, v) = (least(&|c| c.uv.x), least(&|c| c.uv.y));
                let (end_u, end_v) = (most(&|c| c.uv.x), most(&|c| c.uv.y));
                for (line, from) in (v..end_v).enumerate() {
                    for (at, from_u) in (u..end_u).enumerate() {
                        let (to_x, to_y) = (x + at, y + line);
                        let cover = letters.pixels().get(from * atlas + from_u);
                        if let (true, Some(cover)) = (to_x < wide && to_y < high, cover) {
                            let point = &mut word.cover[to_y * wide + to_x];
                            *point = (*point).max(cover.a());
                        }
                    }
                }
            }
        }
        (wide > 0).then_some(word)
    }
}
