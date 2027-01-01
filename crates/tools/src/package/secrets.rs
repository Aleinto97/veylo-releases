//! Nothing that is somebody's own goes out in a package: no key, no password, no folder of whoever built it, no address
//! of a network at home.

use std::path::{Path, PathBuf};

use veylo_base::error::{Context, Result};
use veylo_base::json::{self, Value};
use veylo_base::{bail, ensure};

use super::{files, plain, read, read_text};
use crate::bytes::{contains, find, wide};

/// What we build ourselves: whatever stands in there we put there.
const BUILT: [&str; 8] = [
    "veylo",
    "veylo-dx.exe",
    "libveylo.so",
    "classes.dex",
    "resources.arsc",
    "AndroidManifest.xml",
    ".veylo-bundle",
    "Info.plist",
];
const TEXTS: [&str; 7] = [
    ".json", ".txt", ".md", ".plist", ".desktop", ".xml", ".html",
];

/// Folders of people, what stands behind a name there, and names that are nobody's.
const HOMES: [(&str, &str, &[&str]); 3] = [
    ("/home/", "/", &["runner"]),
    ("/Users/", "/", &["runner", "Shared"]),
    (
        "C:\\Users\\",
        "\\",
        &["runneradmin", "runner", "Public", "Default"],
    ),
];
fn is_name(byte: &u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
}
/// Somebody's folder, if one stands in there.
fn home(data: &[u8]) -> Option<&'static str> {
    for (folder, end, nobody) in HOMES {
        for is_wide in [false, true] {
            let write = |text: &str| match is_wide {
                true => wide(text),
                false => text.as_bytes().to_vec(),
            };
            let (folder_there, end) = (write(folder), write(end));
            let mut at = 0;
            while let Some(found) = find(data, &folder_there, at) {
                at = found + folder_there.len();
                let rest = &data[at..data.len().min(at + 128 * end.len())];
                let step = end.len();
                let letters = rest
                    .chunks_exact(step)
                    .take_while(|letter| **letter != end[..]);
                let letters: Vec<&[u8]> = letters.collect();
                // (Without an end it is no folder.)
                if letters.len() * step + step > rest.len() {
                    continue;
                }
                let plain = letters
                    .iter()
                    .all(|letter| is_name(&letter[0]) && letter[1..].iter().all(|b| *b == 0));
                let name: String = letters.iter().map(|letter| char::from(letter[0])).collect();
                if plain && (1..=64).contains(&name.len()) && !nobody.contains(&&*name) {
                    return Some(folder);
                }
            }
        }
    }
    None
}
/// An address of a network at home with a port: a television under test, a server at home.
fn address(data: &[u8]) -> Option<String> {
    let is_inside = |byte: &u8| byte.is_ascii_digit() || *byte == b'.';
    let mut at = 0;
    while let Some(long) = data[at..].iter().position(is_inside) {
        let from = at + long;
        let long = data[from..]
            .iter()
            .take_while(|byte| is_inside(byte))
            .count();
        at = from + long;
        let Some(rest) = data[at..].strip_prefix(b":") else {
            continue;
        };
        let port = rest.iter().take_while(|byte| byte.is_ascii_digit()).count();
        let Ok(text) = std::str::from_utf8(&data[from..at]) else {
            continue;
        };
        let parts: Vec<Option<u8>> = text.split('.').map(|part| part.parse().ok()).collect();
        let is_home = matches!(
            parts[..],
            [Some(192), Some(168), Some(_), Some(_)]
                | [Some(10), Some(_), Some(_), Some(_)]
                | [Some(172), Some(16..32), Some(_), Some(_)]
        );
        if is_home && (2..=5).contains(&port) {
            let port = String::from_utf8_lossy(&rest[..port]);
            return Some(format!("{text}:{port}"));
        }
    }
    None
}
/// The private half of a key: its first line, and letters of it.
fn key(data: &[u8]) -> bool {
    let mut at = 0;
    while let Some(found) = find(data, b"-----BEGIN ", at) {
        at = found + 11;
        let line = data[at..]
            .split(|byte| *byte == b'\n')
            .next()
            .unwrap_or_default();
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if !line.ends_with(b"PRIVATE KEY-----") {
            continue;
        }
        let mut lines = data[at..].split(|byte| *byte == b'\n').skip(1);
        let is_letters = |line: &[u8]| {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            let of_it = |byte: &u8| byte.is_ascii_alphanumeric() || b"+/=".contains(byte);
            line.len() >= 40 && line.iter().all(of_it)
        };
        if (0..2).all(|_| lines.next().is_some_and(is_letters)) {
            return true;
        }
    }
    false
}

/// What must not stand in any of them, word for word, and what it is.
fn needles(home: Option<&Path>) -> Result<Vec<(String, String)>> {
    let own = |name: &str| std::env::var(name).unwrap_or_default();
    let mut needles = Vec::new();
    let data = Some(own("XDG_DATA_HOME")).filter(|folder| !folder.is_empty());
    let data = data
        .map(PathBuf::from)
        .or_else(|| Some(user()?.join(".local/share")));
    if let Some(data) = data {
        let look = |name: &str| -> Result<Value> {
            let path = data.join("veylo-dx").join(name);
            if !path.is_file() {
                return Ok(Value::Null);
            }
            let read = json::from_str::<Value>(&read_text(&path)?).ok();
            read.context("Veylo's own settings here cannot be read, to look for keys")
        };
        let settings = look("settings.json")?;
        let sync = look("sync-key.json")?;
        let keys = [
            (settings.get("tmdb_key"), 8),
            (settings.get("rd_key"), 8),
            (sync.get("key"), 16),
        ];
        for (key, least) in keys {
            if let Some(key) = key.and_then(Value::as_str).filter(|key| key.len() >= least) {
                needles.push((key.to_owned(), "a key from local data".to_owned()));
            }
        }
    }
    let names = match own("VEYLO_PRIVACY_SECRETS") {
        names if names.is_empty() => {
            "GH_TOKEN SENTRY_AUTH_TOKEN VEYLO_KEYSTORE_PASS ANDROID_KEYSTORE_PASSWORD".to_owned()
        }
        names => names,
    };
    for name in names.split_whitespace() {
        let value = own(name);
        if value.len() >= 8 {
            needles.push((value, format!("the value of {name}")));
        }
    }
    for more in own("VEYLO_PRIVACY_NEEDLES").lines().map(str::trim) {
        if more.len() >= 6 {
            needles.push((
                more.to_owned(),
                "something of your own (an address, a name)".to_owned(),
            ));
        }
    }
    if let Some(home) = home {
        needles.push((home.display().to_string(), "your home folder".to_owned()));
    }
    Ok(needles)
}
fn user() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    home.map(PathBuf::from)
        .filter(|home| !home.as_os_str().is_empty())
}

