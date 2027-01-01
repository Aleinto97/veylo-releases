//! What an APK has to be: the app people have installed, which takes it as its update.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use veylo_base::ensure;
use veylo_base::error::{Context, Result};

use super::programs::{has_class, read_elf};
use super::{name_of, read};
use crate::bytes::contains;
use crate::zip;

pub struct Wishes {
    pub abi: String,
    pub version: String,
    /// The number Android counts versions by.
    pub code: String,
    /// What `aapt2 dump badging` says of it.
    pub badging: String,
    /// What `aapt2 dump xmltree --file AndroidManifest.xml` says.
    pub manifest: String,
    pub licences: Vec<String>,
    pub classes: Vec<String>,
    pub contains: Vec<String>,
    pub is_debuggable: bool,
}

/// Part of a manifest.
#[derive(Debug, Default)]
struct Node {
    tag: String,
    has: BTreeMap<String, String>,
    parts: Vec<Node>,
}
impl Node {
    /// It and all that is in it.
    fn all(&self) -> Vec<&Node> {
        let mut all = vec![self];
        let mut at = 0;
        while at < all.len() {
            all.extend(&all[at].parts);
            at += 1;
        }
        all
    }
    fn get(&self, name: &str) -> &str {
        self.has.get(name).map_or("", String::as_str)
    }
    fn is_true(&self, name: &str) -> bool {
        matches!(
            &*self.get(name).to_lowercase(),
            "true" | "0xffffffff" | "-1"
        )
    }
    fn is_false(&self, name: &str) -> bool {
        matches!(&*self.get(name).to_lowercase(), "false" | "0x0" | "0")
    }
    /// What a `meta-data` in it says.
    fn told(&self, name: &str) -> &str {
        let told = self.parts.iter();
        let mut told = told.filter(|part| part.tag == "meta-data" && part.get("name") == name);
        told.next().map_or("", |part| part.get("value"))
    }
    /// What its filters name, of a kind.
    fn filters(&self, kind: &str, what: &str) -> BTreeSet<&str> {
        let filters = self.parts.iter().filter(|part| part.tag == "intent-filter");
        let parts = filters.flat_map(|filter| &filter.parts);
        parts
            .filter(|part| part.tag == kind)
            .map(|part| part.get(what))
            .collect()
    }
}
/// Reads what aapt2 says: an element (`E: tag (line=3)`), and further in what it has (`A: …:name(0x…)="…" (Raw: …)`)
/// and what is in it.
fn read_manifest(text: &str) -> Node {
    // Those that are open, with how far in they stand.
    let mut open = vec![(-1, Node::default())];
    let close = |open: &mut Vec<(i64, Node)>, to: i64| {
        while open.len() > 1 && open.last().is_some_and(|(far, _)| *far >= to) {
            let (_, node) = open.pop().unwrap_or_default();
            if let Some((_, parent)) = open.last_mut() {
                parent.parts.push(node);
            }
        }
    };
    for line in text.lines() {
        let far = (line.len() - line.trim_start().len()) as i64;
        let line = line.trim();
        if let Some(tag) = line.strip_prefix("E: ") {
            close(&mut open, far);
            let tag = tag.split(" (line=").next().unwrap_or(tag);
            let tag = tag.rsplit(':').next().unwrap_or(tag).to_owned();
            open.push((
                far,
                Node {
                    tag,
                    ..Node::default()
                },
            ));
        } else if let Some((name, value)) = line.strip_prefix("A: ").and_then(|a| a.split_once('='))
        {
            close(&mut open, far);
            let name = name.split('(').next().unwrap_or(name);
            let name = name.rsplit(':').next().unwrap_or(name);
            let value = value.split(" (Raw: \"").next().unwrap_or(value);
            let bare = value
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'));
            if let Some((_, node)) = open.last_mut() {
                node.has
                    .insert(name.to_owned(), bare.unwrap_or(value).to_owned());
            }
        }
    }
    close(&mut open, 0);
    open.pop().unwrap_or_default().1
}

