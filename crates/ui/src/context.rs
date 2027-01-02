//! Everything there is of an interface: the input, what is kept, and what is drawn. All that is shown is made between
//! the beginning and the end of a frame; and whoever works elsewhere asks for the next one here.

use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Duration;

use crate::controls::{Control, Controls, Doing, Hits};
use crate::draw::Drawer;
use crate::input::{Key, Modifiers, RawInput};
use crate::layers::{GraphicLayers, Leaving};
use crate::math::{remap_clamp, Align, Pos2, Rangef, Rect, Vec2};
use crate::memory::{AreaState, IdTypeMap, Memory, Options};
use crate::names::{Id, LayerId};
use crate::output::{
    CursorIcon, FullOutput, LogicOutput, OutputCommand, PlatformOutput, ScreenshotCallback,
    ViewportCommand,
};
use crate::painter::Painter;
use crate::picture::{ImageData, TextureHandle, TextureId, TextureManager, TextureOptions};
use crate::quick::Map;
use crate::response::{Flags, Response};
use crate::shape::{ClippedShape, Drawing, Shape, Stamp};
use crate::state::InputState;
use crate::style::{ScrollAnimation, Style};
use crate::text::{FontDefinitions, Fonts, Others};
use crate::ui::{Ui, UiBuilder};

/// Somebody wants a frame.
#[derive(Clone, Copy, Debug)]
pub struct RequestRepaintInfo {
    pub delay: Duration,
}
type Wake = Box<dyn Fn(RequestRepaintInfo) + Send + Sync>;
type AtEnd = Arc<dyn Fn(&mut Ui) + Send + Sync>;

/// When there is to be a frame again.
struct Next {
    /// Since the last one began.
    delay: Duration,
    /// One more after this one: what was asked for in the midst of a frame may have come too late for it.
    one_more: bool,
    /// The last frame asked for this one.
    follows: bool,
    wake: Option<Wake>,
}
impl Next {
    fn ask(&mut self, delay: Duration) {
        self.one_more |= delay.is_zero();
        if delay < self.delay {
            self.delay = delay;
            if let Some(wake) = &self.wake {
                wake(RequestRepaintInfo { delay });
            }
        }
    }
    fn begin(&mut self) {
        self.follows = self.delay.is_zero();
        self.delay = Duration::MAX;
        if std::mem::take(&mut self.one_more) {
            self.delay = Duration::ZERO;
            if let Some(wake) = &self.wake {
                wake(RequestRepaintInfo {
                    delay: Duration::ZERO,
                });
            }
        }
    }
}
/// Something that goes from one number to another in a while.
#[derive(Clone, Copy)]
struct Going {
    from: f32,
    to: f32,
    since: f64,
}
/// A switch: how far it has come, and when it was asked last.
#[derive(Clone, Copy)]
struct Turning {
    now: f32,
    asked: f64,
}
/// Where somebody wants to have scrolled to.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ScrollTarget {
    pub range: Rangef,
    pub align: Option<Align>,
    pub how: ScrollAnimation,
}
/// What only this frame is about.
#[derive(Default)]
pub(crate) struct Now {
    /// Across, and down.
    pub scroll_to: [Option<ScrollTarget>; 2],
    pub scroll_by: Vec2,
    pub scroll_how: ScrollAnimation,
    /// What had to be measured is measured now: make it once more before anybody sees it.
    again: bool,
    /// What lies over the page in this frame and goes away softly once it does not.
    pub over: Vec<LayerId>,
}

#[derive(Default)]
struct Inner {
    input: InputState,
    memory: Memory,
    graphics: GraphicLayers,
    leaving: Leaving,
    output: PlatformOutput,
    commands: Vec<ViewportCommand>,
    definitions: FontDefinitions,
    others: Option<Others>,
    fonts: Option<Fonts>,
    drawer: Drawer,
    /// By name and how many pixels a point has; and the last frame somebody asked for it.
    stamps: Map<(Id, u32), (Arc<Stamp>, u64)>,
    textures: Arc<Mutex<TextureManager>>,
    /// Of this frame, and of the last one.
    controls: [Controls; 2],
    doing: Doing,
    now: Now,
    next: Next,
    zoom: Option<f32>,
    going: Map<Id, Going>,
    turning: Map<Id, Turning>,
    passes: u64,
    frames: u64,
    at_end: Vec<AtEnd>,
    /// The screen of this frame, once somebody has put something on it.
    root: Option<Ui>,
}
impl Default for Next {
    fn default() -> Self {
        Self {
            delay: Duration::MAX,
            one_more: true,
            follows: false,
            wake: None,
        }
    }
}
/// How often a frame is made again at most.
const MOST_PASSES: usize = 2;

