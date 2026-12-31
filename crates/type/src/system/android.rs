//! Android: a file says which typeface is for which language, in the order in which they are asked for a letter.

use std::path::Path;

use super::{Place, Wanted};
use crate::signs::sign;

#[derive(Debug, Default, PartialEq)]
struct Family {
    name: String,
    /// The languages it is for.
    languages: String,
    /// Its upright typeface that is neither light nor bold, and how far from that it is.
    file: String,
    index: u32,
    far: u32,
}
pub struct Typefaces(Vec<Family>);
impl Typefaces {
    pub fn new() -> Self {
        // (From Android 15 on it is the second one that is kept up to date.)
        let read = |name: &&str| std::fs::read_to_string(Path::new("/system/etc").join(name)).ok();
        let text = ["font_fallback.xml", "fonts.xml"].iter().find_map(read);
        Self(text.map(|text| families(&text)).unwrap_or_default())
    }
    pub fn with(&self, wanted: Wanted) -> Vec<Place> {
        let first = if wanted.is_even {
            "monospace"
        } else {
            "sans-serif"
        };
        let is_chinese = matches!(&sign(wanted.c).script.name(), b"Hani" | b"Zyyy" | b"Bopo");
        let rank = |family: &&Family| {
            let is_first = family.name == first;
            // Chinese signs as they are drawn where the owner is.
            let is_near = is_chinese && is_for(&family.languages, wanted.language);
            (!is_first, !family.name.is_empty(), !is_near)
        };
        let mut families: Vec<&Family> = self.0.iter().collect();
        families.sort_by_key(rank);
        let place = |family: &Family| {
            Place::new(Path::new("/system/fonts").join(&family.file), family.index)
        };
        families.into_iter().map(place).collect()
    }
}
/// Whether one of these languages (`zh-Hant,zh-Bopo`) is that of a place (`zh-TW`).
fn is_for(languages: &str, language: &str) -> bool {
    let is_old = ["TW", "HK", "MO", "Hant"]
        .iter()
        .any(|place| language.contains(place));
    let wanted = match language.get(..2) {
        Some("zh") if is_old => "zh-Hant",
        Some("zh") => "zh-Hans",
        Some(two) => two,
        None => return false,
    };
    languages
        .split([',', ' '])
        .any(|its| its.starts_with(wanted))
}
fn families(text: &str) -> Vec<Family> {
    let mut families: Vec<Family> = Vec::new();
    let mut is_open = false;
    for tag in text.split('<').skip(1) {
        let (tag, after) = tag.split_once('>').unwrap_or((tag, ""));
        let value = |name: &str| {
            let at = tag.find(&format!(" {name}=\""))? + name.len() + 3;
            tag[at..].split('"').next()
        };
        match tag.split_whitespace().next() {
            Some("family") => {
                is_open = !tag.ends_with('/');
                families.push(Family {
                    name: value("name").unwrap_or_default().to_owned(),
                    languages: value("lang").unwrap_or_default().to_owned(),
                    far: u32::MAX,
                    ..Family::default()
                });
            }
            Some("/family") => is_open = false,
            Some("font") if is_open => {
                let Some(family) = families.last_mut() else {
                    continue;
                };
                let weight: u32 = value("weight")
                    .and_then(|its| its.parse().ok())
                    .unwrap_or(400);
                let slanted = u32::from(value("style") == Some("italic")) * 1000;
                // (One that stands in for another family is not this one's own.)
                let other = u32::from(value("fallbackFor").is_some()) * 2000;
                let far = weight.abs_diff(400) + slanted + other;
                let file = after.trim();
                if far < family.far && !file.is_empty() {
                    family.file = file.to_owned();
                    family.index = value("index").and_then(|its| its.parse().ok()).unwrap_or(0);
                    family.far = far;
                }
            }
            _ => {}
        }
    }
    families.retain(|family| !family.file.is_empty());
    families
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_read() {
        let text = r#"<?xml version="1.0"?><familyset version="23">
            <family name="sans-serif">
                <font weight="100" style="normal">Roboto-Thin.ttf</font>
                <font weight="400" style="normal">Roboto-Regular.ttf
                  <axis tag="wdth" stylevalue="100" /></font>
                <font weight="400" style="italic">Roboto-Italic.ttf</font>
            </family>
            <alias name="arial" to="sans-serif" />
            <family lang="und-Arab" variant="elegant"><font weight="700" style="normal">NotoNaskh-Bold.ttf</font></family>
            <family lang="zh-Hans"><font weight="400" style="normal" index="2">NotoSansCJK-Regular.ttc</font></family>
            <family lang="ja"><font weight="400" style="normal" index="0">NotoSansCJK-Regular.ttc</font>
                <font weight="400" style="normal" index="0" fallbackFor="serif">NotoSerifCJK-Regular.ttc</font></family>
        </familyset>"#;
        let families = families(text);
        let files: Vec<_> = families
            .iter()
            .map(|its| (its.file.as_str(), its.index))
            .collect();
        let cjk = "NotoSansCJK-Regular.ttc";
        assert_eq!(
            files,
            [
                ("Roboto-Regular.ttf", 0),
                ("NotoNaskh-Bold.ttf", 0),
                (cjk, 2),
                (cjk, 0)
            ]
        );
        let all = Typefaces(families);
        let first = |c: char, language: &str| {
            let wanted = Wanted {
                c,
                is_even: false,
                language,
            };
            all.with(wanted)[1].index
        };
        assert_eq!(
            (first('\u{76f4}', "ja-JP"), first('\u{76f4}', "zh-CN")),
            (0, 2)
        );
        assert!(
            is_for("zh-Hant,zh-Bopo", "zh-TW") && !is_for("zh-Hans", "zh-TW") && !is_for("ja", "")
        );
    }
}
