//! `veylo --bench …` (feature `bench`, in no release): the same pages and the same presses each time, a frame every
//! sixtieth of a second, and what each of them cost. `tools/do.sh bench` runs it and sets the numbers beside those of the
//! versions before.
//!
//!   veylo --bench seed <pictures>                 makes the store (`VEYLO_DX_DATA`) everybody begins with
//!   veylo --bench start <pictures> <form>         from nothing to Home with its pictures, and five seconds of rest
//!   veylo --bench pages <pictures> <form> <out>   what somebody does, a line for each frame
//!
//!   veylo --bench guard <pictures>                fails where a frame asks for more than it may: see `bench/guard.rs`
//!   veylo --bench walk <pictures> <form> <steps>  goes wherever it is told, to look at a screen: see `bench/walk.rs`
//!
//! Forms: desk, phone, tv (that one wants `VEYLO_TV=1`, too). `VEYLO_BENCH_SHOTS=<folder>`: a picture of the end of each
//! scene; with `VEYLO_BENCH_FILM=open,back` one of each frame of these. `VEYLO_BENCH_WHO=<scene>,997`: who asks for memory in it, by every 997th time. `VEYLO_BENCH_LARGE`: what covers much of the screen at the end of each. `VEYLO_BENCH_ANEW=500`: so often are the letters of a page drawn anew, for a profile. `VEYLO_BENCH_BLIND`: nothing is drawn, for a machine whose graphics cannot be asked (a television over ssh).

mod count;
mod guard;
mod screen;
mod walk;
mod world;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::{Key, MouseWheelSource, PointerButton, TouchPhase};
use screen::{Hidden, Made, Tally, Watched};
use veylo_player::pictures::Picture;
use veylo_window::due::Due;
use veylo_window::input::{Input, Scrolled, Stroke};
use veylo_window::paint::Painter;
use veylo_window::stage::Stage;

/// When the screens of this frame were made.
static MADE: Mutex<Option<Instant>> = Mutex::new(None);
/// The film to be opened.
static OPEN: Mutex<Option<String>> = Mutex::new(None);
pub fn film_to_open() -> Option<String> {
    OPEN.lock().ok()?.take()
}
/// What the app came to on the way, and when: how long somebody waits for it.
static NOTES: Mutex<Vec<(Instant, String)>> = Mutex::new(Vec::new());
pub fn note(what: &str) {
    if let Ok(mut notes) = NOTES.lock() {
        notes.push((Instant::now(), what.to_owned()));
    }
}
const EACH: Duration = Duration::from_nanos(16_666_667);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Form {
    Desk,
    Phone,
    Tv,
}
impl Form {
    fn named(name: &str) -> Option<Self> {
        Some(match name {
            "desk" => Self::Desk,
            "phone" => Self::Phone,
            "tv" => Self::Tv,
            _ => return None,
        })
    }
    /// In pixels, and how many of them there are in a point.
    fn size(self) -> ([u32; 2], f32) {
        match self {
            Self::Desk | Self::Tv => ([1920, 1080], 1.),
            Self::Phone => ([1080, 2400], 2.625),
        }
    }
}