impl Inner {
    fn begin(&mut self, mut input: RawInput) {
        self.next.begin();
        if let Some(zoom) = self.zoom.take() {
            // The screen is as large as before, but not in points.
            let by = self.memory.options.zoom_factor / zoom;
            self.memory.options.zoom_factor = zoom;
            let screen = match input.screen_rect {
                Some(screen) if self.passes == 0 => screen,
                _ => self.input.viewport_rect(),
            };
            input.screen_rect = Some(screen * by);
        }
        let native = input.viewport.native_pixels_per_point;
        let scale = self.memory.options.zoom_factor * native.unwrap_or(1.);
        self.memory.begin(&input.events);
        let options = self.memory.options.input_options;
        self.input.begin(input, self.next.follows, scale, options);
        self.controls[0].clear();
        self.now = Now::default();
        let most = self.memory.options.picture_bytes_a_frame;
        if self.textures().go_on(most) {
            self.next.ask(Duration::ZERO);
        }

        let areas = self.memory.areas();
        let takes_pointer =
            |layer: &&LayerId| areas.get(**layer).is_none_or(|area| area.interactable);
        let layers: Vec<_> = areas
            .order()
            .iter()
            .filter(takes_pointer)
            .copied()
            .collect();
        let last = &self.controls[1];
        let hits = match self.input.pointer.interact_pos() {
            Some(pos) => Hits::find(last, &layers, pos),
            None => Hits::default(),
        };
        self.doing = self
            .doing
            .next(last, &hits, &self.input, &mut self.memory.pressed);

        let screen = self.input.content_rect();
        let state = AreaState {
            at: screen.min,
            size: screen.size(),
            interactable: true,
            since: None,
        };
        self.memory.areas_mut().set(LayerId::background(), state);
        let side = self.input.max_texture_side;
        self.fonts().begin(side, scale);
        if let Some(delay) = self.input.wants_frame_after() {
            self.next.ask(delay);
        }
    }
    fn fonts(&mut self) -> &mut Fonts {
        let (definitions, others, input) = (&self.definitions, &self.others, &self.input);
        self.fonts.get_or_insert_with(|| {
            let side = input.max_texture_side;
            let mut fonts = Fonts::new(side, definitions.clone()).with_others(others.clone());
            fonts.begin(side, input.pixels_per_point);
            fonts
        })
    }
    fn textures(&self) -> std::sync::MutexGuard<'_, TextureManager> {
        self.textures.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn end(&mut self) -> FullOutput {
        let now = self.passes;
        self.stamps.retain(|_, (_, last)| *last == now);
        self.passes += 1;
        self.memory.end(&self.controls[0]);
        let changes = self.fonts.as_mut().map(Fonts::take_changes);
        for (id, change) in changes.into_iter().flatten() {
            if let Some(change) = change {
                self.textures().set(id, change);
            }
        }
        let textures_delta = self.textures().take_delta();
        let mut platform_output = std::mem::take(&mut self.output);
        platform_output.num_completed_passes = 1;
        if let Some(ime) = &mut platform_output.ime {
            ime.should_interrupt_composition |= self.memory.breaks_writing;
        }
        let over = std::mem::take(&mut self.now.over);
        let (time, long) = (self.input.time, self.memory.options.style.animation_time);
        if self.leaving.end(&over, &mut self.graphics, time, long) {
            self.next.ask(Duration::ZERO);
        }
        let shapes = self.graphics.take(self.memory.areas().order());
        self.controls.swap(0, 1);
        FullOutput {
            platform_output,
            textures_delta,
            shapes,
            pixels_per_point: self.input.pixels_per_point,
            commands: std::mem::take(&mut self.commands),
            repaint_delay: self.next.delay,
        }
    }
    /// What a control is told about itself.
    fn answer(&mut self, its: &Control) -> (Flags, Option<Pos2>) {
        let id = its.id;
        let (doing, input) = (&self.doing, &self.input);
        let is = |other: Option<Id>| other == Some(id);
        let can_click = its.enabled && its.sense.senses_click();
        let is_clicked = is(doing.clicked);
        let is_let_go = input.pointer.any_released();
        let mut flags = Flags {
            enabled: its.enabled,
            under_pointer: doing.under.contains(&id),
            hovered: its.enabled && doing.hovered.contains(&id),
            clicked: can_click && is_clicked && input.pointer.any_click(),
            chosen: can_click
                && self.memory.has_focus(id)
                && (input.key_pressed(Key::Space) || input.key_pressed(Key::Enter)),
            long_touched: can_click && is(doing.long_touched),
            drag_started: its.enabled && is(doing.drag_started),
            dragged: its.enabled && is(doing.dragged) && !is_let_go,
            drag_stopped: its.enabled && is(doing.drag_stopped),
            held: (is(self.memory.pressed.click) || is(self.memory.pressed.drag)) && !is_let_go,
            changed: false,
        };
        let is_busy = flags.held || flags.long_touched || is_clicked || flags.drag_stopped;
        if input.pointer.any_down() && !is_busy {
            // The pointer holds something else.
            flags.hovered = false;
        }
        let pointer = input.pointer.interact_pos().filter(|_| is_busy);
        if input.pointer.any_click() && !flags.hovered {
            self.memory.surrender_focus(id);
        }
        (flags, pointer)
    }
}

