//! Nothing somebody's own goes into the repository, which everybody can read: no folder of a person, no address of a
//! network at home, no mail address, nothing shaped like a key. What is found is told with most of it left out, so that
//! no log says it again.

use veylo_base::error::{Context, Result};
use veylo_base::pattern::Pattern;

use super::{tracked, wrong};
use crate::root;

/// Files longer than this are read no further.
const MOST: usize = 4 << 20;
/// Names in the folders of people that are nobody's.
const NOBODY: [&str; 29] = [
    "runner",
    "runneradmin",
    "user",
    "username",
    "you",
    "me",
    "example",
    "ubuntu",
    "linuxbrew",
    "vscode",
    "root",
    "admin",
    "USER",
    "USERNAME",
    "alice",
    "Alice",
    "bob",
    "Bob",
    "carol",
    "Carol",
    "someone",
    "jane",
    "john",
    "name",
    "a",
    "x",
    "...",
    "Public",
    "Default",
];

/// What is looked for: a pattern, and what a place of it has to be besides.
struct Kind {
    name: &'static str,
    pattern: Pattern,
    /// What was found, what stands before it in its line, and what behind.
    is_one: fn(&str, &str, &str) -> bool,
}
fn before(text: &str, of_it: impl Fn(char) -> bool) -> bool {
    text.chars().next_back().is_some_and(of_it)
}
fn is_word(letter: char) -> bool {
    letter.is_ascii_alphanumeric()
}
/// (A name that begins as nobody's and goes on with something else, as in "me-too", is nobody's either.)
fn is_somebody(name: &str) -> bool {
    !NOBODY.iter().any(|nobody| {
        name.strip_prefix(nobody)
            .is_some_and(|rest| !rest.starts_with(|next: char| is_word(next) || next == '_'))
    })
}
fn kinds() -> Vec<Kind> {
    let kind = |name, pattern: &str, is_one| Kind {
        name,
        pattern: Pattern::new(pattern),
        is_one,
    };
    let any = |_: &str, _: &str, _: &str| true;
    vec![
        kind(
            "the folder of somebody",
            "/(?:home|Users)/([A-Za-z0-9._-]+)/",
            |found, front, _| {
                let name = found
                    .trim_end_matches('/')
                    .rsplit('/')
                    .next()
                    .unwrap_or_default();
                is_somebody(name) && !before(front, |c| is_word(c) || matches!(c, '_' | '.' | '-'))
            },
        ),
        kind(
            "the folder of somebody",
            r"(?i)[a-z]:\\\\?Users\\\\?([a-z0-9._ -]+)\\",
            |found, _, _| {
                let name = found
                    .trim_end_matches('\\')
                    .rsplit('\\')
                    .next()
                    .unwrap_or_default();
                !NOBODY
                    .iter()
                    .any(|nobody| nobody.eq_ignore_ascii_case(name))
            },
        ),
        kind(
            "an address of a network at home",
            concat!(
                r"(?:10\.\d{1,3}|192\.168|172\.(?:1[6-9]|2\d|3[01])|100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7]))",
                r"\.\d{1,3}\.\d{1,3}"
            ),
            |_, front, rest| {
                let of_it = |c: char| c.is_ascii_digit() || c == '.';
                let rest = rest.split(|c| !of_it(c)).next().unwrap_or_default();
                !before(front, of_it) && !rest.contains(|c: char| c.is_ascii_digit())
            },
        ),
        kind(
            "an address of a network at home",
            "(?i)fd[0-9a-f]{2}:[0-9a-f]{1,4}:[0-9a-f]{1,4}:[0-9a-f:]+",
            |_, front, _| !before(front, |c| is_word(c) || c == ':'),
        ),
        // (Not who signs in to a server, `scheme://user@host`: what redacts those is tested with many.)
        kind(
            "a mail address",
            r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}\b",
            |found, front, _| {
                let anybodys = Pattern::new(concat!(
                    r"(?i)^(?:no-?reply@|.*@users\.noreply\.github\.com$|.*@example\.(?:com|org|net)$",
                    r"|git@github\.com$|.*@(?:localhost|test|invalid)$|noreply@anthropic\.com$)"
                ));
                !before(front, |c| is_word(c) || "._%+:/-".contains(c)) && !anybodys.is_match(found)
            },
        ),
        kind("a key of Google's", "AIza[0-9A-Za-z_-]{35}", any),
        kind(
            "a token of GitHub's",
            r"\b(?:gh[pousr]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{40,})",
            any,
        ),
        kind("a token of Slack's", r"\bxox[abprs]-[A-Za-z0-9-]{10,}", any),
        kind("a key of Amazon's", r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b", any),
        kind(
            "a secret key",
            r"\bsk-(?:proj-|ant-)?[A-Za-z0-9_-]{24,}",
            any,
        ),
        kind(
            "a private key",
            "-----BEGIN (?:[A-Z]+ )?PRIVATE KEY-----",
            any,
        ),
        kind(
            "an address of Sentry's",
            r"(?i)https://[0-9a-f]{32}@[a-z0-9.-]*sentry\.io/\d+",
            any,
        ),
        kind(
            "a debrid key in an add-on's address",
            concat!(
                r"(?i)\b(?:realdebrid|alldebrid|premiumize|debridlink|torbox|easydebrid|offcloud|putio)",
                "[=|%7C:]+[A-Za-z0-9]{16,}"
            ),
            any,
        ),
        kind(
            "an add-on's own address",
            r#"https?://[^\s"'/]+/[A-Za-z0-9_%=-]{40,}/manifest\.json"#,
            any,
        ),
        kind(
            SECRET,
            concat!(
                r#"(?i)\b(?:api[_-]?key|apikey|secret|token|password|passwd)\b["']?\s*[:=]\s*"#,
                r#"["']([A-Za-z0-9_\-+/=.]{20,})["']"#
            ),
            |found, _, _| {
                // (Where one is only named, or stands for one.)
                let is_none = Pattern::new(concat!(
                    r"(?i)secrets\.|__[A-Z0-9_]+__|\$\{|\$[A-Z_]|<[^>]+>|x{6,}|placeholder|example",
                    r"|redacted|changeme|your[_-]"
                ));
                !is_none.is_match(found)
            },
        ),
    ]
}
const SECRET: &str = "a secret";