struct Run {
    stage: Stage,
    hidden: Option<Hidden>,
    due: Arc<Due>,
    input: Input,
    tally: Rc<Tally>,
    form: Form,
    /// In pixels, and how many of them there are in a point.
    size: ([u32; 2], f32),
    /// The time of the app, which goes on by a sixtieth of a second with each frame, and when that is due.
    time: f64,
    next: Instant,
    began: Instant,
    art_at: Option<Duration>,
    first_at: Option<Duration>,
    drawn: usize,
    lines: String,
    shots: Option<PathBuf>,
    pictures: PathBuf,
    /// Of which scene it is noted who asks for memory, and of every how many-th time.
    noted: Option<(String, u64)>,
}
impl Run {
    /// (`most`: what it may grow to, beside what its form has.)
    fn new(form: Form, most: [u32; 2], pictures: PathBuf, began: Instant) -> Result<Self, String> {
        let hidden = match std::env::var_os("VEYLO_BENCH_BLIND") {
            Some(_) => None,
            None => {
                let (size, _) = form.size();
                Some(Hidden::open([0, 1].map(|i| size[i].max(most[i])))?)
            }
        };
        let gl = hidden.as_ref().map(|hidden| Arc::clone(&hidden.gl));
        let tally = Rc::new(Tally::new());
        // SAFETY: the context stays current on this thread for as long as the program runs.
        let inner = gl
            .clone()
            .map(|gl| unsafe { Painter::new(gl, form == Form::Desk) })
            .transpose()?;
        let painter = Watched {
            inner,
            tally: Rc::clone(&tally),
        };
        let due = Arc::new(Due::new(|| {}));
        // SAFETY: as above.
        let stage = unsafe { Stage::new(Box::new(painter), gl, Arc::clone(&due), crate::made())? };
        let mut input = Input::default();
        input.focus(true);
        Ok(Self {
            stage,
            hidden,
            due,
            input,
            tally,
            form,
            size: form.size(),
            time: 1.,
            next: Instant::now(),
            began,
            art_at: None,
            first_at: None,
            drawn: 0,
            lines: String::new(),
            shots: std::env::var_os("VEYLO_BENCH_SHOTS").map(PathBuf::from),
            pictures,
            noted: std::env::var("VEYLO_BENCH_WHO").ok().and_then(|its| {
                let (scene, every) = its.split_once(',')?;
                Some((scene.to_owned(), every.parse().ok()?))
            }),
        })
    }
    /// The next sixtieth of a second: a frame if one is due. What it cost goes into the line of `scene`.
    fn step(&mut self, scene: Option<&str>) -> bool {
        // (Who measures does not sleep: a processor that wakes up is slow at first.)
        while Instant::now() < self.next {
            match scene {
                Some(_) => std::hint::spin_loop(),
                None => std::thread::sleep(self.next.saturating_duration_since(Instant::now())),
            }
        }
        self.next = (self.next + EACH).max(Instant::now());
        self.time += EACH.as_secs_f64();
        if !self.input.is_empty() {
            self.due.now();
        }
        if !self.due.take() {
            return false;
        }
        let (size, own) = self.size;
        let ctx = self.stage.ctx().clone();
        let mut input =
            self.input
                .take(size, own, ctx.zoom_factor(), egui::ViewportInfo::default());
        input.time = Some(self.time);
        self.tally.made.set(Made::default());
        self.tally.looking.set(0.);
        self.tally.has_art.set(false);
        self.tally.counted.set([0; 3]);
        let noted = self
            .noted
            .as_ref()
            .filter(|(of, _)| Some(of.as_str()) == scene);
        count::note(noted.map_or(0, |(_, every)| *every));
        let (since, before) = (Instant::now(), self.tally.count());
        self.stage.show(input, size);
        let all = since.elapsed().as_secs_f64() * 1e6;
        count::note(0);
        let (now, nobodys) = (self.tally.count(), self.tally.counted.get());
        let counted: [u64; 3] = std::array::from_fn(|i| now[i] - before[i] - nobodys[i]);
        if let Some(hidden) = &self.hidden {
            hidden.finish();
        }
        let mut made = self.tally.made.get();
        let at =
            |at: Option<Instant>| at.map_or(0., |at| at.duration_since(since).as_secs_f64() * 1e6);
        made.ui = at(MADE.lock().unwrap().take());
        made.triangles = at(self.tally.triangles_done.take()) - made.ui;
        made.drawn = since.elapsed().as_secs_f64() * 1e6
            - made.ui
            - made.triangles
            - self.tally.looking.get();
        // (What is left is the end of the frame, after the last that the app does in it.)
        made.told = all - made.ui - made.triangles - self.tally.looking.get();
        let [instructions, allocations, allocated] = counted.map(|many| many as f64);
        made.instructions = instructions / 1e3;
        (made.allocations, made.allocated) = (allocations, allocated);
        self.drawn += 1;
        self.first_at.get_or_insert_with(|| self.began.elapsed());
        if self.tally.has_art.get() {
            self.art_at = Some(self.began.elapsed());
        }
        if let Some(scene) = scene {
            let m = made;
            let _ = writeln!(
                self.lines,
                "{scene}\t{:.1}\t{:.1}\t{:.1}\t{:.1}\t{:.1}\t{}\t{}\t{}\t{}\t{}\t{}\t{:.3}",
                m.ui,
                m.triangles,
                m.told,
                m.drawn,
                m.instructions,
                m.allocations,
                m.allocated,
                m.calls,
                m.corners,
                m.sent,
                m.pictures,
                m.layers
            );
        }
        true
    }
    /// Goes on until nothing is on its way any more, or for so many seconds.
    fn settle(&mut self, most: f32) {
        let until = Instant::now() + Duration::from_secs_f32(most);
        let mut still = 0;
        while Instant::now() < until && still < 20 {
            let drew = self.step(None);
            still = if drew || world::quiet_for() < 300 {
                0
            } else {
                still + 1
            };
        }
    }
    fn scene(&mut self, name: &str, frames: usize, mut hand: impl FnMut(usize, &mut Input)) {
        // (Its time is that of the app: the scene begins when whatever was before it is done.)
        self.tally.same.take();
        for frame in 0..frames {
            let (_, own) = self.size;
            self.input.set_scale(own * self.stage.ctx().zoom_factor());
            hand(frame, &mut self.input);
            self.step(Some(name));
            if let Some(folder) = self.shots.as_ref().filter(|_| films(name)) {
                self.shoot(&folder.join("film"), &format!("{name}-{frame:03}"));
            }
        }
        let _ = writeln!(self.lines, "#same\t{name}\t{}", self.tally.same.get());
        self.ends(name);
        self.settle(2.5);
    }
    /// The same page when nobody has written a letter yet.
    fn anew(&mut self, name: &str) {
        let many = std::env::var("VEYLO_BENCH_ANEW").map_or(20, |many| many.parse().unwrap_or(20));
        for _ in 0..many {
            self.stage.ctx().forget_letters();
            self.stage.ctx().request_repaint();
            self.step(Some(name));
        }
    }
    fn ends(&self, name: &str) {
        if let Some(folder) = &self.shots {
            self.shoot(folder, name);
        }
        if self.tally.wants_large.get() {
            println!("{name}\n{}", self.tally.large.borrow());
        }
    }
    /// The same page again and again, as an animation somewhere on it has it drawn.
    fn still(&mut self, name: &str) {
        for _ in 0..90 {
            self.stage.ctx().request_repaint();
            self.step(Some(name));
        }
        self.ends(name);
    }
    /// A film, if there is one beside the pictures: its controls come (by `hand`), go, and it goes on without them.
    fn film(&mut self, hand: impl FnMut(usize, &mut Input)) {
        let film = self.pictures.join("film.mkv");
        if !film.is_file() {
            return;
        }
        *OPEN.lock().unwrap() = Some(film.to_string_lossy().into_owned());
        for _ in 0..360 {
            self.step(None);
        }
        self.scene("film-controls", 120, hand);
        for _ in 0..240 {
            self.step(None);
        }
        self.scene("film", 120, |_, _| {});
    }
    fn shoot(&self, folder: &Path, name: &str) {
        let (size, _) = self.size;
        // SAFETY: the context is this thread's.
        let image = unsafe { self.stage.painter().read(size) };
        let [wide, high] = image.resolution();
        let bytes = image
            .pixels()
            .iter()
            .flat_map(|p| [p.r(), p.g(), p.b()])
            .collect();
        if let Some(its) = Picture::new(wide, high, 3, bytes) {
            let _ = std::fs::create_dir_all(folder);
            let _ = std::fs::write(
                folder.join(format!("{:?}-{name}.png", self.form).to_lowercase()),
                its.as_png(),
            );
        }
    }
}
/// Of which scenes every frame is kept.
fn films(name: &str) -> bool {
    let which = std::env::var("VEYLO_BENCH_FILM").unwrap_or_default();
    which.split(',').any(|its| its == name)
}
fn key(input: &mut Input, key: Key, is_down: bool) {
    let stroke = Stroke {
        key: Some(key),
        place: Some(key),
        is_down,
        text: None,
    };
    input.key(stroke, &mut || None);
}
/// Pressed in this frame and let go of three later; `every` so many frames once more.
fn presses(which: Key, every: usize, most: usize) -> impl FnMut(usize, &mut Input) {
    move |frame, input| {
        if frame / every < most {
            match frame % every {
                0 => key(input, which, true),
                3 => key(input, which, false),
                _ => {}
            }
        }
    }
}
fn click(at: [f32; 2]) -> impl FnMut(usize, &mut Input) {
    move |frame, input| match frame {
        0 => input.point(at),
        6 => input.button(PointerButton::Primary, true),
        9 => input.button(PointerButton::Primary, false),
        _ => {}
    }
}
fn tap(at: [f32; 2]) -> impl FnMut(usize, &mut Input) {
    move |frame, input| match frame {
        0 => input.touch(99, TouchPhase::Start, at, None),
        4 => input.touch(99, TouchPhase::End, at, None),
        _ => {}
    }
}
fn wheel(by: egui::Vec2, every: usize, most: usize) -> impl FnMut(usize, &mut Input) {
    move |frame, input| {
        if frame % every == 0 && frame / every < most {
            input.scroll(
                Scrolled::Lines(by),
                TouchPhase::Move,
                MouseWheelSource::Wheel,
            );
        }
    }
}
/// A finger that goes from one place to another in twelve frames, and lets go in full flight.
fn flick(from: [f32; 2], to: [f32; 2], every: usize, most: usize) -> impl FnMut(usize, &mut Input) {
    move |frame, input| {
        let (turn, step) = (frame / every, frame % every);
        if turn >= most {
            return;
        }
        let part = step as f32 / 12.;
        let at = [0, 1].map(|i| from[i] + (to[i] - from[i]) * part.min(1.));
        match step {
            0 => input.touch(turn as u64, TouchPhase::Start, at, None),
            1..=12 => input.touch(turn as u64, TouchPhase::Move, at, None),
            13 => input.touch(turn as u64, TouchPhase::End, at, None),
            _ => {}
        }
    }
}
fn writes(text: &'static str, every: usize) -> impl FnMut(usize, &mut Input) {
    move |frame, input| {
        if let Some(letter) = text
            .chars()
            .nth(frame / every)
            .filter(|_| frame % every == 0)
        {
            let its = Key::from_name(&letter.to_uppercase().to_string());
            let text = Some(letter.to_string());
            input.key(
                Stroke {
                    key: its,
                    place: its,
                    is_down: true,
                    text,
                },
                &mut || None,
            );
            input.key(
                Stroke {
                    key: its,
                    place: its,
                    is_down: false,
                    text: None,
                },
                &mut || None,
            );
        }
    }
}