/// (All of them are the same one.)
#[derive(Clone, Default)]
pub struct Context(Arc<RwLock<Inner>>);
impl std::fmt::Debug for Context {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Context")
    }
}
impl PartialEq for Context {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Context {
    fn look(&self) -> RwLockReadGuard<'_, Inner> {
        self.0.read().unwrap_or_else(PoisonError::into_inner)
    }
    fn change(&self) -> RwLockWriteGuard<'_, Inner> {
        self.0.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// A frame: `ui` makes the screen. (Twice, if something had to be measured first.)
    pub fn run_ui(&self, input: RawInput, mut ui: impl FnMut(&mut Ui)) -> FullOutput {
        self.begin(input.clone());
        self.root(&mut ui);
        let mut output = self.end();
        while self.wants_again() && output.platform_output.num_completed_passes < MOST_PASSES {
            // The same frame once more: what happened in it was seen already.
            let mut same = RawInput {
                events: Vec::new(),
                dropped_files: Vec::new(),
                screen_rect: None,
                ..input.clone()
            };
            same.viewport.wants_to_close = false;
            self.begin(same);
            self.root(&mut ui);
            let again = self.end();
            output.platform_output.append(again.platform_output);
            output.textures_delta.append(again.textures_delta);
            output.shapes = again.shapes;
            output.pixels_per_point = again.pixels_per_point;
            output.commands.extend(again.commands);
            output.repaint_delay = output.repaint_delay.min(again.repaint_delay);
        }
        self.change().frames += 1;
        output
    }
    fn begin(&self, input: RawInput) {
        self.change().begin(input);
    }
    fn wants_again(&self) -> bool {
        self.look().now.again
    }
    /// The screen itself; it is there once in a frame, and goes at its end.
    fn root(&self, make: &mut dyn FnMut(&mut Ui)) {
        let mut ui = self.take_root();
        make(&mut ui);
        self.change().root = Some(ui);
    }
    fn take_root(&self) -> Ui {
        let known = self.change().root.take();
        known.unwrap_or_else(|| {
            let builder = UiBuilder::new().max_rect(self.input(InputState::viewport_rect));
            Ui::new(
                self.clone(),
                Id::unique("screen"),
                LayerId::background(),
                builder,
            )
        })
    }
    fn end(&self) -> FullOutput {
        let at_end = self.look().at_end.clone();
        for look in at_end {
            self.root(&mut |ui| look(ui));
        }
        crate::marked::end(self);
        // (It says how large it was when it goes.)
        let root = self.change().root.take();
        drop(root);
        self.keys();
        self.change().end()
    }
    /// What every window does: Ctrl with +, - and 0 makes everything larger and smaller, and with Q it closes.
    fn keys(&self) {
        let pressed = |key| self.input_mut(|input| input.consume_key(Modifiers::COMMAND, key));
        let zoom = |by: f32| {
            let to = (self.zoom_factor() + by).clamp(0.2, 5.);
            self.set_zoom_factor((to * 10.).round() / 10.);
        };
        if pressed(Key::Num0) {
            self.set_zoom_factor(1.);
        } else {
            if pressed(Key::Plus) || pressed(Key::Equals) {
                zoom(0.1);
            }
            if pressed(Key::Minus) {
                zoom(-0.1);
            }
        }
        if pressed(Key::Q) {
            self.send_viewport_cmd(ViewportCommand::Close);
        }
    }
    /// A frame that nobody sees: `logic` only thinks. The input stays for one that is seen.
    pub fn run_logic(&self, input: &RawInput, logic: impl FnOnce(&Self)) -> LogicOutput {
        {
            let mut its = self.change();
            its.next.begin();
            its.input.raw.viewport.clone_from(&input.viewport);
            its.input.raw.focused = input.focused;
        }
        logic(self);
        let mut its = self.change();
        LogicOutput {
            platform_output: std::mem::take(&mut its.output),
            commands: std::mem::take(&mut its.commands),
        }
    }
    /// The frame that is being made has to be made again before anybody sees it: something was measured.
    pub fn request_discard(&self, why: &str) {
        let mut its = self.change();
        if !its.now.again {
            veylo_base::log::trace!("the frame is made again: {why}");
            its.now.again = true;
        }
    }