/// What aapt2 says of the whole: who it is, and what it wants.
fn looks_right(wishes: &Wishes) -> Result<()> {
    let (code, version) = (&wishes.code, &wishes.version);
    let first = wishes.badging.lines().next().unwrap_or_default();
    let wanted =
        format!("package: name='dev.veylo.dx' versionCode='{code}' versionName='{version}'");
    ensure!(
        first.starts_with(&wanted),
        "it is {first:?}, not {wanted:?} (installed copies would not take it as their update)"
    );
    let lines: BTreeSet<&str> = wishes.badging.lines().map(str::trim).collect();
    let mut sdk = lines.iter().filter_map(|line| {
        let sdk = line
            .strip_prefix("minSdkVersion:'")
            .or(line.strip_prefix("sdkVersion:'"))?;
        sdk.strip_suffix('\'')?.parse::<u32>().ok()
    });
    ensure!(
        sdk.next().is_some_and(|sdk| sdk <= 26),
        "it needs a later Android than 8 (26): no device that has Veylo is left behind"
    );
    for part in ["android.hardware.touchscreen", "android.software.leanback"] {
        ensure!(
            lines.contains(&*format!("uses-feature-not-required: name='{part}'")),
            "{part} is not marked as not required: televisions (or phones) would refuse it"
        );
    }
    ensure!(
        lines.contains("application-debuggable") == wishes.is_debuggable,
        "whether it can be looked into is not as it should be"
    );
    Ok(())
}

/// The launcher starts this one: shortcuts of older versions name it.
const ALIAS: &str = "dev.dioxus.main.MainActivity";
fn is_built_right(wishes: &Wishes) -> Result<()> {
    let manifest = read_manifest(&wishes.manifest);
    let all = manifest.all();
    let tagged = |tag: &'static str| all.iter().copied().filter(move |node| node.tag == tag);
    ensure!(
        tagged("manifest").count() == 1,
        "its manifest cannot be read"
    );
    let app = tagged("application")
        .next()
        .context("its manifest has no application")?;
    let mut wrong = Vec::new();
    let mut must = |is: bool, why: &str| {
        if !is {
            wrong.push(why.to_owned());
        }
    };
    for may in [
        "INTERNET",
        "REQUEST_INSTALL_PACKAGES",
        "ACCESS_NETWORK_STATE",
    ] {
        let may = format!("android.permission.{may}");
        let has = tagged("uses-permission").any(|node| node.get("name") == may);
        must(has, &format!("no {may}"));
    }
    must(
        app.is_true("debuggable") == wishes.is_debuggable,
        "debuggable is not as it should be",
    );
    must(
        app.is_false("allowBackup"),
        "allowBackup is not false (the store holds keys)",
    );
    must(
        app.has.contains_key("dataExtractionRules"),
        "no dataExtractionRules (Android 12 and later copy the store to the next phone)",
    );
    must(
        app.has.contains_key("banner"),
        "no banner (what a television shows of it)",
    );
    must(
        app.is_false("extractNativeLibs"),
        "extractNativeLibs is not false",
    );
    must(
        app.is_true("usesCleartextTraffic"),
        "usesCleartextTraffic is not true (add-ons and servers at home without TLS)",
    );
    if let Some(alias) = tagged("activity-alias").find(|node| node.get("name") == ALIAS) {
        for one in ["LAUNCHER", "LEANBACK_LAUNCHER"] {
            let one = format!("android.intent.category.{one}");
            let has = alias.filters("category", "name").contains(&*one);
            must(has, &format!("the launcher's entry lacks {one}"));
        }
        let main = alias
            .filters("action", "name")
            .contains("android.intent.action.MAIN");
        must(main, "the launcher's entry lacks MAIN");
        must(
            alias.is_true("exported"),
            "the launcher's entry is not exported",
        );
        let name = alias.get("targetActivity");
        match tagged("activity").find(|node| node.get("name") == name) {
            None => must(
                false,
                &format!("the launcher's entry leads to {name:?}, which is not there"),
            ),
            Some(activity) => {
                must(
                    matches!(activity.get("launchMode"), "2" | "singleTask"),
                    "the activity is not singleTask (there is one main thread of ours)",
                );
                let lib = activity.told("android.app.lib_name") == "veylo";
                must(lib, "the activity does not name libveylo.so");
            }
        }
        // `NativeActivity` asks whatever was started: this one.
        let lib = alias.told("android.app.lib_name") == "veylo";
        must(lib, "the launcher's entry does not name libveylo.so");
    } else {
        must(
            false,
            &format!("no {ALIAS}: shortcuts on home screens would lead nowhere"),
        );
    }
    let schemes: BTreeSet<&str> = all
        .iter()
        .flat_map(|node| node.filters("data", "scheme"))
        .collect();
    for scheme in ["stremio", "veylo"] {
        must(
            schemes.contains(scheme),
            &format!("no links of {scheme}://"),
        );
    }
    ensure!(wrong.is_empty(), "{}", wrong.join("; "));
    Ok(())
}

