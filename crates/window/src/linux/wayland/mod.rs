//! A window of a Wayland compositor's.

mod cursor;
mod frame;
mod link;
mod protocol;
mod seat;
mod share;

use std::ffi::{c_int, c_void, CString};
use std::ptr::NonNull;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use egui::output::OutputCommand;
use egui::{PointerButton, ViewportCommand, ViewportInfo};
use veylo_base::library::Library;

use self::cursor::Cursor;
use self::frame::{Act, Frame, BAR};
use self::link::{new, number, object, size, text, Link, Proxy, Told};
use self::protocol::*;
use self::seat::{Deed, Seat};
use self::share::Share;
use super::wake::Bell;
use crate::due::Due;
use crate::egl::{self, Egl};
use crate::gl::Gl;
use crate::input::Input;
use crate::paint::Painter;
use crate::stage::{Stage, Wishes};
use crate::{Create, Failed, Look};

/// So long the compositor may take to ask for the next picture before nobody seems to see the window.
const UNSEEN: Duration = Duration::from_millis(250);
/// What is asked for of all a compositor has.
const WANTED: [Kind; 17] = [
    Kind::wl_compositor,
    Kind::wl_shm,
    Kind::wl_seat,
    Kind::wl_output,
    Kind::wl_data_device_manager,
    Kind::zwp_primary_selection_device_manager_v1,
    Kind::xdg_wm_base,
    Kind::zxdg_decoration_manager_v1,
    Kind::wp_viewporter,
    Kind::wp_fractional_scale_manager_v1,
    Kind::wp_cursor_shape_manager_v1,
    Kind::zwp_text_input_manager_v3,
    Kind::xdg_activation_v1,
    Kind::wl_subcompositor,
    Kind::wl_region,
    Kind::wl_buffer,
    Kind::wl_callback,
];

/// Opens a window and runs the app in it until it is closed. (`create` is taken once there is one.)
pub fn run(look: &Look, create: &mut Option<Create<'_>>) -> Result<(), Failed> {
    let mut window = Window::open(look)?;
    // SAFETY: the line stays open for longer than this.
    let egl = unsafe {
        Egl::open(Some(egl::WAYLAND), window.link.display(), false, &|_| {
            Some(0)
        })?
    };
    let canvas = Canvas::new(window.surface, window.view.pixels())?;
    // SAFETY: made for this surface; it goes after this.
    unsafe { egl.draw_into(canvas.window.as_ptr())? };
    // (The compositor asks for each picture: nothing else is waited for.)
    egl.wait_for(0);
    // SAFETY: the context is current and stays that, and finds its own functions.
    let gl = Arc::new(unsafe { Gl::find(&|name| egl.find(name))? });
    let create = create.take().ok_or("one window is enough")?;
    // SAFETY: as above.
    let painter = unsafe { Painter::new(Arc::clone(&gl), true)? };
    // SAFETY: as above.
    let mut stage =
        unsafe { Stage::new(Box::new(painter), Some(gl), Arc::clone(&window.due), create)? };
    let ended = window.play(&mut stage, &egl, &canvas);
    if matches!(ended, Err(Failed::Lost(_))) {
        stage.lost();
    }
    stage.close();
    egl.let_go();
    drop(canvas);
    drop(egl);
    ended
}

/// How the window stands on the screen.
struct View {
    /// In the compositor's points, without a frame of ours.
    size: [i32; 2],
    /// While it is neither large nor full: what it goes back to.
    loose: [i32; 2],
    /// Pixels in a point, in hundred-and-twentieths.
    scale: u32,
    is_large: bool,
    is_full: bool,
    /// The compositor says that nobody sees it.
    is_hidden: bool,
}
impl View {
    fn scale(&self) -> f32 {
        self.scale as f32 / 120.0
    }
    fn pixels(&self) -> [u32; 2] {
        let along = |side: i32| {
            // (Halves up, as the compositor counts.)
            let side = u64::from(side.max(1).cast_unsigned());
            ((side * u64::from(self.scale) + 60) / 120).max(1) as u32
        };
        self.size.map(along)
    }
}
/// What the compositor asked for last, until it says that this is all.
#[derive(Default)]
struct Asked {
    /// With a frame of ours.
    size: [i32; 2],
    most: [i32; 2],
    is_large: bool,
    is_full: bool,
    is_hidden: bool,
}
struct Screen {
    proxy: Proxy,
    /// In pixels, and pictures in a thousand seconds.
    size: [i32; 2],
    rate: i32,
    scale: i32,
    /// The window is on it.
    is_ours: bool,
}

