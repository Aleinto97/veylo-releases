//! What is asked of the sources before anything is built of them.

mod private;
mod yaml;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Command;

use veylo_base::error::{Context, Result};
use veylo_base::pattern::Pattern;
use veylo_base::{bail, ensure};

use crate::{root, Words};

pub const HOW: &str = "private [--untracked] [<file>…]   nothing in them is somebody's own (tools/ci/privacy-allow.txt)
    locks                  no closure that has the lock of the interface's context asks it again
    workflows [<file>…]    each can be read, and takes others' actions by their whole hash
    crates                 of others there are those of tools/licenses/crates.txt, and no more";

pub fn check(with: &[String]) -> Result<()> {
    let mut words = Words::new(with);
    let what = words.word()?;
    let bad = match &*what {
        "private" => {
            let untracked = words.flag("--untracked");
            private::look(untracked, &words.rest())?
        }
        "locks" => locks()?,
        "workflows" => workflows(&words.rest())?,
        "crates" => crates()?,
        other => bail!("{other}? What there is:\n    {HOW}"),
    };
    ensure!(bad == 0, "{bad} of them are not right");
    Ok(())
}
/// As GitHub shows it beside the line.
fn wrong(path: &str, line: usize, why: &str) {
    println!("::error file={path},line={line}::{why}");
}
/// The files git knows, from the root on.
fn tracked(untracked: bool, like: &[&str]) -> Result<Vec<String>> {
    let mut git = Command::new("git");
    git.arg("-C")
        .arg(root()?)
        .args(["ls-files", "-z", "--cached"]);
    if untracked {
        git.args(["--others", "--exclude-standard"]);
    }
    let said = git.args(like).output().context("git")?;
    ensure!(said.status.success(), "git ended with {}", said.status);
    let names = said.stdout.split(|byte| *byte == 0);
    let names = names.filter(|name| !name.is_empty());
    let names: BTreeSet<_> = names
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect();
    Ok(names.into_iter().collect())
}

/// The context of `crates/ui` has one lock, and `ctx.input(|i| …)` and its like hold it while their closure runs: a
/// closure that asks the context anything itself waits for ever, and the window with it. No compiler sees that.
fn asks_itself(text: &str) -> Vec<usize> {
    let locks = Pattern::new(concat!(
        r"\.(?:input|input_mut|input_for|input_mut_for|data|data_mut|memory|memory_mut|options|options_mut",
        r"|viewport|viewport_for|output|output_mut|graphics|graphics_mut|fonts|fonts_mut)\s*\("
    ));
    let asks = Pattern::new(r"\bctx\s*(?:\.|\(\)|[,)])|\begui_ctx\b");
    let mut lines = Vec::new();
    for found in locks.find_all(text) {
        let Some(place) = found.range(0) else {
            continue;
        };
        let rest = &text[place.end..];
        let mut deep = 1;
        let end = rest.bytes().position(|byte| {
            deep += match byte {
                b'(' => 1,
                b')' => -1,
                _ => 0,
            };
            deep == 0
        });
        let inside = &rest[..end.unwrap_or(rest.len())];
        let closure = inside.find('|').filter(|at| *at < 80);
        if closure.is_some_and(|at| asks.is_match(&inside[at..])) {
            lines.push(1 + text[..place.start].matches('\n').count());
        }
    }
    lines
}
fn locks() -> Result<usize> {
    let mut bad = 0;
    for path in tracked(true, &["apps/veylo/src/*.rs"])? {
        let Ok(text) = std::fs::read_to_string(root()?.join(&path)) else {
            continue;
        };
        for line in asks_itself(&text) {
            wrong(
                &path,
                line,
                "the context is asked inside a closure that has its lock",
            );
            bad += 1;
        }
    }
    Ok(bad)
}

fn workflows(files: &[String]) -> Result<usize> {
    let files: Vec<PathBuf> = match files {
        [] => {
            let all = tracked(true, &[".github/workflows/*.yml"])?;
            let root = root()?;
            all.iter()
                .map(|path| root.join(path))
                .filter(|path| path.is_file())
                .collect()
        }
        files => files.iter().map(PathBuf::from).collect(),
    };
    let mut bad = 0;
    for path in &files {
        let text = std::fs::read_to_string(path).with_context(|| path.display().to_string())?;
        let name = path.display().to_string();
        for (line, why) in yaml::wrong(&text).into_iter().chain(unpinned(&text)) {
            wrong(&name, line, &why);
            bad += 1;
        }
    }
    println!("{} workflows looked at", files.len());
    Ok(bad)
}
/// Actions of others that are not taken by their whole hash: what stands behind a name can become something else.
fn unpinned(text: &str) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    for (at, line) in text.lines().enumerate() {
        let line = line.trim_start().trim_start_matches("- ").trim_start();
        let Some(action) = line.strip_prefix("uses:") else {
            continue;
        };
        let action = action.trim().split([' ', '#']).next().unwrap_or_default();
        let is_pinned = action.split_once('@').is_some_and(|(name, hash)| {
            let is_hash = |byte: u8| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte);
            name.contains('/') && hash.len() == 40 && hash.bytes().all(is_hash)
        });
        if !action.starts_with("./") && !is_pinned {
            found.push((at + 1, format!("{action} is not taken by its whole hash")));
        }
    }
    found
}

