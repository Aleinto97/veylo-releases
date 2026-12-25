//! The language the interface speaks: English or Italian (Settings › Display), the system's own
//! unless one was chosen.
//!
//! Text in the code goes through `tr!` (crates/lang), which holds both lines and will not compile
//! without the Italian one (`lang/it.txt`). Names the app only meets while it runs (a catalog's
//! genre, a shelf's name) are said with [`say`]; a name with no translation is said as it is.
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU8, Ordering},
        LazyLock,
    },
};

#[path = "../../../crates/lang/src/table.rs"]
#[allow(dead_code)]
mod table;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum Lang {
    #[default]
    English,
    Italian,
}
impl Lang {
    pub const ALL: [Lang; 2] = [Lang::English, Lang::Italian];
    /// As settings.json keeps it.
    pub fn key(self) -> &'static str {
        match self {
            Lang::English => "en",
            Lang::Italian => "it",
        }
    }
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|l| l.key() == key)
    }
    /// Its own name, the same in every language.
    pub fn name(self) -> &'static str {
        match self {
            Lang::English => "English",
            Lang::Italian => "Italiano",
        }
    }
    /// The language of a system locale ("it-IT", "it_CH.UTF-8", "Italian_Italy.1252").
    fn of_locale(locale: &str) -> Option<Self> {
        let tag = locale.split(['-', '_', '.', '@']).next()?.trim();
        if tag.eq_ignore_ascii_case("it") || tag.eq_ignore_ascii_case("italian") {
            Some(Lang::Italian)
        } else {
            None
        }
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);
#[cfg(test)]
thread_local! {
    /// The test on this thread speaks this language (the others keep theirs).
    pub(crate) static TEST_LANG: std::cell::Cell<Option<Lang>> = const { std::cell::Cell::new(None) };
}

/// The language on screen now.
pub(crate) fn current() -> Lang {
    #[cfg(test)]
    if let Some(l) = TEST_LANG.get() {
        return l;
    }
    match CURRENT.load(Ordering::Relaxed) {
        1 => Lang::Italian,
        _ => Lang::English,
    }
}
pub(crate) fn italian() -> bool {
    current() == Lang::Italian
}
/// Speak `chosen` (a [`Lang::key`]), or the system's language without one.
pub(crate) fn set(chosen: Option<&str>) {
    let lang = chosen.and_then(Lang::from_key).unwrap_or_else(system);
    CURRENT.store(lang as u8, Ordering::Relaxed);
}
/// The system's language, asked once: Italian where that is the first one of its list, English
/// everywhere else.
pub(crate) fn system() -> Lang {
    // Tests read the English lines wherever they run.
    if cfg!(test) {
        return Lang::English;
    }
    static SYSTEM: LazyLock<Lang> = LazyLock::new(|| {
        locale()
            .as_deref()
            .and_then(Lang::of_locale)
            .unwrap_or_default()
    });
    *SYSTEM
}
/// The system's locale. An LG television gives its apps no LANG: its menus' language stands in a
/// file every app can read.
fn locale() -> Option<String> {
    #[cfg(feature = "webos")]
    if let Some(menus) = std::fs::read_to_string("/var/luna/preferences/localeInfo")
        .ok()
        .and_then(|info| of_television(&info))
    {
        return Some(menus);
    }
    sys_locale::get_locale()
}
#[cfg(any(feature = "webos", test))]
fn of_television(info: &str) -> Option<String> {
    let info: serde_json::Value = serde_json::from_str(info).ok()?;
    Some(info["localeInfo"]["locales"]["UI"].as_str()?.to_owned())
}