    pub fn input<R>(&self, look: impl FnOnce(&InputState) -> R) -> R {
        look(&self.look().input)
    }
    pub fn input_mut<R>(&self, change: impl FnOnce(&mut InputState) -> R) -> R {
        change(&mut self.change().input)
    }
    pub fn memory<R>(&self, look: impl FnOnce(&Memory) -> R) -> R {
        look(&self.look().memory)
    }
    pub fn memory_mut<R>(&self, change: impl FnOnce(&mut Memory) -> R) -> R {
        change(&mut self.change().memory)
    }
    pub fn data<R>(&self, look: impl FnOnce(&IdTypeMap) -> R) -> R {
        look(&self.look().memory.data)
    }
    pub fn data_mut<R>(&self, change: impl FnOnce(&mut IdTypeMap) -> R) -> R {
        change(&mut self.change().memory.data)
    }
    pub fn options_mut<R>(&self, change: impl FnOnce(&mut Options) -> R) -> R {
        change(&mut self.change().memory.options)
    }
    pub fn graphics<R>(&self, look: impl FnOnce(&GraphicLayers) -> R) -> R {
        look(&self.look().graphics)
    }
    pub fn graphics_mut<R>(&self, change: impl FnOnce(&mut GraphicLayers) -> R) -> R {
        change(&mut self.change().graphics)
    }
    pub fn output_mut<R>(&self, change: impl FnOnce(&mut PlatformOutput) -> R) -> R {
        change(&mut self.change().output)
    }
    pub(crate) fn now<R>(&self, change: impl FnOnce(&mut Now) -> R) -> R {
        change(&mut self.change().now)
    }
    pub fn fonts<R>(&self, look: impl FnOnce(&Fonts) -> R) -> R {
        look(self.change().fonts())
    }
    pub fn fonts_mut<R>(&self, change: impl FnOnce(&mut Fonts) -> R) -> R {
        change(self.change().fonts())
    }
    /// The typefaces, from the next text on.
    pub fn set_fonts(&self, definitions: FontDefinitions) {
        let mut its = self.change();
        its.definitions = definitions;
        its.fonts = None;
    }
    /// Every text is set anew, and every letter drawn. (For measuring how long that takes.)
    pub fn forget_letters(&self) {
        let mut its = self.change();
        let known = its.fonts().letters_drawn();
        its.fonts = None;
        // (Which ones there were is known all the same.)
        drop(its.fonts().letters_ahead(&known));
    }
    /// The typefaces of the system, for letters that these do not have.
    pub fn set_other_fonts(&self, others: Others) {
        let mut its = self.change();
        its.others = Some(others);
        its.fonts = None;
    }