pub fn check(folder: &Path) -> Result<()> {
    let is_ci = std::env::var("GITHUB_ACTIONS").is_ok_and(|is| is == "true");
    let home = if is_ci { None } else { user() };
    if home.is_none() {
        eprintln!("Privacy: a machine of GitHub's, whose own folder is not looked for");
    }
    let needles = needles(home.as_deref())?;
    let must = std::env::var("VEYLO_PRIVACY_REQUIRE_NEEDLES").is_ok_and(|must| must == "1");
    ensure!(
        !must || !needles.is_empty(),
        "there is no secret to look for: pass GH_TOKEN and the others to this step"
    );
    look(folder, &needles)?;
    let mut kinds: Vec<_> = needles.iter().map(|(_, what)| &**what).collect();
    kinds.sort_unstable();
    kinds.dedup();
    println!(
        "privacy ok: {} words ({}) and 4 patterns, none of them in the files",
        needles.len(),
        kinds.join(", ")
    );
    Ok(())
}
fn look(folder: &Path, needles: &[(String, String)]) -> Result<()> {
    for path in files(folder)? {
        let place = folder.join(&path);
        // (A link leads to something else that is looked at.)
        if !place.is_file() {
            continue;
        }
        let data = read(&place)?;
        let place = plain(&path);
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if let Some((_, what)) = needles.iter().find(|(needle, _)| contains(&data, needle)) {
            bail!("{what} is inside {place}");
        }
        ensure!(!key(&data), "a private key is inside {place}");
        let is_ours = BUILT.contains(&&*name);
        if is_ours || TEXTS.iter().any(|end| name.ends_with(end)) {
            if let Some(folder) = home(&data) {
                bail!("somebody's folder ({folder}<name>) is inside {place}");
            }
        }
        if is_ours {
            if let Some(address) = address(&data) {
                bail!("an address of a network at home ({address}) is inside {place}");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_of_people_are_seen() {
        assert_eq!(home(b"x/home/someone/src/veylo\0"), Some("/home/"));
        assert_eq!(
            home(b"/home/runner/work\0/Users/Shared/x /home/$USER/ /home//"),
            None
        );
        assert_eq!(home(b"/home/runner/x/home/someone/"), Some("/home/"));
        assert_eq!(home(b"/home/someone"), None);
        assert_eq!(home(&wide("C:\\Users\\someone\\x")), Some("C:\\Users\\"));
        assert_eq!(home(&wide("C:\\Users\\runneradmin\\x")), None);
    }
    #[test]
    fn addresses_at_home_are_seen() {
        let seen = |text: &str| address(text.as_bytes()).is_some();
        assert!(seen("adb connect 10.11.12.13:4321") && seen("http://172.16.31.32:1234/"));
        assert!(seen("127.0.0.1:80 192.168.1.2:80"));
        assert!(
            !seen("127.0.0.1:8080 and version 10.0.1")
                && !seen("10.0.0.1")
                && !seen("172.32.0.1:80")
        );
        assert!(!seen("1.10.0.0.1:8080") && !seen("10.0.0.1:8") && !seen("192.168.300.2:80"));
    }
    #[test]
    fn private_keys_are_seen() {
        let line = "a".repeat(64);
        // (Written in two parts, or it would be found in here.)
        let begin = ["-----BEGIN OPENSSH PRIVATE", "KEY-----"].join(" ");
        assert!(key(format!("x{begin}\n{line}\n{line}\n").as_bytes()));
        assert!(key(format!("{begin}\r\n{line}\r\n{line}\r\n").as_bytes()));
        assert!(!key(format!("{begin}\nabc\n").as_bytes()));
        assert!(!key(format!(
            "-----BEGIN PUBLIC KEY-----\n{line}\n{line}\n"
        )
        .as_bytes()));
    }
    #[test]
    fn a_folder_with_a_secret_is_refused() {
        let folder = veylo_base::temp::folder().unwrap();
        let needles = [("ghs_secretsecretsecret".to_owned(), "a token".to_owned())];
        std::fs::write(folder.path().join("ok.txt"), "fine 10.1.2.3:80").unwrap();
        look(folder.path(), &needles).unwrap();
        for bad in [
            &b"\0ghs_secretsecretsecret\0"[..],
            b"\0http://172.16.31.32:1234/\0",
            b"/home/someone/",
        ] {
            std::fs::write(folder.path().join("veylo"), bad).unwrap();
            assert!(look(folder.path(), &needles).is_err());
        }
        std::fs::write(folder.path().join("veylo"), wide("ghs_secretsecretsecret")).unwrap();
        assert!(look(folder.path(), &needles).is_err());
    }
}