/// The two files `tr!` reads, for what is only known while the app runs.
static WORDS: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
    [
        include_str!("../lang/it.words.txt"),
        include_str!("../lang/it.txt"),
    ]
    .into_iter()
    .flat_map(|t| table::entries(t).unwrap_or_default())
    .collect()
});
/// A name met while the app runs ("Comedy", "Trending movies", "Directed by") in the language on
/// screen; as it is where there is no translation.
pub(crate) fn say(text: &str) -> &str {
    if !italian() {
        return table::said(text);
    }
    match WORDS.get(text) {
        Some(it) => it,
        None => table::said(text),
    }
}
/// The awards as Cinemeta words them ("Won 4 Oscars. 159 wins & 220 nominations total"), said in
/// Italian; anything worded another way is left as it came.
pub(crate) fn awards(text: &str) -> String {
    if !italian() {
        return text.to_owned();
    }
    let one = |part: &str| -> Option<String> {
        let words: Vec<&str> = part.split_whitespace().collect();
        let prize = |name: &str| -> String {
            match name.trim_end_matches('s') {
                "Oscar" | "Academy Award" => "Oscar".into(),
                "Golden Globe" => "Golden Globe".into(),
                "Primetime Emmy" | "Emmy" => "Emmy".into(),
                "BAFTA Award" | "BAFTA Film Award" | "BAFTA" => "BAFTA".into(),
                _ => name.to_owned(),
            }
        };
        let number = |w: &str| w.parse::<u32>().ok();
        match words.as_slice() {
            ["Won", n, name @ ..] if number(n).is_some() && !name.is_empty() => {
                Some(format!("Ha vinto {n} {}", prize(&name.join(" "))))
            }
            ["Nominated", "for", n, name @ ..] if number(n).is_some() && !name.is_empty() => {
                let times = if *n == "1" {
                    "candidatura"
                } else {
                    "candidature"
                };
                Some(format!("{n} {times} a {}", prize(&name.join(" "))))
            }
            _ => {
                // "159 wins & 220 nominations total", or either half alone.
                let counted = part.strip_suffix(" total").unwrap_or(part);
                let halves: Option<Vec<String>> = counted
                    .split('&')
                    .map(|half| {
                        let (n, what) = half.trim().split_once(' ')?;
                        number(n)?;
                        Some(match what {
                            "win" => format!("{n} vittoria"),
                            "wins" => format!("{n} vittorie"),
                            "nomination" => format!("{n} candidatura"),
                            "nominations" => format!("{n} candidature"),
                            _ => return None,
                        })
                    })
                    .collect();
                halves.map(|h| {
                    h.join(" e ")
                        + if part.ends_with(" total") {
                            " in totale"
                        } else {
                            ""
                        }
                })
            }
        }
    };
    let end = if text.trim_end().ends_with('.') {
        "."
    } else {
        ""
    };
    let parts: Option<Vec<String>> = text
        .trim()
        .trim_end_matches('.')
        .split(". ")
        .map(one)
        .collect();
    parts.map_or_else(|| text.to_owned(), |p| p.join(". ") + end)
}
/// Why the core suggests a title ("Because you liked Dune: same director, Denis Villeneuve"),
/// said in Italian; the titles and the names in it stay as they came.
pub(crate) fn reason(text: &str) -> String {
    const STARTS: [(&str, &str); 7] = [
        ("Because you liked ", "Perché ti è piaciuto "),
        ("Because you watched ", "Perché hai visto "),
        ("Because you saved ", "Perché hai salvato "),
        ("Similar to ", "Simile a "),
        ("Shared director: ", "Stesso regista: "),
        ("Shared genres/tags: ", "Generi in comune: "),
        ("Shared cast: ", "Nel cast: "),
    ];
    let start = STARTS.iter().find(|(en, _)| text.starts_with(en));
    let Some((en, it)) = start.filter(|_| italian()) else {
        return text.to_owned();
    };
    let rest = &text[en.len()..];
    let rest = if let Some((title, who)) = rest.split_once(": same director, ") {
        format!("{title}: stesso regista, {who}")
    } else if let Some((title, who)) = rest
        .strip_suffix(" in the cast")
        .and_then(|r| r.split_once(": shares "))
    {
        format!("{title}: nel cast {who}")
    } else {
        rest.to_owned()
    };
    format!("{it}{rest}")
}
/// The Italian of a line, whatever language is on screen (to be found by its Italian name too).
pub(crate) fn italian_of(english: &str) -> &str {
    WORDS.get(english).map_or(english, String::as_str)
}
/// The English a line on screen was said from, for what only knows English (the on-device model
/// behind the moods); the text itself when it is no line of ours.
pub(crate) fn english(said: &str) -> &str {
    if !italian() {
        return said;
    }
    WORDS
        .iter()
        .find(|(_, it)| it.as_str() == said)
        .map_or(said, |(en, _)| table::said(en))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Speak Italian on this thread while the test runs.
    fn in_italian(test: impl FnOnce()) {
        TEST_LANG.set(Some(Lang::Italian));
        test();
        TEST_LANG.set(None);
    }

    #[test]
    fn the_systems_language_is_read_from_its_locale() {
        for it in [
            "it-IT",
            "it",
            "it_CH.UTF-8",
            "IT_it",
            "Italian_Italy.1252",
            "it-IT@euro",
        ] {
            assert_eq!(Lang::of_locale(it), Some(Lang::Italian), "{it}");
        }
        for other in ["en-US", "", "C", "itx", "de-DE", "fr_FR.UTF-8"] {
            assert_eq!(Lang::of_locale(other), None, "{other}");
        }
    }

    #[test]
    fn an_lg_television_speaks_the_language_of_its_menus() {
        let set = r#"{"localeInfo":{"locales":{"UI":"it-IT","TV":"en-GB","FMT":"en-GB","AUD":"it-IT"},
            "clock":"locale","keyboards":["it"]},"country":"ITA"}"#;
        assert_eq!(of_television(set).as_deref(), Some("it-IT"));
        assert_eq!(of_television("{}"), None);
        assert_eq!(of_television("not json"), None);
    }

    #[test]
    fn both_languages_are_said_from_the_same_line() {
        let y = 1970;
        let line = || tr!("born in {y}");
        assert_eq!(line(), "born in 1970");
        assert_eq!(say("Comedy"), "Comedy");
        in_italian(|| {
            assert_eq!(line(), "nato nel 1970");
            assert_eq!(say("Comedy"), "Commedia");
            // A name with no Italian is said as it came; one kept apart by its meaning is said
            // without the note.
            assert_eq!(say("Some catalog"), "Some catalog");
            assert_eq!(english("Commedia"), "Comedy");
            assert_eq!(english("un film mio"), "un film mio");
        });
        assert_eq!(italian_of("Comedy"), "Commedia");
    }

    #[test]
    fn awards_and_reasons_that_come_in_english_are_said_in_italian() {
        let won = "Won 4 Oscars. 159 wins & 220 nominations total";
        let liked = "Because you liked Dune: same director, Denis Villeneuve";
        assert_eq!(awards(won), won);
        assert_eq!(reason(liked), liked);
        in_italian(|| {
            assert_eq!(
                awards(won),
                "Ha vinto 4 Oscar. 159 vittorie e 220 candidature in totale"
            );
            assert_eq!(awards("Nominated for 1 Oscar."), "1 candidatura a Oscar.");
            assert_eq!(awards("A cult classic"), "A cult classic");
            assert_eq!(
                reason(liked),
                "Perché ti è piaciuto Dune: stesso regista, Denis Villeneuve"
            );
            assert_eq!(
                reason("Similar to Heat: shares Al Pacino in the cast"),
                "Simile a Heat: nel cast Al Pacino"
            );
            assert_eq!(reason("Something new"), "Something new");
        });
    }

    #[test]
    fn a_line_stands_once_in_the_table() {
        let mut seen: HashMap<String, String> = HashMap::new();
        for text in [
            include_str!("../lang/it.words.txt"),
            include_str!("../lang/it.txt"),
        ] {
            for (en, it) in table::entries(text).unwrap() {
                let twice = seen.insert(en.clone(), it.clone());
                assert!(twice.is_none_or(|t| t == it), "{en}");
            }
        }
        assert!(seen.len() > 1200, "{}", seen.len());
    }
}
