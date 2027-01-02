//! How fast Veylo is: runs a Veylo built with the feature `bench` (apps/veylo/src/bench.rs) again and again, always the
//! same way, keeps its numbers under a name, and sets them beside the best there were before.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use veylo_base::ensure;
use veylo_base::error::{Context, Result};

use crate::Words;

pub const HOW: &str = "<veylo with the feature bench> --as <name> [--folder <where numbers are kept>] [--runs 5] [--forms desk,phone,tv]
    or: --show <name> [--against <name>]   numbers that are there already
    the same pages, presses and film each time; every number beside the best of the versions before";

/// What is written for a frame, in its order.
const PARTS: [&str; 12] = [
    "ui",
    "triangles",
    "told",
    "drawn",
    "instructions",
    "allocations",
    "allocated",
    "calls",
    "corners",
    "sent",
    "pictures",
    "layers",
];
type Scores = BTreeMap<String, f64>;

fn median(mut all: Vec<f64>) -> f64 {
    all.sort_by(f64::total_cmp);
    match all.len() {
        0 => 0.,
        many if many % 2 == 1 => all[many / 2],
        many => (all[many / 2 - 1] + all[many / 2]) / 2.,
    }
}
fn mean(all: &[f64]) -> f64 {
    all.iter().sum::<f64>() / all.len().max(1) as f64
}

struct Bench {
    veylo: PathBuf,
    folder: PathBuf,
}
impl Bench {
    /// One run in a place of its own: no network, no window, no sound, and nobody's store.
    fn run(&self, store: &Path, form: &str, words: &[&str]) -> Result<String> {
        let home = self.folder.join("home");
        std::fs::create_dir_all(&home)?;
        let sound = self.folder.join("asound.conf");
        std::fs::write(
            &sound,
            "pcm.!default { type null }\nctl.!default { type null }\n",
        )?;
        let mut run = Command::new(&self.veylo);
        run.arg("--bench").args(words);
        for gone in ["DISPLAY", "WAYLAND_DISPLAY", "VEYLO_TV", "VEYLO_PROFILE"] {
            run.env_remove(gone);
        }
        run.env("VEYLO_DX_DATA", store)
            .env("HOME", &home)
            .env("XDG_RUNTIME_DIR", &home)
            .env("PULSE_SERVER", "unix:/nowhere")
            .env("PIPEWIRE_REMOTE", "/nowhere")
            .env("ALSA_CONFIG_PATH", &sound)
            .env("LANG", "en_US.UTF-8")
            .env("http_proxy", "http://127.0.0.1:1")
            .env("https_proxy", "http://127.0.0.1:1")
            .env("no_proxy", "127.0.0.1");
        if form == "tv" {
            run.env("VEYLO_TV", "1");
        }
        let said = run
            .output()
            .with_context(|| self.veylo.display().to_string())?;
        ensure!(
            said.status.success(),
            "{words:?}: {}",
            String::from_utf8_lossy(&said.stderr)
        );
        Ok(String::from_utf8_lossy(&said.stdout).into_owned())
    }
    fn fresh(&self, from: &Path) -> Result<PathBuf> {
        let store = self.folder.join("store");
        if store.exists() {
            std::fs::remove_dir_all(&store)?;
        }
        copy(from, &store)?;
        Ok(store)
    }
    fn measure(&self, runs: usize, forms: &[String]) -> Result<Scores> {
        let pictures = self.folder.join("pictures");
        let seen = pictures.to_string_lossy().into_owned();
        let seed = self.folder.join("seed");
        if seed.exists() {
            std::fs::remove_dir_all(&seed)?;
        }
        std::fs::create_dir_all(&seed)?;
        self.run(&seed, "", &["seed", &seen])?;
        film(&pictures.join("film.mkv"));
        let mut scores = Scores::new();
        for form in forms {
            // Most of the time somebody has been there before: pictures, shelves and letters are kept.
            let store = self.fresh(&seed)?;
            let out = self.folder.join("warm.tsv");
            let out = out.to_string_lossy().into_owned();
            self.run(&store, form, &["pages", &seen, form, &out])?;
            let warm = self.folder.join(format!("warm-{form}"));
            if warm.exists() {
                std::fs::remove_dir_all(&warm)?;
            }
            copy(&store, &warm)?;
            // The first start of all, and one like that.
            let mut starts: BTreeMap<String, Vec<f64>> = BTreeMap::new();
            for _ in 0..runs {
                for (kind, from) in [("first-start", &seed), ("start", &warm)] {
                    let store = self.fresh(from)?;
                    let said = self.run(&store, form, &["start", &seen, form])?;
                    for line in said.lines() {
                        let Some((name, value)) = line.split_once(' ') else {
                            continue;
                        };
                        let all = starts.entry(format!("{form}.{kind}.{name}")).or_default();
                        all.extend(value.parse::<f64>());
                    }
                }
                eprint!(".");
            }
            scores.extend(starts.into_iter().map(|(name, all)| (name, median(all))));
            let mut pages = Vec::new();
            for turn in 0..runs {
                let store = self.fresh(&warm)?;
                let out = self.folder.join(format!("{form}-{turn}.tsv"));
                let to = out.to_string_lossy().into_owned();
                self.run(&store, form, &["pages", &seen, form, &to])?;
                let text = std::fs::read_to_string(&out)?;
                let its = read_pages(&text);
                for (scene, _) in &its {
                    scores.insert(format!("{form}.{scene}.same"), same(&text, scene));
                }
                pages.push(its);
                eprint!(".");
            }
            pages_scores(form, &pages, &mut scores);
            eprintln!(" {form}");
        }
        Ok(scores)
    }
}
fn copy(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let to = to.join(entry.file_name());
        match entry.file_type()?.is_dir() {
            true => copy(&entry.path(), &to)?,
            false => {
                std::fs::copy(entry.path(), &to)?;
            }
        }
    }
    Ok(())
}
/// A film without sound to lay the player's controls over. (Who has no ffmpeg measures without it.)
fn film(to: &Path) {
    if !to.exists() {
        let of = "testsrc2=s=1920x1080:r=24,format=yuv420p";
        let _ = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", of, "-t", "90"])
            .args([
                "-c:v", "libx264", "-preset", "veryfast", "-b:v", "6M", "-g", "48",
            ])
            .arg(to)
            .status();
    }
}

