//! Rust asks Android by names (`crates/base`, java): a class, a method, the kinds of what goes to it and comes from
//! it, all in one line of text, and one that is wrong shows only when somebody asks for just that. Each is held here
//! against the list the SDK brings (`platforms/android-…/data/api-versions.xml`), which also says since which Android
//! it is there: one that came later than the first Veylo runs on has to say so.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use veylo_base::error::{Context, Result};

/// The first Android Veylo runs on (`minSdkVersion`).
const FIRST: u32 = 26;

#[derive(Default)]
struct Class {
    since: u32,
    /// What it is made from, each since when.
    parents: Vec<(String, u32)>,
    /// Methods with their kinds, and fields by name alone.
    parts: BTreeMap<String, u32>,
}
type Classes = BTreeMap<String, Class>;

/// The value of an attribute in a tag.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let at = tag.find(&format!(" {name}=\""))? + name.len() + 3;
    let value = tag[at..].split('"').next()?;
    let plain = [
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&amp;", "&"),
    ];
    let plain = plain
        .iter()
        .fold(value.to_owned(), |all, (from, to)| all.replace(from, to));
    Some(plain)
}
fn read(list: &str) -> Classes {
    let mut classes = Classes::new();
    let mut now = String::new();
    for tag in list.split('<').skip(1) {
        let since = attribute(tag, "since").and_then(|since| {
            // (Some are "36.1".)
            since.split('.').next().and_then(|since| since.parse().ok())
        });
        let Some(name) = attribute(tag, "name") else {
            continue;
        };
        // What is not there any more is as good as never there.
        let since = match attribute(tag, "removed") {
            Some(_) => u32::MAX,
            None => since.unwrap_or(1),
        };
        match tag.split_whitespace().next() {
            Some("class") => {
                let class = Class {
                    since,
                    ..Class::default()
                };
                classes.insert(name.clone(), class);
                now = name;
            }
            Some("extends" | "implements") => {
                classes
                    .entry(now.clone())
                    .or_default()
                    .parents
                    .push((name, since));
            }
            Some("method" | "field") => {
                classes
                    .entry(now.clone())
                    .or_default()
                    .parts
                    .insert(name, since);
            }
            _ => {}
        }
    }
    classes
}
/// Since when a class has this, by itself or from what it is made from.
fn since(classes: &Classes, class: &str, part: &str) -> Option<u32> {
    let one = classes.get(class)?;
    let own = one.parts.get(part).copied();
    // (Nobody inherits how something is made.)
    let from = one.parents.iter().filter(|_| !part.starts_with("<init>"));
    let from = from.filter_map(|(parent, from)| Some(since(classes, parent, part)?.max(*from)));
    from.chain(own).min().map(|since| since.max(one.since))
}

/// The lines in a source that name something of Android's or Java's: `30 android/view/Window.…`.
fn names(source: &str) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(quote) = source[at..].find('"') {
        let from = at + quote + 1;
        at = from;
        let text = &source[from..];
        let bare = text.trim_start_matches(|digit: char| digit.is_ascii_digit());
        let bare = bare.strip_prefix(' ').unwrap_or(bare);
        if !bare.starts_with("android/") && !bare.starts_with("java/") {
            continue;
        }
        let Some(end) = text.find('"') else { break };
        // (A line that goes on in the next one.)
        let mut name = String::new();
        for (index, part) in text[..end].split("\\\n").enumerate() {
            name.push_str(if index == 0 { part } else { part.trim_start() });
        }
        found.push((1 + source[..from].matches('\n').count(), name));
        at = from + end + 1;
    }
    found
}
/// What is wrong with a name.
fn wrong(classes: &Classes, line: &str) -> Option<String> {
    let (said, line) = match line.split_once(' ') {
        Some((said, line)) => (said.parse().unwrap_or(0), line),
        None => (0, line),
    };
    let (class, part) = match line.split_once('.') {
        Some((class, part)) => (class, Some(part)),
        None => (line, None),
    };
    let Some(there) = classes.get(class) else {
        return Some("there is no such class".into());
    };
    // (Of a field the list says no kind.)
    let part = part.map(|part| part.split(':').next().unwrap_or(part));
    let is = match part {
        Some(part) => since(classes, class, part),
        None => Some(there.since),
    };
    match is {
        None => {
            let name = part
                .unwrap_or("")
                .split('(')
                .next()
                .unwrap_or("")
                .to_owned()
                + "(";
            let alike = there.parts.keys().filter(|part| part.starts_with(&name));
            let alike: Vec<&str> = alike.map(String::as_str).collect();
            Some(format!("its class has no such thing, but {alike:?}"))
        }
        Some(u32::MAX) => Some("newer Androids do not have it any more".into()),
        Some(is) if is > FIRST && said != is => Some(format!("it is there since {is}: say so")),
        Some(is) if is <= FIRST && said != 0 => {
            Some(format!("it is there since {is}: say nothing"))
        }
        Some(_) => None,
    }
}