    pub fn global_style(&self) -> Arc<Style> {
        self.look().memory.options.style.clone()
    }
    pub fn all_styles_mut(&self, change: impl FnOnce(&mut Style)) {
        change(Arc::make_mut(&mut self.change().memory.options.style));
    }
    pub fn pixels_per_point(&self) -> f32 {
        self.input(|input| input.pixels_per_point)
    }
    pub fn native_pixels_per_point(&self) -> Option<f32> {
        self.input(|input| input.viewport().native_pixels_per_point)
    }
    pub fn zoom_factor(&self) -> f32 {
        self.look().memory.options.zoom_factor
    }
    /// From the next frame on.
    pub fn set_zoom_factor(&self, zoom: f32) {
        let mut its = self.change();
        if its.memory.options.zoom_factor != zoom {
            its.zoom = Some(zoom);
            its.next.ask(Duration::ZERO);
        }
    }
    /// The whole window.
    pub fn viewport_rect(&self) -> Rect {
        self.input(InputState::viewport_rect)
    }
    /// What the system does not cover of it.
    pub fn content_rect(&self) -> Rect {
        self.input(InputState::content_rect)
    }
    pub fn pointer_latest_pos(&self) -> Option<Pos2> {
        self.input(|input| input.pointer.latest_pos())
    }

    /// There is something new to be seen.
    pub fn request_repaint(&self) {
        self.request_repaint_after(Duration::ZERO);
    }
    pub fn request_repaint_after(&self, delay: Duration) {
        self.change().next.ask(delay);
    }
    pub fn request_repaint_after_secs(&self, seconds: f32) {
        if let Ok(delay) = Duration::try_from_secs_f32(seconds) {
            self.request_repaint_after(delay);
        }
    }
    /// Is told whenever somebody wants a frame sooner than anybody before.
    pub fn set_request_repaint_callback(
        &self,
        wake: impl Fn(RequestRepaintInfo) + Send + Sync + 'static,
    ) {
        self.change().next.wake = Some(Box::new(wake));
    }
    /// How many frames there were; and how many with those that were made again.
    pub fn cumulative_frame_nr(&self) -> u64 {
        self.look().frames
    }
    pub fn cumulative_pass_nr(&self) -> u64 {
        self.look().passes
    }
    /// Is asked at the end of every frame.
    pub fn on_end_pass(&self, _name: &'static str, look: AtEnd) {
        self.change().at_end.push(look);
    }

    /// A picture, which is there with the next frame.
    pub fn load_texture(
        &self,
        name: impl Into<String>,
        image: impl Into<ImageData>,
        options: TextureOptions,
    ) -> TextureHandle {
        self.load(name.into(), image.into(), options, TextureManager::add)
    }
    /// A picture that goes to the graphics bit by bit, so much with each frame ([`Options::picture_bytes_a_frame`]):
    /// nothing stands still while a large one comes, or many at once. It is not to be shown before it
    /// [is there](TextureHandle::is_here).
    pub fn load_texture_gently(
        &self,
        name: impl Into<String>,
        image: impl Into<ImageData>,
        options: TextureOptions,
    ) -> TextureHandle {
        self.load(
            name.into(),
            image.into(),
            options,
            TextureManager::add_gently,
        )
    }
    fn load(
        &self,
        name: String,
        image: ImageData,
        options: TextureOptions,
        add: fn(&mut TextureManager, String, ImageData, TextureOptions, bool) -> TextureId,
    ) -> TextureHandle {
        let (all, most) = {
            let its = self.look();
            (its.textures.clone(), its.input.max_texture_side)
        };
        let [wide, high] = image.resolution();
        debug_assert!(
            wide.max(high) <= most,
            "{name}: {wide} x {high} is larger than {most}"
        );
        let is_opaque = image.is_opaque();
        let id = {
            let mut all = all.lock().unwrap_or_else(PoisonError::into_inner);
            add(&mut all, name, image, options, is_opaque)
        };
        TextureHandle::new(all, id)
    }
    pub fn tex_manager(&self) -> Arc<Mutex<TextureManager>> {
        self.look().textures.clone()
    }
    /// What these shapes (lines and areas, white) look like, kept under this name for as long as it is asked for in
    /// every frame.
    pub fn stamp(&self, name: Id, shapes: impl FnOnce() -> Vec<Shape>) -> Arc<Stamp> {
        let (ppp, passes) = {
            let its = &mut *self.change();
            let (ppp, passes) = (its.input.pixels_per_point, its.passes);
            if let Some((stamp, last)) = its.stamps.get_mut(&(name, ppp.to_bits())) {
                *last = passes;
                return Arc::clone(stamp);
            }
            (ppp, passes)
        };
        let shapes = shapes();
        let mut its = self.change();
        let stamp = Arc::new(its.drawer.stamp(ppp, shapes));
        let known = (Arc::clone(&stamp), passes);
        its.stamps.insert((name, ppp.to_bits()), known);
        stamp
    }
    /// What whoever draws is given for a screen of these shapes, in place of what is in `to`. (Its letters are in
    /// their picture by then.)
    pub fn draw(&self, shapes: Vec<ClippedShape>, to: &mut Drawing) {
        let mut its = self.change();
        its.fonts();
        let Inner {
            drawer,
            fonts,
            input,
            ..
        } = &mut *its;
        if let Some(fonts) = fonts {
            drawer.all(fonts, input.viewport_rect(), shapes, to);
        }
    }

