//! A window of an X server's.

mod hand;
mod library;
mod screens;
mod server;
mod share;
mod words;

use std::ffi::{c_int, c_uint, c_ulong, CString};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::output::OutputCommand;
use egui::{CursorIcon, Modifiers, UserAttentionType, ViewportCommand, ViewportInfo};

use self::hand::Hands;
use self::library::{kind, Event, Handle, Id, KeyEvent, KeysState, Paint, Shapes, Visual, Wishes};
use self::screens::Screen;
use self::server::Server;
use self::share::Share;
use self::words::{Draft, Words};
use super::keys;
use super::wake::Bell;
use crate::due::Due;
use crate::egl::{self, Egl};
use crate::gl::Gl;
use crate::input::{Input, Stroke};
use crate::paint::Painter;
use crate::places;
use crate::stage::{self, Stage};
use crate::{Create, Failed, Look};

/// Whoever thinks without being seen does not do it more often than this.
const UNSEEN: Duration = Duration::from_millis(50);
/// `XkbUseCoreKbd`, `XkbStateNotify`, and the part of its events that says what is held down.
const KEYBOARD: c_uint = 0x100;
const KEYS_STATE: c_uint = 2;
const KEYS_HELD: c_ulong = 1;

/// Opens a window and runs the app in it until it is closed.
/// (`create` is taken once there is one.)
pub fn run(look: &Look, create: &mut Option<Create<'_>>) -> Result<(), Failed> {
    let server = Server::open()?;
    // (Whether the picture of such a number fits into a window as they are all here: the plainer the better.)
    let fits = |visual: i32| {
        let visual = find_visual(&server, visual)?;
        let is_plain = visual.class == 4 && visual.depth == 24;
        is_plain
            .then_some(1)
            .or((visual.class == 4 && visual.depth > 24).then_some(0))
    };
    // SAFETY: the line stays open for longer than this.
    let egl = unsafe { Egl::open(Some(egl::X11), server.display, false, &fits)? };
    let mut window = Window::open(server, look, egl.visual())?;
    // SAFETY: made for this number; it goes after this.
    unsafe { egl.draw_into(std::ptr::without_provenance_mut(window.window as usize))? };
    egl.wait_for(1);
    // SAFETY: the context is current and stays that, and finds its own functions.
    let gl = Arc::new(unsafe { Gl::find(&|name| egl.find(name))? });
    let create = create.take().ok_or("one window is enough")?;
    // SAFETY: as above.
    let painter = unsafe { Painter::new(Arc::clone(&gl), true)? };
    // SAFETY: as above.
    let mut stage =
        unsafe { Stage::new(Box::new(painter), Some(gl), Arc::clone(&window.due), create)? };
    let ended = window.play(&mut stage, &egl);
    window.share.leave(&window.server, window.window);
    if matches!(ended, Err(Failed::Lost(_))) {
        stage.lost();
    }
    stage.close();
    egl.let_go();
    drop(egl);
    window.close();
    ended
}
/// The kind of picture the server knows by this number.
fn find_visual(server: &Server, id: i32) -> Option<Visual> {
    let wanted = Visual {
        visual: std::ptr::null_mut(),
        id: Id::try_from(id).ok()?,
        screen: server.screen,
        depth: 0,
        class: 0,
        red: 0,
        green: 0,
        blue: 0,
        colormap: 0,
        bits: 0,
    };
    let mut count = 0;
    // SAFETY: a list that is given back; the first one is copied. (1 and 2: by its number and its screen.)
    unsafe {
        let found = (server.x.visuals)(server.display, 1 | 2, &wanted, &mut count);
        let first = (!found.is_null() && count > 0).then(|| found.read());
        if !found.is_null() {
            (server.x.free)(found.cast());
        }
        first
    }
}

