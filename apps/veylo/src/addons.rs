//! Neutral Stremio add-on management: installed add-ons, update checks, `stremio://` & `veylo://`
//! deep-link installation, `configurable` manifest support, portable add-on bundle import/export,
//! optional one-time import from a user's own Stremio account, and generic user-supplied add-on
//! directory URLs.
//!
//! Veylo ships with zero third-party streaming add-ons or debrid credentials. Every add-on URL
//! stays masked in the UI, stored only in the app's private folder, and is never logged or put in
//! errors.
use crate::backend::{self, exec, on_runtime, s};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::LazyLock;
use veylo_base::error::{bail, ensure, Result};
use veylo_base::json;
use veylo_base::json::Value;
use veylo_base::task;
use veylo_http::{Client, Redirects};

// ---------------------------------------------------------------- languages

/// An audio language: its settings key, display label, flag, common release tags, and ISO 639-1 /
/// 639-2 track codes (mpv's `alang` order).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Language {
    pub key: &'static str,
    pub label: &'static str,
    flag: &'static str,
    tags: &'static [&'static str],
    pub codes: &'static [&'static str],
}

impl Language {
    /// Whether a source's label says it has this audio: see [`sound_in`].
    pub fn matches(&self, label: &str) -> bool {
        self.is_among(languages_in(label))
    }
    /// Whether it is one of what [`languages_in`] found.
    pub fn is_among(&self, found: u64) -> bool {
        let place = LANGUAGES.iter().position(|l| l.key == self.key);
        place.is_some_and(|i| found >> i & 1 == 1)
    }
}

/// The languages by what releases call them, in small letters, and by their flags: a bit for each,
/// at its place in [`LANGUAGES`].
fn language_names() -> &'static HashMap<String, u64> {
    static NAMES: std::sync::OnceLock<HashMap<String, u64>> = std::sync::OnceLock::new();
    NAMES.get_or_init(|| {
        // Flags that add-ons use besides a language's own.
        const MORE: [(&str, &str); 5] = [
            ("english", "🇺🇸"),
            ("latino", "💃"),
            ("portuguese", "🇧🇷"),
            ("chinese", "🇹🇼"),
            ("chinese", "🇭🇰"),
        ];
        let mut names = HashMap::new();
        for (i, l) in LANGUAGES.iter().enumerate() {
            let more = MORE.iter().filter(|(key, _)| *key == l.key).map(|m| m.1);
            for name in l.tags.iter().copied().chain([l.flag]).chain(more) {
                *names.entry(name.to_lowercase()).or_insert(0) |= 1 << i;
            }
        }
        names
    })
}

/// What a release's label says of its sound.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sound {
    /// The languages it names: see [`Language::is_among`].
    pub languages: u64,
    /// It has several, as it says.
    pub several: bool,
}

/// Every audio language a source's label names: see [`Language::matches`] and
/// [`Language::is_among`].
pub fn languages_in(label: &str) -> u64 {
    sound_in(label).languages
}

/// What stands before the languages of the subtitles, or after them.
fn is_subtitles(word: &str) -> bool {
    const WORDS: [&str; 8] = [
        "sub",
        "subs",
        "subbed",
        "subtitle",
        "subtitles",
        "subtitled",
        "sottotitoli",
        "softsubs",
    ];
    WORDS.iter().any(|w| word.eq_ignore_ascii_case(w))
}
/// One word of a line: where it stands, and the languages it names.
struct Named {
    from: usize,
    to: usize,
    languages: u64,
}
/// Takes the languages away from the words that tell of the subtitles in `line`: those after "sub"
/// ("SUB.iTA.ENG", "[Multiple Subtitle] [ENG][ITA]"), all in the brackets with it ("[Sub Rus Eng]",
/// "Sub (Rus Eng)"), and one before it that belongs to nothing else ("[Eng-Subs]", "KOR.Eng.Subs").
/// As a rule the one before is the sound: "ITA.ENG.SUBS", "Eng Sub Ita".
fn leave_subtitles_out(line: &str, words: &mut [Named]) {
    const OPEN: [char; 3] = ['[', '(', '{'];
    const CLOSE: [char; 3] = [']', ')', '}'];
    // What stands among languages and is none: "POR-BR", "Eng (forced)".
    const AMONG: [&str; 7] = ["br", "la", "forced", "full", "sdh", "cc", "and"];
    let gap = |a: usize, b: usize| line.get(a..b).unwrap_or_default();
    // How a word is written: "ITA" (or "iTA"), "Ita", "ita".
    let style = |w: &str| {
        let upper = w.chars().filter(|c| c.is_uppercase()).count();
        (upper * 2 > w.chars().count(), upper > 0)
    };
    for i in 0..words.len() {
        let (from, to) = (words[i].from, words[i].to);
        if !is_subtitles(&line[from..to]) {
            continue;
        }
        let before = gap(i.checked_sub(1).map_or(0, |b| words[b].to), from);
        let after = gap(to, words.get(i + 1).map_or(line.len(), |w| w.from));
        let one = i.checked_sub(1).filter(|b| words[*b].languages != 0);
        let earlier = one.and_then(|b| b.checked_sub(1)).map(|e| &words[e]);
        let lead = one.map_or("", |b| gap(earlier.map_or(0, |e| e.to), words[b].from));
        // "[Eng-Subs]", "ITA (ENG SUBS)": nothing after that belongs to it.
        if let Some(b) = one.filter(|_| lead.ends_with(OPEN) && after.contains(CLOSE)) {
            words[b].languages = 0;
            continue;
        }
        let inside = (before.ends_with(OPEN) || after.contains(OPEN)) && !after.contains(CLOSE);
        let mut end = i + 1;
        while let Some(w) = words.get(end) {
            let word = &line[w.from..w.to];
            let here = if inside {
                end == i + 1 || !gap(words[end - 1].to, w.from).contains(CLOSE)
            } else {
                w.languages != 0 || AMONG.iter().any(|a| word.eq_ignore_ascii_case(a))
            };
            if !here {
                break;
            }
            end += 1;
        }
        let told = words[i + 1..end].iter().any(|w| w.languages != 0);
        let other = one.is_some_and(|b| {
            let own = style(&line[words[b].from..words[b].to]);
            let apart = |e: &Named| e.languages != 0 && style(&line[e.from..e.to]) != own;
            earlier.is_some_and(apart) && style(&line[from..to]) == own && !before.contains('+')
        });
        words[i + 1..end].iter_mut().for_each(|w| w.languages = 0);
        if let Some(b) = one.filter(|_| other && !told) {
            words[b].languages = 0;
        }
    }
}

