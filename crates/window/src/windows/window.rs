//! The window itself, on a thread of its own: Windows keeps whoever asks it for messages for as long as somebody drags
//! a window or has its menu open, and the interface goes on meanwhile.

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};

use egui::{CursorIcon, Key, Modifiers, PointerButton, TouchPhase, Vec2};
use veylo_base::com::{check, Guid};
use veylo_base::{log, objects};

use super::keys;
use super::system::{
    self, numbered, told, wide, Bell, Choices, Class, Draft, Flash, Handle, Limits, Made, Message,
    Monitor, Placement, Point, Pointer, Rect, Scales, Track, PLAIN,
};
use crate::Look;

/// What happened to the window, in pixels of its inside.
pub enum Told {
    Size([i32; 2]),
    /// It was put away, or is back.
    Small(bool),
    /// Dots to an inch.
    Scale(u32),
    Focus(bool),
    Hold(Modifiers),
    Point([i32; 2]),
    Leave,
    Button(PointerButton, bool),
    /// By the steps of a wheel.
    Scroll(Vec2),
    Touch(u32, TouchPhase, [i32; 2]),
    Key {
        key: Option<Key>,
        place: Option<Key>,
        is_down: bool,
    },
    Text(String),
    Compose(String, Option<Range<usize>>),
    Write(String),
    Files(Vec<PathBuf>),
    /// It has to be painted again.
    Paint,
    Close,
}
/// What the window is to do.
pub enum Order {
    Cursor(CursorIcon),
    Full(bool),
    /// Something is written there (or nothing any more), and what was begun is given up.
    Words(Option<Rect>, bool),
    End,
}
/// What both threads look at.
struct Between {
    orders: Mutex<Vec<Order>>,
    /// Something was told.
    bell: Arc<Bell>,
    /// A frame was shown.
    shown: Bell,
    /// The app has seen to everything of its own.
    over: Bell,
    is_full: AtomicBool,
}