    pub fn send_viewport_cmd(&self, command: ViewportCommand) {
        let mut its = self.change();
        its.commands.push(command);
        its.next.ask(Duration::ZERO);
    }
    /// A picture of the window as it is after this frame.
    pub fn request_screenshot(&self, wants: impl FnOnce(Arc<crate::ColorImage>) + Send + 'static) {
        self.send_viewport_cmd(ViewportCommand::Screenshot(ScreenshotCallback::new(wants)));
    }
    pub fn set_cursor_icon(&self, cursor: CursorIcon) {
        self.output_mut(|output| output.cursor_icon = cursor);
    }
    pub fn copy_text(&self, text: String) {
        self.output_mut(|output| output.commands.push(OutputCommand::CopyText(text)));
    }
    pub fn layer_painter(&self, layer: LayerId) -> Painter {
        Painter::new(self.clone(), layer, self.content_rect())
    }

    /// From 0 to 1 while it is on, and back; `seconds` for the whole way.
    pub fn animate_bool_with_time(&self, id: Id, on: bool, seconds: f32) -> f32 {
        let mut its = self.change();
        let (time, frame) = (its.input.time, its.input.stable_dt);
        let to = if on { 1. } else { 0. };
        let turning = its.turning.entry(id).or_insert(Turning {
            now: to,
            asked: time,
        });
        // (However long nobody asked, it goes on from where it was.)
        let step = ((time - turning.asked) as f32).min(frame) / seconds;
        let now = turning.now + if on { step } else { -step };
        *turning = Turning {
            now: if now.is_finite() {
                now.clamp(0., 1.)
            } else {
                to
            },
            asked: time,
        };
        let now = turning.now;
        if now > 0. && now < 1. {
            its.next.ask(Duration::ZERO);
        }
        now
    }
    /// The same, faster or slower on its way; coming back it goes as it came.
    pub fn animate_bool_with_time_and_easing(
        &self,
        id: Id,
        on: bool,
        seconds: f32,
        how: fn(f32) -> f32,
    ) -> f32 {
        let now = self.animate_bool_with_time(id, on, seconds);
        if on {
            how(now)
        } else {
            1. - how(1. - now)
        }
    }
    /// To another number whenever it is another one.
    pub fn animate_value_with_time(&self, id: Id, to: f32, seconds: f32) -> f32 {
        let mut its = self.change();
        let (time, frame) = (its.input.time, its.input.predicted_dt);
        let still = Going {
            from: to,
            to,
            since: f64::NEG_INFINITY,
        };
        let going = its.going.entry(id).or_insert(still);
        if seconds == 0. {
            *going = still;
            return to;
        }
        // (What is drawn now is seen half a frame later.)
        let gone = (time - going.since) as f32 + 0.5 * frame;
        let now = remap_clamp(gone, 0.0..=seconds, going.from..=going.to);
        if going.to != to {
            *going = Going {
                from: now,
                to,
                since: time,
            };
        }
        if now != to {
            its.next.ask(Duration::ZERO);
        }
        now
    }

