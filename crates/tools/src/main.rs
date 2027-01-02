//! What builds, checks and feeds Veylo and is not in it: one program, whose first word says what it is to do.
//!
//!   tools/do.sh <what> …            (from anywhere; it is built when it has to be)

mod android_names;
mod atlas;
mod bench;
mod bytes;
mod clips;
mod dice;
mod fonts;
mod gist;
mod icons;
mod ipk;
mod letters;
mod look;
mod pack;
mod package;
mod parts;
mod rules;
mod serve;
mod sources;
mod version;
mod web;
mod zip;

use std::path::PathBuf;
use std::process::ExitCode;

use veylo_base::error::{Context, Result};

/// Does something with the words behind its name.
type Does = fn(&[String]) -> Result<()>;
/// What there is, how it is asked for, and what does it.
const ALL: &[(&str, &str, Does)] = &[
    ("check", package::HOW, package::check),
    ("ipk", ipk::HOW, ipk::make),
    ("part", parts::HOW, parts::run),
    ("look", look::HOW, look::look),
    ("sources", sources::HOW, sources::check),
    ("bump", version::HOW, version::bump),
    ("icons", icons::HOW, icons::write),
    ("clips", clips::HOW, clips::make),
    ("atlas", atlas::HOW, atlas::run),
    ("gist", gist::HOW, gist::run),
    ("fonts", fonts::HOW, fonts::run),
    ("letters", letters::HOW, letters::fetch),
    ("rules", rules::HOW, rules::test),
    ("fake-release", serve::RELEASE, serve::release),
    ("endless-film", serve::FILM, serve::film),
    ("bench", bench::HOW, bench::run),
    (
        "android-names",
        "<api-versions.xml> <folder>…   every part of Android the sources name is there, and since when they say",
        android_names::check,
    ),
];

/// The words behind the first one.
pub struct Words(Vec<String>);
impl Words {
    pub fn new(words: &[String]) -> Self {
        Self(words.to_vec())
    }
    /// The next that is no option. (Options are taken first.)
    pub fn word(&mut self) -> Result<String> {
        let next = (!self.0.is_empty()).then(|| self.0.remove(0));
        next.context("something is missing")
    }
    pub fn path(&mut self) -> Result<PathBuf> {
        self.word().map(PathBuf::from)
    }
    pub fn rest(&mut self) -> Vec<String> {
        std::mem::take(&mut self.0)
    }
    pub fn flag(&mut self, name: &str) -> bool {
        let long = self.0.len();
        self.0.retain(|word| word != name);
        self.0.len() < long
    }
    /// What stands behind each word of this name.
    pub fn options(&mut self, name: &str) -> Result<Vec<String>> {
        let mut all = Vec::new();
        while let Some(at) = self.0.iter().position(|word| word == name) {
            self.0.remove(at);
            veylo_base::ensure!(at < self.0.len(), "{name} what?");
            all.push(self.0.remove(at));
        }
        Ok(all)
    }
    pub fn option(&mut self, name: &str) -> Result<Option<String>> {
        Ok(self.options(name)?.pop())
    }
    pub fn needed(&mut self, name: &str) -> Result<String> {
        self.option(name)?.with_context(|| format!("no {name}"))
    }
}

/// The folder all of Veylo is in: this one or one above it, and else where this program was built.
pub fn root() -> Result<PathBuf> {
    let here = std::env::current_dir()?;
    let built = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut places = here.ancestors().chain(built.ancestors());
    let place = places.find(|place| place.join("apps/veylo/Cargo.toml").is_file());
    place.map(PathBuf::from).context("not in Veylo's folder")
}

fn main() -> ExitCode {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let what = words.first().map_or("", String::as_str);
    let Some((_, _, run)) = ALL.iter().find(|(name, ..)| *name == what) else {
        eprintln!("What is it to do?");
        for (name, how, _) in ALL {
            eprintln!("  {name} {how}");
        }
        return ExitCode::from(2);
    };
    match run(&words[1..]) {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{what}: {why:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_taken_out_of_the_words() {
        let words = [
            "elf",
            "--needed",
            "a",
            "file",
            "--no-debug",
            "--needed",
            "b",
        ]
        .map(String::from);
        let mut words = Words::new(&words);
        assert_eq!(words.word().unwrap(), "elf");
        assert_eq!(words.options("--needed").unwrap(), ["a", "b"]);
        assert!(words.flag("--no-debug") && !words.flag("--no-debug"));
        assert_eq!(words.path().unwrap(), PathBuf::from("file"));
        assert!(words.word().is_err() && words.needed("--abi").is_err());
        assert!(Words::new(&["--abi".into()]).option("--abi").is_err());
    }
}
