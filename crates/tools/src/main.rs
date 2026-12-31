//! What builds, checks and feeds Veylo and is not in it: one program, whose first word says what it is to do.
//!
//!   cargo run -p veylo-tools -- <what> …

mod android_names;

use std::process::ExitCode;

use veylo_base::error::Result;

/// What there is, how it is asked for, and what does it.
const ALL: &[(&str, &str, fn(&[String]) -> Result<()>)] = &[(
    "android-names",
    "<api-versions.xml> <folder>…   every part of Android the sources name is there, and since when they say",
    android_names::check,
)];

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
