//! Windows on Windows.

mod graphics;
mod keys;
mod paint;
mod share;
mod system;
mod window;

use std::ptr::null;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::output::OutputCommand;
use egui::{
    CursorIcon, MouseWheelSource, TouchPhase, UserAttentionType, ViewportCommand, ViewportInfo,
};

use self::graphics::Canvas;
use self::paint::Painter;
use self::system::{Bell, Rect, Waited, PLAIN};
use self::window::{Order, Resize, Told};
use crate::due::Due;
use crate::input::{Input, Scrolled, Stroke};
use crate::stage::{self, Stage};
use crate::{Create, CreationContext, Failed, Graphics, Look};

/// Whoever thinks without being seen does not do it more often than this.
const UNSEEN: Duration = Duration::from_millis(50);

/// Opens a window and runs the app in it until it is closed.
pub fn run(look: &Look, create: Create<'_>) -> Result<(), Failed> {
    let bell = Arc::new(Bell::new()?);
    let mut window = Window::open(look, Arc::clone(&bell))?;
    let handle = window.window.handle();
    let size = window.size.map(i32::cast_unsigned);
    // SAFETY: the window goes after everything else that is made here.
    let canvas = Rc::new(unsafe { Canvas::new(graphics::Graphics::open()?, handle, size)? });
    let painter = Painter::new(Rc::clone(&canvas))?;
    let graphics = Graphics {
        window: handle,
        name: canvas.graphics.name.clone(),
        is_software: canvas.graphics.is_software,
        is_clear: canvas.is_clear(),
    };
    let create: Create<'_> = Box::new(move |context| {
        create(&CreationContext {
            egui_ctx: context.egui_ctx.clone(),
            gl: None,
            graphics: Some(&graphics),
        })
    });
    // SAFETY: the painter brings what it draws with.
    let mut stage =
        unsafe { Stage::new(Box::new(painter), None, Arc::clone(&window.due), create)? };
    let ended = window.play(&mut stage, &canvas);
    if matches!(ended, Err(Failed::Lost(_))) {
        stage.lost();
    }
    stage.close();
    window.window.over();
    ended
}

/// The window, for whom the interface is made in it.
struct Window {
    window: window::Window,
    bell: Arc<Bell>,
    timer: Option<Waited>,
    due: Arc<Due>,
    input: Input,
    size: [i32; 2],
    scale: u32,
    is_small: bool,
    is_over: bool,
    icon: CursorIcon,
    /// Where something is written.
    words: Option<Rect>,
    thought: Option<Instant>,
}
impl Window {
    fn open(look: &Look, bell: Arc<Bell>) -> Result<Self, String> {
        let window = window::Window::open(look, Arc::clone(&bell))?;
        let ring = Arc::clone(&bell);
        // `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`, `TIMER_ALL_ACCESS`: any other wait is only as fine as the clock's
        // own steps, which are as long as a frame.
        // SAFETY: a plain call; it is ours to close. (Older ones do not know it.)
        let timer = unsafe { Waited::new(system::timer(null(), null(), 2, 0x1f_0003)) };
        Ok(Self {
            size: window.size,
            scale: window.scale,
            window,
            bell,
            timer,
            due: Arc::new(Due::new(move || ring.ring())),
            input: Input::default(),
            is_small: false,
            is_over: false,
            icon: CursorIcon::Default,
            words: None,
            thought: None,
        })
    }
    /// One frame after the other.
    fn play(&mut self, stage: &mut Stage, canvas: &Canvas) -> Result<(), Failed> {
        let mut is_shown = false;
        loop {
            self.hear(stage)?;
            if self.is_over {
                return Ok(());
            }
            let is_due = |due: &Due| due.left().is_some_and(|left| left.is_zero());
            let is_seen = !self.is_small || !is_shown;
            if is_seen && is_due(&self.due) {
                // (What comes in until there is room for another picture belongs to this one.)
                canvas.wait();
                self.hear(stage)?;
                if self.is_over {
                    return Ok(());
                }
                self.due.take();
                let size = self.size.map(i32::cast_unsigned);
                canvas.resize(size)?;
                let input = self.take_input(stage, false);
                let wishes = stage.show(input, size);
                canvas.show()?;
                self.window.shown();
                if !is_shown {
                    is_shown = true;
                    self.window.show();
                }
                self.grant(wishes, stage);
                continue;
            }
            let rest = self.thought.map(|at| UNSEEN.saturating_sub(at.elapsed()));
            let rest = rest.filter(|rest| !is_seen && !rest.is_zero());
            if !is_seen && rest.is_none() && self.due.take() {
                self.thought = Some(Instant::now());
                let input = self.take_input(stage, true);
                let wishes = stage.think(input);
                self.grant(wishes, stage);
                continue;
            }
            let time = self.due.left();
            self.sleep(time.map(|left| left.max(rest.unwrap_or_default())));
        }
    }
    /// Until something happens, or until then.
    fn sleep(&self, time: Option<Duration>) {
        const FOR_EVER: u32 = u32::MAX;
        let bell = self.bell.waited();
        let Some(time) = time else {
            bell.comes(FOR_EVER);
            return;
        };
        let steps = i64::try_from(time.as_nanos() / 100).unwrap_or(i64::MAX);
        if let Some(timer) = self.timer.as_ref().filter(|_| steps < 10_000_000) {
            // (Less than nothing: from now on.)
            let from_now = -steps.max(1);
            let both = [bell.raw(), timer.raw()];
            // SAFETY: both are open, and the number is read while it is there.
            unsafe {
                if system::set_timer(timer.raw(), &from_now, 0, null(), null(), 0) != 0 {
                    system::wait_any(2, both.as_ptr(), 0, FOR_EVER);
                    return;
                }
            }
        }
        let time = u32::try_from(time.as_millis() + 1).unwrap_or(FOR_EVER);
        bell.comes(time);
    }
    fn points(&self) -> f32 {
        self.scale as f32 / PLAIN as f32
    }
    fn take_input(&mut self, stage: &Stage, is_unseen: bool) -> egui::RawInput {
        let zoom = stage.ctx().zoom_factor();
        let points = self.points() * zoom;
        let viewport = ViewportInfo {
            fullscreen: Some(self.window.is_full()),
            maximized: Some(self.window.is_large()),
            minimized: Some(self.is_small),
            occluded: Some(is_unseen),
            monitor_size: self.window.screen().map(|size| {
                let [wide, high] = size.map(|side| side as f32 / points);
                egui::vec2(wide, high)
            }),
            ..ViewportInfo::default()
        };
        let size = self.size.map(i32::cast_unsigned);
        self.input.take(size, self.points(), zoom, viewport)
    }