struct Window {
    server: Server,
    window: Id,
    hands: Hands,
    words: Option<Words>,
    /// Something is to be written.
    is_writing: bool,
    share: Share,
    bell: Bell,
    due: Arc<Due>,
    input: Input,
    /// What the keyboard's own events are called in the server.
    keys_event: c_int,
    /// When somebody pressed something last: with it one may ask for what only a hand may ask for.
    last: c_ulong,
    size: [i32; 2],
    at: [i32; 2],
    scale: f32,
    screens: Vec<Screen>,
    settings: Id,
    is_mapped: bool,
    is_hidden: bool,
    is_full: bool,
    is_large: bool,
    icon: CursorIcon,
    shapes: Vec<(CursorIcon, Id)>,
    is_over: bool,
    thought: Option<Instant>,
}
impl Window {
    fn open(server: Server, look: &Look, visual: i32) -> Result<Self, String> {
        let (x, display, root) = (server.x, server.display, server.root);
        let atoms = server.atoms;
        let screens = screens::all(&server);
        let scale = screens::set(&server).unwrap_or_else(|| {
            // (Nobody knows on which one it will be: the first.)
            screens.first().map_or(1.0, |screen| screen.scale)
        });
        let most = screens.iter().fold([0, 0], |most: [i32; 2], screen| {
            [most[0].max(screen.size[0]), most[1].max(screen.size[1])]
        });
        let long = |points: f32| ((points * scale).round() as i32).max(1);
        let sides = [0, 1].map(|at| {
            let most = if most[at] > 0 {
                most[at]
            } else {
                i32::from(i16::MAX)
            };
            long(look.size[at]).min(most)
        });
        let visual = find_visual(&server, visual).ok_or("no such picture in this X server")?;
        let events = kind::WANTS_KEYS
            | kind::WANTS_EXPOSE
            | kind::WANTS_STRUCTURE
            | kind::WANTS_FOCUS
            | kind::WANTS_PROPERTIES;
        // SAFETY: plain calls with numbers of the server's, and structures the library reads during them.
        let window = unsafe {
            let mut wishes: Wishes = std::mem::zeroed();
            wishes.events = events;
            wishes.colormap = (x.colormap)(display, root, visual.visual, 0);
            // (The edge, the ground none, the colors and the events: 8, 1, 1 << 13, 1 << 11.)
            let which = 1 | 1 << 3 | 1 << 11 | 1 << 13;
            let [wide, high] = sides.map(i32::cast_unsigned);
            (x.window)(
                display,
                root,
                0,
                0,
                wide,
                high,
                0,
                visual.depth,
                1,
                visual.visual,
                which,
                &mut wishes,
            )
        };
        if window == 0 {
            return Err("the X server gives no window".into());
        }
        server.say_text(window, atoms.net_name, atoms.utf8, look.title.as_bytes());
        server.say_text(window, atoms.name, atoms.string, look.title.as_bytes());
        let class = format!("{0}\0{0}\0", look.id);
        server.say_text(window, atoms.class, atoms.string, class.as_bytes());
        let mut machine = [0_u8; 256];
        // SAFETY: a buffer as long as it says, less the zero that ends it.
        unsafe { libc::gethostname(machine.as_mut_ptr().cast(), 255) };
        let machine = machine.split(|byte| *byte == 0).next().unwrap_or_default();
        server.say_text(window, atoms.machine, atoms.string, machine);
        server.say(
            window,
            atoms.net_pid,
            atoms.cardinal,
            &[std::process::id().into()],
        );
        server.say(window, atoms.net_type, atoms.atom, &[atoms.net_type_normal]);
        server.say(
            window,
            atoms.protocols,
            atoms.atom,
            &[atoms.delete, atoms.net_ping],
        );
        server.say(window, atoms.dnd_aware, atoms.atom, &[5]);
        if let Some(icon) = &look.icon {
            let mut points = vec![c_ulong::from(icon.wide), c_ulong::from(icon.high)];
            let (each, _) = icon.points.as_chunks::<4>();
            let point =
                |[r, g, b, a]: &[u8; 4]| c_ulong::from(u32::from_be_bytes([*a, *r, *g, *b]));
            points.extend(each.iter().map(point));
            server.say(window, atoms.net_icon, atoms.cardinal, &points);
        }
        let hands = Hands::new(&server, window)?;
        let words = Words::new(&server, window);
        if let Some(words) = &words {
            // SAFETY: a plain call.
            unsafe { (x.select)(display, window, events | words.events(&server)) };
        }
        let mut keys_event = -1;
        // SAFETY: places for numbers.
        unsafe {
            let (mut major, mut minor) = (1, 0);
            let (code, error) = (&mut 0, &mut 0);
            if (x.keys)(
                display,
                code,
                &mut keys_event,
                error,
                &mut major,
                &mut minor,
            ) != 0
            {
                (x.keys_select)(display, KEYBOARD, KEYS_STATE, KEYS_HELD, KEYS_HELD);
            } else {
                keys_event = -1;
            }
            // (A key that is held is not told as let go of and pressed again.)
            (x.hold_quietly)(display, 1, std::ptr::null_mut());
        }
        let bell = Bell::new()?;
        let ring = bell.clone();
        let mut this = Self {
            window,
            hands,
            words,
            is_writing: false,
            share: Share::default(),
            bell,
            due: Arc::new(Due::new(move || ring.ring())),
            input: Input::default(),
            keys_event,
            last: 0,
            size: sides,
            at: [0; 2],
            scale,
            screens,
            settings: 0,
            is_mapped: false,
            is_hidden: false,
            is_full: false,
            is_large: false,
            icon: CursorIcon::Default,
            shapes: Vec::new(),
            is_over: false,
            thought: None,
            server,
        };
        this.hint(look.least, false);
        this.watch_settings();
        this.begin();
        Ok(this)
    }
    /// How small it may be, and whether it wants to be looked at.
    fn hint(&self, least: [f32; 2], is_urgent: bool) {
        let atoms = &self.server.atoms;
        let least = least.map(|side| (side * self.scale).round() as c_ulong);
        let mut sizes = [0; 18];
        // (The program says how large it is, and the least it can be.)
        sizes[0] = 1 << 3 | 1 << 4;
        [sizes[3], sizes[4]] = self.size.map(|side| side as c_ulong);
        [sizes[5], sizes[6]] = least;
        if least[0] > 0 {
            self.server
                .say(self.window, atoms.normal_hints, atoms.size_hints, &sizes);
        }
        // It wants the keys, and is to be seen.
        let flags = 1 | 1 << 1 | if is_urgent { 1 << 8 } else { 0 };
        let hints = [flags, 1, 1, 0, 0, 0, 0, 0, 0];
        self.server
            .say(self.window, atoms.hints, atoms.hints, &hints);
    }
    /// Shows it. Whoever started this is told that it is there.
    fn begin(&mut self) {
        let (server, atoms) = (&self.server, &self.server.atoms);
        let id = std::env::var("DESKTOP_STARTUP_ID")
            .ok()
            .filter(|id| !id.is_empty());
        if let Some(id) = &id {
            server.say_text(self.window, atoms.startup, atoms.utf8, id.as_bytes());
            // (The time stands at its end.)
            let time = id
                .rsplit_once("_TIME")
                .and_then(|(_, time)| time.parse().ok());
            self.last = time.unwrap_or(0);
        }
        // SAFETY: a plain call.
        unsafe { (server.x.map)(server.display, self.window) };
        if let Some(id) = id {
            // `remove: ID="..."`, in parts of twenty bytes.
            let id = id.replace('\\', "\\\\").replace('"', "\\\"");
            let mut text = format!("remove: ID=\"{id}\"").into_bytes();
            text.push(0);
            for (at, part) in text.chunks(20).enumerate() {
                let mut event = Event::new();
                let what = if at == 0 {
                    atoms.startup_begin
                } else {
                    atoms.startup_more
                };
                event.message = library::MessageEvent {
                    kind: kind::CLIENT_MESSAGE,
                    serial: 0,
                    is_sent: 1,
                    display: server.display,
                    window: self.window,
                    what,
                    format: 8,
                    with: [0; 5],
                };
                // SAFETY: twenty bytes of the forty (or twenty) there are; an event of this kind.
                unsafe {
                    let with = (&raw mut event.message.with).cast::<u8>();
                    std::ptr::copy_nonoverlapping(part.as_ptr(), with, part.len());
                    (server.x.send)(
                        server.display,
                        server.root,
                        0,
                        kind::WANTS_PROPERTIES,
                        &mut event,
                    );
                }
            }
        }
        server.flush();
    }
    fn close(mut self) {
        if let Some(words) = self.words.take() {
            words.end(&self.server);
        }
        // SAFETY: nothing draws into it any more.
        unsafe { (self.server.x.window_end)(self.server.display, self.window) };
        self.server.flush();
    }

