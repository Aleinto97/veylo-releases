//! Hands for the window of the benchmark: goes wherever a few words say, for somebody who wants to look at a screen (or
//! at every frame of something that moves) without a display. Nothing is measured.
//!
//!   veylo --bench walk <pictures> <form> press=Library shot=library wheel=600 shot=further film=open*40 press=Dune
//!
//! - `press=<words>`, `over=<words>`: what has these words on it (`#2` after them: the second such), pressed or pointed at
//! - `at=<x>,<y>`, `to=<x>,<y>`: a place, in pixels, pressed or pointed at
//! - `key=<name>*<times>`, `write=<text>`, `wheel=<points down>`, `side=<points to the right>`
//! - `drag=<x>,<y>,<x>,<y>*<frames>`: a finger that goes from one place to the other, and lets go there
//! - `size=<wide>x<high>`: the window (or the phone, held on its side) has another size from now on
//! - `wait=<frames>`, `rest` (until nothing is on its way), `shot=<name>`
//! - `film=<name>*<frames>`: every frame of the next step is kept, and so many after it (as the first word: from the
//!   start of the app on, with a `wait` after it)
//! - `cost=<name>*<frames>`: what each frame of the next step costs, and of so many after it
//! - `memory`: what the program has of it now
//! - `play`: the film beside the pictures; `words`: all there is to read now
//! - `moves=<words>`: presses what has these words on it, and waits until a film moves: when it came to what on the way
//!
//! At its end it names every line that was shown in English while the app speaks Italian.

use std::collections::BTreeSet;
use std::sync::Mutex;
use std::time::Instant;

use egui::{Key, Pos2, Rect, Shape, TouchPhase};

use super::{click, presses, tap, wheel, writes, Form, Input, Run, NOTES, OPEN};

/// How large a window may be made here.
pub const MOST: [u32; 2] = [2560, 2400];