    /// All that happened to the window meanwhile.
    fn hear(&mut self, stage: &Stage) -> Result<(), Failed> {
        self.input
            .set_scale(self.points() * stage.ctx().zoom_factor());
        let gone = |()| Failed::Gone("the window is gone".into());
        while let Some(told) = self.window.next().map_err(gone)? {
            self.hear_one(told, stage);
        }
        if !self.input.is_empty() {
            self.due.now();
        }
        Ok(())
    }
    fn hear_one(&mut self, told: Told, stage: &Stage) {
        let place = |at: [i32; 2]| at.map(|side| side as f32);
        match told {
            Told::Size(size) => {
                // (One that is put away has none.)
                if size.iter().all(|side| *side > 0) && self.size != size {
                    self.size = size;
                    self.due.now();
                }
            }
            Told::Small(is_small) => {
                if std::mem::replace(&mut self.is_small, is_small) != is_small {
                    self.due.now();
                }
            }
            Told::Scale(scale) => {
                self.scale = scale;
                self.input
                    .set_scale(self.points() * stage.ctx().zoom_factor());
                self.due.now();
            }
            Told::Focus(is_focused) => self.input.focus(is_focused),
            Told::Hold(modifiers) => self.input.hold(modifiers),
            Told::Point(at) => self.input.point(place(at)),
            Told::Leave => self.input.leave(),
            Told::Button(button, is_down) => self.input.button(button, is_down),
            Told::Scroll(by) => {
                let by = Scrolled::Lines(by);
                self.input
                    .scroll(by, TouchPhase::Move, MouseWheelSource::Wheel);
            }
            Told::Touch(finger, phase, at) => {
                self.input.touch(finger.into(), phase, place(at), None);
            }
            Told::Key {
                key,
                place,
                is_down,
            } => {
                let stroke = Stroke {
                    key,
                    place,
                    is_down,
                    text: None,
                };
                let window = self.window.handle();
                self.input.key(stroke, &mut || share::paste(window));
            }
            Told::Text(text) => {
                let stroke = Stroke {
                    key: None,
                    place: None,
                    is_down: true,
                    text: Some(text),
                };
                self.input.key(stroke, &mut || None);
            }
            Told::Compose(text, part) => self.input.compose(text, part),
            Told::Write(text) => self.input.write(text),
            Told::Files(files) => self.input.drop_in(files),
            Told::Paint => self.due.now(),
            Told::Close => self.is_over = true,
        }
    }
    /// Does what the app asks for.
    fn grant(&mut self, wishes: stage::Wishes, stage: &Stage) {
        self.is_over |= wishes.closes();
        for command in &wishes.commands {
            match command {
                ViewportCommand::Fullscreen(on) => self.window.order(Order::Full(*on)),
                ViewportCommand::Maximized(true) => self.window.resize(Resize::Large),
                ViewportCommand::Minimized(true) => self.window.resize(Resize::Small),
                ViewportCommand::Maximized(false) | ViewportCommand::Minimized(false) => {
                    self.window.resize(Resize::Back);
                }
                ViewportCommand::Focus => self.window.focus(),
                ViewportCommand::RequestUserAttention(how) => {
                    self.window.flash(*how != UserAttentionType::Reset);
                }
                _ => {}
            }
        }
        for command in wishes.output.commands {
            if let OutputCommand::CopyText(text) = command {
                share::copy(self.window.handle(), &text);
            }
        }
        if self.icon != wishes.output.cursor_icon {
            self.icon = wishes.output.cursor_icon;
            self.window.order(Order::Cursor(self.icon));
        }
        let wanted = wishes.output.ime;
        let is_other = wanted.is_some_and(|wanted| wanted.should_interrupt_composition);
        let words = wanted.map(|wanted| {
            let at = wanted.cursor_rect * (self.points() * stage.ctx().zoom_factor());
            Rect {
                left: at.min.x as i32,
                top: at.min.y as i32,
                right: at.max.x as i32,
                bottom: at.max.y as i32,
            }
        });
        if self.words != words || is_other {
            self.words = words;
            self.window.order(Order::Words(words, is_other));
        }
    }
}