/// What a label says of the sound, by languages and flags. The subtitles' languages, a commentary's
/// and those of a description for the blind are none of it.
pub fn sound_in(label: &str) -> Sound {
    const OTHER: &[&str] = &[
        "commentary",
        "commento",
        "comentario",
        "commentaire",
        "kommentar",
        "descriptive",
        "audiodescription",
        "audiodescrizione",
    ];
    const SKIP_AFTER: &[&str] = &["ad", "dvs"];
    const SKIP_ROLE: &[&str] = &["director", "directors", "cast", "crew", "audio"];
    // (No tag in Latin letters without marks is longer.)
    const LONGEST: usize = 12;
    let names = language_names();
    let is_any = |arr: &[&str], w: &str| arr.iter().any(|s| w.eq_ignore_ascii_case(s));
    let mut out = Sound::default();
    let mut words: Vec<Named> = Vec::new();
    for line in label.lines() {
        // (Add-ons list the sound's flags, then "Subs" and those of the subtitles.)
        let audio = line.find("Subs").map_or(line, |i| &line[..i]);
        // A flag is two letters of its own kind.
        let mut chars = audio.char_indices().peekable();
        while let Some((at, c)) = chars.next() {
            let letter = |c: char| ('\u{1F1E6}'..='\u{1F1FF}').contains(&c);
            let end = match chars.peek() {
                Some((next, n)) if letter(c) && letter(*n) => next + n.len_utf8(),
                _ if c == '💃' => at + c.len_utf8(),
                _ => continue,
            };
            out.languages |= names.get(&audio[at..end]).copied().unwrap_or(0);
            if letter(c) {
                chars.next();
            }
        }
        words.clear();
        let mut from = None;
        let ends = line.char_indices().chain([(line.len(), ' ')]);
        for (at, c) in ends {
            match (from, c.is_alphanumeric()) {
                (None, true) => from = Some(at),
                (Some(start), false) => {
                    let word = &line[start..at];
                    let mut small = [0u8; LONGEST];
                    let languages = match small.get_mut(..word.len()) {
                        _ if !word.is_ascii() => names.get(&word.to_lowercase()).copied(),
                        Some(small) => {
                            small.copy_from_slice(word.as_bytes());
                            small.make_ascii_lowercase();
                            let small = std::str::from_utf8(small).ok();
                            small.and_then(|w| names.get(w).copied())
                        }
                        None => None,
                    };
                    words.push(Named {
                        from: start,
                        to: at,
                        languages: languages.unwrap_or(0),
                    });
                    from = None;
                }
                _ => {}
            }
        }
        leave_subtitles_out(line, &mut words);
        let word = |i: usize| words.get(i).map_or("", |w| &line[w.from..w.to]);
        for (i, languages) in words.iter().map(|w| w.languages).enumerate() {
            let before = || i.checked_sub(1).map_or("", word);
            // "MULTi", "Dual Audio", but not "Multi-Subs" or "sub MULTI".
            if is_any(&["multi", "dual", "multiaudio", "dualaudio"], word(i)) {
                out.several |= !is_subtitles(word(i + 1)) && !is_subtitles(before());
                continue;
            }
            if languages == 0 || is_any(OTHER, before()) {
                continue;
            }
            let (next, next_but_one) = (word(i + 1), word(i + 2));
            let role = is_any(SKIP_ROLE, next)
                && (is_any(OTHER, next_but_one)
                    || next_but_one.eq_ignore_ascii_case("description"));
            if !(is_any(OTHER, next) || is_any(SKIP_AFTER, next) || role) {
                out.languages |= languages;
            }
        }
    }
    out
}

/// Whether a word of a release name is a language tag ("ITA", "iTALiAN"), whatever the language.
pub fn is_language_word(word: &str) -> bool {
    let is_name = |w: &str| language_names().contains_key(w);
    is_name(word) || is_name(&word.to_lowercase())
}

/// The key of the language releases call so ("ita", "pl"), in small letters.
pub fn language_called(word: &str) -> Option<&'static str> {
    let place = language_names().get(word)?.trailing_zeros();
    LANGUAGES.get(place as usize).map(|l| l.key)
}

macro_rules! lang { ($key:expr, $label:expr, $flag:expr, [$($tag:expr),*], [$($code:expr),*]) => {
    Language { key: $key, label: $label, flag: $flag, tags: &[$($tag),*], codes: &[$($code),*] }
}; }

pub const LANGUAGES: &[Language] = &[
    lang!(
        "english",
        "English",
        "🇬🇧",
        ["ENG", "ENGLISH"],
        ["en", "eng"]
    ),
    lang!(
        "italian",
        "Italian",
        "🇮🇹",
        ["ITA", "ITALIAN", "ITALIANO"],
        ["it", "ita"]
    ),
    lang!(
        "spanish",
        "Spanish",
        "🇪🇸",
        ["SPA", "ESP", "SPANISH", "CASTELLANO", "ESPANOL", "ESPAÑOL"],
        ["es", "spa"]
    ),
    lang!(
        "latino",
        "Latino",
        "🇲🇽",
        ["LATINO", "LAT"],
        ["es-419", "es-mx", "es", "spa"]
    ),
    lang!(
        "french",
        "French",
        "🇫🇷",
        [
            "FRE",
            "FRA",
            "FRENCH",
            "FRANCAIS",
            "FRANÇAIS",
            "VFF",
            "VFQ",
            "VFI",
            "VF2",
            "VF",
            "TRUEFRENCH"
        ],
        ["fr", "fre", "fra"]
    ),
    lang!(
        "german",
        "German",
        "🇩🇪",
        ["GER", "DEU", "GERMAN", "DEUTSCH"],
        ["de", "ger", "deu"]
    ),
    lang!(
        "portuguese",
        "Portuguese",
        "🇵🇹",
        ["POR", "PORTUGUESE", "DUBLADO", "PORTUGUES", "PORTUGUÊS"],
        ["pt", "por", "pt-br", "pob"]
    ),
    lang!(
        "dutch",
        "Dutch",
        "🇳🇱",
        ["DUT", "NLD", "DUTCH", "NEDERLANDS"],
        ["nl", "dut", "nld"]
    ),
    lang!(
        "polish",
        "Polish",
        "🇵🇱",
        ["POL", "POLISH", "PL", "POLSKI"],
        ["pl", "pol"]
    ),
    lang!(
        "russian",
        "Russian",
        "🇷🇺",
        ["RUS", "RUSSIAN", "РУССКИЙ"],
        ["ru", "rus"]
    ),
    lang!(
        "ukrainian",
        "Ukrainian",
        "🇺🇦",
        ["UKR", "UKRAINIAN", "УКРАЇНСЬКА"],
        ["uk", "ukr"]
    ),
    lang!(
        "turkish",
        "Turkish",
        "🇹🇷",
        ["TUR", "TURKISH", "TÜRKÇE"],
        ["tr", "tur"]
    ),
    lang!(
        "greek",
        "Greek",
        "🇬🇷",
        ["GRE", "GREEK", "ΕΛΛΗΝΙΚΆ"],
        ["el", "gre", "ell"]
    ),
    lang!(
        "swedish",
        "Swedish",
        "🇸🇪",
        ["SWE", "SWEDISH", "SVENSKA"],
        ["sv", "swe"]
    ),
    lang!(
        "danish",
        "Danish",
        "🇩🇰",
        ["DAN", "DANISH", "DANSK"],
        ["da", "dan"]
    ),
    lang!(
        "norwegian",
        "Norwegian",
        "🇳🇴",
        ["NOR", "NORWEGIAN", "NORSK"],
        ["no", "nor", "nob", "nb"]
    ),
    lang!(
        "finnish",
        "Finnish",
        "🇫🇮",
        ["FIN", "FINNISH", "SUOMI"],
        ["fi", "fin"]
    ),
    lang!(
        "czech",
        "Czech",
        "🇨🇿",
        ["CZE", "CES", "CZECH", "ČEŠTINA"],
        ["cs", "cze", "ces"]
    ),
    lang!(
        "hungarian",
        "Hungarian",
        "🇭🇺",
        ["HUN", "HUNGARIAN", "MAGYAR"],
        ["hu", "hun"]
    ),
    lang!(
        "romanian",
        "Romanian",
        "🇷🇴",
        ["ROM", "RON", "ROMANIAN", "ROMÂNĂ"],
        ["ro", "rum", "ron"]
    ),
    lang!("arabic", "Arabic", "🇸🇦", ["ARA", "ARABIC"], ["ar", "ara"]),
    lang!("hebrew", "Hebrew", "🇮🇱", ["HEB", "HEBREW"], ["he", "heb"]),
    lang!("hindi", "Hindi", "🇮🇳", ["HIN", "HINDI"], ["hi", "hin"]),
    lang!(
        "japanese",
        "Japanese",
        "🇯🇵",
        ["JAP", "JPN", "JAPANESE", "日本語"],
        ["ja", "jpn"]
    ),
    lang!(
        "korean",
        "Korean",
        "🇰🇷",
        ["KOR", "KOREAN", "한국어"],
        ["ko", "kor"]
    ),
    lang!(
        "chinese",
        "Chinese",
        "🇨🇳",
        ["CHI", "CHN", "CHINESE", "MANDARIN", "中文"],
        ["zh", "chi", "zho"]
    ),
];

pub fn language(key: &str) -> Option<&'static Language> {
    LANGUAGES.iter().find(|l| l.key == key)
}

pub fn host_of(url: &str) -> String {
    veylo_base::url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_default()
}

/// (By its host: another add-on may have these words in its path, and must stay removable.)
fn is_cinemeta(url: &str) -> bool {
    host_of(url) == "v3-cinemeta.strem.io"
}