/// What is done in each frame.
type Hand = Box<dyn FnMut(usize, &mut Input)>;
/// What is written on the screen, and where; from below to above.
static WRITTEN: Mutex<Vec<(String, Rect)>> = Mutex::new(Vec::new());
/// What was written in English and should not have been.
static UNSAID: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Reads the screens as they are made.
pub fn read(ui: &mut egui::Ui) {
    fn look(shape: &Shape, clip: Rect, to: &mut Vec<(String, Rect)>) {
        match shape {
            Shape::Vec(all) => all.iter().for_each(|its| look(its, clip, to)),
            Shape::Ending(its) => look(&its.0, clip, to),
            Shape::Text(its) if its.opacity_factor > 0.4 => {
                let place = its.visual_bounding_rect().intersect(clip);
                if place.is_positive() {
                    to.push((its.galley.text().to_owned(), place));
                }
            }
            _ => {}
        }
    }
    let mut all = Vec::new();
    ui.ctx().graphics(|layers| {
        for (_, list) in layers.in_order() {
            for its in list.all_entries() {
                look(&its.shape, its.clip_rect, &mut all);
            }
        }
    });
    if crate::lang::italian() {
        let english = all
            .iter()
            .filter(|(text, _)| crate::lang::say(text) != text);
        UNSAID
            .lock()
            .unwrap()
            .extend(english.map(|(text, _)| text.clone()));
    }
    *WRITTEN.lock().unwrap() = all;
}
/// In the middle of what has these words on it: all it says, or else a part of it.
fn place(words: &str) -> Result<Pos2, String> {
    let (words, which) = match words.rsplit_once('#') {
        Some((words, which)) => (words, which.parse::<usize>().map_err(|_| "which one?")?),
        None => (words, 1),
    };
    let all = WRITTEN.lock().unwrap();
    let whole = all.iter().filter(|(text, _)| text == words);
    let part = all
        .iter()
        .filter(|(text, _)| text != words && text.contains(words));
    let found = whole.chain(part).nth(which - 1);
    found
        .map(|(_, place)| place.center())
        .ok_or_else(|| format!("nothing says {words:?}"))
}
fn pair(words: &str) -> Result<[f32; 2], String> {
    let (x, y) = words.split_once(',').ok_or("x,y")?;
    let number = |its: &str| its.parse::<f32>().map_err(|why| why.to_string());
    Ok([number(x)?, number(y)?])
}
fn times(words: &str) -> Result<(&str, usize), String> {
    match words.rsplit_once('*') {
        Some((words, many)) => Ok((words, many.parse().map_err(|_| "how often?")?)),
        None => Ok((words, 1)),
    }
}
/// What the frames of `scene` cost, in the middle and the worst of them.
fn price_of(lines: &str, scene: &str) -> String {
    let ours = lines.lines().filter_map(|line| {
        let (name, rest) = line.split_once('\t')?;
        let numbers = rest.split('\t').filter_map(|n| n.parse::<f64>().ok());
        (name == scene).then(|| numbers.collect::<Vec<f64>>())
    });
    let ours: Vec<Vec<f64>> = ours.filter(|its| its.len() >= 9).collect();
    let of = |what: &dyn Fn(&[f64]) -> f64| {
        let mut all: Vec<f64> = ours.iter().map(|its| what(its)).collect();
        all.sort_by(f64::total_cmp);
        let worst = all.last().copied().unwrap_or(0.);
        format!(
            "{:.1} (worst {worst:.1})",
            all.get(all.len() / 2).unwrap_or(&0.)
        )
    };
    format!(
        "{scene}: {} frames, processor {} ms, {} million instructions, asks for memory {}, corners {}",
        ours.len(),
        of(&|its| (its[0] + its[1]) / 1e3),
        of(&|its| its[4] / 1e3),
        of(&|its| its[5]),
        of(&|its| its[8]),
    )
}
pub fn go(run: &mut Run, steps: &[&str]) -> Result<(), String> {
    let folder = run
        .shots
        .take()
        .ok_or("where to? (VEYLO_BENCH_SHOTS=<folder>)")?;
    let form = run.form;
    // What the next step is filmed as, and for how long after it.
    let filmed = std::cell::RefCell::new(None::<(String, usize)>);
    // The same of what it costs.
    let priced = std::cell::RefCell::new(None::<(String, usize)>);
    let act = |run: &mut Run, frames: usize, mut hand: Hand| {
        let (film, price) = (filmed.take(), priced.take());
        let after = film.as_ref().or(price.as_ref()).map_or(0, |its| its.1);
        let scene = price.as_ref().map(|(name, _)| name.as_str());
        for frame in 0..frames + after {
            let (_, own) = run.size;
            run.input.set_scale(own * run.stage.ctx().zoom_factor());
            hand(frame, &mut run.input);
            run.step(scene);
            if let Some((name, _)) = &film {
                run.shoot(&folder.join("film"), &format!("{name}-{frame:03}"));
            }
        }
        if let Some(scene) = scene {
            println!("{}", price_of(&run.lines, scene));
        }
        if film.is_none() {
            run.settle(2.5);
        }
    };
    let press = |run: &mut Run, at: [f32; 2]| {
        if form == Form::Phone {
            act(run, 20, Box::new(tap(at)));
        } else {
            act(run, 20, Box::new(click(at)));
        }
    };
    for step in steps {
        let (does, words) = step.split_once('=').unwrap_or((step, ""));
        let pixels = run.stage.ctx().pixels_per_point();
        let on = |words: &str| place(words).map(|at| [at.x * pixels, at.y * pixels]);
        match does {
            "press" => press(run, on(words)?),
            "over" => {
                let at = on(words)?;
                act(run, 30, Box::new(move |_, input| input.point(at)));
            }
            "at" => press(run, pair(words)?),
            "to" => {
                let at = pair(words)?;
                act(run, 30, Box::new(move |_, input| input.point(at)));
            }
            "drag" => {
                let (places, many) = times(words)?;
                let (from, to) = places
                    .match_indices(',')
                    .nth(1)
                    .map(|(at, _)| places.split_at(at))
                    .ok_or("x,y,x,y")?;
                let (from, to) = (pair(from)?, pair(&to[1..])?);
                let many = many.max(2);
                let hand = move |frame: usize, input: &mut Input| {
                    let part = (frame as f32 / (many - 1) as f32).min(1.);
                    let at = [0, 1].map(|i| from[i] + (to[i] - from[i]) * part);
                    let phase = match frame {
                        0 => TouchPhase::Start,
                        _ if frame < many => TouchPhase::Move,
                        _ if frame == many => TouchPhase::End,
                        _ => return,
                    };
                    input.touch(98, phase, at, None);
                };
                act(run, many + 1, Box::new(hand));
            }
            "size" => {
                let (wide, high) = words.split_once('x').ok_or("<wide>x<high>")?;
                let number = |its: &str| its.parse::<u32>().map_err(|why| why.to_string());
                let size = [number(wide)?, number(high)?];
                if (0..2).any(|i| size[i] < 64 || size[i] > MOST[i]) {
                    return Err(format!("no more than {MOST:?}"));
                }
                run.size.0 = size;
                run.stage.ctx().request_repaint();
                run.settle(2.5);
            }
            "key" => {
                let (name, many) = times(words)?;
                let key = Key::from_name(name).ok_or_else(|| format!("no key {name}"))?;
                act(run, 12 * many + 12, Box::new(presses(key, 12, many)));
            }
            "write" => {
                let words: &'static str = String::from(words).leak();
                act(
                    run,
                    4 * words.chars().count() + 30,
                    Box::new(writes(words, 4)),
                );
            }
            "wheel" | "side" => {
                let far: f32 = words.parse().map_err(|_| "how far?")?;
                let many = (far.abs() / 50.).ceil() as usize;
                let by = far / many as f32 / -50.;
                let by = match does {
                    "wheel" => egui::vec2(0., by),
                    _ => egui::vec2(by, 0.),
                };
                act(run, 2 * many + 30, Box::new(wheel(by, 2, many)));
            }
            "wait" => {
                let many = words.parse().map_err(|_| "how many?")?;
                let is_filmed = filmed.borrow().is_some();
                match is_filmed {
                    true => act(run, many, Box::new(|_, _| {})),
                    false => (0..many).for_each(|_| _ = run.step(None)),
                }
            }
            "rest" => run.settle(4.),
            "play" => {
                *OPEN.lock().unwrap() = Some(run.pictures.join("film.mkv").display().to_string());
                (0..240).for_each(|_| _ = run.step(None));
            }
            "shot" => run.shoot(&folder, words),
            "memory" => {
                let [_, now, most] = super::count::used();
                println!("memory {now:.1} MB, {most:.1} at most");
            }
            "moves" => {
                let (at, pressed) = (on(words)?, Instant::now());
                NOTES.lock().unwrap().clear();
                let mut hand: Hand = match form {
                    Form::Phone => Box::new(tap(at)),
                    _ => Box::new(click(at)),
                };
                let (_, own) = run.size;
                let is_there = || {
                    let notes = NOTES.lock().unwrap();
                    notes
                        .iter()
                        .any(|(_, what)| matches!(what.as_str(), "Moves" | "Over"))
                };
                let mut frame = 0;
                while !is_there() && pressed.elapsed().as_secs() < 30 {
                    run.input.set_scale(own * run.stage.ctx().zoom_factor());
                    hand(frame, &mut run.input);
                    run.step(None);
                    frame += 1;
                }
                let notes = NOTES.lock().unwrap();
                let notes = notes.iter().map(|(when, what)| {
                    let ms = when.saturating_duration_since(pressed).as_millis();
                    format!("{what} {ms}")
                });
                println!("{}", notes.collect::<Vec<_>>().join(", "));
            }
            "film" => {
                let (name, many) = times(words)?;
                filmed.replace(Some((name.to_owned(), many)));
            }
            "cost" => {
                let (name, many) = times(words)?;
                priced.replace(Some((name.to_owned(), many)));
            }
            "words" => {
                for (text, place) in WRITTEN.lock().unwrap().iter() {
                    let at = place.center();
                    println!("{:5.0} {:5.0}  {text:?}", at.x, at.y);
                }
            }
            _ => return Err(format!("{step:?}?")),
        }
    }
    for line in UNSAID.lock().unwrap().iter() {
        println!("in English: {line:?}");
    }
    Ok(())
}