struct Window {
    link: Link,
    registry: Proxy,
    /// All it has, by the numbers it goes by.
    things: Vec<(u32, Kind, Proxy)>,
    screens: Vec<Screen>,
    surface: Proxy,
    shape: Proxy,
    top: Proxy,
    viewport: Option<Proxy>,
    has_parts: bool,
    /// Ours, where the compositor draws none.
    frame: Option<Frame>,
    /// The part that is the window, as the compositor was told last: its shadow is not.
    told: [i32; 4],
    least: [i32; 2],
    /// It can be made as large as the screen, and put away.
    can: [bool; 2],
    /// The one drawn for a picture that is on its way, and since when.
    callback: Option<(Proxy, Instant)>,
    seat: Option<Seat>,
    share: Option<Share>,
    bell: Bell,
    due: Arc<Due>,
    input: Input,
    view: View,
    asked: Asked,
    is_placed: bool,
    is_over: bool,
}
impl Window {
    fn open(look: &Look) -> Result<Self, String> {
        let link = Link::open()?;
        let registry = link.registry();
        link.round()?;
        let mut things = Vec::new();
        while let Some(mut told) = link.next() {
            things.extend(found(&link, registry, &mut told));
        }
        let has = |kind| {
            let thing = things.iter().find(|(_, known, _)| *known == kind);
            thing.map(|(.., proxy)| *proxy)
        };
        let missing = |what: &str| format!("this Wayland compositor has no {what}");
        let compositor = has(Kind::wl_compositor).ok_or_else(|| missing("wl_compositor"))?;
        let shapes = has(Kind::xdg_wm_base).ok_or_else(|| missing("xdg_wm_base"))?;

        let code = wl_compositor::ask::create_surface;
        let surface = link.make(compositor, code, &[new()], Kind::wl_surface);
        let code = xdg_wm_base::ask::get_xdg_surface;
        let shape = link.make(shapes, code, &[new(), object(surface)], Kind::xdg_surface);
        let code = xdg_surface::ask::get_toplevel;
        let top = link.make(shape, code, &[new()], Kind::xdg_toplevel);
        let say = |code, what: &str| {
            let what = CString::new(what).unwrap_or_default();
            link.ask(top, code, &[text(&what)]);
        };
        say(xdg_toplevel::ask::set_title, &look.title);
        say(xdg_toplevel::ask::set_app_id, &look.id);
        // (A look at our own frame, where the compositor would draw one.)
        let wants_ours = std::env::var_os("VEYLO_OWN_FRAME").is_some();
        let frames = has(Kind::zxdg_decoration_manager_v1).filter(|_| !wants_ours);
        if let Some(frames) = frames {
            let code = zxdg_decoration_manager_v1::ask::get_toplevel_decoration;
            let kind = Kind::zxdg_toplevel_decoration_v1;
            let frame = link.make(frames, code, &[new(), object(top)], kind);
            // The compositor's own.
            link.ask(
                frame,
                zxdg_toplevel_decoration_v1::ask::set_mode,
                &[size(2)],
            );
        }
        let viewport = has(Kind::wp_viewporter).map(|all| {
            let code = wp_viewporter::ask::get_viewport;
            link.make(all, code, &[new(), object(surface)], Kind::wp_viewport)
        });
        // (Without a viewport there are only whole steps.)
        let parts = has(Kind::wp_fractional_scale_manager_v1).filter(|_| viewport.is_some());
        if let Some(parts) = parts {
            let code = wp_fractional_scale_manager_v1::ask::get_fractional_scale;
            let kind = Kind::wp_fractional_scale_v1;
            link.make(parts, code, &[new(), object(surface)], kind);
        }

        let seat = has(Kind::wl_seat);
        let words = has(Kind::zwp_text_input_manager_v3).zip(seat);
        let words = words.map(|(all, seat)| {
            let code = zwp_text_input_manager_v3::ask::get_text_input;
            link.make(all, code, &[new(), object(seat)], Kind::zwp_text_input_v3)
        });
        let share = seat.map(|seat| {
            let copied = has(Kind::wl_data_device_manager);
            let selected = has(Kind::zwp_primary_selection_device_manager_v1);
            Share::new(&link, seat, copied, selected)
        });
        let screens = things
            .iter()
            .filter(|(_, kind, _)| *kind == Kind::wl_output);
        let screens = screens.map(|(.., proxy)| Screen::new(*proxy)).collect();
        let bell = Bell::new()?;
        let ring = bell.clone();
        let loose = look.size.map(|side| side as i32);
        let mut window = Self {
            registry,
            things,
            screens,
            surface,
            shape,
            top,
            viewport,
            has_parts: parts.is_some(),
            frame: None,
            told: [0; 4],
            least: look.least.map(|side| side as i32),
            can: [true; 2],
            callback: None,
            seat: seat.map(|seat| Seat::new(seat, words)),
            share,
            bell,
            due: Arc::new(Due::new(move || ring.ring())),
            input: Input::default(),
            view: View {
                size: loose,
                loose,
                scale: 120,
                is_large: false,
                is_full: false,
                is_hidden: false,
            },
            asked: Asked::default(),
            is_placed: false,
            is_over: false,
            link,
        };
        window.frame_it(frames.is_none());
        // It has to be told how large it is before anything is shown in it.
        window.link.ask(surface, wl_surface::ask::commit, &[]);
        while !window.is_placed && !window.is_over {
            window.link.round()?;
            window.listen();
        }
        window.come_forward(std::env::var("XDG_ACTIVATION_TOKEN").ok());
        Ok(window)
    }
    fn thing(&self, kind: Kind) -> Option<Proxy> {
        let thing = self.things.iter().find(|(_, known, _)| *known == kind);
        thing.map(|(.., proxy)| *proxy)
    }
    /// Draws a frame around it, or none.
    fn frame_it(&mut self, is_ours: bool) {
        if is_ours && self.frame.is_none() {
            let needs = [
                self.thing(Kind::wl_compositor),
                self.thing(Kind::wl_subcompositor),
                self.thing(Kind::wl_shm),
            ];
            if let [Some(compositor), Some(parts), Some(memory)] = needs {
                let scaler = self.thing(Kind::wp_viewporter);
                let needs = [compositor, parts, memory];
                self.frame = Some(Frame::new(&self.link, self.surface, needs, scaler));
            }
        } else if let Some(mut frame) = self.frame.take_if(|_| !is_ours) {
            frame.show(&self.link, None, &egui::Context::default());
        }
        let [wide, high] = self.least;
        let least = [number(wide), number(high + self.bar())];
        self.link
            .ask(self.top, xdg_toplevel::ask::set_min_size, &least);
    }
    /// How high the bar of our frame is.
    fn bar(&self) -> i32 {
        match self.frame.is_some() && !self.asked.is_full {
            true => BAR,
            false => 0,
        }
    }
    /// Pixels in a point of the app's.
    fn points(&self, stage: &Stage) -> f32 {
        self.view.scale() * stage.ctx().zoom_factor()
    }