// ---------------------------------------------------------------- local seen-version record

/// addons.json: the add-on versions you have seen, so a newer one can be announced once, and the
/// add-ons you removed (`link_tag`s, newest last), so your other devices remove them too.
#[derive(Default)]
struct Store {
    seen: HashMap<String, String>,
    removed: Vec<String>,
}

/// Removed add-ons remembered at most.
const REMOVED_LIMIT: usize = 200;

/// An add-on's link, told apart without keeping it: a link can carry a token.
pub fn link_tag(url: &str) -> String {
    crate::hex(&crate::secrets::sha256(url.as_bytes()))[..40].to_owned()
}

fn remember_removed(store: &mut Store, tag: &str) {
    store.removed.retain(|t| t != tag);
    store.removed.push(tag.to_owned());
    let over = store.removed.len().saturating_sub(REMOVED_LIMIT);
    store.removed.drain(..over);
}

fn store_path() -> std::path::PathBuf {
    backend::backend_data_dir().join("addons.json")
}

fn load() -> Store {
    let v: Value = std::fs::read_to_string(store_path())
        .ok()
        .and_then(|t| json::from_str(&t).ok())
        .unwrap_or_default();
    let seen = v["seen"]
        .as_object()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(k, v)| v.as_str().map(|v| (k, v.to_owned())))
        .collect();
    let removed = strings(&v["removed"]);
    Store { seen, removed }
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(str::to_owned))
        .collect()
}

fn save(store: &Store) {
    let v = json!({"seen": store.seen, "removed": store.removed});
    let _ = backend::write_private_file(&store_path(), v.to_string().as_bytes());
    backend::sync_soon();
}

/// The installed add-ons (core descriptors: the manifest plus `manifest_url`).
async fn installed() -> Vec<Value> {
    installed_in(&exec).await
}

async fn installed_in<F: Future<Output = Result<Value>>>(core: &impl Fn(Value) -> F) -> Vec<Value> {
    core(json!({"op":"addons"}))
        .await
        .ok()
        .and_then(|v| v["addons"].as_array().cloned())
        .unwrap_or_default()
}

// ---------------------------------------------------------------- status for Settings

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub name: String,
    /// With an `update` the version before it.
    pub version: String,
    /// A newer version you have not applied yet.
    pub update: Option<String>,
    pub offers: String,
    /// Manifest declares `behaviorHints.configurable == true`.
    pub configurable: bool,
    /// Installed add-on's link: kept inside the app for Configure, Update and Remove, never displayed.
    url: String,
}

impl Row {
    /// It is the add-on this link installs.
    pub fn is_at(&self, manifest_url: &str) -> bool {
        self.url == manifest_url
    }
    /// Custom user-installed add-ons can be removed; Cinemeta is the built-in metadata core.
    pub fn removable(&self) -> bool {
        !is_cinemeta(&self.url)
    }

    /// Tells this add-on from every other in the app's own state: the same one can be installed
    /// twice under one name, with other settings. A number made from the link, not the link.
    pub fn key(&self) -> String {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.url.hash(&mut h);
        format!("{:016x}", h.finish())
    }

    /// Standard Stremio `/configure` page URL derived from `manifest_url`, when `configurable`.
    pub fn configure_url(&self) -> Option<String> {
        if !self.configurable {
            return None;
        }
        derive_configure_url(&self.url)
    }
}

/// Derive a Stremio add-on's `/configure` URL from its manifest URL, preserving query parameters.
pub fn derive_configure_url(manifest_url: &str) -> Option<String> {
    let mut parsed = veylo_base::url::Url::parse(manifest_url).ok()?;
    if parsed.scheme() != "https" {
        return None;
    }
    let path = parsed.path().to_owned();
    let trimmed = path
        .strip_suffix("/manifest.json")
        .unwrap_or(path.trim_end_matches('/'));
    parsed.set_path(&format!("{trimmed}/configure"));
    Some(parsed.into())
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Overview {
    /// All installed add-ons (built-in Cinemeta plus user-installed add-ons).
    pub addons: Vec<Row>,
    pub updates: usize,
}

use crate::updater::newer;

fn seen_key(addon: &Value) -> String {
    format!("{}@{}", s(addon, "id"), host_of(&s(addon, "manifest_url")))
}

/// The add-ons installed from this device or the home network: theirs may be addresses there.
static NEAR: std::sync::RwLock<Vec<veylo_base::url::Url>> = std::sync::RwLock::new(Vec::new());
/// Whether a picture may be fetched from this address: anywhere in the internet, but on this device
/// or in the home network only where an add-on of the viewer's own is there too. (A catalogue
/// could else have the app knock at the router's door.)
pub fn may_show(url: &str) -> bool {
    let Ok(url) = veylo_base::url::Url::parse(url) else {
        return false;
    };
    veylo_http::place_of(&url) == veylo_http::Place::Public
        || (NEAR.read()).is_ok_and(|near| near.iter().any(|own| veylo_http::may_name(own, &url)))
}

/// The version of an add-on to say something of, and whether it is seen for the first time. What came
/// with Veylo follows its own versions: the description it is first there with is older than all of
/// them, and nobody is to be told so at the first start.
fn to_announce(store: &Store, addon: &Value) -> (Option<String>, bool) {
    if is_cinemeta(&s(addon, "manifest_url")) {
        return (None, false);
    }
    let version = s(addon, "version");
    match store.seen.get(&seen_key(addon)) {
        Some(seen) => (newer(&version, seen).then_some(version), false),
        None => (None, true),
    }
}

/// The version to show beside an add-on: the one before the `update` announced ("v1.1, Update 1.1"
/// says nothing).
fn version_shown(store: &Store, addon: &Value, update: Option<&String>) -> String {
    let before = update.and_then(|_| store.seen.get(&seen_key(addon)));
    before.cloned().unwrap_or_else(|| s(addon, "version"))
}

/// Installed add-ons with their versions; the first sighting of an add-on is recorded silently,
/// later a higher version shows as an update until you apply it.
pub async fn overview() -> Overview {
    let addons = installed().await;
    if let Ok(mut near) = NEAR.write() {
        let urls = addons
            .iter()
            .filter_map(|a| veylo_base::url::Url::parse(&s(a, "manifest_url")).ok());
        *near = urls
            .filter(|u| veylo_http::place_of(u) != veylo_http::Place::Public)
            .collect();
    }
    let mut store = load();
    let mut changed = false;
    let mut rows = Vec::new();
    for a in &addons {
        let url = s(a, "manifest_url");
        if crate::backend::retired_addon(&url) {
            continue;
        }
        let (update, first) = to_announce(&store, a);
        if first {
            mark_seen(&mut store, a);
            changed = true;
        }
        let version = version_shown(&store, a, update.as_ref());
        let offers = a["resources"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| {
                r.as_str()
                    .map(str::to_owned)
                    .or_else(|| r["name"].as_str().map(str::to_owned))
            })
            .collect::<Vec<_>>()
            .join(", ");
        let configurable = a["behaviorHints"]["configurable"]
            .as_bool()
            .unwrap_or(false)
            && derive_configure_url(&url).is_some();
        rows.push(Row {
            name: s(a, "name"),
            version,
            update,
            offers,
            configurable,
            url,
        });
    }
    if changed {
        save(&store);
    }
    let updates = rows.iter().filter(|r| r.update.is_some()).count();
    Overview {
        addons: rows,
        updates,
    }
}

/// Ask every installed add-on (but the one that is no longer browsed) for its manifest again.
async fn ask_again() -> Option<Value> {
    exec(json!({"op":"refresh_addons","skip":[backend::KITSU_HOST]}))
        .await
        .ok()
}

/// The check for new versions, with what to tell you: updates found, and add-ons that didn't
/// answer.
pub async fn check() -> (usize, String) {
    let refreshed = ask_again().await;
    let unreachable: Vec<String> = refreshed
        .iter()
        .flat_map(|v| v["results"].as_array().cloned().unwrap_or_default())
        .filter(|r| r.get("error").is_some())
        .map(|r| s(&r["addon"], "name"))
        .collect();
    let ov = overview().await;
    let total = ov.addons.len();
    let mut note = match ov.updates {
        0 => tr!("All {total} add-ons are on their latest version."),
        1 => tr!("1 update available: tap Update on it.").to_owned(),
        n => tr!("{n} updates available: tap Update on each."),
    };
    if !unreachable.is_empty() {
        note.push(' ');
        note.push_str(&tr!("Couldn't reach {}.", unreachable.join(", ")));
    }
    (ov.updates, note)
}

fn mark_seen(store: &mut Store, addon: &Value) {
    store.seen.insert(seen_key(addon), s(addon, "version"));
}

// ---------------------------------------------------------------- install, update, remove

static CHANGING: task::Semaphore = task::Semaphore::new(1);

pub async fn remove(row: &Row) -> Result<()> {
    let _one = CHANGING.acquire().await;
    exec(json!({"op":"remove_addon","url":row.url})).await?;
    let mut store = load();
    remember_removed(&mut store, &link_tag(&row.url));
    save(&store);
    backend::forget_sources();
    Ok(())
}

/// What a link from outside asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    /// The add-on at this https manifest.
    Addon(String),
    /// A title's page, by its type and id.
    Title(String, String),
    /// These words in Search.
    Search(String),
}

