//! Raises Veylo's version, wherever it is written down.

use veylo_base::ensure;
use veylo_base::error::{Context, Result};

use crate::{root, Words};

pub const HOW: &str = "<0.15.0>   that is Veylo's version from now on (tools/bump-version.sh)";

/// Puts it between two texts, of which the first stands behind `after`, once.
fn put(text: &str, after: &str, front: &str, end: char, version: &str) -> Option<String> {
    let from = text.find(after)? + after.len();
    let from = from + text[from..].find(front)? + front.len();
    let to = from + text[from..].find(end)?;
    Some([&text[..from], version, &text[to..]].concat())
}
/// (The number Android counts versions by has two places for each of the last two.)
fn is_version(version: &str) -> bool {
    let (numbers, more) = version.split_once('-').unwrap_or((version, "x"));
    let parts: Vec<&str> = numbers.split('.').collect();
    let is_number =
        |part: &&str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    let fits = |part: &&str| part.parse::<u32>().is_ok_and(|part| part < 100);
    let is_more = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-');
    parts.len() == 3
        && parts.iter().all(is_number)
        && parts[1..].iter().all(fits)
        && !more.is_empty()
        && more.bytes().all(is_more)
}
pub fn bump(with: &[String]) -> Result<()> {
    let version = Words::new(with).word()?;
    ensure!(
        is_version(&version),
        "{version:?}: three numbers, the last two below 100"
    );
    let root = root()?;
    let places = [
        (
            "apps/veylo/Cargo.toml",
            "[package]\n",
            "\nversion = \"",
            '"',
        ),
        (
            "Cargo.lock",
            "[[package]]\nname = \"veylo\"\n",
            "version = \"",
            '"',
        ),
        // (GitHub compares this page with Cargo.lock.)
        (
            "licenses/THIRD_PARTY_RUST.html",
            "crates.io/crates/veylo\">",
            "veylo ",
            '<',
        ),
    ];
    let mut all = Vec::new();
    for (path, after, front, end) in places {
        let path = root.join(path);
        let text = std::fs::read_to_string(&path).with_context(|| path.display().to_string())?;
        let new = put(&text, after, front, end, &version);
        all.push((
            new.with_context(|| format!("no version in {}", path.display()))?,
            path,
        ));
    }
    for (text, path) in all {
        std::fs::write(path, text)?;
    }
    println!("Veylo is {version} now (Cargo.toml, Cargo.lock, the licences' page)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_is_put_in_its_place() {
        let text =
            "[package]\nname = \"veylo\"\nversion = \"0.1.2\"\n[dependencies]\nversion = \"9\"\n";
        let new = put(text, "[package]\n", "\nversion = \"", '"', "1.0.0").unwrap();
        assert_eq!(new, text.replace("0.1.2", "1.0.0"));
        assert_eq!(put(text, "[other]", "version", '"', "1.0.0"), None);
    }
    #[test]
    fn what_a_version_is() {
        assert!(is_version("0.15.0") && is_version("10.0.99-rc1"));
        for no in [
            "0.15",
            "0.15.100",
            "0.x.1",
            "v1.2.3",
            "1.2.3-",
            "1..3",
            "1.2.3-a b",
        ] {
            assert!(!is_version(no), "{no}");
        }
    }
}
