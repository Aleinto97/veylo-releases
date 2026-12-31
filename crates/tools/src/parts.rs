//! The smaller steps of putting a package together.

use std::path::Path;

use veylo_base::error::{Context, Result};
use veylo_base::{bail, ensure};

use crate::package::{files, plain};
use crate::{zip, Words};

pub const HOW: &str = "folder <folder> <package.zip>      all that is in it
    apk <base.apk> <classes.dex> <library> <abi> <to.apk>   what aapt2 made, with our classes and library
    one-folder <package.zip> <folder> <file>…   nothing stands beside that folder, and these files are in it
    plist <Info.plist> <version>   a Mac is told the right things of Veylo
    no-newer <version> <version>   the first is no later than the second";

pub fn run(with: &[String]) -> Result<()> {
    let mut words = Words::new(with);
    match words.word()?.as_str() {
        "folder" => folder(&words.path()?, &words.path()?),
        "apk" => apk(
            &words.path()?,
            &words.path()?,
            &words.path()?,
            &words.word()?,
            &words.path()?,
        ),
        "one-folder" => one_folder(&words.path()?, &words.word()?, &words.rest()),
        "plist" => plist(&std::fs::read_to_string(words.path()?)?, &words.word()?),
        "no-newer" => no_newer(&words.word()?, &words.word()?),
        other => bail!("{other}? What there is:\n    {HOW}"),
    }
}

fn folder(from: &Path, to: &Path) -> Result<()> {
    let mut made = zip::Made::default();
    for path in files(from)? {
        made.add(&plain(&path), &std::fs::read(from.join(&path))?, true);
    }
    Ok(std::fs::write(to, made.end())?)
}
/// The library is not packed: Android uses it where it lies.
fn apk(base: &Path, dex: &Path, library: &Path, abi: &str, to: &Path) -> Result<()> {
    let base = std::fs::read(base)?;
    let mut made = zip::Made::default();
    for entry in zip::entries(&base)? {
        ensure!(
            entry.name != "classes.dex" && !entry.name.starts_with("lib/"),
            "what aapt2 made already has {}",
            entry.name
        );
        made.add(&entry.name, &zip::read(&base, &entry)?, entry.is_packed);
    }
    made.add("classes.dex", &std::fs::read(dex)?, true);
    made.add(
        &format!("lib/{abi}/libveylo.so"),
        &std::fs::read(library)?,
        false,
    );
    Ok(std::fs::write(to, made.end())?)
}
fn one_folder(package: &Path, folder: &str, wanted: &[String]) -> Result<()> {
    let entries = zip::entries(&std::fs::read(package)?)?;
    let inside = format!("{folder}/");
    let beside = entries
        .iter()
        .find(|entry| !entry.name.starts_with(&inside));
    ensure!(
        beside.is_none(),
        "{:?} stands beside {folder}",
        beside.map(|entry| &entry.name)
    );
    for wanted in wanted {
        ensure!(
            entries.iter().any(|entry| entry.name == *wanted),
            "no {wanted}"
        );
    }
    Ok(())
}

/// Reads as much of a Mac's list as ours has: a name, and behind it a text, or texts in a list.
fn plist(text: &str, version: &str) -> Result<()> {
    let value = |name: &str| {
        let behind = text.split_once(&format!("<key>{name}</key>"))?.1;
        behind
            .trim_start()
            .strip_prefix("<string>")?
            .split("</string>")
            .next()
    };
    for (name, wanted) in [
        ("CFBundleIdentifier", "dev.veylo.dx"),
        ("CFBundleExecutable", "veylo"),
        ("CFBundleName", "Veylo"),
        ("CFBundleShortVersionString", version),
        ("CFBundlePackageType", "APPL"),
    ] {
        let is = value(name);
        ensure!(is == Some(wanted), "{name} is {is:?}, not {wanted:?}");
    }
    let mut schemes = Vec::new();
    for list in text.split("<key>CFBundleURLSchemes</key>").skip(1) {
        let list = list.split("</array>").next().unwrap_or_default();
        let all = list.split("<string>").skip(1);
        schemes.extend(all.filter_map(|scheme| scheme.split("</string>").next()));
    }
    for scheme in ["stremio", "veylo"] {
        ensure!(schemes.contains(&scheme), "no links of {scheme}://");
    }
    ensure!(!text.contains('@'), "something was not filled in");
    Ok(())
}

fn no_newer(one: &str, other: &str) -> Result<()> {
    let read = |version: &str| -> Result<Vec<u32>> {
        let parts = version.split('.').map(|part| part.parse().ok());
        let parts: Option<Vec<u32>> = parts.collect();
        parts.with_context(|| format!("{version:?} is no version"))
    };
    ensure!(read(one)? <= read(other)?, "{one} is later than {other}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_numbers() {
        no_newer("11.0", "11.0").unwrap();
        no_newer("9.4", "11.0").unwrap();
        assert!(no_newer("11.1", "11.0").is_err() && no_newer("", "11.0").is_err());
    }
    #[test]
    fn a_mac_is_told_the_right_things() {
        let ours = include_str!("../../../apps/veylo/macos/Info.plist");
        let ours = ours
            .replace("@VERSION@", "1.2.3")
            .replace("@MIN_MACOS@", "11.0");
        plist(&ours, "1.2.3").unwrap();
        assert!(plist(&ours, "1.2.4").is_err());
        assert!(plist(&ours.replace("stremio", "http"), "1.2.3").is_err());
        assert!(plist(&format!("{ours}<!-- @THIS@ -->"), "1.2.3").is_err());
    }
    #[test]
    fn a_package_is_put_together() {
        let folder = veylo_base::temp::folder().unwrap();
        let at = |name: &str| folder.path().join(name);
        std::fs::create_dir_all(at("Veylo.app/Contents")).unwrap();
        std::fs::write(at("Veylo.app/Contents/veylo"), "x").unwrap();
        std::fs::write(at("dex"), "dex").unwrap();
        std::fs::write(at("so"), "so").unwrap();
        let wanted = ["Veylo.app/Contents/veylo".to_owned()];
        super::folder(folder.path(), &at("a.zip")).unwrap();
        assert!(one_folder(&at("a.zip"), "Veylo.app", &wanted).is_err());
        super::folder(&at("Veylo.app"), &at("b.zip")).unwrap();
        one_folder(&at("b.zip"), "Contents", &[]).unwrap();
        assert!(one_folder(&at("b.zip"), "Contents", &wanted).is_err());
        apk(&at("b.zip"), &at("dex"), &at("so"), "x86", &at("c.apk")).unwrap();
        let made = std::fs::read(at("c.apk")).unwrap();
        let all: Vec<_> = zip::entries(&made)
            .unwrap()
            .into_iter()
            .map(|one| (one.name, one.is_packed))
            .collect();
        assert_eq!(all[1], ("classes.dex".into(), true));
        assert_eq!(all[2], ("lib/x86/libveylo.so".into(), false));
        assert!(apk(&at("c.apk"), &at("dex"), &at("so"), "x86", &at("d.apk")).is_err());
    }
}