fn desk(run: &mut Run) {
    run.input.point([960., 1040.]);
    run.settle(1.);
    run.still("home");
    run.scene("hover", 150, |frame, input| {
        input.point([300. + 9. * frame as f32, 800.])
    });
    run.scene("shelf", 150, |frame, input| {
        if frame == 0 {
            input.point([960., 800.]);
        }
        wheel(egui::vec2(-1., 0.), 8, 12)(frame, input);
    });
    run.scene("scroll", 300, wheel(egui::vec2(0., -1.), 5, 50));
    run.scene("open", 90, click([730., 420.]));
    run.still("title");
    run.scene("title-scroll", 120, wheel(egui::vec2(0., -1.), 6, 12));
    run.scene("back", 90, presses(Key::Escape, 90, 1));
    run.scene("scroll-back", 180, wheel(egui::vec2(0., 3.), 4, 40));
    for (name, x) in [("picks", 280.), ("library", 338.), ("settings", 398.)] {
        run.scene(name, 90, click([x, 47.]));
    }
    run.anew("settings-anew");
    run.scene("search", 60, click([1838., 47.]));
    run.scene("write", 180, writes("interstellar", 10));
    run.scene("leave", 60, presses(Key::Escape, 60, 1));
    run.film(|frame, input| {
        if frame % 2 == 0 {
            input.point([700. + 2. * frame as f32, 500.]);
        }
    });
}
fn phone(run: &mut Run) {
    run.still("home");
    run.scene("shelf", 120, flick([900., 1950.], [200., 1950.], 60, 2));
    run.scene("scroll", 300, flick([540., 1900.], [540., 500.], 60, 4));
    run.scene("open", 90, tap([240., 700.]));
    run.still("title");
    run.scene(
        "title-scroll",
        120,
        flick([540., 1900.], [540., 700.], 60, 2),
    );
    run.scene("back", 90, presses(Key::Escape, 90, 1));
    run.scene(
        "scroll-back",
        240,
        flick([540., 700.], [540., 2200.], 40, 5),
    );
    for (name, x) in [
        ("picks", 324.),
        ("search", 540.),
        ("library", 756.),
        ("settings", 972.),
    ] {
        run.scene(name, 90, tap([x, 2310.]));
    }
    run.film(tap([540., 1200.]));
}
fn tv(run: &mut Run) {
    // (The first press only says that there is a remote.)
    run.scene("wake", 30, presses(Key::ArrowDown, 30, 1));
    run.still("home");
    run.scene("right", 240, presses(Key::ArrowRight, 12, 16));
    run.scene("down", 240, presses(Key::ArrowDown, 24, 9));
    run.scene("up", 120, presses(Key::ArrowUp, 10, 9));
    run.scene("open", 90, presses(Key::Enter, 90, 1));
    run.still("title");
    run.scene("title-down", 120, presses(Key::ArrowDown, 20, 5));
    run.scene("back", 90, presses(Key::Escape, 90, 1));
    run.scene("left", 180, presses(Key::ArrowLeft, 8, 20));
    for name in ["spine-1", "spine-2", "spine-3", "spine-4"] {
        run.scene(name, 90, presses(Key::ArrowDown, 90, 1));
    }
    run.anew("search-anew");
    run.film(presses(Key::ArrowDown, 30, 3));
}