/// What an OS deep link asks for: an add-on (`stremio://...` or `veylo://install?url=...`), or one
/// of Stremio's own pages (`stremio:///detail/movie/tt0111161`, `stremio:///search?search=...`).
/// Only https manifests: any web page can fire a deep link, so the plain-http local add-ons a
/// pasted link may name (`http://127.0.0.1:7000/...`) are never installed from one.
pub fn parse_deep_link(raw: &str) -> Option<Link> {
    if let Some(page) = raw.trim().strip_prefix("stremio:///") {
        return stremio_page(page);
    }
    deep_link_manifest(raw)
        .filter(|url| url.starts_with("https://"))
        .map(Link::Addon)
}

/// The link to a title's page, as [`parse_deep_link`] takes it.
#[cfg(not(any(target_os = "android", feature = "webos")))]
pub fn title_link(kind: &str, id: &str) -> Option<String> {
    let mut page = veylo_base::url::Url::parse("https://page.invalid").ok()?;
    page.push_steps(["detail", kind, id]);
    Some(format!("stremio://{}", page.path()))
}

/// Stremio's documented links into its own pages; those Veylo has no page for are left alone.
fn stremio_page(page: &str) -> Option<Link> {
    let url = veylo_base::url::Url::parse(&format!("https://page.invalid/{page}")).ok()?;
    let parts: Vec<String> = (url.path_segments()?)
        .map(|p| {
            let p = format!("p={}", p.replace('+', "%2B"));
            let mut pairs = veylo_base::url::form::read(&p);
            pairs.next().map_or_else(String::new, |(_, v)| v)
        })
        .collect();
    let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
    match parts.as_slice() {
        ["detail", kind @ ("movie" | "series"), id, ..] if !id.is_empty() && id.len() < 200 => {
            Some(Link::Title((*kind).to_owned(), (*id).to_owned()))
        }
        ["search", ..] => {
            let words = url.query_pairs().find(|(k, _)| k == "search")?.1;
            let words: String = words.trim().chars().take(200).collect();
            (!words.is_empty()).then_some(Link::Search(words))
        }
        _ => None,
    }
}

fn deep_link_manifest(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.starts_with("stremio://") {
        return normalize_custom_addon_url(trimmed).ok();
    }
    if let Ok(parsed) = veylo_base::url::Url::parse(trimmed) {
        if parsed.scheme().eq_ignore_ascii_case("veylo") {
            if let Some((_, target)) = parsed
                .query_pairs()
                .find(|(k, _)| k == "url" || k == "manifest")
            {
                return normalize_custom_addon_url(&target).ok();
            }
            if parsed
                .host_str()
                .is_some_and(|h| !h.eq_ignore_ascii_case("install"))
            {
                let rest = trimmed.strip_prefix("veylo://").unwrap_or_default();
                return normalize_custom_addon_url(&format!("https://{rest}")).ok();
            }
        }
    }
    None
}

/// Normalize a user-provided Stremio add-on URL (`stremio://` -> `https://`, appending
/// `/manifest.json` if omitted). Rejects non-HTTPS remote URLs; never echoes the URL in errors.
pub fn normalize_custom_addon_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    ensure!(
        !trimmed.is_empty(),
        tr!("Paste a Stremio add-on manifest URL.")
    );
    let normalized = if let Some(rest) = trimmed.strip_prefix("stremio://") {
        format!("https://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("veylo://") {
        if let Ok(parsed) = veylo_base::url::Url::parse(trimmed) {
            if let Some((_, target)) = parsed
                .query_pairs()
                .find(|(k, _)| k == "url" || k == "manifest")
            {
                return normalize_custom_addon_url(&target);
            }
        }
        format!("https://{rest}")
    } else {
        trimmed.to_owned()
    };
    let wrong = || veylo_base::error!(tr!("That doesn't look like a valid add-on URL."));
    let parsed = veylo_base::url::Url::parse(&normalized).map_err(|_| wrong())?;
    let is_local = rustmedia_core::is_loopback(&parsed);
    ensure!(
        parsed.scheme() == "https" || (parsed.scheme() == "http" && is_local),
        tr!("Add-on links must start with https:// (or stremio://).")
    );
    // The rest is the core's rule: what it would install is what is compared and shown here.
    rustmedia_core::normalize_link(&normalized, false).map_err(|_| wrong())
}

/// Fetch basic public metadata (name, description, version, resources) of a manifest URL before
/// confirming installation from a deep link, without installing it yet.
#[derive(Clone, Debug, PartialEq)]
pub struct ManifestPreview {
    pub url: String,
    pub host: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub offers: String,
    /// It has to be configured on this page of its own before it can be installed.
    pub set_up: Option<String>,
}
/// The page where an add-on that finds nothing before it was configured is configured.
fn set_up_page(manifest: &Value, url: &str) -> Option<String> {
    (manifest["behaviorHints"]["configurationRequired"] == true)
        .then(|| derive_configure_url(url))
        .flatten()
}

const MAX_MANIFEST_BYTES: usize = 1024 * 1024;

pub async fn preview_manifest(raw: &str) -> Result<ManifestPreview> {
    let url = normalize_custom_addon_url(raw)?;
    let host = host_of(&url);
    let fetch_url = url.clone();
    let v: Value =
        on_runtime(async move {
            // Built once: a second check reuses the connection.
            static CLIENT: LazyLock<Client> = LazyLock::new(|| {
                Client::builder()
                    .user_agent(concat!("veylo/", env!("CARGO_PKG_VERSION")))
                    .redirects(Redirects::None)
                    .connect_timeout(std::time::Duration::from_secs(8))
                    .timeout(std::time::Duration::from_secs(12))
                    .build()
            });
            let mut current = veylo_base::url::Url::parse(&fetch_url).map_err(|_| {
                veylo_base::error!(tr!("That doesn't look like a valid add-on URL."))
            })?;
            let mut resp = None;
            for hop in 0..=3 {
                let r =
                    CLIENT.get(current.clone()).send().await.map_err(|_| {
                        veylo_base::error!(tr!("Couldn't reach that add-on server."))
                    })?;
                if r.status().is_redirection() {
                    ensure!(hop < 3, tr!("That add-on link redirected too many times."));
                    let loc = r
                        .headers()
                        .get(veylo_http::header::LOCATION)
                        .and_then(|v| v.to_str().ok())
                        .ok_or_else(|| {
                            veylo_base::error!(tr!("That add-on server sent an invalid redirect."))
                        })?;
                    let next = current.join(loc).map_err(|_| {
                        veylo_base::error!(tr!("That add-on server sent an invalid redirect."))
                    })?;
                    ensure!(
                        veylo_http::may_follow(&current, &next),
                        tr!("Add-on links must stay on https://.")
                    );
                    current = next;
                    continue;
                }
                resp = Some(r);
                break;
            }
            let mut resp =
                resp.ok_or_else(|| veylo_base::error!(tr!("Couldn't reach that add-on server.")))?;
            ensure!(
                resp.status().is_success(),
                tr!("That add-on server didn't return a manifest.")
            );
            if let Some(len) = resp.content_length() {
                ensure!(
                    len as usize <= MAX_MANIFEST_BYTES,
                    tr!("That add-on manifest is unexpectedly large.")
                );
            }
            let mut body = Vec::new();
            while let Some(chunk) = resp.chunk().await.map_err(|_| {
                veylo_base::error!(tr!("Couldn't finish reading that add-on manifest."))
            })? {
                ensure!(
                    body.len().saturating_add(chunk.len()) <= MAX_MANIFEST_BYTES,
                    tr!("That add-on manifest is unexpectedly large.")
                );
                body.extend_from_slice(&chunk);
            }
            json::from_slice::<Value>(&body).map_err(|_| {
                veylo_base::error!(tr!("That link didn't return a valid Stremio manifest."))
            })
        })
        .await??;
    let name = s(&v, "name");
    ensure!(
        !name.is_empty(),
        tr!("That link didn't return a valid Stremio manifest.")
    );
    let offers = v["resources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            r.as_str()
                .map(str::to_owned)
                .or_else(|| r["name"].as_str().map(str::to_owned))
        })
        .collect::<Vec<_>>()
        .join(", ");
    Ok(ManifestPreview {
        set_up: set_up_page(&v, &url),
        url,
        host,
        name,
        version: s(&v, "version"),
        description: s(&v, "description").chars().take(240).collect(),
        offers,
    })
}