    // -----------------------------------------------------------------------------------------------------------------
    // One frame after the other

    fn play(&mut self, stage: &mut Stage, egl: &Egl, canvas: &Canvas) -> Result<(), Failed> {
        while !self.is_over {
            let waited = self.link.wait(&[self.bell.file()], self.time_to_sleep());
            waited.map_err(Failed::Gone)?;
            self.bell.hush();
            self.input.set_scale(self.points(stage));
            self.listen();
            self.hold_keys();
            if !self.input.is_empty() {
                self.due.now();
            }
            let is_unseen = self.is_unseen();
            if self.callback.is_none() && !self.view.is_hidden && self.due.take() {
                self.show(stage, egl, canvas)?;
            } else if is_unseen && self.due.take() {
                let input = self.take_input(stage, true);
                let wishes = stage.think(input);
                self.grant(wishes, self.points(stage));
            }
        }
        Ok(())
    }
    /// The compositor does not ask for the next picture.
    fn is_unseen(&self) -> bool {
        let is_late = |(_, since): &(Proxy, Instant)| since.elapsed() >= UNSEEN;
        self.view.is_hidden || self.callback.as_ref().is_some_and(is_late)
    }
    /// How long nothing has to be done, whatever comes.
    fn time_to_sleep(&self) -> Option<Duration> {
        let keys = self.seat.as_ref().and_then(Seat::next);
        let frame = self.due.left().map(|left| match &self.callback {
            Some((_, since)) if !self.view.is_hidden => {
                left.max(UNSEEN.saturating_sub(since.elapsed()))
            }
            _ => left,
        });
        keys.into_iter().chain(frame).min()
    }
    fn take_input(&mut self, stage: &Stage, is_unseen: bool) -> egui::RawInput {
        let (own, zoom) = (self.view.scale(), stage.ctx().zoom_factor());
        let screen = self.screens.iter().find(|screen| screen.is_ours);
        let screen = screen.filter(|screen| screen.size[0] > 0);
        let viewport = ViewportInfo {
            fullscreen: Some(self.view.is_full),
            maximized: Some(self.view.is_large),
            minimized: Some(false),
            occluded: Some(is_unseen),
            monitor_size: screen.map(|screen| {
                let [wide, high] = screen.size.map(|side| side as f32 / (own * zoom));
                egui::vec2(wide, high)
            }),
            monitor_refresh_rate: screen.map(|screen| screen.rate as f32 / 1000.0),
            ..ViewportInfo::default()
        };
        self.input.take(self.view.pixels(), own, zoom, viewport)
    }
    fn show(&mut self, stage: &mut Stage, egl: &Egl, canvas: &Canvas) -> Result<(), Failed> {
        let pixels = self.view.pixels();
        canvas.resize(pixels);
        let input = self.take_input(stage, false);
        let wishes = stage.show(input, pixels);
        let points = self.points(stage);
        // All this belongs to the picture, which goes with the swap.
        let link = &self.link;
        let code = wl_surface::ask::frame;
        let callback = link.make(self.surface, code, &[new()], Kind::wl_callback);
        if let Some((old, _)) = self.callback.replace((callback, Instant::now())) {
            link.end(old, None);
        }
        match self.viewport {
            Some(viewport) => {
                let sides = self.view.size.map(number);
                link.ask(viewport, wp_viewport::ask::set_destination, &sides);
            }
            None => {
                let scale = number((self.view.scale / 120).cast_signed());
                if link.version(self.surface) >= 3 {
                    link.ask(self.surface, wl_surface::ask::set_buffer_scale, &[scale]);
                }
            }
        }
        self.show_frame(stage.ctx());
        egl.swap().map_err(|lost| Failed::Lost(lost.0))?;
        self.grant(wishes, points);
        Ok(())
    }
    /// Our frame as the window stands now. It is seen with the window's next picture.
    fn show_frame(&mut self, ctx: &egui::Context) {
        let bar = self.bar();
        let Some(frame) = &mut self.frame else { return };
        let [wide, high] = self.view.size;
        let look = frame::Look {
            size: self.view.size,
            scale: self.view.scale(),
            is_active: self.input.is_focused(),
            is_large: self.view.is_large,
            can_large: self.can[0],
            can_small: self.can[1],
        };
        frame.show(&self.link, (bar > 0).then_some(look), ctx);
        let part = [0, -bar, wide, high + bar];
        if std::mem::replace(&mut self.told, part) != part {
            let code = xdg_surface::ask::set_window_geometry;
            self.link.ask(self.shape, code, &part.map(number));
        }
    }
    /// Does what the app asks for. `points`: pixels in a point of the app's.
    fn grant(&mut self, wishes: Wishes, points: f32) {
        self.is_over |= wishes.closes();
        let (link, top) = (&self.link, self.top);
        for command in wishes.commands {
            match command {
                ViewportCommand::Fullscreen(true) => {
                    link.ask(top, xdg_toplevel::ask::set_fullscreen, &[object(None)]);
                }
                ViewportCommand::Fullscreen(false) => {
                    link.ask(top, xdg_toplevel::ask::unset_fullscreen, &[]);
                }
                ViewportCommand::Maximized(true) => {
                    link.ask(top, xdg_toplevel::ask::set_maximized, &[]);
                }
                ViewportCommand::Maximized(false) => {
                    link.ask(top, xdg_toplevel::ask::unset_maximized, &[]);
                }
                ViewportCommand::Minimized(true) => {
                    link.ask(top, xdg_toplevel::ask::set_minimized, &[]);
                }
                ViewportCommand::RequestUserAttention(how)
                    if how != egui::UserAttentionType::Reset =>
                {
                    self.ask_for_attention();
                }
                _ => {}
            }
        }
        let link = &self.link;
        let Some(seat) = &mut self.seat else { return };
        if let Some(pointer) = &mut seat.pointer {
            let is_here = pointer.at.is_some_and(|(over, _)| over == self.surface);
            if is_here {
                let icon = wishes.output.cursor_icon;
                (pointer.cursor).look(link, pointer.proxy, icon, self.view.scale());
            }
        }
        if let Some(words) = &mut seat.words {
            let scale = points / self.view.scale();
            words.want(link, wishes.output.ime, scale, &mut self.input);
        }
        for command in wishes.output.commands {
            let Some(share) = &mut self.share else { break };
            match command {
                OutputCommand::CopyText(text) => share.copy(link, seat.serial, text),
                OutputCommand::TextSelectionSettled(text) => share.select(link, seat.serial, text),
                _ => {}
            }
        }
    }