/// The window, for whom it is shown.
pub struct Window {
    handle: Handle,
    told: Receiver<Told>,
    between: Arc<Between>,
    thread: Option<std::thread::JoinHandle<()>>,
    pub size: [i32; 2],
    pub scale: u32,
}
impl Window {
    /// Opens one, which nobody sees yet.
    pub fn open(look: &Look, bell: Arc<Bell>) -> Result<Self, String> {
        let (tell, told) = channel();
        let (made, is_made) = channel();
        let between = Arc::new(Between {
            orders: Mutex::default(),
            bell,
            shown: Bell::new()?,
            over: Bell::new()?,
            is_full: AtomicBool::new(false),
        });
        let (title, size, least) = (wide(&look.title), look.size, look.least);
        let there = Arc::clone(&between);
        let thread = std::thread::Builder::new()
            .name("window".into())
            .spawn(move || {
                // SAFETY: a thread of its own, which is set up for the objects of the desktop, and gives that back.
                let has_objects = unsafe { system::objects_begin(null(), 2) } >= 0;
                live(&title, size, least, tell, there, &made);
                if has_objects {
                    // SAFETY: as above.
                    unsafe { system::objects_end() };
                }
            })
            .map_err(|e| e.to_string())?;
        let made = is_made
            .recv()
            .unwrap_or_else(|_| Err("the window's thread is gone".into()))?;
        Ok(Self {
            handle: made.window as Handle,
            told,
            between,
            thread: Some(thread),
            size: made.size,
            scale: made.scale,
        })
    }
    pub fn handle(&self) -> Handle {
        self.handle
    }
    /// The next thing that happened. `Err`: the window is gone.
    pub fn next(&self) -> Result<Option<Told>, ()> {
        use std::sync::mpsc::TryRecvError::Disconnected;
        match self.told.try_recv() {
            Ok(told) => Ok(Some(told)),
            Err(Disconnected) => Err(()),
            Err(_) => Ok(None),
        }
    }
    pub fn order(&self, order: Order) {
        let orders = self.between.orders.lock();
        orders.unwrap_or_else(PoisonError::into_inner).push(order);
        // SAFETY: a message without anything in it.
        unsafe { system::post(self.handle, told::ORDERS, 0, 0) };
    }
    /// A frame was shown. (Whoever drags the window's edge waits for that.)
    pub fn shown(&self) {
        self.between.shown.ring();
    }
    /// The app has seen to everything of its own: the computer may go off.
    pub fn over(&self) {
        self.between.over.ring();
    }
    pub fn is_full(&self) -> bool {
        self.between.is_full.load(Ordering::Relaxed)
    }
    pub fn is_large(&self) -> bool {
        // SAFETY: a question about a window of ours.
        unsafe { system::is_large(self.handle) != 0 }
    }
    /// As large as its screen.
    pub fn screen(&self) -> Option<[i32; 2]> {
        monitor(self.handle).map(|monitor| monitor.all.size())
    }
    /// Has everybody see it.
    pub fn show(&self) {
        // SAFETY: a window of ours. (`SW_SHOW`)
        unsafe { system::show(self.handle, 5) };
    }
    pub fn resize(&self, how: Resize) {
        // SAFETY: as above. (`SW_MINIMIZE`, `SW_RESTORE`, `SW_MAXIMIZE`)
        unsafe {
            system::show(
                self.handle,
                match how {
                    Resize::Small => 6,
                    Resize::Back => 9,
                    Resize::Large => 3,
                },
            );
        }
    }
    /// To the front, where the system lets it. (It lets whoever a key was pressed for: Alt, which does nothing by
    /// itself.)
    pub fn focus(&self) {
        // SAFETY: plain calls about a window of ours.
        unsafe {
            if system::to_front(self.handle) == 0 || system::front() != self.handle {
                const ALT: u8 = 0x12;
                const UP: u32 = 2;
                system::press(ALT, 0, 0, 0);
                system::press(ALT, 0, UP, 0);
                system::to_front(self.handle);
            }
        }
    }
    /// Its place in the bar of the programs is lit, until somebody looks.
    pub fn flash(&self, is_wanted: bool) {
        let flash = Flash {
            long: size_of::<Flash>() as u32,
            window: self.handle,
            // `FLASHW_TRAY | FLASHW_TIMERNOFG`
            how: if is_wanted { 2 | 12 } else { 0 },
            times: u32::MAX,
            each: 0,
        };
        // SAFETY: a structure that is read while it is there.
        unsafe { system::flash(&flash) };
    }
}
/// As small as it gets, as it was, or as large as the screen.
pub enum Resize {
    Small,
    Back,
    Large,
}
impl Drop for Window {
    fn drop(&mut self) {
        self.over();
        self.order(Order::End);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
/// What is known of a window that was just made. (A number, for one thread to give it to the other.)
struct First {
    window: usize,
    size: [i32; 2],
    scale: u32,
}
fn monitor(window: Handle) -> Option<Monitor> {
    let mut monitor = Monitor {
        long: size_of::<Monitor>() as u32,
        ..Monitor::default()
    };
    // SAFETY: a place for it. (2: the nearest one.)
    let is_told = unsafe { system::monitor(system::monitor_of(window, 2), &mut monitor) };
    (is_told != 0).then_some(monitor)
}

/// `WS_OVERLAPPEDWINDOW`: a frame with all that belongs to it.
const FRAMED: u32 = 0x00cf_0000;
/// `GWL_STYLE`, `GWLP_USERDATA`
const STYLE: i32 = -16;
const OURS: i32 = -21;
/// `SWP_NOSIZE`, `SWP_NOMOVE`, `SWP_NOZORDER`, `SWP_NOACTIVATE`, `SWP_FRAMECHANGED`, `SWP_NOOWNERZORDER`
const SAME_SIZE: u32 = 1;
const SAME_PLACE: u32 = 2;
const SAME_ORDER: u32 = 4;
const QUIETLY: u32 = 0x10;
const NEW_FRAME: u32 = 0x20;
const SAME_OWNER: u32 = 0x200;

/// The window's thread: makes it, and hears what happens to it until it goes.
fn live(
    title: &[u16],
    size: [f32; 2],
    least: [f32; 2],
    tell: Sender<Told>,
    between: Arc<Between>,
    made: &Sender<Result<First, String>>,
) {
    let hand = Box::new(Hand {
        window: Cell::new(null_mut()),
        tell,
        between,
        scales: Scales::begin(),
        scale: Cell::new(PLAIN),
        least,
        modifiers: Cell::new(Modifiers::NONE),
        has_graph: Cell::new(keys::has_graph()),
        point: Cell::new(None),
        buttons: Cell::new(0),
        half: Cell::new(0),
        cursor: Cell::new(CursorIcon::Default),
        cursors: RefCell::new(Vec::new()),
        is_sizing: Cell::new(false),
        before: Cell::new(None),
        is_writing: Cell::new(false),
    });
    match hand.make(title, size) {
        Ok(first) => {
            let _ = made.send(Ok(first));
        }
        Err(why) => {
            let _ = made.send(Err(why));
            return;
        }
    }
    let mut message = Message {
        window: null_mut(),
        what: 0,
        first: 0,
        second: 0,
        time: 0,
        at: Point::default(),
    };
    // SAFETY: a place for each message. (0: the end; -1: there is no such window.)
    unsafe {
        while system::next_message(&mut message, null_mut(), 0, 0) > 0 {
            system::translate(&message);
            system::dispatch(&message);
        }
    }
}

/// Whoever hears for the window, on its thread. Windows may tell one thing in the midst of another, so nothing here is
/// held while it is asked for anything.
struct Hand {
    window: Cell<Handle>,
    tell: Sender<Told>,
    between: Arc<Between>,
    scales: Scales,
    scale: Cell<u32>,
    least: [f32; 2],
    modifiers: Cell<Modifiers>,
    has_graph: Cell<bool>,
    /// Where the pointer is, while it is over the window.
    point: Cell<Option<[i32; 2]>>,
    /// The buttons that are down, a bit for each.
    buttons: Cell<u32>,
    /// The first half of a character that comes in two.
    half: Cell<u16>,
    cursor: Cell<CursorIcon>,
    cursors: RefCell<Vec<(CursorIcon, Handle)>>,
    /// Somebody drags it, or its edge.
    is_sizing: Cell<bool>,
    /// How it was before it filled the screen.
    before: Cell<Option<Placement>>,
    is_writing: Cell<bool>,
}
impl Hand {
    fn make(&self, title: &[u16], size: [f32; 2]) -> Result<First, String> {
        let name = wide("Veylo");
        // SAFETY: plain calls, with texts that end as they should; what is said to be ours lives until after the window.
        unsafe {
            let program = system::program(null());
            // (The first picture of the program's own: `IMAGE_ICON`, as large as the system wants it.)
            let icon = |wide, high| {
                let [wide, high] = [wide, high].map(|which| system::metric(which));
                system::image(program, numbered(1), 1, wide, high, 0)
            };
            let class = Class {
                long: size_of::<Class>() as u32,
                style: 0,
                hear,
                more: 0,
                more_each: 0,
                program,
                icon: icon(11, 12),
                cursor: system::cursor(null_mut(), numbered(ARROW)),
                // (Black, beside a picture that is not as large as the window yet: `BLACK_BRUSH`.)
                ground: system::stock(4),
                menu: null(),
                name: name.as_ptr(),
                small_icon: icon(49, 50),
            };
            // (A second one of the same name is refused, and the first will do.)
            system::register(&class);
            // On which screen it will be, only Windows knows.
            let guess = self.scales.system();
            let inside =
                |scale: u32| size.map(|side| (side * scale as f32 / PLAIN as f32).round() as i32);
            let [wide, high] = self.scales.outer(inside(guess), FRAMED, 0, guess);
            const ANYWHERE: i32 = i32::MIN;
            let window = system::make(
                0,
                name.as_ptr(),
                title.as_ptr(),
                FRAMED,
                ANYWHERE,
                ANYWHERE,
                wide,
                high,
                null_mut(),
                null_mut(),
                program,
                std::ptr::from_ref(self).cast_mut().cast(),
            );
            if window.is_null() {
                let why = std::io::Error::last_os_error();
                return Err(format!("Windows gives no window: {why}"));
            }
            let scale = self.scales.window(window);
            self.scale.set(scale);
            self.fit(inside(scale));
            self.darken();
            system::take_files(window, 1);
            // (Keys are keys until something is written.)
            system::words_of(window, null_mut(), 0);
            Ok(First {
                window: window as usize,
                size: self.inside(),
                scale,
            })
        }
    }
    /// So large inside, and no larger than the screen has room for.
    fn fit(&self, inside: [i32; 2]) {
        let window = self.window.get();
        let mut at = Rect::default();
        // SAFETY: a place for it, and a window of ours.
        unsafe {
            system::outer(window, &mut at);
            let [mut wide, mut high] = self.scales.outer(inside, FRAMED, 0, self.scale.get());
            let (mut x, mut y) = (at.left, at.top);
            if let Some(monitor) = monitor(window) {
                let free = monitor.free;
                let [most_wide, most_high] = free.size();
                (wide, high) = (wide.min(most_wide), high.min(most_high));
                x = x.min(free.right - wide).max(free.left);
                y = y.min(free.bottom - high).max(free.top);
            }
            system::place(window, null_mut(), x, y, wide, high, SAME_ORDER | QUIETLY);
        }
    }
    fn inside(&self) -> [i32; 2] {
        let mut rect = Rect::default();
        // SAFETY: a place for it.
        unsafe { system::inner(self.window.get(), &mut rect) };
        rect.size()
    }
    /// The frame is as dark as the system has its programs.
    fn darken(&self) {
        let key = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
        let name = wide("AppsUseLightTheme");
        let (mut is_light, mut long) = (1_u32, 4_u32);
        /// `HKEY_CURRENT_USER`, `RRF_RT_REG_DWORD`
        const USER: usize = 0x8000_0001;
        const NUMBER: u32 = 0x10;
        // SAFETY: a place for a number; a setting that older ones do not know is refused.
        unsafe {
            // (Its upper half is all ones, as for any negative number.)
            let user = std::ptr::without_provenance_mut(USER as u32 as i32 as isize as usize);
            let there = (&raw mut is_light).cast();
            let said = system::setting(
                user,
                key.as_ptr(),
                name.as_ptr(),
                NUMBER,
                null_mut(),
                there,
                &mut long,
            );
            let is_dark = i32::from(said == 0 && is_light == 0);
            // `DWMWA_USE_IMMERSIVE_DARK_MODE`, and what it was called before it had a name.
            for which in [20, 19] {
                let set = (&raw const is_dark).cast();
                if system::set_look(self.window.get(), which, set, 4) >= 0 {
                    break;
                }
            }
        }
    }
    fn tell(&self, told: Told) {
        // (Nobody listens any more once the app is over.)
        if self.tell.send(told).is_ok() {
            self.between.bell.ring();
        }
    }

    // -----------------------------------------------------------------------------------------------------------------
    // What Windows says

    /// `None`: it is to do as it always does.
    fn hear(&self, what: u32, first: usize, second: isize) -> Option<isize> {
        let window = self.window.get();
        match what {
            told::SIZE => self.hear_size(first),
            told::SIZING_BEGINS => self.is_sizing.set(true),
            told::SIZING_ENDS => self.is_sizing.set(false),
            told::SCALE => self.hear_scale(first, second),
            told::LIMITS => {
                if !self.between.is_full.load(Ordering::Relaxed) {
                    let scale = self.scale.get();
                    let least = self
                        .least
                        .map(|side| (side * scale as f32 / PLAIN as f32).round() as i32);
                    let [x, y] = self.scales.outer(least, FRAMED, 0, scale);
                    // SAFETY: it is there while this is told.
                    unsafe { (*(second as *mut Limits)).least_track = Point { x, y } };
                }
            }
            told::PAINT => {
                self.tell(Told::Paint);
                return None;
            }
            told::SCREENS => {
                if self.between.is_full.load(Ordering::Relaxed) {
                    self.cover();
                }
                self.tell(Told::Paint);
                return None;
            }
            told::SETTING => {
                self.darken();
                return None;
            }
            told::CLOSE => self.tell(Told::Close),
            // The computer goes off: as long as the app needs, but not for ever.
            told::LOGS_OUT => {
                if first != 0 {
                    self.tell(Told::Close);
                    self.between.over.waited().comes(4000);
                }
            }
            // SAFETY: a plain call.
            told::DESTROYED => unsafe { system::post_end(0) },
            told::FOCUS | told::FOCUS_GONE => {
                self.tell(Told::Focus(what == told::FOCUS));
                self.modifiers.set(Modifiers::NONE);
                self.hold();
            }
            told::LANGUAGE => {
                self.has_graph.set(keys::has_graph());
                return None;
            }
            told::KEY_DOWN | told::KEY_UP => self.hear_key(first, second, what == told::KEY_DOWN),
            told::SYSTEM_KEY_DOWN | told::SYSTEM_KEY_UP => {
                self.hear_key(first, second, what == told::SYSTEM_KEY_DOWN);
                // (Alt and F4 close it, and so on.)
                return None;
            }
            told::CHARACTER => self.hear_character(first as u16),
            told::SYSTEM_CHARACTER => {
                // (Alt and the space bar open the window's menu. With anything else there would be a beep.)
                return (first != 0x20).then_some(0);
            }
            told::COMMAND => {
                /// `SC_KEYMENU`, `SC_SCREENSAVE`, `SC_MONITORPOWER`
                const MENU: usize = 0xf100;
                const SAVER: usize = 0xf140;
                const SCREEN: usize = 0xf170;
                let is_full = self.between.is_full.load(Ordering::Relaxed);
                return match first & 0xfff0 {
                    // Alt or F10 alone are keys as any other.
                    MENU if second == 0 => Some(0),
                    SAVER | SCREEN if is_full => Some(0),
                    _ => None,
                };
            }
            told::DRAFT_BEGINS | told::DRAFT | told::DRAFT_ENDS | told::DRAFT_SHOWN => {
                return self.hear_draft(what, first, second);
            }
            told::CURSOR => {
                /// `HTCLIENT`
                const INSIDE: isize = 1;
                if second & 0xffff != INSIDE {
                    return None;
                }
                self.point_with();
                return Some(1);
            }
            told::MOVE => self.hear_move(second),
            told::LEFT => {
                self.point.set(None);
                // (What is held goes on being told.)
                if self.buttons.get() == 0 {
                    self.tell(Told::Leave);
                }
            }
            told::LEFT_DOWN..=told::OTHER_TWICE | told::WHEEL_ACROSS => {
                return self.hear_mouse(what, first, second);
            }
            told::CAPTURE_GONE => {
                if second as Handle != window {
                    self.buttons.set(0);
                }
            }
            told::POINTER_DOWN
            | told::POINTER_MOVED
            | told::POINTER_UP
            | told::POINTER_LOST
            | told::POINTER_LEFT => return self.hear_finger(what, first),
            told::DROPPED => self.tell(Told::Files(files(first as Handle))),
            told::ORDERS => self.obey(),
            _ => return None,
        }
        Some(0)
    }
    fn hear_size(&self, how: usize) {
        /// `SIZE_MINIMIZED`
        const SMALL: usize = 1;
        if how == SMALL {
            return self.tell(Told::Small(true));
        }
        self.tell(Told::Small(false));
        let shown = self.between.shown.waited();
        shown.comes(0);
        self.tell(Told::Size(self.inside()));
        if self.is_sizing.get() {
            // The edge does not run away from what is inside.
            shown.comes(50);
        }
    }
    fn hear_scale(&self, first: usize, second: isize) {
        let scale = first as u32 & 0xffff;
        self.scale.set(scale);
        self.tell(Told::Scale(scale));
        if self.between.is_full.load(Ordering::Relaxed) {
            return self.cover();
        }
        // SAFETY: it is there while this is told: where Windows would have the window, as large as it was.
        unsafe {
            let at = *(second as *const Rect);
            let [wide, high] = at.size();
            let how = SAME_ORDER | QUIETLY;
            system::place(
                self.window.get(),
                null_mut(),
                at.left,
                at.top,
                wide,
                high,
                how,
            );
        }
    }
    fn hold(&self) {
        let modifiers = keys::modifiers(self.has_graph.get());
        if self.modifiers.replace(modifiers) != modifiers {
            self.tell(Told::Hold(modifiers));
        }
    }
    fn hear_key(&self, first: usize, second: isize, is_down: bool) {
        /// `VK_PROCESSKEY`, `VK_PACKET`: an input method has it, or it is no key at all.
        const TAKEN: u32 = 0xe5;
        const NONE: u32 = 0xe7;
        self.hold();
        let meaning = first as u32 & 0xffff;
        if meaning == TAKEN || meaning == NONE {
            return;
        }
        let mut code = (second >> 16) as u32 & 0xff;
        let mut is_second = second >> 24 & 1 != 0;
        if code == 0 {
            // (Another program pressed it. `MAPVK_VK_TO_VSC_EX`)
            // SAFETY: a plain call.
            let found = unsafe { system::map_key(meaning, 4) };
            (code, is_second) = (found & 0xff, found >> 8 == 0xe0);
        }
        let is_graph = keys::is_graph(self.has_graph.get());
        self.tell(Told::Key {
            key: keys::key(meaning, code, is_graph),
            place: keys::place(code, is_second),
            is_down,
        });
    }
    fn hear_character(&self, unit: u16) {
        let half = self.half.replace(0);
        if (0xd800..0xdc00).contains(&unit) {
            return self.half.set(unit);
        }
        let both = [half, unit];
        let units = if half == 0 { &both[1..] } else { &both[..] };
        if let Ok(text) = String::from_utf16(units) {
            self.tell(Told::Text(text));
        }
    }
    fn hear_move(&self, second: isize) {
        let at = place_of(second);
        if self.point.get().is_none() {
            /// `TME_LEAVE`
            const LEAVES: u32 = 2;
            let mut track = Track {
                long: size_of::<Track>() as u32,
                how: LEAVES,
                window: self.window.get(),
                time: 0,
            };
            // SAFETY: a structure that is read while it is there.
            unsafe { system::track(&mut track) };
        }
        // (Windows tells it also when nothing moved.)
        if self.point.replace(Some(at)) != Some(at) {
            self.hold();
            self.tell(Told::Point(at));
        }
    }
    fn hear_mouse(&self, what: u32, first: usize, second: isize) -> Option<isize> {
        let number = first >> 16;
        // (120 to a step, more or less; to the right is what lies to the left.)
        let steps = f32::from(number as u16 as i16) / 120.0;
        self.hold();
        let (button, is_down) = match what {
            told::WHEEL => {
                self.tell(Told::Scroll(Vec2::new(0.0, steps)));
                return Some(0);
            }
            told::WHEEL_ACROSS => {
                self.tell(Told::Scroll(Vec2::new(-steps, 0.0)));
                return Some(0);
            }
            told::LEFT_DOWN | told::LEFT_TWICE => (PointerButton::Primary, true),
            told::LEFT_UP => (PointerButton::Primary, false),
            told::RIGHT_DOWN | told::RIGHT_TWICE => (PointerButton::Secondary, true),
            told::RIGHT_UP => (PointerButton::Secondary, false),
            told::MIDDLE_DOWN | told::MIDDLE_TWICE => (PointerButton::Middle, true),
            told::MIDDLE_UP => (PointerButton::Middle, false),
            _ => {
                let button = match number {
                    1 => PointerButton::Extra1,
                    _ => PointerButton::Extra2,
                };
                (button, what != told::OTHER_UP)
            }
        };
        self.hear_move(second);
        let bit = 1 << button as u32;
        let before = self.buttons.get();
        let after = if is_down { before | bit } else { before & !bit };
        self.buttons.set(after);
        // Whoever holds one is told where the pointer goes, wherever that is.
        // SAFETY: plain calls.
        unsafe {
            if before == 0 && after != 0 {
                system::capture(self.window.get());
            } else if before != 0 && after == 0 {
                system::release();
            }
        }
        self.tell(Told::Button(button, is_down));
        Some(0)
    }
    /// A finger or a pen. (A mouse tells it in its own way.)
    fn hear_finger(&self, what: u32, first: usize) -> Option<isize> {
        /// `PT_PEN`; `POINTER_FLAG_INCONTACT`, `POINTER_FLAG_CANCELED`
        const PEN: u32 = 3;
        const TOUCHES: u32 = 4;
        const CANCELLED: u32 = 0x8000;
        let finger = first as u32 & 0xffff;
        let mut pointer = Pointer {
            kind: 0,
            id: 0,
            frame: 0,
            how: 0,
            device: null_mut(),
            window: null_mut(),
            at: Point::default(),
            at_fine: Point::default(),
            at_raw: Point::default(),
            at_fine_raw: Point::default(),
            time: 0,
            many: 0,
            data: 0,
            keys: 0,
            count: 0,
            change: 0,
        };
        // SAFETY: a place for it; the point is one of the screen's.
        let is_told = unsafe {
            system::pointer(finger, &mut pointer) != 0
                && system::to_inside(self.window.get(), &mut pointer.at) != 0
        };
        if !is_told {
            return None;
        }
        self.hold();
        let at = [pointer.at.x, pointer.at.y];
        let is_cancelled = pointer.how & CANCELLED != 0;
        let phase = match what {
            told::POINTER_DOWN => TouchPhase::Start,
            told::POINTER_UP if !is_cancelled => TouchPhase::End,
            told::POINTER_UP | told::POINTER_LOST => TouchPhase::Cancel,
            told::POINTER_MOVED if pointer.how & TOUCHES != 0 => TouchPhase::Move,
            // A pen that does not touch points only.
            told::POINTER_MOVED if pointer.kind == PEN => {
                self.tell(Told::Point(at));
                return Some(0);
            }
            told::POINTER_LEFT if pointer.kind == PEN => {
                self.tell(Told::Leave);
                return Some(0);
            }
            _ => return Some(0),
        };
        self.tell(Told::Touch(finger, phase, at));
        Some(0)
    }

    // -----------------------------------------------------------------------------------------------------------------
    // Input methods

    fn hear_draft(&self, what: u32, first: usize, second: isize) -> Option<isize> {
        /// `GCS_COMPSTR`, `GCS_COMPATTR`, `GCS_CURSORPOS`, `GCS_RESULTSTR`
        const TEXT: u32 = 8;
        const PARTS: u32 = 0x10;
        const CARET: u32 = 0x80;
        const RESULT: u32 = 0x800;
        /// `ISC_SHOWUICOMPOSITIONWINDOW`
        const ITS_OWN: isize = 0x8000_0000;
        let window = self.window.get();
        match what {
            // What is begun is shown where it is written, not in a window of its own.
            told::DRAFT_SHOWN => {
                // SAFETY: what it always does, without this.
                return Some(unsafe {
                    system::hear_default(window, what, first, second & !ITS_OWN)
                });
            }
            told::DRAFT_ENDS => self.tell(Told::Compose(String::new(), None)),
            told::DRAFT => {
                let is_told = |part: u32| second as u32 & part != 0;
                // SAFETY: plain calls; what is asked for goes into as much room as it says it needs.
                unsafe {
                    let words = system::words(window);
                    if words.is_null() {
                        return Some(0);
                    }
                    let bytes = |what: u32| {
                        let long = system::words_text(words, what, null_mut(), 0).max(0) as u32;
                        let mut bytes = vec![0_u8; long as usize];
                        system::words_text(words, what, bytes.as_mut_ptr().cast(), long);
                        bytes
                    };
                    let units = |what: u32| -> Vec<u16> {
                        let bytes = bytes(what);
                        let (pairs, _) = bytes.as_chunks::<2>();
                        pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect()
                    };
                    if is_told(RESULT) {
                        self.tell(Told::Compose(String::new(), None));
                        let text = String::from_utf16_lossy(&units(RESULT));
                        if !text.is_empty() {
                            self.tell(Told::Write(text));
                        }
                    }
                    if is_told(TEXT) {
                        let text = units(TEXT);
                        let caret = system::words_text(words, CARET, null_mut(), 0) & 0xffff;
                        let part = part_of(&text, &bytes(PARTS), caret as usize);
                        self.tell(Told::Compose(String::from_utf16_lossy(&text), part));
                    }
                    system::words_done(window, words);
                }
            }
            _ => {}
        }
        Some(0)
    }
    fn write_there(&self, place: Option<Rect>, is_other: bool) {
        /// `IACE_DEFAULT`; `NI_COMPOSITIONSTR`, `CPS_CANCEL`; `CFS_POINT`, `CFS_EXCLUDE`
        const AS_ALWAYS: u32 = 0x10;
        const DRAFT: u32 = 0x15;
        const GIVE_UP: u32 = 4;
        const THERE: u32 = 2;
        const NOT_OVER: u32 = 0x80;
        let window = self.window.get();
        let was_writing = self.is_writing.replace(place.is_some());
        // SAFETY: plain calls, with structures that are read while they are there.
        unsafe {
            if place.is_some() && !was_writing {
                system::words_of(window, null_mut(), AS_ALWAYS);
            }
            let words = system::words(window);
            if !words.is_null() {
                if is_other || was_writing && place.is_none() {
                    system::words_say(words, DRAFT, GIVE_UP, 0);
                }
                if let Some(area) = place {
                    let draft = Draft {
                        how: THERE,
                        at: Point {
                            x: area.left,
                            y: area.top,
                        },
                        area: Rect::default(),
                    };
                    system::words_place(words, &draft);
                    let choices = Choices {
                        index: 0,
                        how: NOT_OVER,
                        at: Point {
                            x: area.left,
                            y: area.bottom,
                        },
                        area,
                    };
                    system::words_choices(words, &choices);
                }
                system::words_done(window, words);
            }
            if place.is_none() && was_writing {
                system::words_of(window, null_mut(), 0);
            }
        }
    }

    // -----------------------------------------------------------------------------------------------------------------
    // What the app wants

    fn obey(&self) {
        let orders = {
            let mut orders = self.between.orders.lock();
            std::mem::take(&mut **orders.as_mut().unwrap_or_else(|p| p.get_mut()))
        };
        for order in orders {
            match order {
                Order::Cursor(icon) => {
                    self.cursor.set(icon);
                    if self.is_pointed_at() {
                        self.point_with();
                    }
                }
                Order::Full(on) => self.fill(on),
                Order::Words(place, is_other) => self.write_there(place, is_other),
                // SAFETY: a window of ours, on its own thread.
                Order::End => unsafe {
                    system::destroy(self.window.get());
                },
            }
        }
    }
    /// The pointer is over the inside of the window.
    fn is_pointed_at(&self) -> bool {
        let window = self.window.get();
        let mut at = Point::default();
        // SAFETY: a place for it.
        let is_over = unsafe {
            system::cursor_at(&mut at) != 0
                && system::window_at(at) == window
                && system::to_inside(window, &mut at) != 0
        };
        let [wide, high] = self.inside();
        is_over && (0..wide).contains(&at.x) && (0..high).contains(&at.y)
    }
    fn point_with(&self) {
        let icon = self.cursor.get();
        let known = self
            .cursors
            .borrow()
            .iter()
            .find(|(known, _)| *known == icon)
            .copied();
        let (_, cursor) = known.unwrap_or_else(|| {
            let cursor = match cursor(icon) {
                0 => null_mut(),
                // SAFETY: the number of one of the system's.
                number => unsafe { system::cursor(null_mut(), numbered(number)) },
            };
            self.cursors.borrow_mut().push((icon, cursor));
            (icon, cursor)
        });
        // SAFETY: one of the system's, or none.
        unsafe { system::set_cursor(cursor) };
    }
    /// All of the screen, without a frame; or as it was before.
    fn fill(&self, on: bool) {
        let window = self.window.get();
        if self.between.is_full.load(Ordering::Relaxed) == on {
            return;
        }
        // SAFETY: a window of ours, on its own thread, and places for what is asked.
        unsafe {
            let style = system::number(window, STYLE) as u32;
            if on {
                let mut before = Placement {
                    long: size_of::<Placement>() as u32,
                    ..Placement::default()
                };
                if system::placement(window, &mut before) == 0 {
                    return;
                }
                self.before.set(Some(before));
                self.between.is_full.store(true, Ordering::Relaxed);
                system::set_number(window, STYLE, (style & !FRAMED) as isize);
                self.cover();
            } else {
                self.between.is_full.store(false, Ordering::Relaxed);
                system::set_number(window, STYLE, (style | FRAMED) as isize);
                if let Some(before) = self.before.take() {
                    system::set_placement(window, &before);
                }
                let how = SAME_SIZE | SAME_PLACE | SAME_ORDER | SAME_OWNER | NEW_FRAME;
                system::place(window, null_mut(), 0, 0, 0, 0, how);
            }
        }
        if let Err(why) = mark_full(window, on) {
            log::debug!("the bar of the programs does not hear of it: {why}");
        }
    }
    fn cover(&self) {
        let window = self.window.get();
        if let Some(monitor) = monitor(window) {
            let all = monitor.all;
            let [wide, high] = all.size();
            // SAFETY: a window of ours. (`HWND_TOP`)
            unsafe {
                let how = SAME_OWNER | NEW_FRAME;
                system::place(window, null_mut(), all.left, all.top, wide, high, how);
            }
        }
    }
}
/// The bar of the programs goes out of the way of a window that fills the screen.
fn mark_full(window: Handle, on: bool) -> Result<(), veylo_base::com::Failed> {
    objects! {
        Bar 0x602d4995_b13a_429b_a66e_1935e44f4317 {
            begin = 3 () -> i32;
            mark = 8 (window: Handle, is_full: i32) -> i32;
        }
    }
    const BARS: Guid = Guid::new(0x56fdf344_fd6d_11d0_958a_006097c9a090);
    /// `CLSCTX_INPROC_SERVER`
    const HERE: u32 = 1;
    let mut made = null_mut();
    // SAFETY: a place for what is made, which is ours; this thread is set up for it.
    unsafe {
        let said = system::object(&BARS, null_mut(), HERE, &Bar::ID, &mut made);
        let bar = Bar::made(said, made)?;
        check(bar.begin())?;
        check(bar.mark(window, on.into()))
    }
}

/// Everything the window is told comes here first.
unsafe extern "system" fn hear(window: Handle, what: u32, first: usize, second: isize) -> isize {
    // SAFETY: on the window's thread. What is ours there was put there with its first message, and lives for as long
    // as the thread; only its cells are written to.
    unsafe {
        if what == told::MADE_FIRST {
            let hand = (*(second as *const Made)).with.cast::<Hand>();
            system::set_number(window, OURS, hand as isize);
            if let Some(hand) = hand.as_ref() {
                hand.window.set(window);
            }
        } else if let Some(hand) = (system::number(window, OURS) as *const Hand).as_ref() {
            if let Some(answer) = hand.hear(what, first, second) {
                return answer;
            }
        }
        system::hear_default(window, what, first, second)
    }
}
/// Where something is, in the two halves of a number. (To the left of the window it is negative.)
fn place_of(second: isize) -> [i32; 2] {
    [second, second >> 16].map(|half| i32::from(half as u16 as i16))
}
/// The part of a draft that is looked at just now, in characters: what is being chosen, else where the caret is.
/// `parts`: of what kind each of its units is.
fn part_of(text: &[u16], parts: &[u8], caret: usize) -> Option<Range<usize>> {
    if text.is_empty() {
        return None;
    }
    let characters = |units: usize| {
        String::from_utf16_lossy(&text[..units.min(text.len())])
            .chars()
            .count()
    };
    // `ATTR_TARGET_CONVERTED`, `ATTR_TARGET_NOTCONVERTED`
    let is_chosen = |part: &u8| matches!(part, 1 | 3);
    let first = parts.iter().position(is_chosen);
    let last = parts.iter().rposition(is_chosen);
    Some(match first.zip(last) {
        Some((first, last)) => characters(first)..characters(last + 1),
        None => characters(caret)..characters(caret),
    })
}
/// The files that were let go of over the window.
fn files(dropped: Handle) -> Vec<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    // SAFETY: what the message brought, asked first for how many there are and how long each is, and given back.
    unsafe {
        let many = system::file(dropped, u32::MAX, null_mut(), 0);
        let files = (0..many)
            .map(|file| {
                let long = system::file(dropped, file, null_mut(), 0);
                let mut path = vec![0_u16; long as usize + 1];
                let long = system::file(dropped, file, path.as_mut_ptr(), long + 1);
                path.truncate(long as usize);
                std::ffi::OsString::from_wide(&path).into()
            })
            .collect();
        system::files_done(dropped);
        files
    }
}
/// `IDC_ARROW`
const ARROW: u16 = 32512;
/// The number of one of the system's own (0: none is to be seen).
fn cursor(icon: CursorIcon) -> u16 {
    use CursorIcon as Icon;
    match icon {
        Icon::None => 0,
        Icon::PointingHand => 32649,
        Icon::Text | Icon::VerticalText => 32513,
        Icon::Wait => 32514,
        Icon::Progress => 32650,
        Icon::Crosshair | Icon::Cell => 32515,
        Icon::Help => 32651,
        Icon::Move | Icon::AllScroll | Icon::Grab | Icon::Grabbing => 32646,
        Icon::NotAllowed | Icon::NoDrop => 32648,
        Icon::ResizeHorizontal | Icon::ResizeColumn | Icon::ResizeEast | Icon::ResizeWest => 32644,
        Icon::ResizeVertical | Icon::ResizeRow | Icon::ResizeNorth | Icon::ResizeSouth => 32645,
        Icon::ResizeNeSw | Icon::ResizeNorthEast | Icon::ResizeSouthWest => 32643,
        Icon::ResizeNwSe | Icon::ResizeNorthWest | Icon::ResizeSouthEast => 32642,
        _ => ARROW,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_may_be_to_the_left() {
        assert_eq!(place_of(0x0010_0020), [32, 16]);
        assert_eq!(place_of(0xfff0_ffff), [-1, -16]);
    }
    #[test]
    fn what_is_chosen_of_a_draft_is_counted_in_characters() {
        let text: Vec<u16> = "a😀漢字".encode_utf16().collect();
        assert_eq!(part_of(&text, &[], 3), Some(2..2));
        assert_eq!(part_of(&text, &[2, 2, 2, 1, 1], 0), Some(2..4));
        assert_eq!(part_of(&text, &[], 99), Some(4..4));
        assert_eq!(part_of(&[], &[], 0), None);
    }
}