    // -----------------------------------------------------------------------------------------------------------------
    // One frame after the other

    fn play(&mut self, stage: &mut Stage, egl: &Egl) -> Result<(), Failed> {
        loop {
            self.input.set_scale(self.scale * stage.ctx().zoom_factor());
            while let Some(mut event) = self.server.next() {
                self.hear(&mut event);
            }
            self.hear_drafts();
            if self.is_over {
                return Ok(());
            }
            if !self.input.is_empty() {
                self.due.now();
            }
            let is_seen = self.is_mapped && !self.is_hidden;
            if is_seen && self.due.take() {
                let input = self.take_input(stage, false);
                let size = self.size.map(i32::cast_unsigned);
                let wishes = stage.show(input, size);
                egl.swap().map_err(|lost| Failed::Lost(lost.0))?;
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
            let time = self
                .due
                .left()
                .map(|left| left.max(rest.unwrap_or_default()));
            self.server.wait(&[self.bell.file()], time);
            self.bell.hush();
        }
    }
    fn screen(&self) -> Option<&Screen> {
        let middle = [0, 1].map(|at| self.at[at] + self.size[at] / 2);
        let is_there = |screen: &&Screen| {
            (0..2).all(|at| (0..screen.size[at]).contains(&(middle[at] - screen.at[at])))
        };
        self.screens.iter().find(is_there).or(self.screens.first())
    }
    fn take_input(&mut self, stage: &Stage, is_unseen: bool) -> egui::RawInput {
        let zoom = stage.ctx().zoom_factor();
        let points = self.scale * zoom;
        let screen = self.screen();
        let viewport = ViewportInfo {
            fullscreen: Some(self.is_full),
            maximized: Some(self.is_large),
            minimized: Some(self.is_hidden),
            occluded: Some(is_unseen),
            monitor_size: screen.map(|screen| {
                let [wide, high] = screen.size.map(|side| side as f32 / points);
                egui::vec2(wide, high)
            }),
            monitor_refresh_rate: screen.and_then(|screen| screen.rate),
            ..ViewportInfo::default()
        };
        let size = self.size.map(i32::cast_unsigned);
        self.input.take(size, self.scale, zoom, viewport)
    }
    /// Does what the app asks for.
    fn grant(&mut self, wishes: stage::Wishes, stage: &Stage) {
        self.is_over |= wishes.closes();
        let (server, atoms) = (&self.server, &self.server.atoms);
        let state = |on: bool, one: Id, two: Id| {
            // (1: on, 0: off; and it is a program that asks.)
            let with = [on.into(), one, two, 1, 0];
            server.tell(server.root, self.window, atoms.net_state, with);
        };
        for command in &wishes.commands {
            match command {
                ViewportCommand::Fullscreen(on) => state(*on, atoms.net_full, 0),
                ViewportCommand::Maximized(on) => {
                    state(*on, atoms.net_large_v, atoms.net_large_h);
                }
                ViewportCommand::Minimized(true) => {
                    // `IconicState`
                    let with = [3, 0, 0, 0, 0];
                    server.tell(server.root, self.window, atoms.change_state, with);
                }
                // (Whoever is brought to the front is not put away any more.)
                ViewportCommand::Minimized(false) | ViewportCommand::Focus => {
                    let with = [1, self.last, 0, 0, 0];
                    server.tell(server.root, self.window, atoms.net_active, with);
                }
                ViewportCommand::RequestUserAttention(how) => {
                    self.hint([0.0; 2], *how != UserAttentionType::Reset);
                }
                _ => {}
            }
        }
        for command in wishes.output.commands {
            match command {
                OutputCommand::CopyText(text) => {
                    self.share.copy(server, self.window, self.last, text);
                }
                OutputCommand::TextSelectionSettled(text) => {
                    self.share.select(server, self.window, self.last, text);
                }
                _ => {}
            }
        }
        if self.icon != wishes.output.cursor_icon {
            self.icon = wishes.output.cursor_icon;
            self.shape();
        }
        if let Some(words) = &mut self.words {
            let wanted = wishes.output.ime;
            let was_writing = std::mem::replace(&mut self.is_writing, wanted.is_some());
            let is_other = wanted.is_some_and(|wanted| wanted.should_interrupt_composition);
            if (was_writing && wanted.is_none()) || is_other {
                words.give_up(&self.server);
            }
            if let Some(wanted) = wanted {
                let points = self.scale * stage.ctx().zoom_factor();
                let at = wanted.cursor_rect * points;
                words.place(&self.server, [at.min.x as i32, at.max.y as i32]);
            }
        }
        self.server.flush();
    }
    /// The pointer looks as it is to look.
    fn shape(&mut self) {
        let known = self.shapes.iter().find(|(icon, _)| *icon == self.icon);
        let shape = match known {
            Some((_, shape)) => *shape,
            None => {
                let shape = make_shape(&self.server, self.window, self.icon);
                self.shapes.push((self.icon, shape));
                shape
            }
        };
        // SAFETY: a plain call. (None is the one of whatever lies under the window.)
        unsafe { (self.server.x.shape)(self.server.display, self.window, shape) };
    }

    // -----------------------------------------------------------------------------------------------------------------
    // What the server says

    fn hear(&mut self, event: &mut Event) {
        // SAFETY: an event's number says of what kind it is.
        unsafe {
            // (An input method takes what is for it.)
            if (self.server.x.filter)(event, 0) != 0 {
                return;
            }
            match event.kind {
                kind::GENERIC => {
                    let display = self.server.display;
                    if (self.server.x.cookie)(display, event) == 0 {
                        return;
                    }
                    let cookie = event.cookie;
                    if cookie.extension == self.hands.extension {
                        let data = cookie.data.cast_const().cast();
                        let (server, input) = (&self.server, &mut self.input);
                        let last = &mut self.last;
                        let is_middle = self.hands.hear(server, cookie.event, data, input, last);
                        if is_middle {
                            let share = &self.share;
                            let selected = share.paste_selected(server, self.window, self.last);
                            input.paste_there(selected);
                        }
                    }
                    (self.server.x.cookie_end)(display, event);
                }
                kind::KEY_PRESS | kind::KEY_RELEASE => self.hear_key(&mut event.key),
                kind::MAPPING => {
                    (self.server.x.keys_changed)(event);
                }
                kind::FOCUS_IN | kind::FOCUS_OUT => {
                    let focus = event.focus;
                    // (Not when somebody holds the keyboard for a moment, and not for the pointer's sake.)
                    if matches!(focus.mode, 1 | 2) || matches!(focus.detail, 5..=7) {
                        return;
                    }
                    let is_focused = focus.kind == kind::FOCUS_IN;
                    self.input.focus(is_focused);
                    if let Some(words) = &self.words {
                        words.focus(&self.server, is_focused);
                    }
                    if is_focused {
                        let mut state = KeysState::default();
                        (self.server.x.keys_state)(self.server.display, KEYBOARD, &mut state);
                        self.input.hold(modifiers(state.held.into()));
                    }
                }
                kind::CONFIGURE => self.hear_place(&event.configure),
                kind::EXPOSE => self.due.now(),
                kind::MAP => {
                    self.is_mapped = true;
                    self.due.now();
                }
                kind::UNMAP => self.is_mapped = false,
                kind::DESTROY => self.is_over |= event.any.window == self.window,
                kind::PROPERTY => self.hear_property(&event.property),
                kind::SELECTION_CLEAR => self.share.lost(&self.server, event.clear.selection),
                kind::SELECTION_REQUEST => self.share.give(&self.server, &event.request),
                kind::CLIENT_MESSAGE => self.hear_message(&event.message),
                other if other == self.keys_event && event.keys.which == KEYS_STATE as c_int => {
                    self.input.hold(modifiers(event.keys.held));
                }
                _ => {}
            }
        }
    }
    fn hear_key(&mut self, event: &mut KeyEvent) {
        let is_down = event.kind == kind::KEY_PRESS;
        self.last = event.time;
        let said = match (&self.words, is_down) {
            (Some(words), true) => words.say(&self.server, event),
            _ => plain(&self.server, event),
        };
        let (symbol, text) = said;
        if event.code == 0 {
            // (No key: an input method wrote it.)
            if let Some(text) = text {
                self.input.compose(String::new(), None);
                self.input.write(text);
            }
            return;
        }
        let (server, share, window, last) = (&self.server, &self.share, self.window, self.last);
        let stroke = Stroke {
            key: keys::by_name(symbol),
            // (X counts keys from eight.)
            place: event.code.checked_sub(8).and_then(places::by_place),
            is_down,
            text,
        };
        self.input
            .key(stroke, &mut || share.paste(server, window, last));
    }
    fn hear_drafts(&mut self) {
        let drafts = self.words.as_ref().map(Words::drafts).unwrap_or_default();
        for draft in drafts {
            match draft {
                Draft::Shown(text, caret) => {
                    let caret = (!text.is_empty()).then_some(caret..caret);
                    self.input.compose(text.into_iter().collect(), caret);
                }
                Draft::Lost => {
                    // (Its library has taken it apart already; keys write what stands on them until there is another one.)
                    std::mem::forget(self.words.take());
                    self.words = Words::new(&self.server, self.window);
                }
            }
        }
    }
    fn hear_place(&mut self, told: &library::ConfigureEvent) {
        if told.window != self.window {
            return;
        }
        let size = [told.wide.max(1), told.high.max(1)];
        if self.size != size {
            self.size = size;
            self.due.now();
        }
        let (mut x, mut y, mut child) = (0, 0, 0);
        let server = &self.server;
        // SAFETY: places for the answer.
        let is_told = unsafe {
            (server.x.move_to)(
                server.display,
                self.window,
                server.root,
                0,
                0,
                &mut x,
                &mut y,
                &mut child,
            )
        };
        if is_told != 0 {
            self.at = [x, y];
        }
        self.rescale();
    }
    /// How large a point is there, unless somebody set it for all screens.
    fn rescale(&mut self) {
        let set = screens::set(&self.server);
        let scale = set
            .or(self.screen().map(|screen| screen.scale))
            .unwrap_or(1.0);
        if self.scale != scale {
            self.scale = scale;
            self.due.now();
        }
    }
    fn hear_property(&mut self, told: &library::PropertyEvent) {
        let atoms = self.server.atoms;
        if told.window == self.window && told.atom == atoms.net_state {
            let states = self.server.numbers(self.window, atoms.net_state);
            self.is_full = states.contains(&atoms.net_full);
            self.is_large = states.contains(&atoms.net_large_v);
            self.is_hidden = states.contains(&atoms.net_hidden);
            self.due.now();
        } else if (told.window == self.server.root && told.atom == atoms.resources)
            || (told.window == self.settings && told.atom == atoms.settings)
        {
            self.rescale();
        }
    }
    /// The desktop's settings are told to whoever watches the window they belong to.
    fn watch_settings(&mut self) {
        let server = &self.server;
        let (x, display) = (server.x, server.display);
        self.settings = screens::settings_window(server);
        // SAFETY: plain calls.
        unsafe {
            let wants = kind::WANTS_PROPERTIES | kind::WANTS_STRUCTURE;
            (x.select)(display, server.root, wants);
            if self.settings != 0 {
                (x.select)(display, self.settings, kind::WANTS_PROPERTIES);
            }
        }
    }
    fn hear_message(&mut self, told: &library::MessageEvent) {
        let atoms = self.server.atoms;
        let first = told.with[0] as c_ulong;
        if told.what == atoms.manager {
            // (Somebody new looks after the settings.)
            if told.with[1] as c_ulong == atoms.settings_owner {
                self.watch_settings();
                self.rescale();
            }
        } else if told.what == atoms.protocols && first == atoms.delete {
            self.is_over = true;
        } else if told.what == atoms.protocols && first == atoms.net_ping {
            // It still answers.
            let with = told.with.map(|number| number as c_ulong);
            let root = self.server.root;
            self.server.tell(root, root, atoms.protocols, with);
        } else {
            let files = self.share.hear(&self.server, self.window, told);
            if !files.is_empty() {
                self.input.drop_in(files);
            }
        }
    }
}
/// What a key says and writes without an input method.
fn plain(server: &Server, event: &mut KeyEvent) -> (u32, Option<String>) {
    let mut buffer = [0_u8; 32];
    let mut symbol = 0;
    let nothing: Handle = std::ptr::null_mut();
    // SAFETY: a buffer as long as it says, and a place for a number.
    let long = unsafe {
        let long = buffer.len() as c_int;
        (server.x.plain_text)(
            event,
            buffer.as_mut_ptr().cast(),
            long,
            &mut symbol,
            nothing,
        )
    };
    // (Its letters are those of the West.)
    let text = &buffer[..usize::try_from(long).unwrap_or(0).min(buffer.len())];
    let text: String = text.iter().copied().map(char::from).collect();
    (symbol as u32, (!text.is_empty()).then_some(text))
}
fn modifiers(held: c_uint) -> Modifiers {
    let ctrl = held & 1 << 2 != 0;
    Modifiers {
        alt: held & 1 << 3 != 0,
        ctrl,
        shift: held & 1 != 0,
        mac_cmd: false,
        command: ctrl,
    }
}
/// How the pointer looks: from the theme that is set, else from the server's own typeface. (0: as it is around the window.)
fn make_shape(server: &Server, window: Id, icon: CursorIcon) -> Id {
    use CursorIcon as Icon;
    let (names, plain): (&[&str], c_uint) = match icon {
        Icon::None => return no_shape(server, window),
        Icon::Default => (&["default", "left_ptr"], 68),
        Icon::PointingHand => (&["pointer", "hand2"], 60),
        Icon::Text => (&["text", "xterm"], 152),
        Icon::Wait => (&["wait", "watch"], 150),
        Icon::Progress => (&["progress", "left_ptr_watch"], 150),
        Icon::Crosshair => (&["crosshair", "cross"], 34),
        Icon::Move | Icon::AllScroll => (&["move", "fleur"], 52),
        Icon::Grab => (&["grab", "openhand"], 60),
        Icon::Grabbing => (&["grabbing", "closedhand"], 52),
        Icon::NotAllowed | Icon::NoDrop => (&["not-allowed", "crossed_circle"], 0),
        Icon::ResizeHorizontal | Icon::ResizeColumn | Icon::ResizeEast | Icon::ResizeWest => {
            (&["ew-resize", "sb_h_double_arrow"], 108)
        }
        Icon::ResizeVertical | Icon::ResizeRow | Icon::ResizeNorth | Icon::ResizeSouth => {
            (&["ns-resize", "sb_v_double_arrow"], 116)
        }
        Icon::Help => (&["help", "question_arrow"], 92),
        _ => (&["default", "left_ptr"], 68),
    };
    if let Ok(shapes) = Shapes::get() {
        for name in names {
            let name = CString::new(*name).unwrap_or_default();
            // SAFETY: a name that ends as it should.
            let shape = unsafe { (shapes.load)(server.display, name.as_ptr()) };
            if shape != 0 {
                return shape;
            }
        }
    }
    // SAFETY: a number of `<X11/cursorfont.h>`.
    unsafe { (server.x.shape_of_font)(server.display, plain) }
}
/// Nothing at all.
fn no_shape(server: &Server, window: Id) -> Id {
    let paint = Paint {
        pixel: 0,
        red: 0,
        green: 0,
        blue: 0,
        flags: 0,
        pad: 0,
    };
    let (x, display) = (server.x, server.display);
    // SAFETY: one point that is not there, of which the server keeps a copy.
    unsafe {
        let nothing = (x.bitmap)(display, window, [0].as_ptr(), 1, 1);
        let shape = (x.shape_of_bitmap)(display, nothing, nothing, &paint, &paint, 0, 0);
        (x.bitmap_end)(display, nothing);
        shape
    }
}