fn sources(folder: &Path, into: &mut BTreeSet<std::path::PathBuf>) -> Result<()> {
    for entry in std::fs::read_dir(folder).with_context(|| folder.display().to_string())? {
        let path = entry?.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if path.is_dir() && name != "target" {
            sources(&path, into)?;
        } else if name.ends_with(".rs") && name != "tests.rs" && name != "android_names.rs" {
            into.insert(path);
        }
    }
    Ok(())
}
pub fn check(with: &[String]) -> Result<()> {
    let [list, folders @ ..] = with else {
        veylo_base::bail!("which list?");
    };
    let classes = read(&std::fs::read_to_string(list).with_context(|| list.clone())?);
    veylo_base::ensure!(classes.len() > 1000, "{list}: no list of Android's classes");
    let mut all = BTreeSet::new();
    for folder in folders {
        sources(Path::new(folder), &mut all)?;
    }
    let (mut many, mut bad) = (0, 0);
    for path in all {
        for (at, name) in names(&std::fs::read_to_string(&path)?) {
            many += 1;
            if let Some(why) = wrong(&classes, &name) {
                bad += 1;
                println!("::error file={},line={at}::{name}: {why}", path.display());
            }
        }
    }
    veylo_base::ensure!(many > 0, "nobody asks Android for anything");
    veylo_base::ensure!(bad == 0, "{bad} of {many} names are not right");
    println!("{many} names of Android's, all of them right");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<api version="4">
    <class name="android/view/View" since="1">
        <extends name="java/lang/Object"/>
        <method name="&lt;init>(Landroid/content/Context;)V"/>
        <method name="setVisibility(I)V"/>
        <method name="old()V" removed="30"/>
        <method name="late()I" since="31"/>
        <field name="GONE"/>
    </class>
    <class name="android/view/SurfaceView" since="1">
        <extends name="android/view/View"/>
        <implements name="java/lang/Runnable" since="29"/>
    </class>
    <class name="java/lang/Runnable" since="1"><method name="run()V"/></class>
    <class name="java/lang/Object" since="1"><method name="toString()Ljava/lang/String;"/></class>
    <class name="android/view/New$Er" since="34.1"><method name="is()Z"/></class>
</api>"#;

    #[test]
    fn a_name_is_right_or_it_is_told_why_not() {
        let classes = read(LIST);
        let wrong = |line| wrong(&classes, line);
        for right in [
            "android/view/View.setVisibility(I)V",
            "android/view/SurfaceView.setVisibility(I)V",
            "android/view/SurfaceView.toString()Ljava/lang/String;",
            "android/view/View.<init>(Landroid/content/Context;)V",
            "31 android/view/SurfaceView.late()I",
            "29 android/view/SurfaceView.run()V",
            "android/view/View.GONE:I",
            "34 android/view/New$Er.is()Z",
            "android/view/View",
        ] {
            assert_eq!(wrong(right), None, "{right}");
        }
        for bad in [
            "android/view/Nobody",
            "android/view/View.setVisibility(J)V",
            "android/view/SurfaceView.<init>(Landroid/content/Context;)V",
            "android/view/View.late()I",
            "30 android/view/View.late()I",
            "31 android/view/View.setVisibility(I)V",
            "android/view/View.old()V",
            "android/view/New$Er.is()Z",
        ] {
            assert!(wrong(bad).is_some(), "{bad}");
        }
    }
    #[test]
    fn names_are_found_in_a_source() {
        let source =
            "let a = \"other\";\nlet b = \"30 android/view/View.a(\\\n        I)V\"; c(\"java/x\")";
        let names = names(source);
        assert_eq!(names[0], (2, "30 android/view/View.a(I)V".into()));
        assert_eq!(names[1], (3, "java/x".into()));
    }
}