/// What this program is asked for, if it is.
pub fn asked(words: &[&str]) -> bool {
    let Some(at) = words.iter().position(|word| *word == "--bench") else {
        return false;
    };
    let words = &words[at + 1..];
    if let Err(why) = run(words) {
        eprintln!("bench: {why}");
        std::process::exit(1);
    }
    // (Nothing is to be kept, and no thread to be waited for.)
    std::process::exit(0);
}
fn run(words: &[&str]) -> Result<(), String> {
    let (what, folder) = match words {
        [what, folder, ..] => (*what, PathBuf::from(folder)),
        _ => return Err("what, and the folder of the pictures?".into()),
    };
    if what == "guard" {
        return guard::all(&folder);
    }
    if std::env::var_os("VEYLO_DX_DATA").is_none() {
        return Err("a store of its own, please (VEYLO_DX_DATA)".into());
    }
    world::paint(&folder);
    // (VEYLO_BENCH_AWAY: nobody answers, as where there is no network.)
    if std::env::var_os("VEYLO_BENCH_AWAY").is_none() {
        world::open(folder.clone()).map_err(|why| format!("port {}: {why}", world::PORT))?;
    }
    if what == "seed" {
        crate::ready();
        let runtime = crate::backend::runtime().map_err(|why| why.to_string())?;
        runtime
            .block_on(world::settle_in())
            .map_err(|why| why.to_string())?;
        crate::backend::save_before_the_end(Duration::from_secs(5));
        return Ok(());
    }
    let form = words
        .get(2)
        .and_then(|name| Form::named(name))
        .ok_or("which form?")?;
    let began = Instant::now();
    if !crate::ready() {
        return Err("no store".into());
    }
    let most = match what {
        "walk" => walk::MOST,
        _ => [0, 0],
    };
    let mut run = Run::new(form, most, folder, began)?;
    let told = Arc::new(|_: &mut egui::Ui| *MADE.lock().unwrap() = Some(Instant::now()));
    run.stage.ctx().on_end_pass("bench", told);
    if what == "held" {
        return guard::held(&mut run);
    }
    if what == "walk" {
        run.stage.ctx().on_end_pass("walk", Arc::new(walk::read));
        // (Or else the first thing that is filmed is the start itself.)
        if !words.get(3).is_some_and(|step| step.starts_with("film=")) {
            run.settle(8.);
        }
        return walk::go(&mut run, &words[3..]);
    }
    if what == "start" {
        // (After five seconds the index behind Search is made ready: that is a part of the start, too.)
        let until = Instant::now() + Duration::from_secs(7);
        while Instant::now() < until {
            run.step(None);
        }
        let [processor, memory, most] = count::used();
        let (drawn, at) = (run.drawn, Instant::now());
        // (As a window waits: until a frame is due, and not sixty times a second.)
        while at.elapsed() < Duration::from_secs(5) {
            let most = Duration::from_millis(500);
            std::thread::sleep(run.due.left().unwrap_or(most).min(most));
            run.step(None);
        }
        let [later, ..] = count::used();
        let ms = |at: Option<Duration>| at.map_or(-1., |at| at.as_secs_f64() * 1e3);
        println!(
            "first {:.1}\npictures {:.1}\nprocessor {processor:.1}\nmemory {memory:.1}\nmemory-most {most:.1}\nrest-frames {:.2}\nrest-processor {:.3}",
            ms(run.first_at),
            ms(run.art_at),
            (run.drawn - drawn) as f64 / 5.,
            (later - processor) / 5.,
        );
        if let Some(folder) = run.shots.clone() {
            run.shoot(&folder, "start");
        }
        return Ok(());
    }
    run.tally
        .wants_large
        .set(std::env::var_os("VEYLO_BENCH_LARGE").is_some());
    run.settle(12.);
    if let Some(folder) = run.shots.clone() {
        run.shoot(&folder, "first");
    }
    match form {
        Form::Desk => desk(&mut run),
        Form::Phone => phone(&mut run),
        Form::Tv => tv(&mut run),
    }
    let name = run.hidden.as_ref().map_or("nothing", |hidden| &hidden.name);
    eprintln!("bench: {form:?}, drawn by {name}, {} frames", run.drawn);
    if run.noted.is_some() {
        println!("{}", count::noted());
    }
    let out = words.get(3).ok_or("where to?")?;
    std::fs::write(out, &run.lines).map_err(|why| why.to_string())?;
    // (As somebody closes it: what is kept for the next start is written.)
    run.stage.close();
    Ok(())
}
