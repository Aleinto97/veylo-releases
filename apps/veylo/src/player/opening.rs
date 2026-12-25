//! Opening what Play chose, and the title's next sources when it does not open: the first
//! start of a film should not depend on one link.
use super::choices::SourceChoices;
use crate::{
    addons,
    backend::Source,
    playback::{config::track_speaks, OpenTicket},
};
use std::time::{Duration, Instant};
use veylo_player::{io::CancelToken, AudioTrackInfo};

/// Sources opened for one press of Play at most.
const MOST_OPENS: usize = 4;
/// No further source is started this long after the first one, so a few that hang (each gives
/// up after about ten seconds) do not add up to minutes.
const KEEP_TRYING: Duration = Duration::from_secs(15);
/// The same when Play could not check any source beforehand: that wait is part of it.
const KEEP_TRYING_UNCHECKED: Duration = Duration::from_secs(9);

/// How far to go for a source that plays.
#[derive(Clone, Debug, Default)]
pub struct Effort {
    /// The audio language wanted (a key of `addons::LANGUAGES`): a file without it gives way to
    /// a source that has it, before anything is seen or heard of it.
    pub language: Option<String>,
    /// None of the sources was checked.
    pub unchecked: bool,
}

/// Opens `sources`' current entry with `open`, else the next ones in order, and marks the one that
/// opened. `trying` is told before each further source. `tracks` are an opened file's audio tracks.
pub fn open_first<T>(
    sources: &mut SourceChoices,
    effort: &Effort,
    ticket: &OpenTicket,
    mut open: impl FnMut(&Source, CancelToken) -> anyhow::Result<T>,
    tracks: impl Fn(&T) -> Vec<AudioTrackInfo>,
    mut trying: impl FnMut(),
) -> anyhow::Result<T> {
    let started = Instant::now();
    let limit = if effort.unchecked {
        KEEP_TRYING_UNCHECKED
    } else {
        KEEP_TRYING
    };
    let language = effort.language.as_deref();
    let claims = |s: &Source| language.is_some_and(|l| may_speak(s, l));
    let mut at = sources.current().unwrap_or(0);
    // The first file that opened without the language: better than nothing.
    let mut without: Option<usize> = None;
    let mut failure = anyhow::anyhow!("no source");
    for turn in 0..MOST_OPENS {
        let Some(choice) = sources.get(at) else { break };
        if turn > 0 {
            trying();
        }
        sources.set_current(at);
        let source = choice.source;
        let next = match ticket.open(|cancel| open(&source, cancel)) {
            Ok(opened) => {
                let wrong = source.in_language.is_none()
                    && language.is_some_and(|l| lacks_language(&tracks(&opened), l));
                let next = sources.next_after(at, claims).filter(|_| wrong);
                if next.is_none() || turn + 1 == MOST_OPENS || started.elapsed() >= limit {
                    return Ok(opened);
                }
                without.get_or_insert(at);
                next
            }
            Err(e) => {
                failure = e;
                if ticket.is_cancelled() {
                    return Err(failure);
                }
                sources.next_after(at, |s| without.is_none() || claims(s))
            }
        };
        match next.filter(|_| started.elapsed() < limit) {
            Some(i) => at = i,
            None => break,
        }
    }
    let Some(choice) = without.and_then(|i| {
        sources.set_current(i);
        sources.get(i)
    }) else {
        return Err(failure);
    };
    ticket.open(|cancel| open(&choice.source, cancel))
}

/// What the source chosen says of itself: "4K · Dolby Vision · Italian".
pub fn said(s: &Source, language: Option<&str>) -> String {
    let label = s.label.to_lowercase();
    let mut words: Vec<&str> = s.quality.into_iter().collect();
    let vision = ["dolby vision", "dolbyvision", "dovi", " dv ", ".dv."];
    match s.hdr {
        Some("DV") => words.push("Dolby Vision"),
        Some(_) if vision.iter().any(|v| label.contains(v)) => words.push("Dolby Vision"),
        hdr => words.extend(hdr),
    }
    if label.contains("atmos") {
        words.push("Dolby Atmos");
    }
    let spoken = language.filter(|l| may_speak(s, l));
    if let Some(l) = spoken.and_then(addons::language) {
        words.push(crate::lang::say(l.label));
    }
    words.join(" · ")
}

/// Whether a source may have this audio: its own tracks say so, else its label.
fn may_speak(s: &Source, language: &str) -> bool {
    s.in_language
        .unwrap_or_else(|| addons::language(language).is_some_and(|l| l.matches(&s.label)))
}