/// Install any user-supplied Stremio add-on manifest URL. Never logs or echoes the URL.
pub async fn install_custom(raw: String) -> Result<String> {
    let url = normalize_custom_addon_url(&raw)?;
    let _one = CHANGING.acquire().await;
    let addon = exec(json!({"op":"install_addon","url":url}))
        .await
        .map_err(|e| {
            veylo_base::error!(if e.to_string() == rustmedia_core::NEEDS_SETUP {
                tr!("This add-on has to be set up first, on its own page. Then install the link it gives you.")
            } else {
                tr!("That add-on couldn't be installed. Check the link and your connection.")
            })
        })?;
    let mut store = load();
    mark_seen(&mut store, &addon);
    save(&store);
    backend::forget_sources();
    backend::sync_soon();
    let name = s(&addon, "name");
    Ok(if name.is_empty() {
        tr!("Add-on").into()
    } else {
        name
    })
}

/// Refresh a single installed add-on's manifest.
pub async fn update(row: &Row) -> Result<()> {
    let _one = CHANGING.acquire().await;
    let addon = exec(json!({"op":"install_addon","url":row.url})).await?;
    let mut store = load();
    mark_seen(&mut store, &addon);
    save(&store);
    backend::forget_sources();
    Ok(())
}

// ---------------------------------------------------------------- bundle import / export & Stremio import

/// Export all user-installed add-ons (excluding built-in Cinemeta) as a portable JSON bundle.
/// Saved to `veylo-addons-bundle.json` with owner-only permissions; returns the count exported.
pub async fn export_bundle() -> Result<(usize, String)> {
    let all = installed().await;
    let urls: Vec<String> = all
        .iter()
        .map(|a| s(a, "manifest_url"))
        .filter(|u| !u.is_empty() && !is_cinemeta(u) && !crate::backend::retired_addon(u))
        .collect();
    let count = urls.len();
    let payload = json!({
        "veylo_addons_bundle": 1,
        "addons": urls.iter().map(|u| json!({"transportUrl": u})).collect::<Vec<_>>(),
    });
    let text = json::to_string_pretty(&payload);
    let _ = backend::write_private_file(
        &backend::backend_data_dir().join("veylo-addons-bundle.json"),
        text.as_bytes(),
    );
    Ok((count, text))
}

/// Parse manifest URLs from a Veylo bundle JSON, a Stremio `addonCollection` JSON array, a JSON
/// array of strings, or a newline-separated list of manifest URLs.
pub fn parse_bundle_urls(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |candidate: &str| {
        if let Ok(url) = normalize_custom_addon_url(candidate) {
            if !is_cinemeta(&url) && seen.insert(url.clone()) {
                out.push(url);
            }
        }
    };
    if let Ok(v) = json::from_str::<Value>(trimmed) {
        let items = v
            .as_array()
            .or_else(|| v["addons"].as_array())
            .or_else(|| v["result"]["addons"].as_array());
        if let Some(arr) = items {
            for entry in arr {
                if let Some(u) = entry.as_str() {
                    push(u);
                } else if let Some(u) = entry["transportUrl"]
                    .as_str()
                    .or_else(|| entry["manifestUrl"].as_str())
                    .or_else(|| entry["url"].as_str())
                {
                    push(u);
                }
            }
            return out;
        }
    }
    for line in trimmed.lines() {
        let t = line.trim();
        if !t.is_empty() && !t.starts_with('#') {
            push(t);
        }
    }
    out
}

/// Install all valid add-on URLs from a pasted bundle or URL list. Returns `(installed, failed)`.
pub async fn import_bundle(raw: &str) -> Result<(usize, usize)> {
    let urls = parse_bundle_urls(raw);
    ensure!(!urls.is_empty(), tr!("No valid add-on URLs found. Paste a bundle JSON or one https:// or stremio:// link per line."));
    let _one = CHANGING.acquire().await;
    let here: HashSet<String> = installed()
        .await
        .iter()
        .map(|a| s(a, "manifest_url"))
        .collect();
    let mut ok = 0usize;
    let mut failed = 0usize;
    let mut store = load();
    for url in urls {
        if here.contains(&url) {
            continue;
        }
        match exec(json!({"op":"install_addon","url":url})).await {
            Ok(addon) => {
                mark_seen(&mut store, &addon);
                ok += 1;
            }
            Err(_) => {
                failed += 1;
            }
        }
    }
    save(&store);
    backend::forget_sources();
    backend::sync_soon();
    Ok((ok, failed))
}