/// Whose crates there are in a lock file.
fn others(lock: &str) -> BTreeSet<&str> {
    let packages = lock.split("[[package]]").skip(1);
    let others = packages.filter(|package| package.contains("source = "));
    others
        .filter_map(|package| package.split_once("name = \"")?.1.split('"').next())
        .collect()
}
fn crates() -> Result<usize> {
    const LIST: &str = "tools/licenses/crates.txt";
    let read =
        |path: &str| std::fs::read_to_string(root()?.join(path)).with_context(|| path.to_owned());
    let (lock, list) = (read("Cargo.lock")?, read(LIST)?);
    let there = others(&lock);
    let lines = list
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'));
    let known: BTreeSet<&str> = lines.filter_map(|line| line.split(':').next()).collect();
    for name in there.difference(&known) {
        wrong(
            LIST,
            1,
            &format!(
                "{name} is somebody else's and not in the list: write it ourselves, or say why not"
            ),
        );
    }
    for name in known.difference(&there) {
        wrong(
            LIST,
            1,
            &format!("{name} is in the list and not in Cargo.lock any more"),
        );
    }
    println!("{} crates of others", there.len());
    Ok(there.symmetric_difference(&known).count())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closure_that_asks_the_context_again() {
        let text =
            "let a = 1;\nlet s = ctx.input(|i| {\n    i.time * f64::from(ctx.zoom_factor())\n});\n";
        assert_eq!(asks_itself(text), [2]);
        assert_eq!(asks_itself("ui.input(|i| f(ui.ctx(), i.time));"), [1]);
        assert_eq!(asks_itself("ctx.data_mut(|d| keep(&ctx, d));"), [1]);
    }
    #[test]
    fn one_that_does_not() {
        let text =
            "let zoom = ctx.zoom_factor();\nctx.input(|i| i.time * zoom);\nctx.request_repaint();";
        assert_eq!(asks_itself(text).len(), 0);
        assert_eq!(
            asks_itself("d.data(id); ctx.memory(|m| m.focused())").len(),
            0
        );
    }
    #[test]
    fn actions_are_taken_by_their_hash() {
        let hash = "0123456789abcdef0123456789abcdef01234567";
        let good = format!("  - uses: a/b@{hash} # v4\n    uses: ./.github/workflows/ci.yml\n");
        assert_eq!(unpinned(&good).len(), 0);
        assert_eq!(unpinned("x:\n  - uses: a/b@v4\n")[0].0, 2);
        assert_eq!(unpinned(&format!("uses: b@{hash}\n")).len(), 1);
    }
    #[test]
    fn crates_of_others_are_those_that_come_from_somewhere() {
        let lock =
            "[[package]]\nname = \"ours\"\nversion = \"1\"\n\n[[package]]\nname = \"theirs\"\n\
                    version = \"1\"\nsource = \"registry\"\n";
        assert_eq!(others(lock), BTreeSet::from(["theirs"]));
    }
    /// Which jobs a change runs (`tools/ci/changes.sh`).
    #[cfg(target_os = "linux")]
    mod changes {
        use super::*;
        use std::collections::BTreeMap;
        use std::path::Path;

        struct Repository(veylo_base::temp::Folder);
        impl Repository {
            fn git(&self, with: &[&str]) -> String {
                let who = [
                    "user.name=test",
                    "user.email=test@example.com",
                    "commit.gpgsign=false",
                ];
                let mut git = Command::new("git");
                git.current_dir(self.0.path())
                    .args(who.iter().flat_map(|who| ["-c", who]));
                let said = git.args(with).output().unwrap();
                assert!(
                    said.status.success(),
                    "{}",
                    String::from_utf8_lossy(&said.stderr)
                );
                String::from_utf8(said.stdout).unwrap().trim().to_owned()
            }
            fn commit(&self, names: &[String]) -> String {
                for name in names {
                    let path = self.0.path().join(name);
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    std::fs::write(path, name).unwrap();
                }
                self.git(&["add", "-A"]);
                self.git(&["commit", "-q", "-m", "x"]);
                self.git(&["rev-parse", "HEAD"])
            }
            fn jobs(&self, base: &str, head: &str) -> BTreeMap<String, bool> {
                let script =
                    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/ci/changes.sh");
                let mut run = Command::new("bash");
                run.arg(script)
                    .args([base, head])
                    .current_dir(self.0.path());
                let said = String::from_utf8(run.output().unwrap().stdout).unwrap();
                let jobs = said.lines().filter_map(|line| line.split_once('='));
                jobs.map(|(job, is)| (job.to_owned(), is == "true"))
                    .collect()
            }
        }

        #[test]
        fn a_change_runs_what_it_touches() {
            let here = Repository(veylo_base::temp::folder().unwrap());
            here.git(&["init", "-q"]);
            let base = here.commit(&["README.md".into()]);
            let docs = here.commit(&["docs/a.md".into()]);
            let jobs = here.jobs(&base, &docs);
            assert!(!jobs.is_empty() && jobs.values().all(|is| !is));
            let player = "crates/veylo-player/src/a.rs".to_owned();
            let head = here.commit(&[player]);
            let jobs = here.jobs(&docs, &head);
            assert!(jobs["player"] && jobs["app"] && jobs["package"] && !jobs["root"]);
            // The one that counts comes first, and more than a pipe holds after it.
            let long = "a-long-folder-name-".repeat(4);
            let mut all = vec!["crates/veylo-player/src/b.rs".to_owned()];
            all.extend((0..3000).map(|at| format!("docs/{long}{}/{at:05}.md", at / 100)));
            let last = here.commit(&all);
            for _ in 0..5 {
                assert!(here.jobs(&head, &last)["player"]);
            }
        }
    }
}