/// The frames of each scene, in the order the scenes came.
type Pages = Vec<(String, Vec<[f64; 12]>)>;
/// How many frames of a scene were the same as the one before: drawn for nobody.
fn same(text: &str, scene: &str) -> f64 {
    let of = |line: &str| {
        let (name, many) = line.strip_prefix("#same\t")?.split_once('\t')?;
        (name == scene).then(|| many.parse().ok())?
    };
    text.lines().find_map(of).unwrap_or(0.)
}
fn read_pages(text: &str) -> Pages {
    let mut all: Pages = Vec::new();
    for line in text.lines().filter(|line| !line.starts_with('#')) {
        let mut words = line.split('\t');
        let Some(scene) = words.next() else { continue };
        let mut frame = [0.; 12];
        for (to, word) in frame.iter_mut().zip(words) {
            *to = word.parse().unwrap_or(0.);
        }
        match all.iter_mut().find(|(name, _)| name == scene) {
            Some((_, frames)) => frames.push(frame),
            None => all.push((scene.to_owned(), vec![frame])),
        }
    }
    all
}
fn pages_scores(form: &str, runs: &[Pages], scores: &mut Scores) {
    let Some(first) = runs.first() else { return };
    for (scene, _) in first {
        let of = |run: &Pages| {
            let its = run.iter().find(|(name, _)| name == scene);
            its.map_or_else(Vec::new, |(_, frames)| frames.clone())
        };
        let its: Vec<Vec<[f64; 12]>> = runs.iter().map(of).collect();
        // (Each frame as it mostly was: a scene is the same each time, and what else the machine did is not.)
        let same = its.iter().all(|frames| frames.len() == its[0].len());
        let cpu = |frame: &[f64; 12]| frame[0] + frame[1] + frame[2];
        let times: Vec<f64> = match same {
            true => (0..its[0].len())
                .map(|at| median(its.iter().map(|frames| cpu(&frames[at])).collect()))
                .collect(),
            false => its[its.len() / 2].iter().map(cpu).collect(),
        };
        let mut sorted = times.clone();
        sorted.sort_by(f64::total_cmp);
        let at = |part: f64| {
            sorted
                .get(((sorted.len() - 1) as f64 * part).round() as usize)
                .copied()
                .unwrap_or(0.)
        };
        let frames = median(its.iter().map(|frames| frames.len() as f64).collect());
        let mut put = |name: &str, value: f64| {
            scores.insert(format!("{form}.{scene}.{name}"), value);
        };
        put("frames", frames);
        put("cpu", mean(&times));
        put("cpu-95", at(0.95));
        put("cpu-most", at(1.));
        for (which, name) in PARTS.iter().enumerate() {
            let value = its.iter().map(|frames| {
                let its: Vec<f64> = frames.iter().map(|frame| frame[which]).collect();
                mean(&its)
            });
            put(name, median(value.collect()));
        }
    }
}
/// The whole walk of a form: how much was done in all of it, and the worst frame of a scene as it mostly is. (Drawing
/// a page's letters anew is no part of it: nobody does that.)
fn whole_walk(scores: &mut Scores) {
    let mut sums: BTreeMap<String, (f64, f64)> = BTreeMap::new();
    for (name, value) in scores.iter() {
        let parts: Vec<&str> = name.split('.').collect();
        let [form, scene, what] = parts[..] else {
            continue;
        };
        let Some(frames) = scores.get(&format!("{form}.{scene}.frames")) else {
            continue;
        };
        if scene == "all" || scene.ends_with("anew") {
            continue;
        }
        let (sum, many) = sums.entry(format!("{form}.all.{what}")).or_default();
        *many += 1.;
        *sum += match what {
            "frames" | "same" | "cpu-95" | "cpu-most" => *value,
            _ => value * frames,
        };
    }
    for (name, (sum, many)) in sums {
        let is_worst = name.ends_with("cpu-95") || name.ends_with("cpu-most");
        // (Microseconds become milliseconds, thousands millions.)
        let is_thousands = ["cpu", "ui", "triangles", "told", "drawn", "instructions"];
        let what = name.rsplit('.').next().unwrap_or_default();
        let value = match is_worst {
            true => sum / many,
            false if is_thousands.contains(&what) => sum / 1000.,
            false => sum,
        };
        scores.insert(name, value);
    }
}