/// What Android itself has for a program.
const ANDROIDS: [&str; 22] = [
    "libc.so",
    "libm.so",
    "libdl.so",
    "liblog.so",
    "libandroid.so",
    "libEGL.so",
    "libGLESv1_CM.so",
    "libGLESv2.so",
    "libGLESv3.so",
    "libjnigraphics.so",
    "libmediandk.so",
    "libOpenSLES.so",
    "libaaudio.so",
    "libnativewindow.so",
    "libvulkan.so",
    "libz.so",
    "libsync.so",
    "libbinder_ndk.so",
    "libamidi.so",
    "libcamera2ndk.so",
    "libneuralnetworks.so",
    "libOpenMAXAL.so",
];
/// Pages of 16 KB, which Android 15 and later may have.
const PAGE: usize = 0x4000;
fn holds_what_it_should(data: &[u8], wishes: &Wishes) -> Result<String> {
    let there = zip::entries(data)?;
    let one = |name: &str| there.iter().find(|entry| entry.name == name);
    let lib = format!("lib/{}/libveylo.so", wishes.abi);
    let fixed = ["AndroidManifest.xml", "resources.arsc", "classes.dex", &lib];
    let licences = wishes
        .licences
        .iter()
        .map(|name| format!("assets/licenses/{name}"));
    let wanted: BTreeSet<String> = fixed
        .iter()
        .map(ToString::to_string)
        .chain(licences)
        .collect();
    let missing: Vec<_> = wanted.iter().filter(|name| one(name).is_none()).collect();
    let is_signature = |name: &str| {
        name.strip_prefix("META-INF/").is_some_and(|name| {
            let ends = [".SF", ".RSA", ".EC", ".DSA"]
                .iter()
                .any(|end| name.ends_with(end));
            !name.contains('/') && (ends || name == "MANIFEST.MF")
        })
    };
    let more = there.iter().map(|entry| &*entry.name);
    let more = more.filter(|name| !wanted.contains(*name) && !name.starts_with("res/"));
    let more: Vec<_> = more.filter(|name| !is_signature(name)).collect();
    ensure!(
        missing.is_empty() && more.is_empty(),
        "missing {missing:?}, unexpected {more:?}"
    );
    let get = |name: &str| one(name).with_context(|| format!("no {name}"));
    let library = get(&lib)?;
    ensure!(
        !library.is_packed,
        "{lib} is packed (Android uses it where it lies)"
    );
    ensure!(
        library.at % PAGE == 0,
        "{lib} begins at {}, not at a page of 16 KB (zipalign -P 16)",
        library.at
    );
    ensure!(
        !get("resources.arsc")?.is_packed,
        "resources.arsc is packed (Android 11 and later refuse that)"
    );
    let dex = zip::read(data, get("classes.dex")?)?;
    for class in &wishes.classes {
        ensure!(has_class(&dex, class), "classes.dex lacks {class}");
    }
    let long = library.long;
    let library = zip::read(data, library)?;
    let elf = read_elf(&library).with_context(|| format!("{lib} cannot be read"))?;
    let others: Vec<_> = elf
        .needed
        .iter()
        .filter(|name| !ANDROIDS.contains(&&***name))
        .collect();
    ensure!(
        others.is_empty(),
        "libveylo.so needs {others:?}, which are not in it"
    );
    ensure!(
        elf.debug.is_empty(),
        "libveylo.so still has what only a debugger wants"
    );
    ensure!(
        !elf.is_64 || elf.pages.iter().all(|is| *is >= PAGE),
        "libveylo.so does not lie on pages of 16 KB"
    );
    for text in &wishes.contains {
        ensure!(
            contains(&library, text),
            "libveylo.so does not contain {text:?}: is it of this version?"
        );
    }
    Ok(format!(
        "{} licences, libveylo.so {:.1} MB needing {}",
        wishes.licences.len(),
        long as f64 / f64::from(1 << 20),
        elf.needed.join(", ")
    ))
}