    pub(crate) fn add_control(&self, its: Control, can_have_focus: bool) -> Response {
        debug_assert!(!its.rect.any_nan(), "a control is somewhere");
        let mut inner = self.change();
        inner.controls[0].add(its);
        if can_have_focus {
            inner
                .memory
                .can_have_focus(its.id, its.layer, its.enabled && its.sense.is_focusable());
        }
        let (flags, pointer) = inner.answer(&its);
        drop(inner);
        self.response(its, flags, pointer)
    }
    fn response(&self, its: Control, flags: Flags, pointer: Option<Pos2>) -> Response {
        Response {
            ctx: self.clone(),
            layer_id: its.layer,
            id: its.id,
            rect: its.rect,
            interact_rect: its.seen,
            sense: its.sense,
            flags,
            pointer,
        }
    }
    /// How a control answers that is made elsewhere, in this frame or the last one.
    pub fn read_response(&self, id: Id) -> Option<Response> {
        let mut inner = self.change();
        let [new, old] = &inner.controls;
        let old = old.get(id).copied();
        let mut its = new.get(id).copied().or(old)?;
        if !(its.rect.is_positive() && its.rect.is_finite()) {
            // (It is there, but not placed yet.)
            its.rect = old.map_or(its.rect, |old| old.rect);
        }
        let (flags, pointer) = inner.answer(&its);
        drop(inner);
        Some(self.response(its, flags, pointer))
    }
    /// Where the arrow keys find a control, if that is not where it can be pressed.
    pub fn set_focus_box(&self, id: Id, rect: Rect) {
        self.change().controls[0].set_box(id, rect);
    }
    pub fn dragged_id(&self) -> Option<Id> {
        self.look().doing.dragged
    }
    /// The pointer is there, and nothing lies over it.
    pub(crate) fn has_pointer(&self, layer: LayerId, rect: Rect) -> bool {
        let its = self.look();
        let is_there = |pos: Pos2| rect.contains(pos) && its.memory.areas().at(pos) == Some(layer);
        rect.is_positive() && its.input.pointer.interact_pos().is_some_and(is_there)
    }
    pub(crate) fn scroll_to(&self, rect: Rect, align: Option<Align>, how: ScrollAnimation) {
        let to = |range| Some(ScrollTarget { range, align, how });
        self.now(|now| now.scroll_to = [to(rect.x_range()), to(rect.y_range())]);
    }
    /// Somebody writes into a field.
    pub fn text_edit_focused(&self) -> bool {
        let its = self.look();
        let state = |id| {
            its.memory
                .data
                .get_temp::<crate::text_edit::TextEditState>(id)
        };
        its.memory.focused().and_then(state).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controls::Sense;
    use crate::input::{Event, PointerButton};
    use crate::math::{pos2, vec2};

    fn frame(ctx: &Context, time: f64, events: Vec<Event>, ui: impl FnMut(&mut Ui)) -> FullOutput {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400., 300.))),
            time: Some(time),
            events,
            ..RawInput::default()
        };
        ctx.run_ui(input, ui)
    }
    fn press(pressed: bool, pos: Pos2) -> Event {
        Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }
    }

    #[test]
    fn a_click_is_told_to_the_control_it_is_on() {
        let ctx = Context::default();
        let mut clicks = Vec::new();
        let mut hovers = Vec::new();
        let at = pos2(20., 10.);
        let steps = [
            vec![],
            vec![Event::PointerMoved(at)],
            vec![press(true, at)],
            vec![press(false, at)],
            vec![],
        ];
        for (i, events) in steps.into_iter().enumerate() {
            let _ = frame(&ctx, i as f64 * 0.1, events, |ui| {
                for name in ["a", "b"] {
                    let (_, its) = ui.allocate_exact_size(vec2(100., 20.), Sense::click());
                    if its.clicked() {
                        clicks.push((i, name));
                    }
                    if its.hovered() {
                        hovers.push((i, name));
                    }
                }
            });
        }
        assert_eq!(clicks, [(3, "a")]);
        assert_eq!(hovers, [(1, "a"), (2, "a"), (3, "a"), (4, "a")]);
    }
    #[test]
    fn a_frame_is_asked_for_and_measured_twice() {
        let ctx = Context::default();
        let woken = Arc::new(Mutex::new(Vec::new()));
        let told = woken.clone();
        ctx.set_request_repaint_callback(move |asked| told.lock().unwrap().push(asked.delay));
        let mut made = 0;
        let out = frame(&ctx, 0., vec![], |ui| {
            made += 1;
            if made == 1 {
                ui.ctx().request_discard("measured");
            }
        });
        assert_eq!(
            (made, ctx.cumulative_frame_nr(), ctx.cumulative_pass_nr()),
            (2, 1, 2)
        );
        assert_eq!(out.platform_output.num_completed_passes, 2);
        let _ = frame(&ctx, 0.1, vec![], |_| {});
        woken.lock().unwrap().clear();
        let out = frame(&ctx, 0.2, vec![], |ui| {
            ui.ctx().request_repaint_after(Duration::from_secs(3))
        });
        assert_eq!(out.repaint_delay, Duration::from_secs(3));
        ctx.request_repaint_after(Duration::from_secs(5));
        ctx.request_repaint_after(Duration::from_secs(1));
        assert_eq!(*woken.lock().unwrap(), [3, 1].map(Duration::from_secs));
    }
    #[test]
    fn a_switch_goes_and_comes() {
        let ctx = Context::default();
        let id = Id::unique("switch");
        let mut seen = Vec::new();
        for (i, on) in [false, true, true, true, false].into_iter().enumerate() {
            let _ = frame(&ctx, i as f64 / 60., vec![], |ui| {
                ui.ctx().request_repaint();
                seen.push(ui.ctx().animate_bool_with_time(id, on, 4. / 60.));
            });
        }
        let wanted = [0., 0.25, 0.5, 0.75, 0.5];
        assert!(
            seen.iter().zip(wanted).all(|(a, b)| (a - b).abs() < 1e-3),
            "{seen:?}"
        );
    }
    #[test]
    fn a_stamp_is_made_once_and_looks_like_what_it_is_made_of() {
        let ctx = Context::default();
        let line =
            |color| Shape::line(vec![pos2(1., 2.), pos2(9., 7.), pos2(3., 8.)], (1.5, color));
        let at = crate::emath::TSTransform::from_translation(vec2(30., 40.));
        let blue = crate::Color32::from_rgba_premultiplied(0, 20, 100, 200);
        let mut made = 0;
        let mut drawn = [crate::epaint::Drawing::default(), Default::default()];
        for i in 0..4 {
            let out = frame(&ctx, i as f64, vec![], |ui| {
                if i == 2 {
                    return;
                }
                let stamp = ui.ctx().stamp(Id::unique("line"), || {
                    made += 1;
                    vec![line(crate::Color32::WHITE)]
                });
                let color = blue;
                ui.painter().add(crate::epaint::StampShape {
                    stamp,
                    to: at,
                    color,
                });
            });
            if i == 1 {
                ctx.draw(out.shapes, &mut drawn[0]);
            }
        }
        assert_eq!(made, 2, "again, once nobody had asked for it");
        let mut whole = line(blue);
        whole.transform(at);
        let out = frame(&ctx, 9., vec![], |ui| {
            ui.painter().add(whole.clone());
        });
        ctx.draw(out.shapes, &mut drawn[1]);
        let [stamped, whole] = drawn;
        assert_eq!(stamped.indices, whole.indices);
        for (a, b) in stamped.vertices.iter().zip(&whole.vertices) {
            assert!((a.pos - b.pos).length() < 1e-3 && a.color == b.color);
        }
    }
    #[test]
    fn everything_grows_by_a_key() {
        let ctx = Context::default();
        let plus = Event::Key {
            key: Key::Plus,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::COMMAND | Modifiers::CTRL,
        };
        let _ = frame(&ctx, 0., vec![plus], |_| {});
        let input = RawInput::default();
        let _ = ctx.run_ui(input, |ui| {
            assert!((ui.ctx().content_rect().width() - 400. / 1.1).abs() < 0.01);
            assert!((ui.ctx().pixels_per_point() - 1.1).abs() < 1e-6);
        });
    }
}