    // -----------------------------------------------------------------------------------------------------------------
    // What the compositor says

    fn listen(&mut self) {
        while let Some(mut told) = self.link.next() {
            self.hear(&mut told);
        }
    }
    fn hear(&mut self, told: &mut Told) {
        match told.kind {
            Kind::wl_registry => self.hear_registry(told),
            Kind::xdg_wm_base => {
                self.link
                    .ask(told.who, xdg_wm_base::ask::pong, &[size(told.size())]);
            }
            Kind::xdg_toplevel => self.hear_top(told),
            Kind::xdg_surface => {
                let serial = told.size();
                let with = [size(serial)];
                self.link
                    .ask(self.shape, xdg_surface::ask::ack_configure, &with);
                self.place();
            }
            Kind::zxdg_toplevel_decoration_v1 => {
                let is_ours = told.size() == 1;
                self.frame_it(is_ours);
            }
            Kind::wl_buffer => self.link.end(told.who, Some(wl_buffer::ask::destroy)),
            Kind::wl_callback => {
                if self
                    .callback
                    .take_if(|(proxy, _)| *proxy == told.who)
                    .is_some()
                {
                    self.link.end(told.who, None);
                }
            }
            Kind::wl_surface => self.hear_surface(told),
            Kind::wp_fractional_scale_v1 => self.rescale(told.size()),
            Kind::wl_output => self.hear_screen(told),
            Kind::wl_seat if told.code == wl_seat::tell::capabilities => {
                let what = told.size();
                let (shapes, shared, all) = (
                    self.thing(Kind::wp_cursor_shape_manager_v1),
                    self.thing(Kind::wl_shm),
                    self.thing(Kind::wl_compositor),
                );
                let link = &self.link;
                let cursor = |pointer: Proxy| {
                    let shapes = shapes.map(|shapes| {
                        let code = wp_cursor_shape_manager_v1::ask::get_pointer;
                        let kind = Kind::wp_cursor_shape_device_v1;
                        link.make(shapes, code, &[new(), object(pointer)], kind)
                    });
                    let ours = shared.zip(all).filter(|_| shapes.is_none());
                    let ours = ours.map(|(shared, all)| {
                        let code = wl_compositor::ask::create_surface;
                        (link.make(all, code, &[new()], Kind::wl_surface), shared)
                    });
                    Cursor::new(shapes, ours)
                };
                let seat = self.seat.as_mut().filter(|seat| seat.proxy() == told.who);
                if let Some(seat) = seat {
                    seat.has(link, what, cursor);
                }
            }
            Kind::wl_pointer => {
                let Some(seat) = &mut self.seat else { return };
                let scale = self.view.scale();
                if let Some(deed) = seat.hear_pointer(&self.link, told, scale, &mut self.input) {
                    self.point(&deed);
                }
            }
            Kind::wl_keyboard => {
                let (link, share) = (&self.link, &self.share);
                let mut pasted = || share.as_ref()?.paste(link);
                if let Some(seat) = &mut self.seat {
                    seat.hear_keys(told, self.surface, &mut self.input, &mut pasted);
                }
            }
            Kind::wl_touch => {
                let scale = self.view.scale();
                if let Some(seat) = &mut self.seat {
                    seat.hear_touch(told, self.surface, scale, &mut self.input);
                }
            }
            Kind::zwp_text_input_v3 => {
                let words = self.seat.as_mut().and_then(|seat| seat.words.as_mut());
                if let Some(words) = words {
                    // (Where it is written is told with the next frame.)
                    words.hear(&self.link, told, 1.0, &mut self.input);
                }
            }
            Kind::xdg_activation_token_v1 => {
                let token = told.text();
                let code = xdg_activation_token_v1::ask::destroy;
                self.link.end(told.who, Some(code));
                self.come_forward(token);
            }
            _ => {
                if let Some(share) = &mut self.share {
                    let files = share.hear(&self.link, told);
                    if !files.is_empty() {
                        self.input.drop_in(files);
                    }
                }
            }
        }
    }
    fn hear_registry(&mut self, told: &mut Told) {
        if told.code == wl_registry::tell::global_remove {
            let name = told.size();
            let gone = self.things.iter().position(|(known, ..)| *known == name);
            if let Some((_, kind, proxy)) = gone.map(|at| self.things.swap_remove(at)) {
                if kind == Kind::wl_output {
                    self.screens.retain(|screen| screen.proxy != proxy);
                    let is_new = self.link.version(proxy) >= 3;
                    let code = is_new.then_some(wl_output::ask::release);
                    self.link.end(proxy, code);
                }
            }
        } else if let Some(thing) = found(&self.link, self.registry, told) {
            // (Another screen. A second seat, or the like, is nothing to a window that is there already.)
            if thing.1 == Kind::wl_output {
                self.screens.push(Screen::new(thing.2));
                self.things.push(thing);
            }
        }
    }
    fn hear_top(&mut self, told: &mut Told) {
        match told.code {
            xdg_toplevel::tell::configure => {
                self.asked.size = [told.number(), told.number()];
                let states = told.numbers();
                let is = |state| states.contains(&state);
                // (On two sides of the screen it is not as large as it is loose, either.)
                self.asked.is_large = is(1) || (5..=8).any(is);
                self.asked.is_full = is(2);
                self.asked.is_hidden = is(9);
            }
            xdg_toplevel::tell::configure_bounds => {
                self.asked.most = [told.number(), told.number()];
            }
            xdg_toplevel::tell::wm_capabilities => {
                let can = told.numbers();
                self.can = [2, 4].map(|what| can.contains(&what));
            }
            xdg_toplevel::tell::close => self.is_over = true,
            _ => {}
        }
    }
    /// What was asked for is all.
    fn place(&mut self) {
        let bar = self.bar();
        let asked = &self.asked;
        let was_loose = !self.view.is_large && !self.view.is_full;
        if was_loose && self.is_placed {
            self.view.loose = self.view.size;
        }
        let sides = [(0, 0), (1, bar)].map(|(at, bar)| {
            let (loose, most) = (self.view.loose[at], asked.most[at] - bar);
            match asked.size[at] {
                // As we like it, as far as there is room.
                ..=0 if most > 0 => loose.min(most),
                ..=0 => loose,
                side => (side - bar).max(1),
            }
        });
        self.view.size = sides;
        (self.view.is_large, self.view.is_full) = (asked.is_large, asked.is_full);
        self.view.is_hidden = asked.is_hidden;
        self.is_placed = true;
        self.redraw();
    }
    /// The next picture does not wait for the last one.
    fn redraw(&mut self) {
        if let Some((callback, _)) = self.callback.take() {
            self.link.end(callback, None);
        }
        self.due.now();
    }
    fn rescale(&mut self, scale: u32) {
        let scale = scale.clamp(60, 1200);
        if self.view.scale != scale {
            self.view.scale = scale;
            self.redraw();
        }
    }
    fn hear_surface(&mut self, told: &mut Told) {
        if told.who != self.surface {
            return;
        }
        match told.code {
            wl_surface::tell::enter | wl_surface::tell::leave => {
                let screen = told.object();
                let is_ours = told.code == wl_surface::tell::enter;
                for known in &mut self.screens {
                    if Some(known.proxy) == screen {
                        known.is_ours = is_ours;
                    }
                }
                self.scale_of_screens();
            }
            wl_surface::tell::preferred_buffer_scale if !self.has_parts => {
                self.rescale(told.size().clamp(1, 10) * 120);
            }
            _ => {}
        }
    }
    /// Of an older compositor, which says nothing of the window itself: the finest of its screens.
    fn scale_of_screens(&mut self) {
        if !self.has_parts && self.link.version(self.surface) < 6 {
            let ours = self.screens.iter().filter(|screen| screen.is_ours);
            if let Some(scale) = ours.map(|screen| screen.scale).max() {
                self.rescale(scale.clamp(1, 10).cast_unsigned() * 120);
            }
        }
    }
    fn hear_screen(&mut self, told: &mut Told) {
        let Some(screen) = self.screens.iter_mut().find(|s| s.proxy == told.who) else {
            return;
        };
        match told.code {
            wl_output::tell::mode => {
                let is_current = told.size() & 1 != 0;
                let (wide, high, rate) = (told.number(), told.number(), told.number());
                if is_current {
                    (screen.size, screen.rate) = ([wide, high], rate);
                }
            }
            wl_output::tell::scale => screen.scale = told.number(),
            wl_output::tell::done => self.scale_of_screens(),
            _ => {}
        }
    }
    fn point(&mut self, deed: &Deed) {
        let scale = self.view.scale();
        let pixels = |at: &[f32; 2]| at.map(|side| side * scale);
        match deed {
            Deed::Point(over, at) if *over == self.surface => self.input.point(pixels(at)),
            Deed::Press(over, _, button, is_down) if *over == self.surface => {
                self.input.button(*button, *is_down);
                if *button == PointerButton::Middle && *is_down {
                    let share = self.share.as_ref();
                    let selected = share.and_then(|share| share.paste_selected(&self.link));
                    self.input.paste_there(selected);
                }
            }
            Deed::Leave(over) if *over == self.surface => self.input.leave(),
            // The rest is on our frame.
            Deed::Point(over, at) => self.point_at_frame(Some((*over, *at))),
            Deed::Leave(_) => self.point_at_frame(None),
            Deed::Press(over, at, button, is_down) => {
                let frame = self.frame.as_mut();
                let act = frame.and_then(|frame| frame.press(*over, *at, *button, *is_down));
                if let Some(act) = act {
                    self.act(act);
                }
            }
        }
    }
    fn point_at_frame(&mut self, over: Option<(Proxy, [f32; 2])>) {
        let Some(frame) = &mut self.frame else { return };
        let (icon, is_new) = frame.point(over);
        let pointer = self.seat.as_mut().and_then(|seat| seat.pointer.as_mut());
        if let Some(pointer) = pointer.filter(|_| over.is_some()) {
            (pointer.cursor).look(&self.link, pointer.proxy, icon, self.view.scale());
        }
        if is_new {
            self.due.now();
        }
    }
    fn act(&mut self, act: Act) {
        let (link, top) = (&self.link, self.top);
        let Some(seat) = &self.seat else { return };
        let hand = [object(seat.proxy()), size(seat.serial)];
        match act {
            Act::Move => link.ask(top, xdg_toplevel::ask::r#move, &hand),
            Act::Resize(edge) => {
                let with = [hand[0], hand[1], size(edge)];
                link.ask(top, xdg_toplevel::ask::resize, &with);
            }
            Act::Menu([x, y]) => {
                let with = [hand[0], hand[1], number(x), number(y)];
                link.ask(top, xdg_toplevel::ask::show_window_menu, &with);
            }
            Act::Large if self.view.is_large => {
                link.ask(top, xdg_toplevel::ask::unset_maximized, &[]);
            }
            Act::Large => link.ask(top, xdg_toplevel::ask::set_maximized, &[]),
            Act::Small => link.ask(top, xdg_toplevel::ask::set_minimized, &[]),
            Act::Close => self.is_over = true,
        }
    }
    fn hold_keys(&mut self) {
        let (link, share) = (&self.link, &self.share);
        let mut pasted = || share.as_ref()?.paste(link);
        if let Some(seat) = &mut self.seat {
            seat.again(&mut self.input, &mut pasted);
        }
    }

    /// Whoever started this gave a word that lets the window come before the others.
    fn come_forward(&self, token: Option<String>) {
        let token = token.and_then(|token| CString::new(token).ok());
        let manager = self.thing(Kind::xdg_activation_v1);
        if let Some((manager, token)) = manager.zip(token.filter(|token| !token.is_empty())) {
            let with = [text(&token), object(self.surface)];
            self.link
                .ask(manager, xdg_activation_v1::ask::activate, &with);
        }
    }
    /// The same without anybody's word: a compositor shows that this window would like to be looked at.
    fn ask_for_attention(&self) {
        if let Some(manager) = self.thing(Kind::xdg_activation_v1) {
            let code = xdg_activation_v1::ask::get_activation_token;
            let kind = Kind::xdg_activation_token_v1;
            let token = self.link.make(manager, code, &[new()], kind);
            let code = xdg_activation_token_v1::ask::set_surface;
            self.link.ask(token, code, &[object(self.surface)]);
            self.link
                .ask(token, xdg_activation_token_v1::ask::commit, &[]);
        }
    }
}
impl Screen {
    fn new(proxy: Proxy) -> Self {
        Self {
            proxy,
            size: [0; 2],
            rate: 0,
            scale: 1,
            is_ours: false,
        }
    }
}
/// Something the compositor has, if it is wanted.
fn found(link: &Link, registry: Proxy, told: &mut Told) -> Option<(u32, Kind, Proxy)> {
    if told.kind != Kind::wl_registry || told.code != wl_registry::tell::global {
        return None;
    }
    let (name, what, version) = (told.size(), told.text()?, told.size());
    let kind = WANTED
        .into_iter()
        .find(|kind| format!("{kind:?}") == what)?;
    Some((name, kind, link.bind(registry, name, kind, version)))
}

/// The functions of `<wayland-egl-core.h>` that are used here.
struct Api {
    make: unsafe extern "C" fn(*mut c_void, c_int, c_int) -> Option<NonNull<c_void>>,
    end: unsafe extern "C" fn(*mut c_void),
    resize: unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int, c_int),
}
/// What OpenGL draws into, for a surface.
struct Canvas {
    api: &'static Api,
    window: NonNull<c_void>,
    size: std::cell::Cell<[u32; 2]>,
}
impl Canvas {
    fn new(surface: Proxy, size: [u32; 2]) -> Result<Self, String> {
        static API: OnceLock<Result<Api, String>> = OnceLock::new();
        // SAFETY: a library of the system; each function is taken for what its header says it is.
        let load = || unsafe {
            let library = Library::open("libwayland-egl.so.1")?;
            Ok(Api {
                make: library.get("wl_egl_window_create")?,
                end: library.get("wl_egl_window_destroy")?,
                resize: library.get("wl_egl_window_resize")?,
            })
        };
        let api = API.get_or_init(load).as_ref().map_err(String::clone)?;
        let [wide, high] = size.map(u32::cast_signed);
        // SAFETY: a surface of this compositor.
        let window = unsafe { (api.make)(surface.as_ptr(), wide, high) };
        Ok(Self {
            api,
            window: window.ok_or("no room for a picture")?,
            size: size.into(),
        })
    }
    fn resize(&self, size: [u32; 2]) {
        if self.size.replace(size) != size {
            let [wide, high] = size.map(u32::cast_signed);
            // SAFETY: its own.
            unsafe { (self.api.resize)(self.window.as_ptr(), wide, high, 0, 0) };
        }
    }
}
impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: nothing draws into it any more.
        unsafe { (self.api.end)(self.window.as_ptr()) };
    }
}