/// What may stand where: `<path, * for anything> <pattern of what was found>`.
fn exceptions(list: &str) -> Result<Vec<(&str, Pattern)>> {
    let lines = list.lines().map(str::trim);
    let lines = lines.filter(|line| !line.is_empty() && !line.starts_with('#'));
    let read = lines.map(|line| {
        let (path, pattern) = line
            .split_once(' ')
            .with_context(|| format!("{line:?}: which pattern?"))?;
        Ok((path, Pattern::new(pattern.trim())))
    });
    read.collect()
}
/// Whether a path is one of these.
fn is_like(path: &str, like: &str) -> bool {
    match like.split_once('*') {
        None => path == like,
        Some((front, rest)) => path.strip_prefix(front).is_some_and(|path| {
            (0..=path.len()).any(|at| path.is_char_boundary(at) && is_like(&path[at..], rest))
        }),
    }
}
fn masked(found: &str) -> String {
    let long = found.chars().count();
    let few: String = found.chars().take(if long <= 8 { 2 } else { 4 }).collect();
    format!("{few}… ({long} letters)")
}

/// What stands in a text: in which line, what, and what kind of thing it is.
fn found_in<'t>(kinds: &[Kind], text: &'t str) -> Vec<(usize, &'static str, &'t str)> {
    let mut all = Vec::new();
    for (at, line) in text.lines().enumerate() {
        for kind in kinds {
            for found in kind.pattern.find_all(line) {
                let (Some(place), Some(whole)) = (found.range(0), found.get(0)) else {
                    continue;
                };
                if (kind.is_one)(whole, &line[..place.start], &line[place.end..]) {
                    let told = if kind.name == SECRET {
                        found.get(1)
                    } else {
                        None
                    };
                    all.push((at + 1, kind.name, told.unwrap_or(whole)));
                }
            }
        }
    }
    all
}
pub fn look(untracked: bool, files: &[String]) -> Result<usize> {
    let root = root()?;
    let list = std::fs::read_to_string(root.join("tools/ci/privacy-allow.txt")).unwrap_or_default();
    let exceptions = exceptions(&list)?;
    let files = match files {
        [] => tracked(untracked, &[])?,
        files => files.to_vec(),
    };
    let kinds = kinds();
    let (mut many, mut bad) = (0, 0);
    for name in files {
        let path = root.join(&name);
        if path.is_symlink() || !path.is_file() {
            continue;
        }
        let Ok(mut data) = std::fs::read(&path) else {
            continue;
        };
        data.truncate(MOST);
        // (Pictures, sounds and the like.)
        if data[..data.len().min(8192)].contains(&0) {
            continue;
        }
        many += 1;
        for (line, kind, found) in found_in(&kinds, &String::from_utf8_lossy(&data)) {
            let may =
                |(like, pattern): &(&str, Pattern)| is_like(&name, like) && pattern.is_match(found);
            if !exceptions.iter().any(may) {
                wrong(&name, line, &format!("{kind}: {}", masked(found)));
                bad += 1;
            }
        }
    }
    println!("{many} files looked at for what is somebody's own, {bad} places found");
    Ok(bad)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(text: &str) -> Vec<&'static str> {
        let kinds = kinds();
        found_in(&kinds, text)
            .into_iter()
            .map(|(_, kind, _)| kind)
            .collect()
    }

    // (Each written in two parts, or it would be found in here.)
    #[test]
    fn what_is_somebodys_is_seen() {
        let letters = "aB3".repeat(20);
        for text in [
            ["/home/", "mrossi/src"].concat(),
            ["x=/Users/", "mrossi/"].concat(),
            [r"C:\\Users\\", r"Mario Rossi\\"].concat(),
            ["http://192.168", ".1.77:80/"].concat(),
            ["at 100.90", ".1.2,"].concat(),
            ["fd12:3456", ":789a:1::1"].concat(),
            ["write to mario", "@rossi.it now"].concat(),
            ["AIza", &letters[..35]].concat(),
            ["ghp_", &letters[..36]].concat(),
            ["xoxb-", &letters[..12]].concat(),
            ["AKIA", &"A1".repeat(8)].concat(),
            ["sk-ant-", &letters[..30]].concat(),
            ["-----BEGIN RSA ", "PRIVATE KEY-----"].concat(),
            ["torbox=", &letters[..20]].concat(),
            ["https://a.b/", &letters[..45], "/manifest.json"].concat(),
            ["api_key = \"", &letters[..24], "\""].concat(),
        ] {
            assert_eq!(seen(&text).len(), 1, "{text}");
        }
    }
    #[test]
    fn what_is_nobodys_is_not() {
        for text in [
            "/home/runner/work /home/user/x /home/$USER/ /Users/me/",
            r"C:\Users\runneradmin\x",
            "127.0.0.1 8.8.8.8 1.10.0.0.1 10.0.0.1.2 version 10.1.2",
            "git@github.com:a/b.git noreply@anthropic.com me@example.com",
            "https://user:password@example.net/ scheme://me@host.example",
            "token: \"${{ secrets.GITHUB_TOKEN_OF_SOMEBODY }}\"",
            "password = \"xxxxxxxxxxxxxxxxxxxxxxxx\"",
        ] {
            assert_eq!(seen(text).len(), 0, "{text}");
        }
    }
    #[test]
    fn exceptions_are_for_their_file_alone() {
        assert!(
            is_like("a/b.rs", "a/b.rs") && is_like("a/b/c.rs", "a/*.rs") && is_like("abc", "*")
        );
        assert!(!is_like("a/b.rs", "a/b") && !is_like("b/a.rs", "a/*"));
        let list = "# why\n\na/*.rs ^10\\.0\\.0\\.1$\n";
        let all = exceptions(list).unwrap();
        assert!(all.len() == 1 && all[0].1.is_match("10.0.0.1") && !all[0].1.is_match("10.0.0.11"));
        assert!(exceptions("a").is_err());
        assert_eq!(
            (masked("abcdefgh"), masked("abcdefghi")),
            ("ab… (8 letters)".into(), "abcd… (9 letters)".into())
        );
    }
}
