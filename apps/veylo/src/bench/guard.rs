//! What a frame may cost at most: of the numbers of the benchmark those that are the same on any machine, so that the
//! one that builds every change on GitHub holds them, too. Nothing is drawn, and no time is taken.
//!
//!   veylo --bench guard <pictures>   makes a store, and looks at the three forms one after the other
//!
//! A page is drawn anew ninety times, and what it asks for is counted. Then nobody touches anything: nothing is to go on
//! drawing.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use egui::Key;

use super::{click, flick, presses, tap, wheel, Form, Run};

/// Form and page; how often a frame of it asks for memory, calls of the graphics, corners, and how often the screen is
/// painted. Who makes one of them smaller writes it here; who makes one larger says why.
const HELD: [(&str, &str, [f64; 4]); 6] = [
    ("desk", "home", [453., 54., 14749., 2.29]),
    ("desk", "title", [365., 23., 10639., 1.94]),
    ("phone", "home", [312., 24., 7773., 2.51]),
    ("phone", "title", [255., 18., 8261., 2.13]),
    ("tv", "home", [363., 22., 6721., 1.94]),
    ("tv", "title", [214., 24., 10248., 1.82]),
];
const NAMES: [&str; 4] = ["asked for memory", "calls", "corners", "screens painted"];
/// What one machine does a little differently from another.
const MORE: f64 = 1.1;

/// Every form in a program of its own: what it is is known from its start on.
pub fn all(pictures: &Path) -> Result<(), String> {
    let own = std::env::current_exe().map_err(|why| why.to_string())?;
    let store = veylo_base::temp::folder().map_err(|why| why.to_string())?;
    let run = |words: &[&str], tv: bool| {
        let mut its = Command::new(&own);
        its.arg("--bench").args(words);
        // (No service of the real world has a say in it.)
        for name in ["http_proxy", "https_proxy"] {
            its.env(name, "http://127.0.0.1:1");
        }
        its.env("no_proxy", "127.0.0.1")
            .env("LANG", "en_US.UTF-8")
            .env("VEYLO_BENCH_BLIND", "1")
            .env("VEYLO_BENCH_SMALL", "1")
            .env("VEYLO_DX_DATA", store.path());
        if tv {
            its.env("VEYLO_TV", "1");
        }
        its.status().is_ok_and(|status| status.success())
    };
    let folder = pictures.to_string_lossy();
    if !run(&["seed", &folder], false) {
        return Err("no store could be made".into());
    }
    let forms = ["desk", "phone", "tv"];
    let bad = forms.map(|form| !run(&["held", &folder, form], form == "tv"));
    match bad.contains(&true) {
        true => Err("a frame costs more than it may (see above, and bench/guard.rs)".into()),
        false => Ok(()),
    }
}
pub fn held(run: &mut Run) -> Result<(), String> {
    run.settle(20.);
    // (A television's first words of itself stay for four seconds.)
    idle(run, 6.);
    run.still("home");
    let mut bad = rest(run, "home");
    match run.form {
        Form::Desk => {
            run.input.point([960., 800.]);
            run.scene("walk", 300, wheel(egui::vec2(0., -1.), 5, 50));
            run.scene("walk", 90, click([730., 420.]));
        }
        Form::Phone => {
            run.scene("walk", 300, flick([540., 1900.], [540., 500.], 60, 4));
            run.scene("walk", 90, tap([240., 700.]));
        }
        Form::Tv => {
            run.scene("walk", 60, presses(Key::ArrowDown, 20, 2));
            run.scene("walk", 60, presses(Key::Enter, 60, 1));
        }
    }
    run.settle(20.);
    run.still("title");
    bad |= rest(run, "title");
    if run.form == Form::Tv {
        run.scene("walk", 60, presses(Key::Escape, 60, 1));
        run.scene("walk", 120, presses(Key::ArrowLeft, 20, 2));
        run.settle(20.);
        bad |= rest(run, "menu");
    }
    let form = format!("{:?}", run.form).to_lowercase();
    for (_, page, most) in HELD.iter().filter(|its| its.0 == form) {
        let now = mean(&run.lines, page);
        for ((name, now), most) in NAMES.iter().zip(now).zip(most) {
            let word = match now / most {
                by if by > MORE => "TOO MUCH",
                by if by < 0.9 => "less now: write it down",
                _ => "",
            };
            bad |= word == "TOO MUCH";
            println!("{form:6} {page:6} {name:17} {now:9.2} of {most:9.2}  {word}");
        }
    }
    match bad {
        true => Err(format!("{form} costs more than it may")),
        false => Ok(()),
    }
}
/// Nobody touches anything for so many seconds: how many frames are drawn.
fn idle(run: &mut Run, seconds: f32) -> usize {
    let (before, since) = (run.drawn, Instant::now());
    while since.elapsed() < Duration::from_secs_f32(seconds) {
        std::thread::sleep(Duration::from_millis(5));
        run.step(None);
    }
    run.drawn - before
}
/// Whether something goes on drawing at rest. (A few frames there may be: where nobody answers, each question that is
/// given up is one.)
fn rest(run: &mut Run, page: &str) -> bool {
    const MOST: usize = 10;
    run.settle(20.);
    let drawn = idle(run, 3.);
    let word = if drawn > MOST { "TOO MUCH" } else { "" };
    println!("{:?} {page}: {drawn} frames at rest  {word}", run.form);
    drawn > MOST
}
/// Of all frames of a page, in the order of [`NAMES`].
fn mean(lines: &str, page: &str) -> [f64; 4] {
    let rows = lines.lines().filter_map(|line| {
        let mut row = line.split('\t');
        (row.next() == Some(page)).then(|| row.filter_map(|cell| cell.parse().ok()).collect())
    });
    let rows: Vec<Vec<f64>> = rows.collect();
    // (As they stand in a line: see `Run::step`.)
    [5, 7, 8, 11].map(|cell| {
        let all = rows.iter().filter_map(|row| row.get(cell));
        all.sum::<f64>() / rows.len().max(1) as f64
    })
}
