//! What a package of Veylo's has to be before anybody gets it (`tools/release.sh`, `tools/native/`). Whatever is wrong
//! is told in one line, and nothing is published.

mod android;
mod programs;
mod secrets;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use veylo_base::error::{Context, Result};
use veylo_base::{bail, ensure};

use crate::Words;

/// What the updater of installed copies takes at most.
const MOST: u64 = 256 << 20;

fn read(path: &Path) -> Result<Vec<u8>> {
    std::fs::read(path).with_context(|| path.display().to_string())
}
fn read_text(path: &Path) -> Result<String> {
    Ok(String::from_utf8_lossy(&read(path)?).into_owned())
}
fn name_of(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

pub const HOW: &str = "tree <folder> <file>…              exactly these files (and no others) are in the folder
    elf <file> [--needed A,B] [--max-glibc 2.39] [--no-debug] [--page-align 0x4000] [--contains TEXT]
    pe <file> [--deny-import A,B] [--gui] [--contains TEXT]
    run-version <program> <version>    `<program> --version` says it, and opens no window
    apk <apk> --abi ABI --version V --code N --badging FILE --xmltree FILE --licences NAME,…
        [--debuggable] [--class dev/veylo/x/Y]… [--contains TEXT]
    privacy <folder>                   no keys, secrets, home folders or addresses of a network at home
    signed-apk <apk>…                  each carries a signature of Android's (v2 or v3)
    size <file>…                       each is at most 256 MiB, which installed copies take
    licences names                     the licences every package carries (licenses/INDEX.txt)
    licences copy <folder> [file=name]…   copies them, and these files under these names";

pub fn check(with: &[String]) -> Result<()> {
    let mut words = Words::new(with);
    match words.word()?.as_str() {
        "tree" => tree(&words.path()?, &words.rest()),
        "elf" => {
            let list = |names: Option<String>| names.map(|names| split(&names));
            let wishes = programs::Wishes {
                needed: list(words.option("--needed")?),
                newest_glibc: words.option("--max-glibc")?,
                has_no_debug: words.flag("--no-debug"),
                pages: words
                    .option("--page-align")?
                    .map(|n| number(&n))
                    .transpose()?,
                contains: words.options("--contains")?,
            };
            programs::elf(&words.path()?, &wishes)
        }
        "pe" => {
            let deny = words
                .option("--deny-import")?
                .map_or_else(Vec::new, |names| split(&names));
            let texts = words.options("--contains")?;
            let is_window = words.flag("--gui");
            programs::pe(&words.path()?, &deny, is_window, &texts)
        }
        "run-version" => run_version(&words.path()?, &words.word()?),
        "apk" => {
            let wishes = android::Wishes {
                abi: words.needed("--abi")?,
                version: words.needed("--version")?,
                code: words.needed("--code")?,
                badging: read_text(Path::new(&words.needed("--badging")?))?,
                manifest: read_text(Path::new(&words.needed("--xmltree")?))?,
                licences: split(&words.option("--licences")?.unwrap_or_default()),
                classes: words.options("--class")?,
                contains: words.options("--contains")?,
                is_debuggable: words.flag("--debuggable"),
            };
            android::apk(&words.path()?, &wishes)
        }
        "privacy" => secrets::check(&words.path()?),
        "signed-apk" => android::are_signed(&words.rest()),
        "size" => sizes(&words.rest()),
        "licences" => licences(&mut words),
        other => bail!("{other}? What there is:\n    {HOW}"),
    }
}
fn split(names: &str) -> Vec<String> {
    let names = names.split(',').filter(|name| !name.is_empty());
    names.map(str::to_owned).collect()
}
fn number(text: &str) -> Result<usize> {
    let read = match text.strip_prefix("0x") {
        Some(text) => usize::from_str_radix(text, 16),
        None => text.parse(),
    };
    read.ok().with_context(|| format!("{text}: not a number"))
}

/// Every file below a folder, by its name from there. (A link is a file, wherever it leads.)
pub fn files(folder: &Path) -> Result<Vec<PathBuf>> {
    let mut all = Vec::new();
    let mut open = vec![PathBuf::new()];
    while let Some(part) = open.pop() {
        let here = folder.join(&part);
        for entry in std::fs::read_dir(&here).with_context(|| here.display().to_string())? {
            let entry = entry?;
            let name = part.join(entry.file_name());
            match entry.file_type()?.is_dir() {
                true => open.push(name),
                false => all.push(name),
            }
        }
    }
    all.sort();
    Ok(all)
}
/// With `/` wherever it runs.
pub fn plain(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn tree(folder: &Path, wanted: &[String]) -> Result<()> {
    let there: BTreeSet<String> = files(folder)?.iter().map(|path| plain(path)).collect();
    let wanted: BTreeSet<String> = wanted.iter().cloned().collect();
    let missing: Vec<_> = wanted.difference(&there).collect();
    let more: Vec<_> = there.difference(&wanted).collect();
    let name = folder.display();
    ensure!(
        missing.is_empty() && more.is_empty(),
        "{name}: missing {missing:?}, unexpected {more:?}"
    );
    for path in &wanted {
        let long = std::fs::metadata(folder.join(path))?.len();
        ensure!(
            long > 0 || path.ends_with(".veylo-bundle"),
            "{name}: {path} is empty"
        );
    }
    println!("tree ok: {name} holds exactly its {} files", wanted.len());
    Ok(())
}

/// It has to say which version it is, without a window, and to end.
fn run_version(program: &Path, version: &str) -> Result<()> {
    let name = name_of(program);
    // (A store of its own, never the one of whoever builds this.)
    let store = veylo_base::temp::folder()?;
    // (Made whole: Windows looks for a program with `/` in its name elsewhere.)
    let program = std::path::absolute(program)?;
    let mut run = Command::new(&program);
    run.arg("--version").env("VEYLO_DX_DATA", store.path());
    run.env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
    run.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut run = run
        .spawn()
        .with_context(|| format!("{name} --version could not run"))?;
    let end = Instant::now() + Duration::from_secs(60);
    while run.try_wait()?.is_none() {
        if Instant::now() > end {
            let _ = run.kill();
            bail!("{name} --version did not end within a minute (it must not open a window)");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let run = run.wait_with_output()?;
    let said = String::from_utf8_lossy(&[run.stdout, run.stderr].concat()).into_owned();
    ensure!(
        run.status.success() && says(&said, version),
        "{name} --version ended with {} and said {said:?}, not {version}",
        run.status
    );
    let line = said.trim().lines().next().unwrap_or_default();
    println!("version ok: {name} --version -> {line}");
    Ok(())
}
/// Whether a version stands there by itself: not as the beginning or the end of another one.
fn says(text: &str, version: &str) -> bool {
    let is_part = |letter: char| letter.is_alphanumeric() || letter == '.' || letter == '_';
    text.match_indices(version).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + version.len()..].chars().next();
        !before.is_some_and(is_part) && !after.is_some_and(is_part)
    })
}

fn sizes(files: &[String]) -> Result<()> {
    for file in files {
        let long = std::fs::metadata(file).with_context(|| file.clone())?.len();
        ensure!(
            long <= MOST,
            "{file} is {} MiB; installed copies refuse updates over 256 MiB",
            long >> 20
        );
    }
    println!("size ok: {} files, each at most 256 MiB", files.len());
    Ok(())
}

/// Every licence of `licenses/INDEX.txt`, and where it is: in there, or (LICENSE, PRIVACY.md and others) above.
fn all_licences() -> Result<Vec<(String, PathBuf)>> {
    let root = crate::root()?;
    let index = read_text(&root.join("licenses/INDEX.txt"))?;
    let names = index.lines().map(str::trim);
    let names = names.filter(|line| !line.is_empty() && !line.starts_with('#'));
    let all = names.map(|name| {
        let mut places = [root.join("licenses").join(name), root.join(name)].into_iter();
        let place = places.find(|place| place.is_file());
        let place = place
            .with_context(|| format!("licenses/INDEX.txt names {name}, which is not there"))?;
        ensure!(
            std::fs::metadata(&place)?.len() > 0,
            "the licence {name} is empty"
        );
        Ok((name.to_owned(), place))
    });
    let all = all.collect::<Result<Vec<_>>>()?;
    ensure!(!all.is_empty(), "licenses/INDEX.txt names nothing");
    Ok(all)
}
fn licences(words: &mut Words) -> Result<()> {
    let all = all_licences()?;
    match words.word()?.as_str() {
        "names" => {
            let names: Vec<_> = all.into_iter().map(|(name, _)| name).collect();
            println!("{}", names.join(","));
        }
        "copy" => {
            let to = words.path()?;
            std::fs::create_dir_all(&to)?;
            for (name, from) in all {
                std::fs::write(to.join(name), read(&from)?)?;
            }
            for pair in words.rest() {
                let (from, name) = pair.split_once('=').unwrap_or((&pair, ""));
                let from = Path::new(from);
                let is = read(from)?;
                ensure!(!is.is_empty(), "the licence {} is empty", from.display());
                let name = if name.is_empty() {
                    name_of(from)
                } else {
                    name.to_owned()
                };
                std::fs::write(to.join(name), is)?;
            }
        }
        other => bail!("licences {other}?"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_holds_what_it_should_and_nothing_else() {
        let folder = veylo_base::temp::folder().unwrap();
        let at = folder.path();
        std::fs::create_dir_all(at.join("veylo/icons")).unwrap();
        let wanted = [
            "veylo/veylo",
            "veylo/icons/veylo.png",
            "veylo/.veylo-bundle",
        ]
        .map(String::from);
        for file in &wanted[..2] {
            std::fs::write(at.join(file), "x").unwrap();
        }
        assert!(tree(at, &wanted).is_err());
        std::fs::write(at.join(&wanted[2]), "").unwrap();
        tree(at, &wanted).unwrap();
        std::fs::write(at.join(&wanted[0]), "").unwrap();
        assert!(tree(at, &wanted).is_err());
        std::fs::write(at.join(&wanted[0]), "x").unwrap();
        std::fs::write(at.join("veylo/HANDOFF.md"), "notes").unwrap();
        assert!(tree(at, &wanted).is_err());
    }
    #[test]
    fn a_version_is_the_whole_of_it() {
        assert!(says("Veylo 0.15.0\n", "0.15.0") && says("(0.15.0)", "0.15.0"));
        assert!(!says("Veylo 0.15.0", "0.15") && !says("Veylo 10.15.0", "0.15.0"));
        assert!(!says("Veylo 0.15.0-rc1", "0.15.0.1"));
    }
    #[cfg(unix)]
    #[test]
    fn a_program_says_its_version_without_a_window() {
        use std::os::unix::fs::PermissionsExt;
        let folder = veylo_base::temp::folder().unwrap();
        let program = folder.path().join("veylo");
        let does = "#!/bin/sh\n[ -z \"$DISPLAY\" ] && [ -n \"$VEYLO_DX_DATA\" ] && echo \"Veylo 0.15.0\"\n";
        std::fs::write(&program, does).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        run_version(&program, "0.15.0").unwrap();
        assert!(run_version(&program, "0.15.1").is_err());
    }
    #[test]
    fn every_licence_is_there() {
        let all = all_licences().unwrap();
        assert!(all.iter().any(|(name, _)| name == "LICENSE"));
    }
}