fn read(path: &Path) -> Result<Scores> {
    let text = std::fs::read_to_string(path).with_context(|| path.display().to_string())?;
    let one = |line: &str| {
        let (name, value) = line.split_once('\t')?;
        Some((name.to_owned(), value.parse().ok()?))
    };
    let mut scores: Scores = text.lines().filter_map(one).collect();
    whole_walk(&mut scores);
    Ok(scores)
}
fn write(path: &Path, scores: &Scores) -> Result<()> {
    let lines = scores
        .iter()
        .map(|(name, value)| format!("{name}\t{value:.4}\n"));
    std::fs::write(path, lines.collect::<String>())?;
    Ok(())
}
/// By how much a number has to differ to be another one: times waver, counts hardly do.
fn noise(name: &str) -> f64 {
    let is_time = ["cpu", "ui", "triangles", "told", "drawn"];
    match name.rsplit('.').next().unwrap_or_default() {
        last if is_time.contains(&last) || last.starts_with("cpu") => 0.06,
        "first" | "pictures" | "processor" | "rest-processor" => 0.08,
        _ => 0.02,
    }
}
fn show(now: &Scores, others: &[(String, Scores)], in_full: bool) {
    let shown = [
        "frames",
        "same",
        "cpu",
        "cpu-95",
        "cpu-most",
        "drawn",
        "instructions",
        "allocations",
        "calls",
        "corners",
        "sent",
        "pictures",
        "layers",
    ];
    let best = |name: &str| {
        let all = others.iter().filter_map(|(_, its)| its.get(name));
        all.copied().min_by(f64::total_cmp)
    };
    let cell = |name: &str| {
        let Some(value) = now.get(name) else {
            return String::new();
        };
        let text = match value {
            v if *v >= 1e6 => format!("{:.1}M", v / 1e6),
            v if *v >= 1e4 => format!("{:.0}k", v / 1e3),
            v if *v >= 100. => format!("{v:.0}"),
            v => format!("{v:.2}"),
        };
        match best(name) {
            Some(before) if before > 0. && (value / before - 1.).abs() > noise(name) => {
                format!("{text} {:+.0}%", (value / before - 1.) * 100.)
            }
            _ => text,
        }
    };
    let mut scenes: Vec<&str> = Vec::new();
    for name in now.keys() {
        let Some((scene, _)) = name.rsplit_once('.') else {
            continue;
        };
        if !scenes.contains(&scene) {
            scenes.push(scene);
        }
    }
    println!(
        "{:<20}{}",
        "",
        shown.map(|name| format!("{name:>15}")).concat()
    );
    for scene in &scenes {
        let is_start = scene.ends_with("start");
        if is_start || !(in_full || scene.ends_with(".all")) {
            continue;
        }
        let cells = shown.map(|name| format!("{:>15}", cell(&format!("{scene}.{name}"))));
        println!("{scene:<20}{}", cells.concat());
    }
    let shown = [
        "first",
        "pictures",
        "processor",
        "memory",
        "memory-most",
        "rest-frames",
        "rest-processor",
    ];
    println!(
        "\n{:<20}{}",
        "",
        shown.map(|name| format!("{name:>15}")).concat()
    );
    for scene in scenes.iter().filter(|scene| scene.ends_with("start")) {
        let cells = shown.map(|name| format!("{:>15}", cell(&format!("{scene}.{name}"))));
        println!("{scene:<20}{}", cells.concat());
    }
}

