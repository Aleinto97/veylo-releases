//! A package for LG's televisions (`.ipk`): an `ar` of three files, of which one says what it is and another holds
//! it. The same folder makes the same bytes.

use std::collections::BTreeSet;
use std::path::Path;

use veylo_base::ensure;
use veylo_base::error::{Context, Result};
use veylo_base::json::{self, Value};

use crate::package::{files, plain};
use crate::{pack, Words};

pub const HOW: &str = "<folder with appinfo.json> <package.ipk>   packs it for LG's televisions";

/// When everything in it is from.
const TIME: u64 = 1_577_836_800;

/// One thing in a tar: a file, or (without bytes) a folder.
struct Item {
    name: String,
    is: Option<Vec<u8>>,
    runs: bool,
}
/// (`ustar`. Without `./` in front of the names: a television refuses a package that has it.)
fn tar(items: &[Item]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for item in items {
        let is = item.is.as_deref().unwrap_or_default();
        let name = match item.is {
            Some(_) => item.name.clone(),
            None => format!("{}/", item.name),
        };
        // (What is too long is told in two parts.)
        let (folder, name) = match name.len() {
            ..=100 => ("", &*name),
            _ => {
                let inside = name.match_indices('/').map(|(at, _)| at);
                let mut at = inside.filter(|at| name.len() - at <= 101 && *at <= 155);
                let at = at
                    .next()
                    .with_context(|| format!("{name}: too long for a tar"))?;
                (&name[..at], &name[at + 1..])
            }
        };
        let mode = if item.runs || item.is.is_none() {
            0o755
        } else {
            0o644
        };
        let mut head = [0; 512];
        let mut put =
            |at: usize, text: &str| head[at..at + text.len()].copy_from_slice(text.as_bytes());
        put(0, name);
        put(100, &format!("{mode:07o}"));
        put(108, "0000000");
        put(116, "0000000");
        put(124, &format!("{:011o}", is.len()));
        put(136, &format!("{TIME:011o}"));
        put(148, "        ");
        put(156, if item.is.is_some() { "0" } else { "5" });
        put(257, "ustar\0");
        put(263, "00");
        put(345, folder);
        let sum: u32 = head.iter().map(|byte| u32::from(*byte)).sum();
        head[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        out.extend(head);
        out.extend(is);
        out.resize(out.len().next_multiple_of(512), 0);
    }
    out.resize((out.len() + 1024).next_multiple_of(10240), 0);
    Ok(out)
}
fn ar(files: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut out = b"!<arch>\n".to_vec();
    for (name, is) in files {
        let long = is.len();
        let head = format!(
            "{name:<16}{TIME:<12}{0:<6}{0:<6}{1:<8}{long:<10}`\n",
            0, 100_644
        );
        out.extend(head.into_bytes());
        out.extend(is);
        if long % 2 == 1 {
            out.push(b'\n');
        }
    }
    out
}
/// Each folder once, before what is in it.
fn with_folders(files: Vec<Item>) -> Vec<Item> {
    let mut seen = BTreeSet::new();
    let mut all = Vec::new();
    for file in files {
        for (at, _) in file.name.match_indices('/') {
            let folder = file.name[..at].to_owned();
            if seen.insert(folder.clone()) {
                all.push(Item {
                    name: folder,
                    is: None,
                    runs: false,
                });
            }
        }
        all.push(file);
    }
    all
}

/// What is told of the app, and all of it: not packed yet.
fn parts(app: &Path) -> Result<(String, Vec<Item>)> {
    let about = std::fs::read_to_string(app.join("appinfo.json")).context("no appinfo.json")?;
    let about: Value = json::from_str(&about)
        .ok()
        .context("appinfo.json is not right")?;
    let say = |name: &str| {
        let said = about.get(name).and_then(Value::as_str);
        said.with_context(|| format!("appinfo.json does not say its {name}"))
    };
    let (id, version) = (say("id")?, say("version")?);
    for file in ["main", "icon", "largeIcon"] {
        let file = say(file)?;
        ensure!(app.join(file).is_file(), "there is no {file}");
    }
    let mut all = Vec::new();
    let mut long = 0;
    for path in files(app)? {
        let is = std::fs::read(app.join(&path))?;
        long += is.len();
        all.push(Item {
            name: format!("usr/palm/applications/{id}/{}", plain(&path)),
            runs: is.starts_with(b"\x7fELF"),
            is: Some(is),
        });
    }
    let package = json::json!({"id": id, "version": version, "app": id});
    all.push(Item {
        name: format!("usr/palm/packages/{id}/packageinfo.json"),
        is: Some(json::to_string_pretty(&package).into_bytes()),
        runs: false,
    });
    let control = format!(
        "Package: {id}\nVersion: {version}\nSection: misc\nPriority: optional\nArchitecture: arm\n\
         Installed-Size: {long}\nMaintainer: Veylo <nobody@example.com>\nDescription: {}\n\
         webOS-Package-Format-Version: 2\nwebOS-Packager-Version: x.y.x\n",
        say("title")?
    );
    Ok((control, with_folders(all)))
}
pub fn make(with: &[String]) -> Result<()> {
    let mut words = Words::new(with);
    let (app, to) = (words.path()?, words.path()?);
    let (control, all) = parts(&app)?;
    let control = Item {
        name: "control".into(),
        is: Some(control.into_bytes()),
        runs: false,
    };
    let package = ar(&[
        ("debian-binary", b"2.0\n".to_vec()),
        ("control.tar.gz", pack::gzip(&tar(&[control])?)),
        ("data.tar.gz", pack::gzip(&tar(&all)?)),
    ]);
    std::fs::write(&to, &package)?;
    println!("{} {} bytes", to.display(), package.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_becomes_a_package() {
        let folder = veylo_base::temp::folder().unwrap();
        let app = folder.path();
        std::fs::create_dir_all(app.join("licenses")).unwrap();
        let about = r#"{"id":"dev.veylo.tv","version":"1.2.3","title":"Veylo","main":"veylo",
            "icon":"icon.png","largeIcon":"large.png"}"#;
        for (name, is) in [
            ("appinfo.json", about.as_bytes()),
            ("veylo", b"\x7fELF!"),
            ("icon.png", b"i"),
            ("licenses/MIT", b"free"),
        ] {
            std::fs::write(app.join(name), is).unwrap();
        }
        assert!(parts(app).is_err());
        std::fs::write(app.join("large.png"), b"l").unwrap();
        let (control, all) = parts(app).unwrap();
        assert!(control.contains("Package: dev.veylo.tv\nVersion: 1.2.3\n"));
        let names: Vec<_> = all
            .iter()
            .map(|item| (&*item.name, item.is.is_none(), item.runs))
            .collect();
        assert_eq!(names[0], ("usr", true, false));
        assert_eq!(names[2], ("usr/palm/applications", true, false));
        assert!(names.contains(&("usr/palm/applications/dev.veylo.tv/veylo", false, true)));
        let last = names.last().unwrap();
        assert_eq!(last.0, "usr/palm/packages/dev.veylo.tv/packageinfo.json");
        let tar = tar(&all).unwrap();
        assert_eq!(tar.len() % 10240, 0);
        assert_eq!((&tar[..4], &tar[257..262]), (&b"usr/"[..], &b"ustar"[..]));
        let ar = ar(&[("one", b"abc".to_vec()), ("two", b"de".to_vec())]);
        assert_eq!(ar.len(), 8 + 60 + 4 + 60 + 2);
        assert!(ar[8..]
            .starts_with(b"one             1577836800  0     0     100644  3         `\nabc\n"));
    }
    #[test]
    fn a_long_name_is_told_in_two_parts() {
        let name = format!("{}/{}", "a".repeat(90), "b".repeat(60));
        let item = |name| Item {
            name,
            is: Some(Vec::new()),
            runs: false,
        };
        let tar = tar(&[item(name)]).unwrap();
        assert_eq!(
            (&tar[..60], &tar[345..435]),
            (&[b'b'; 60][..], &[b'a'; 90][..])
        );
        assert!(super::tar(&[item("a".repeat(120))]).is_err());
    }
}