pub fn apk(path: &Path, wishes: &Wishes) -> Result<()> {
    let name = name_of(path);
    let about = (|| {
        looks_right(wishes)?;
        is_built_right(wishes)?;
        holds_what_it_should(&read(path)?, wishes)
    })();
    let about = about.with_context(|| name.clone())?;
    let Wishes {
        abi, version, code, ..
    } = wishes;
    println!("apk ok: {name} dev.veylo.dx {version} ({code}), {abi} alone, {about}");
    Ok(())
}

/// Each carries a signature that Android 7 and later look at. One without is never published.
pub fn are_signed(apks: &[String]) -> Result<()> {
    for apk in apks {
        let data = read(Path::new(apk))?;
        let (list, _) = zip::list(&data).with_context(|| format!("{apk} is no zip file"))?;
        ensure!(
            data.get(..list)
                .is_some_and(|before| before.ends_with(b"APK Sig Block 42")),
            "{apk} is not signed"
        );
    }
    println!("signed ok: {} APKs carry a signature", apks.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::programs::tests::library;
    use super::*;

    /// As `aapt2 dump xmltree --file AndroidManifest.xml` prints it (its Debug.cpp, `XmlPrinter`): what is in an
    /// element stands four further in than it, what it has two.
    const MANIFEST: &str = include_str!("manifest.txt");
    const BADGING: &str = "package: name='dev.veylo.dx' versionCode='1500' versionName='0.15.0' \
        platformBuildVersionName='16' platformBuildVersionCode='36'\nminSdkVersion:'26'\ntargetSdkVersion:'35'\n\
        feature-group: label=''\n  uses-gl-es: '0x30000'\n  \
        uses-feature-not-required: name='android.hardware.touchscreen'\n  \
        uses-feature-not-required: name='android.software.leanback'\n";

    fn wishes() -> Wishes {
        Wishes {
            abi: "arm64-v8a".into(),
            version: "0.15.0".into(),
            code: "1500".into(),
            badging: BADGING.into(),
            manifest: MANIFEST.into(),
            licences: vec!["LICENSE".into()],
            classes: vec!["dev/veylo/nativeapp/VeyloDoor".into()],
            contains: vec!["Veylo/0.15.0 (+".into()],
            is_debuggable: false,
        }
    }
    fn package(more: &[&str], every: usize) -> Vec<u8> {
        let mut made = zip::Made::default();
        made.add("AndroidManifest.xml", b"x", true);
        made.add("resources.arsc", b"x", false);
        made.add("classes.dex", b"dex\nLdev/veylo/nativeapp/VeyloDoor;", true);
        made.add("res/mipmap-xxxhdpi-v4/ic_launcher.png", b"png", false);
        made.add("assets/licenses/LICENSE", b"mit", true);
        made.add("META-INF/VEYLO.SF", b"x", true);
        for name in more {
            made.add(name, b"x", false);
        }
        let lib = [
            library(&["libc.so", "liblog.so"], 0x4000, false),
            b"Veylo/0.15.0 (+x)".to_vec(),
        ];
        zip::tests::add_at(&mut made, "lib/arm64-v8a/libveylo.so", &lib.concat(), every);
        made.end()
    }

    #[test]
    fn a_manifest_is_read_as_it_stands() {
        let manifest = read_manifest(MANIFEST);
        let all = manifest.all();
        let alias = all
            .iter()
            .find(|node| node.tag == "activity-alias")
            .unwrap();
        assert_eq!(alias.get("name"), ALIAS);
        assert_eq!(
            alias.get("targetActivity"),
            "dev.veylo.nativeapp.VeyloActivity"
        );
        let parts: Vec<_> = alias.parts.iter().map(|part| &*part.tag).collect();
        assert_eq!(parts, ["meta-data", "intent-filter"]);
        let root = all.iter().find(|node| node.tag == "manifest").unwrap();
        assert_eq!(root.get("package"), "dev.veylo.dx");
        let app = all.iter().find(|node| node.tag == "application").unwrap();
        assert!(app.is_false("allowBackup") && app.has.contains_key("banner"));
    }
    #[test]
    fn a_good_one_is_taken() {
        looks_right(&wishes()).unwrap();
        is_built_right(&wishes()).unwrap();
        holds_what_it_should(&package(&[], 0x4000), &wishes()).unwrap();
    }
    #[test]
    fn a_bad_one_is_not() {
        for more in [
            "lib/x86_64/libveylo.so",
            "kotlin/kotlin.kotlin_builtins",
            "META-INF/a/b.SF",
        ] {
            assert!(holds_what_it_should(&package(&[more], 0x4000), &wishes()).is_err());
        }
        assert!(holds_what_it_should(&package(&[], 0x1000 + 4), &wishes()).is_err());
        let mut other = wishes();
        other.classes.push("dev/veylo/nativeapp/Nobody".into());
        assert!(holds_what_it_should(&package(&[], 0x4000), &other).is_err());
        let changes = [
            ("LEANBACK_LAUNCHER", "HOME"),
            ("dataExtractionRules", "something"),
            (
                "allowBackup(0x01010280)=false",
                "allowBackup(0x01010280)=true",
            ),
            ("launchMode(0x0101001d)=2", "launchMode(0x0101001d)=0"),
            ("\"stremio\"", "\"http\""),
            (
                "android.permission.REQUEST_INSTALL_PACKAGES",
                "android.permission.CAMERA",
            ),
        ];
        for (from, to) in changes {
            let mut other = wishes();
            assert!(MANIFEST.contains(from), "{from}");
            other.manifest = MANIFEST.replace(from, to);
            assert!(is_built_right(&other).is_err(), "{from}");
        }
        // The library's name only on the activity, and not on what the launcher starts.
        let (before, alias) = MANIFEST.split_once("E: activity-alias").unwrap();
        let mut other = wishes();
        let alias = alias.replace("android.app.lib_name", "something.else");
        other.manifest = format!("{before}E: activity-alias{alias}");
        assert!(is_built_right(&other).is_err());
        for (from, to) in [("1500", "1"), ("'26'", "'27'"), ("touchscreen", "camera")] {
            let mut other = wishes();
            other.badging = BADGING.replace(from, to);
            assert!(looks_right(&other).is_err(), "{from}");
        }
    }
    #[test]
    fn one_without_a_signature_is_told_from_one_with_it() {
        let folder = veylo_base::temp::folder().unwrap();
        let path = folder.path().join("a.apk");
        let data = package(&[], 0x4000);
        std::fs::write(&path, &data).unwrap();
        let paths = [path.display().to_string()];
        assert!(are_signed(&paths).is_err());
        let (list, end) = zip::list(&data).unwrap();
        let mut signed = data[..list].to_vec();
        signed.extend([0; 24]);
        signed.extend(b"APK Sig Block 42");
        let at = signed.len() as u32;
        signed.extend(&data[list..]);
        let end = end + 40;
        signed[end + 16..end + 20].copy_from_slice(&at.to_le_bytes());
        std::fs::write(&path, &signed).unwrap();
        are_signed(&paths).unwrap();
    }
}