/// One-time on-device import of the user's own add-ons from their Stremio account.
/// Credentials and the Stremio auth key are used only in memory for this single call and discarded.
pub async fn import_from_stremio(email: String, password: String) -> Result<(usize, usize)> {
    let email = email.trim().to_owned();
    ensure!(
        !email.is_empty() && !password.is_empty(),
        tr!("Enter your Stremio email and password.")
    );
    let urls: Vec<String> = on_runtime(async move {
        use veylo_http::json::{read, tell};
        let http = backend::backend_http();
        let login = http
            .post("https://api.strem.io/api/login")
            .timeout(std::time::Duration::from_secs(15));
        let said = json!({"type": "Login", "email": email, "password": password});
        let login_resp = tell(login, &said)
            .send()
            .await
            .map_err(|_| veylo_base::error!(tr!("Couldn't reach Stremio's account server.")))?;
        let login_json: Value = read(login_resp).await.unwrap_or_default();
        if let Some(err) = login_json["error"]["message"].as_str() {
            let err: String = err.chars().take(120).collect();
            bail!(tr!("Stremio sign-in failed: {err}"));
        }
        let auth_key = login_json["result"]["authKey"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        ensure!(
            !auth_key.is_empty(),
            tr!("Stremio sign-in failed. Check your email and password.")
        );
        let collection = http
            .post("https://api.strem.io/api/addonCollectionGet")
            .timeout(std::time::Duration::from_secs(15));
        let said = json!({"type": "AddonCollectionGet", "authKey": auth_key, "update": true});
        let col_resp = tell(collection, &said).send().await.map_err(|_| {
            veylo_base::error!(tr!("Couldn't fetch your Stremio add-on collection."))
        })?;
        let col_json: Value = read(col_resp).await.unwrap_or_default();
        // Best-effort logout so the temporary authKey is invalidated immediately.
        let logout = http
            .post("https://api.strem.io/api/logout")
            .timeout(std::time::Duration::from_secs(5));
        let said = json!({"type": "Logout", "authKey": auth_key});
        let _ = tell(logout, &said).send().await;
        let list = col_json["result"]["addons"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let mut urls = Vec::new();
        for item in list {
            urls.extend(item["transportUrl"].as_str().and_then(from_account));
        }
        Ok::<Vec<String>, veylo_base::error::Error>(urls)
    })
    .await??;
    ensure!(
        !urls.is_empty(),
        tr!("No custom add-ons were found in that Stremio account.")
    );
    let bundle =
        json!({"addons": urls.iter().map(|u| json!({"transportUrl": u})).collect::<Vec<_>>()})
            .to_string();
    import_bundle(&bundle).await
}

/// A link of a Stremio account's list that means something here: not Stremio's own server on
/// the same computer (`127.0.0.1:11470/local-addon`), nor its add-ons of an older kind, which have
/// no manifest. Counted as failed, they made one look for an add-on that is missing.
fn from_account(link: &str) -> Option<String> {
    let own = veylo_base::url::Url::parse(link).is_ok_and(|u| rustmedia_core::is_loopback(&u));
    let modern = link.split('?').next()?.ends_with("/manifest.json");
    let url = normalize_custom_addon_url(link)
        .ok()
        .filter(|_| modern && !own)?;
    (!is_cinemeta(&url) && !backend::retired_addon(&url)).then_some(url)
}

// ---------------------------------------------------------------- generic add-on directory reader

#[derive(Clone, Debug, PartialEq)]
pub struct DirectoryEntry {
    pub name: String,
    pub version: String,
    pub description: String,
    pub offers: String,
    pub manifest_url: String,
}
impl DirectoryEntry {
    /// Where it would be installed from: the rest of an entry is the directory's own words.
    pub fn host(&self) -> String {
        host_of(&self.manifest_url)
    }
}

/// Read any user-supplied Stremio add-on directory JSON URL (e.g. a community catalog list or
/// self-hosted directory). Veylo ships with zero pre-installed stream directories.
pub async fn fetch_directory(raw_url: String) -> Result<Vec<DirectoryEntry>> {
    let trimmed = raw_url.trim().to_owned();
    let parsed = veylo_base::url::Url::parse(&trimmed)
        .map_err(|_| veylo_base::error!(tr!("That doesn't look like a valid directory URL.")))?;
    let is_local = rustmedia_core::is_loopback(&parsed);
    ensure!(
        parsed.scheme() == "https" || (parsed.scheme() == "http" && is_local),
        tr!("Directory URLs must start with https://.")
    );
    let v: Value = on_runtime(async move {
        let resp = backend::backend_http()
            .get(&trimmed)
            .timeout(std::time::Duration::from_secs(15))
            .send()
            .await
            .map_err(|_| veylo_base::error!(tr!("Couldn't reach that directory URL.")))?;
        ensure!(
            resp.status().is_success(),
            tr!("That directory server returned an error.")
        );
        const LIMIT: usize = 8 * 1024 * 1024;
        let sent = veylo_http::packed::read(resp, LIMIT).await;
        let text = sent.and_then(|s| s.open(LIMIT));
        text.filter(|t| !veylo_http::packed::is_overgrown(t))
            .and_then(|t| json::from_slice::<Value>(&t).ok())
            .ok_or_else(|| {
                veylo_base::error!(tr!("That URL didn't return a valid JSON directory."))
            })
    })
    .await??;
    let arr = v
        .as_array()
        .or_else(|| v["addons"].as_array())
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::new();
    for item in arr {
        let Some(raw) = item["transportUrl"]
            .as_str()
            .or_else(|| item["manifestUrl"].as_str())
            .or_else(|| item["url"].as_str())
        else {
            continue;
        };
        let Ok(manifest_url) = normalize_custom_addon_url(raw) else {
            continue;
        };
        // (A list from outside may name no add-on on this device, like a link from outside.)
        if is_cinemeta(&manifest_url) || !manifest_url.starts_with("https://") {
            continue;
        }
        let m = if item["manifest"].is_object() {
            &item["manifest"]
        } else {
            &item
        };
        let name = s(m, "name");
        if name.is_empty() {
            continue;
        }
        let offers = m["resources"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| {
                r.as_str()
                    .map(str::to_owned)
                    .or_else(|| r["name"].as_str().map(str::to_owned))
            })
            .collect::<Vec<_>>()
            .join(", ");
        out.push(DirectoryEntry {
            name,
            version: s(m, "version"),
            description: s(m, "description").chars().take(180).collect(),
            offers,
            manifest_url,
        });
    }
    ensure!(
        !out.is_empty(),
        tr!("No Stremio add-ons were found in that directory.")
    );
    Ok(out)
}

// ---------------------------------------------------------------- cross-device sync & startup

/// User-installed add-on URLs for encrypted cross-device sync (backend/account.rs), and the ones
/// you removed. `pending` are links from your account this device could not install yet: they are
/// still yours. Travels only inside the end-to-end encrypted sync envelope.
/// An error when the add-ons can't be read: an empty list would say you have none.
pub async fn for_handoff(pending: &[String]) -> Result<Value> {
    let v = exec(json!({"op":"addons"})).await?;
    let installed = v["addons"]
        .as_array()
        .ok_or_else(|| veylo_base::error!(tr!("Your add-ons could not be read.")))?;
    Ok(handoff(installed, pending, &load()))
}

fn handoff(installed: &[Value], pending: &[String], store: &Store) -> Value {
    let mut urls: Vec<String> = installed
        .iter()
        .map(|a| s(a, "manifest_url"))
        .filter(|u| !u.is_empty() && !is_cinemeta(u) && !crate::backend::retired_addon(u))
        .collect();
    for url in pending {
        if !urls.contains(url) {
            urls.push(url.clone());
        }
    }
    // An add-on installed again is not a removed one any more.
    let tags: HashSet<String> = urls.iter().map(|u| link_tag(u)).collect();
    let removed: Vec<&String> = store
        .removed
        .iter()
        .filter(|t| !tags.contains(*t))
        .collect();
    let mut out = json!({"urls": urls});
    // Left out while there is none: the list then reads as it does on versions without it.
    if !removed.is_empty() {
        out["removed"] = json!(removed);
    }
    out
}

/// Combine this device's add-ons with the account's after both changed. Add-ons of either are
/// kept, except one that a side removed while the other only still had it from their last sync
/// (`synced`: the `link_tag`s then). Whatever is unclear is kept.
pub fn merge_handoffs(local: &Value, remote: &Value, synced: Option<&[String]>) -> Value {
    let (ours, theirs) = (strings(&local["urls"]), strings(&remote["urls"]));
    let (dropped_here, dropped_there) = (strings(&local["removed"]), strings(&remote["removed"]));
    let had = |tag: &String| synced.is_some_and(|s| s.contains(tag));
    let mut urls: Vec<String> = Vec::new();
    for url in theirs.iter().chain(&ours) {
        let tag = link_tag(url);
        let gone = if ours.contains(url) {
            !theirs.contains(url) && dropped_there.contains(&tag)
        } else {
            dropped_here.contains(&tag)
        };
        if !(gone && had(&tag)) && !urls.contains(url) {
            urls.push(url.clone());
        }
    }
    let kept: HashSet<String> = urls.iter().map(|u| link_tag(u)).collect();
    let mut removed: Vec<String> = Vec::new();
    for tag in dropped_there.into_iter().chain(dropped_here) {
        if !kept.contains(&tag) && !removed.contains(&tag) {
            removed.push(tag);
        }
    }
    let mut out = remote.as_object().cloned().unwrap_or_default();
    out.insert("urls".into(), json!(urls));
    out.remove("removed");
    if !removed.is_empty() {
        out.insert("removed".into(), json!(removed));
    }
    Value::Object(out)
}

/// Adopt the add-ons synced from another of your devices: install the missing ones, and remove
/// those you removed there (only those it names: a list an add-on is merely missing from may
/// come from a device that could not install it). Returns the links that could not be installed.
/// Supports both the current `{"urls": [...]}` shape and legacy `{"others": [...]}`.
pub async fn adopt(handoff: &Value) -> Vec<String> {
    let _one = CHANGING.acquire().await;
    let mut store = load();
    let before = store.removed.clone();
    let failed = adopt_in(&exec, handoff, &mut store).await;
    if store.removed != before {
        // Read again: installing took a while, and only this list is ours to change.
        let mut now = load();
        now.removed = store.removed;
        save(&now);
    }
    backend::forget_sources();
    failed
}

async fn adopt_in<F: Future<Output = Result<Value>>>(
    core: &impl Fn(Value) -> F,
    handoff: &Value,
    store: &mut Store,
) -> Vec<String> {
    let here: Vec<String> = installed_in(core)
        .await
        .iter()
        .map(|a| s(a, "manifest_url"))
        .collect();
    let mut wanted: Vec<String> = Vec::new();
    for raw in strings(&handoff["urls"])
        .iter()
        .chain(&strings(&handoff["others"]))
    {
        if let Ok(url) = normalize_custom_addon_url(raw) {
            if !is_cinemeta(&url) && !backend::retired_addon(&url) && !wanted.contains(&url) {
                wanted.push(url);
            }
        }
    }
    let mut failed = Vec::new();
    for url in &wanted {
        if !here.contains(url) && core(json!({"op":"install_addon","url":url})).await.is_err() {
            failed.push(url.clone());
        }
    }
    let kept: HashSet<String> = wanted.iter().map(|u| link_tag(u)).collect();
    for tag in strings(&handoff["removed"]) {
        if kept.contains(&tag) {
            continue;
        }
        for url in here
            .iter()
            .filter(|u| !is_cinemeta(u) && link_tag(u) == tag)
        {
            let _ = core(json!({"op":"remove_addon","url":url})).await;
        }
        if !store.removed.contains(&tag) {
            remember_removed(store, &tag);
        }
    }
    failed
}

/// Try again the add-ons from your account that could not be installed. Returns those that still
/// can't be.
pub async fn install_pending(pending: &[String]) -> Vec<String> {
    let _one = CHANGING.acquire().await;
    let mut store = Store::default();
    let failed = adopt_in(&exec, &json!({"urls": pending}), &mut store).await;
    if failed.len() < pending.len() {
        backend::forget_sources();
    }
    failed
}

/// Once per launch: every add-on is asked for its manifest again. True when one of them has other
/// shelves than before: a new catalogue, or the full set in place of the few a new installation
/// begins with. (A new version is only announced; `overview` says so.)
pub async fn startup() -> bool {
    let shelves = |all: &[Value]| -> Vec<(String, Value)> {
        all.iter()
            .map(|a| (s(a, "manifest_url"), a["catalogs"].clone()))
            .collect()
    };
    let before = shelves(&installed().await);
    ask_again().await;
    shelves(&installed().await) != before
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: the same add-on installed twice (two configured links) shared one Remove,
    /// and a television removed the first of them.
    #[test]
    fn two_installs_of_one_addon_are_told_apart() {
        let row = |link: &str| Row {
            name: "Same".into(),
            version: String::new(),
            update: None,
            offers: String::new(),
            configurable: false,
            url: link.into(),
        };
        let a = row("https://one.invalid/key-a/manifest.json");
        let b = row("https://one.invalid/key-b/manifest.json");
        assert_ne!(a.key(), b.key());
        assert_eq!(a.key(), a.clone().key());
        assert!(!a.key().contains("key-a"), "never the link");
    }

    #[test]
    fn languages_match_flags_and_release_tags() {
        let it = language("italian").unwrap();
        let en = language("english").unwrap();
        let ko = language("korean").unwrap();
        assert!(it.matches("Inception 2010 2160p\n🇬🇧 / 🇮🇹"));
        assert!(it.matches("Inception.2010.BDRemux.Ita.Eng.x265"));
        assert!(!it.matches("Inception.2010.2160p.WEB-DL.Italic.Subs"));
        assert!(!it.matches("Inception 2010 2160p 🇬🇧"));
        assert!(!it.matches("Film.2160p\n💾 79 GiB\n🇬🇧 / 🇯🇵 Subs / 🇬🇧 / 🇮🇹"));
        assert!(!it.matches("Film 2010 AC3 5.1 ENG 2160p sub ITA"));
        assert!(it.matches("Film (2010) AC3 5.1 ITA.ENG 2160p H265 sub NUita.eng"));
        // Commentary / AD language tags never advertise main audio in that language.
        assert!(!en.matches("Film.2020.KOR.ENG.Commentary.1080p.mkv"));
        assert!(ko.matches("Film.2020.KOR.ENG.Commentary.1080p.mkv"));
        assert!(!en.matches("Film.2020.KOR.Commentary.ENG.1080p.mkv"));
        assert!(!en.matches("Film.2020.KOR.ENG.Director.Commentary.1080p.mkv"));
        assert!(!it.matches("Film.2020.ENG.ITA.Commento.1080p.mkv"));
        assert!(en.matches("Film.2020.ENG.ITA.Commentary.1080p.mkv"));
        assert!(!it.matches("Film.2020.ENG.ITA.Commentary.1080p.mkv"));
    }

    #[test]
    fn the_subtitles_languages_are_not_the_sounds() {
        let of = |label: &str| {
            let sound = sound_in(label);
            let named = LANGUAGES.iter().filter(|l| l.is_among(sound.languages));
            let named: Vec<&str> = named.map(|l| l.key).collect();
            (named.join(" "), sound.several)
        };
        // (Names of real releases, or parts of them.)
        for (label, languages) in [
            ("Film.2020.KOR.Eng.Subs.1080p", "korean"),
            ("La vita AC3 5.1 ITA 1080p H265 sub ita.eng", "italian"),
            (
                "Il Padrino ITA.ENG 2160p H265 HDR10 sub ita.eng",
                "english italian",
            ),
            (
                "Dune.2021.720p.AC3.ITA.ENG.SUBS.TheEmojiCrew",
                "english italian",
            ),
            ("Show S01 720p.iTA.ENG.SUBS.HEVC", "english italian"),
            (
                "Attack on Titan S02 [720p Ita Eng Jap SubS][MirCrew]",
                "english italian japanese",
            ),
            ("Nuovo Cinema Paradiso (1988) - ITA (ENG SUBS)", "italian"),
            ("[Judas] Show (Season 2) [BD 1080p][Eng-Subs] (Batch)", ""),
            ("Nosferatu.2024.WEBDL Eng Sub Ita x265", "english"),
            ("Show [RUS(int) JAP+Sub] [2023 WEB-DL]", "russian japanese"),
            (
                "The Godfather [1972] Sub (Rus Eng) + Original Eng",
                "english",
            ),
            (
                "Show S01 [BD 1080p] [DUAL JAP PT-BR] [SUB PT-BR ENG]",
                "japanese",
            ),
            ("Spirited Away [Sub - English Arabic] ITA", "italian"),
            (
                "[Erai-raws] Show - 01 [1080p][Multiple Subtitle] [ENG][POR-BR][SPA-LA][ITA][RUS]",
                "",
            ),
        ] {
            assert_eq!(of(label).0, languages, "{label}");
        }
        for (label, several) in [
            ("Film.2020.MULTi.1080p", true),
            ("Show [Dual-Audio][Multi-Subs]", true),
            ("Show [1080p][Multi-Subs]", false),
            ("Show.Multi.Sub.1080p", false),
            ("My Neighbor Totoro [ac3 ITA ENG sub MULTI 7]", false),
        ] {
            assert_eq!(of(label).1, several, "{label}");
        }
    }

    #[test]
    fn query_bearing_addon_urls_preserve_query_on_normalize_and_configure() {
        let u = normalize_custom_addon_url("https://addon.example/base?token=abc").unwrap();
        assert_eq!(u, "https://addon.example/base/manifest.json?token=abc");
        let cfg = derive_configure_url(&u).unwrap();
        assert_eq!(cfg, "https://addon.example/base/configure?token=abc");
    }

    /// Regression: whoever started Veylo for the first time was told of an update of the add-on that
    /// comes with it.
    #[test]
    fn a_new_version_is_told_of_what_the_viewer_installed() {
        let addon =
            |url: &str, version: &str| json!({"id": "x", "manifest_url": url, "version": version});
        let (cinemeta, own) = (
            "https://v3-cinemeta.strem.io/manifest.json",
            "https://addon.example/manifest.json",
        );
        let mut store = Store::default();
        store
            .seen
            .insert(seen_key(&addon(cinemeta, "3.0.0")), "3.0.0".into());
        assert_eq!(
            to_announce(&store, &addon(cinemeta, "3.0.14")),
            (None, false)
        );
        assert_eq!(to_announce(&store, &addon(own, "1.0.0")), (None, true));
        mark_seen(&mut store, &addon(own, "1.0.0"));
        assert_eq!(to_announce(&store, &addon(own, "1.0.0")), (None, false));
        let newer = Some("1.1.0".to_owned());
        // Regression: Settings said "v1.1.0" and "Update 1.1.0" of one add-on.
        let shown = |version, update| version_shown(&store, &addon(own, version), update);
        assert_eq!(shown("1.0.0", None), "1.0.0");
        assert_eq!(shown("1.1.0", newer.as_ref()), "1.0.0");
        assert_eq!(to_announce(&store, &addon(own, "1.1.0")), (newer, false));
    }

    #[test]
    fn versions_compare_by_number() {
        assert!(newer("0.0.16", "0.0.15"));
        assert!(newer("2.40.0", "2.38.1"));
        assert!(!newer("2.38.1", "2.38.1"));
        assert!(!newer("1.9", "1.10"));
    }

    #[test]
    fn normalizes_validates_and_parses_deep_links_and_configure_urls() {
        assert_eq!(
            normalize_custom_addon_url("stremio://example.com/cfg").unwrap(),
            "https://example.com/cfg/manifest.json"
        );
        assert_eq!(
            normalize_custom_addon_url("https://example.com/manifest.json").unwrap(),
            "https://example.com/manifest.json"
        );
        assert_eq!(
            normalize_custom_addon_url("http://127.0.0.1:7000/").unwrap(),
            "http://127.0.0.1:7000/manifest.json"
        );
        assert!(normalize_custom_addon_url("http://remote.example.com/manifest.json").is_err());
        assert!(normalize_custom_addon_url("not-a-url").is_err());

        let addon_of = |raw: &str| match parse_deep_link(raw) {
            Some(Link::Addon(url)) => Some(url),
            _ => None,
        };
        assert_eq!(
            addon_of("stremio://addons.example/my-addon/manifest.json").as_deref(),
            Some("https://addons.example/my-addon/manifest.json")
        );
        assert_eq!(
            addon_of("veylo://install?url=https%3A%2F%2Faddons.example%2Fcfg%2Fmanifest.json")
                .as_deref(),
            Some("https://addons.example/cfg/manifest.json")
        );
        assert_eq!(parse_deep_link("https://example.com/not-a-deep-link"), None);
        #[cfg(not(any(target_os = "android", feature = "webos")))]
        for id in ["tt0111161", "kitsu:1/2", "a b+c?d#e"] {
            let link = title_link("series", id).unwrap();
            let same = Link::Title("series".into(), id.into());
            assert_eq!(parse_deep_link(&link), Some(same), "{link}");
        }
        assert_eq!(
            parse_deep_link("veylo://install?url=http%3A%2F%2F127.0.0.1%3A7000%2Fmanifest.json"),
            None
        );
        assert_eq!(
            parse_deep_link("veylo://install?manifest=http://localhost/manifest.json"),
            None
        );

        assert_eq!(
            derive_configure_url("https://addons.example/cfg/manifest.json").as_deref(),
            Some("https://addons.example/cfg/configure")
        );
        assert_eq!(
            derive_configure_url("http://127.0.0.1:7000/manifest.json"),
            None
        );
    }

    #[test]
    fn parses_stremio_veylo_and_plain_addon_bundles() {
        let stremio = r#"{"addons":[{"transportUrl":"https://v3-cinemeta.strem.io/manifest.json"},{"transportUrl":"https://a.example/manifest.json"},{"transportUrl":"stremio://b.example/cfg"}]}"#;
        assert_eq!(
            parse_bundle_urls(stremio),
            vec![
                "https://a.example/manifest.json",
                "https://b.example/cfg/manifest.json",
            ]
        );
        let plain = "# comment\nhttps://a.example/manifest.json\nstremio://b.example\nhttp://insecure.example/manifest.json\n";
        assert_eq!(
            parse_bundle_urls(plain),
            vec![
                "https://a.example/manifest.json",
                "https://b.example/manifest.json",
            ]
        );
    }

    #[test]
    fn a_removed_add_on_goes_everywhere_and_an_unclear_one_stays() {
        let (x, y, z) = (
            "https://x.example/manifest.json",
            "https://y.example/manifest.json",
            "https://z.example/manifest.json",
        );
        let (tx, ty) = (link_tag(x), link_tag(y));
        assert!(!tx.contains("example"));
        // Without a removal the list reads as earlier versions write it.
        let store = Store::default();
        let installed = [json!({"manifest_url": x}), json!({"manifest_url": y})];
        assert_eq!(handoff(&installed, &[], &store), json!({"urls": [x, y]}));
        // A pending one is still yours; a removed one is named, until it is back.
        let store = Store {
            removed: vec![tx.clone(), ty.clone()],
            ..Store::default()
        };
        assert_eq!(
            handoff(&installed[1..], &[z.to_owned()], &store),
            json!({"urls": [y, z], "removed": [tx]})
        );
        // Both changed since they last matched: the other device removed X, this one only still
        // had it.
        let had = [tx.clone(), ty.clone()];
        let ours = json!({"urls": [x, y, z]});
        let theirs = json!({"urls": [y], "removed": [tx]});
        assert_eq!(
            merge_handoffs(&ours, &theirs, Some(&had)),
            json!({"urls": [y, z], "removed": [tx]})
        );
        assert_eq!(
            merge_handoffs(&theirs, &ours, Some(&had)),
            json!({"urls": [y, z], "removed": [tx]})
        );
        // Not known whether X was added here since: kept. The same when it is merely missing.
        for (theirs, had) in [
            (&theirs, None),
            (&theirs, Some(&had[1..])),
            (&json!({"urls": [y]}), Some(&had[..])),
        ] {
            assert_eq!(
                merge_handoffs(&ours, theirs, had),
                json!({"urls": [y, x, z]})
            );
        }
    }

    #[test]
    fn adopting_installs_removes_and_says_what_failed() {
        let dir = std::env::temp_dir().join(format!("veylo-adopt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            for stream in server.incoming() {
                let Ok(mut stream) = stream else { return };
                let _ = stream.read(&mut [0; 2048]);
                let body = r#"{"id":"t","name":"T","version":"1.0.0","resources":["stream"],"types":["movie"],"catalogs":[]}"#;
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            }
        });
        // A port nobody listens on: the add-on's server is down.
        let closed = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let link = |port: u16, name: &str| format!("http://127.0.0.1:{port}/{name}/manifest.json");
        let (x, y, down) = (link(port, "x"), link(port, "y"), link(closed, "z"));
        let rt = task::Runtime::new(4, "test").unwrap();
        rt.block_on(async {
            let store_core = rustmedia_core::Core::open(&dir).unwrap();
            let core = |op: Value| {
                let core = store_core.clone();
                async move { core.execute(op).await }
            };
            let mut store = Store::default();
            let failed = adopt_in(&core, &json!({"urls": [x, down]}), &mut store).await;
            assert_eq!(failed, std::slice::from_ref(&down));
            let here = installed_in(&core).await;
            let snapshot = handoff(&here, &failed, &store);
            assert_eq!(snapshot, json!({"urls": [x, down]}), "not lost");
            // Removed on another device. One the list only lacks stays.
            adopt_in(&core, &json!({"urls": [y]}), &mut store).await;
            let gone = json!({"urls": [y], "removed": [link_tag(&x)]});
            adopt_in(&core, &gone, &mut store).await;
            let here = installed_in(&core).await;
            assert_eq!(handoff(&here, &[], &store), gone);
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_catalogue_does_not_send_the_app_into_the_home_for_a_picture() {
        assert!(may_show("https://image.tmdb.org/t/p/w300/a.jpg"));
        assert!(may_show("http://pictures.example/a.jpg"));
        for near in [
            "http://192.168.1.1/a.jpg",
            "https://127.0.0.1:1/a.jpg",
            "https://nas.local/a.jpg",
            "file:///etc/passwd",
            "trail:1",
        ] {
            assert!(!may_show(near), "{near}");
        }
    }
}
