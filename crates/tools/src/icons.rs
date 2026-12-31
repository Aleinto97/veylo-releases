//! Writes the interface's icons as Rust (`apps/veylo/src/icons_data.rs`) from their list: Lucide's (ISC), a line for each
//! with its name and its shapes (`apps/veylo/tools/lucide_icons.txt`).

use std::fmt::Write;

use veylo_base::ensure;
use veylo_base::error::{Context, Result};

use crate::root;

pub const HOW: &str = "writes the interface's icons from apps/veylo/tools/lucide_icons.txt";

/// What a shape is said to have: `cx: "11", r: "8"`.
fn value<'t>(shape: &'t str, name: &str) -> Option<&'t str> {
    let mut parts = shape.split('"');
    while let (Some(said), Some(value)) = (parts.next(), parts.next()) {
        if said
            .trim_start_matches([',', ' '])
            .trim_end()
            .strip_suffix(':')
            == Some(name)
        {
            return Some(value);
        }
    }
    None
}
/// `ThumbUp` as `THUMB_UP`.
fn shout(name: &str) -> String {
    let mut out = String::new();
    for letter in name.chars() {
        if letter.is_ascii_uppercase()
            && !out.is_empty()
            && !out.ends_with(|c: char| c.is_ascii_uppercase())
        {
            out.push('_');
        }
        // (What was small stays so until the end: that is how the next large one is told.)
        out.push(letter);
    }
    out.to_ascii_uppercase()
}
fn icon(line: &str) -> Option<Result<String>> {
    let (name, body) = line
        .strip_prefix("#[component] pub fn ")?
        .split_once("() -> Element")?;
    let shapes = || -> Result<String> {
        let mut shapes = Vec::new();
        for part in body.split('}') {
            let Some((before, shape)) = part.rsplit_once('{') else {
                continue;
            };
            let number = |name: &str| -> Result<f64> {
                let number = value(shape, name).unwrap_or("0").parse().ok();
                number.with_context(|| format!("{name} is no number"))
            };
            let all = |names: &[&str]| -> Result<String> {
                let numbers = names.iter().map(|name| Ok(format!("{:?}", number(name)?)));
                Ok(numbers.collect::<Result<Vec<_>>>()?.join(", "))
            };
            shapes.push(match before.split_whitespace().next_back() {
                Some("path") => format!(
                    "Prim::Path(\"{}\")",
                    value(shape, "d").context("a path of nothing")?
                ),
                Some("circle") => format!("Prim::Circle({})", all(&["cx", "cy", "r"])?),
                Some("rect") => {
                    format!("Prim::Rect({})", all(&["x", "y", "width", "height", "rx"])?)
                }
                _ => continue,
            });
        }
        ensure!(!shapes.is_empty(), "it has no shape");
        Ok(shapes.join(", "))
    };
    let fillable = body.contains("fillable: true");
    let shapes = shapes().with_context(|| name.to_owned());
    Some(shapes.map(|shapes| {
        format!(
            "pub const {}: Icon = Icon {{ prims: &[{shapes}], fillable: {fillable} }};\n",
            shout(name)
        )
    }))
}
fn written(list: &str) -> Result<(usize, String)> {
    let mut out = String::from("// GENERATED CODE - DO NOT MODIFY BY HAND.\n");
    let _ = writeln!(
        out,
        "// Generated from apps/veylo/tools/lucide_icons.txt by `tools/do.sh icons`.\n"
    );
    let mut many = 0;
    for icon in list.lines().filter_map(|line| icon(line.trim())) {
        out.push_str(&icon?);
        many += 1;
    }
    Ok((many, out))
}
pub fn write(_: &[String]) -> Result<()> {
    let app = root()?.join("apps/veylo");
    let list = std::fs::read_to_string(app.join("tools/lucide_icons.txt"))?;
    let (many, out) = written(&list)?;
    ensure!(many >= 50, "only {many} icons were read");
    std::fs::write(app.join("src/icons_data.rs"), out)?;
    println!("{many} icons");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_icon_is_written() {
        let list =
            "// x\n#[component] pub fn ThumbUp() -> Element { rsx! { Glyph { fillable: true, \
            path { d: \"M1 2\" } circle { cx: \"11\", cy: \"1.5\", r: \"8\" } \
            rect { width: \"3\", height: \"4\", x: \"1\" } } } }";
        let (many, out) = written(list).unwrap();
        assert_eq!(many, 1);
        let line = "pub const THUMB_UP: Icon = Icon { prims: &[Prim::Path(\"M1 2\"), \
            Prim::Circle(11.0, 1.5, 8.0), Prim::Rect(1.0, 0.0, 3.0, 4.0, 0.0)], fillable: true };\n";
        assert!(out.ends_with(line), "{out}");
        assert!(written("#[component] pub fn No() -> Element { }").is_err());
    }
    /// The app has the icons of the list.
    #[test]
    fn those_in_the_app_are_these() {
        let app = root().unwrap().join("apps/veylo");
        let list = std::fs::read_to_string(app.join("tools/lucide_icons.txt")).unwrap();
        let there = std::fs::read_to_string(app.join("src/icons_data.rs")).unwrap();
        assert_eq!(there.replace("\r\n", "\n"), written(&list).unwrap().1);
    }
}