/// Whether a file's tracks are all tagged and none is in `language`.
fn lacks_language(tracks: &[AudioTrackInfo], language: &str) -> bool {
    !tracks.is_empty()
        && tracks.iter().all(|t| {
            let tag = t.lang.trim();
            !tag.is_empty()
                && !tag.eq_ignore_ascii_case("und")
                && !track_speaks(tag, &t.title, language)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::SourceKind;
    use std::cell::RefCell;

    fn source(name: &str, label: &str) -> Source {
        Source {
            label: label.into(),
            url: format!("https://media.example/{name}"),
            kind: SourceKind::Direct,
            addon: String::new(),
            name: String::new(),
            description: String::new(),
            filename: String::new(),
            size: None,
            size_bytes: None,
            declared_size: false,
            labelled_bytes: None,
            pack: false,
            quality: None,
            hdr: None,
            headers: vec![],
            off_title: false,
            picture: None,
            audio_tracks_count: None,
            extra_audio_tracks: vec![],
            video_codec: None,
            in_language: None,
        }
    }

    fn choices(list: &[(&str, &str)]) -> SourceChoices {
        let mut c = SourceChoices::from_sources(list.iter().map(|(n, l)| source(n, l)));
        c.set_current(0);
        c
    }

    fn track(lang: &str) -> AudioTrackInfo {
        AudioTrackInfo {
            lang: lang.into(),
            track_id: 1,
            codec: veylo_player::AudioCodec::Aac,
            sample_rate: 48_000,
            channels: 2,
            extra_data: vec![],
            duration_secs: 0.,
            title: String::new(),
            default: false,
            forced: false,
            pcm_format: None,
        }
    }

    fn italian() -> Effort {
        Effort {
            language: Some("italian".into()),
            unchecked: false,
        }
    }

    #[test]
    fn a_source_says_what_it_brings() {
        let mut s = source(
            "a",
            "Prova 4K DV\nFilm.2160p.WEB-DL.DV.HDR10.Atmos.H265.mkv",
        );
        s.quality = Some("4K");
        s.hdr = Some("DV");
        assert_eq!(said(&s, None), "4K · Dolby Vision · Dolby Atmos");
        s.in_language = Some(true);
        assert_eq!(
            said(&s, Some("italian")),
            "4K · Dolby Vision · Dolby Atmos · Italian"
        );
        // Its header has HDR, its name the Vision in it.
        s.hdr = Some("HDR10");
        assert!(said(&s, None).starts_with("4K · Dolby Vision"));
        // A plain one is not made more than it is, and one that says nothing gets no line.
        let mut plain = source("b", "Film.1080p.x264.mkv");
        plain.quality = Some("1080p");
        plain.in_language = Some(false);
        assert_eq!(said(&plain, Some("italian")), "1080p");
        assert_eq!(said(&source("c", "Film"), None), "");
    }

    /// Opens with `files`: a name and the languages of its tracks; others fail. Returns what
    /// opened, the names asked in order, and how often another source was announced.
    fn run(
        sources: &mut SourceChoices,
        effort: &Effort,
        files: &[(&str, &[&str])],
    ) -> (anyhow::Result<String>, Vec<String>, usize) {
        let asked = RefCell::new(Vec::new());
        let mut announced = 0;
        let opened = open_first(
            sources,
            effort,
            &OpenTicket::default(),
            |s, _| {
                let name = s.url.rsplit('/').next().unwrap().to_owned();
                asked.borrow_mut().push(name.clone());
                anyhow::ensure!(files.iter().any(|(n, _)| *n == name), "refused");
                Ok(name)
            },
            |name| {
                let (_, langs) = files.iter().find(|(n, _)| n == name).unwrap();
                langs.iter().map(|l| track(l)).collect()
            },
            || announced += 1,
        );
        (opened, asked.into_inner(), announced)
    }

    #[test]
    fn sources_that_do_not_open_hand_over_to_the_next_one() {
        let mut c = choices(&[("a", ""), ("b", ""), ("c", ""), ("d", "")]);
        let (opened, asked, announced) = run(&mut c, &Effort::default(), &[("c", &["ita"])]);
        assert_eq!(opened.unwrap(), "c");
        assert_eq!(asked, ["a", "b", "c"]);
        assert_eq!(announced, 2);
        assert_eq!(c.current(), Some(2), "the player lists the one that plays");
    }

    #[test]
    fn a_title_with_only_dead_links_ends_after_a_few() {
        let names: Vec<String> = (0..20).map(|i| i.to_string()).collect();
        let list: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "")).collect();
        let (opened, asked, _) = run(&mut choices(&list), &Effort::default(), &[]);
        assert!(opened.is_err());
        assert_eq!(asked.len(), MOST_OPENS);
    }

    #[test]
    fn a_file_without_the_language_gives_way_to_a_source_that_has_it() {
        let list = [("a", "Film ITA"), ("b", "Film ENG"), ("c", "Film ITA")];
        let mut c = choices(&list);
        let (opened, asked, _) = run(&mut c, &italian(), &[("a", &["eng"]), ("c", &["ita"])]);
        assert_eq!(opened.unwrap(), "c");
        assert_eq!(asked, ["a", "c"], "the English one is not worth opening");
        assert_eq!(c.current(), Some(2));
    }

    #[test]
    fn a_file_without_the_language_still_plays_when_nothing_better_opens() {
        let list = [("a", "Film ITA"), ("b", "Film ITA")];
        let mut c = choices(&list);
        let (opened, asked, _) = run(&mut c, &italian(), &[("a", &["eng"])]);
        assert_eq!(opened.unwrap(), "a");
        assert_eq!(asked, ["a", "b", "a"]);
        assert_eq!(c.current(), Some(0));
        // No other source claims the language, or the file does not say its own: it just plays.
        let (_, asked, _) = run(
            &mut choices(&[("a", ""), ("b", "Film ENG")]),
            &italian(),
            &[("a", &["eng"])],
        );
        assert_eq!(asked, ["a"]);
        let (_, asked, _) = run(&mut choices(&list), &italian(), &[("a", &["und"])]);
        assert_eq!(asked, ["a"]);
    }

    #[test]
    fn a_cancelled_open_asks_no_other_source() {
        let ticket = OpenTicket::default();
        let mut asked = 0;
        let opened = open_first(
            &mut choices(&[("a", ""), ("b", "")]),
            &Effort::default(),
            &ticket,
            |_, _| -> anyhow::Result<()> {
                asked += 1;
                ticket.cancel();
                anyhow::bail!("cancelled")
            },
            |_| vec![],
            || panic!("nothing else is tried"),
        );
        assert!(opened.is_err());
        assert_eq!(asked, 1);
    }
}