pub fn run(with: &[String]) -> Result<()> {
    let mut words = Words::new(with);
    let folder = match words.option("--folder")? {
        Some(folder) => PathBuf::from(folder),
        None => crate::root()?.join("target/bench"),
    };
    let kept = folder.join("numbers");
    std::fs::create_dir_all(&kept)?;
    let file = |name: &str| kept.join(format!("{name}.tsv"));
    let against = words.option("--against")?;
    let in_full = !words.flag("--short");
    let (name, now) = match words.option("--show")? {
        Some(name) => {
            let now = read(&file(&name))?;
            (name, now)
        }
        None => {
            let name = words.needed("--as")?;
            let runs = words.option("--runs")?.map_or(Ok(5), |runs| runs.parse())?;
            let forms = words.option("--forms")?;
            let forms = forms.unwrap_or_else(|| "desk,phone,tv".into());
            let forms: Vec<_> = forms.split(',').map(str::to_owned).collect();
            let bench = Bench {
                veylo: words.path()?,
                folder,
            };
            write(&file(&name), &bench.measure(runs, &forms)?)?;
            let now = read(&file(&name))?;
            (name, now)
        }
    };
    let mut others = Vec::new();
    for entry in std::fs::read_dir(&kept)? {
        let path = entry?.path();
        let its = path.file_stem().unwrap_or_default().to_string_lossy();
        let is_wanted = match &against {
            Some(one) => *one == its,
            None => *its != name && !its.starts_with("try"),
        };
        if is_wanted {
            others.push((its.into_owned(), read(&path)?));
        }
    }
    show(&now, &others, in_full);
    Ok(())
}
