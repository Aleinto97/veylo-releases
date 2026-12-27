//! A card's actions on the television's Channels screens, and the Library's sort and filter.
//!
//! More beside Play, or MENU on a card, opens a panel at the right edge: Open, then what suits
//! the title (Remove from Continue watching, Save or Remove from Saved, Mark watched, a finished
//! download's Play and Delete, one's on its way Stop or Try again), and on Library Sort and
//! filter. What cannot be undone asks again first, with Keep focused. Neither a held OK nor
//! Play/Pause removes anything by itself.
use super::tv_kit::{PanelOut, Row, RowEnd, TvPanel};
use super::*;

/// The Library's order on television.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::app) enum Sort {
    #[default]
    Newest,
    Title,
    Year,
}
/// Which titles the Library shows on television.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::app) enum Kind {
    #[default]
    All,
    Films,
    Series,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::app) struct Opts {
    pub sort: Sort,
    pub kind: Kind,
}
impl Opts {
    /// A number that changes with the options (the shelves are rebuilt when it does).
    pub fn stamp(self) -> usize {
        (self.sort as usize) << 2 | self.kind as usize
    }
    /// `films` filtered and, unless `keep_order`, sorted.
    pub fn apply(self, films: Films, keep_order: bool) -> Films {
        let mut v: Films = films
            .into_iter()
            .filter(|m| match self.kind {
                Kind::All => true,
                Kind::Films => m.kind == "movie",
                Kind::Series => m.kind != "movie",
            })
            .collect();
        if !keep_order {
            match self.sort {
                Sort::Newest => {}
                Sort::Title => v.sort_by_cached_key(|m| crate::atlas::fold(&m.title())),
                Sort::Year => v.sort_by_key(|m| std::cmp::Reverse(year_of(m))),
            }
        }
        v
    }
}
fn year_of(m: &Media) -> i64 {
    let r = &m.raw;
    r["year"]
        .as_i64()
        .or_else(|| r["year"].as_str().and_then(|s| s.get(..4)?.parse().ok()))
        .or_else(|| {
            r["releaseInfo"]
                .as_str()
                .and_then(|s| s.get(..4)?.parse().ok())
        })
        .unwrap_or(0)
}
/// A title's download on this device.
#[allow(clippy::large_enum_variant)] // (one of them at a time, on the page of a title)
#[derive(Clone)]
pub(in crate::app) enum Saved {
    Here(backend::DownloadEntry),
    /// On its way, or stopped by a failure.
    Coming(backend::DownloadProgress),
}
impl Saved {
    /// What the actions that need no address of it say: where it stands.
    fn note(&self) -> String {
        match self {
            Self::Here(_) => String::new(),
            Self::Coming(job) => job
                .failed()
                .map_or_else(|| coming_words(job), str::to_owned),
        }
    }
    /// Which episode it is, where the title has several.
    fn words(&self) -> &str {
        match self {
            Self::Here(d) => d.subtitle.trim(),
            Self::Coming(job) => job.words.trim(),
        }
    }
    /// The numbers of its season and episode, to list several in their order.
    fn place(&self) -> Vec<i64> {
        let video = match self {
            Self::Here(d) => d.video_id.as_str(),
            Self::Coming(job) => job.key.rsplit('|').next().unwrap_or_default(),
        };
        let parts = video.split(':').skip(1);
        parts.filter_map(|p| p.parse().ok()).collect()
    }
    /// What can be done about it.
    fn acts(&self) -> Vec<Act> {
        match self {
            Self::Here(_) => vec![Act::PlayDownload, Act::DeleteDownload],
            Self::Coming(job) if job.failed().is_some() => {
                vec![Act::RetryDownload, Act::DropDownload]
            }
            Self::Coming(_) => vec![Act::StopDownload],
        }
    }
}
/// How far a download on its way has come: "Downloading 34%".
pub(super) fn coming_words(job: &backend::DownloadProgress) -> String {
    use backend::DownloadState::{Failed, Held, Running, Waiting};
    match (&job.state, job.part()) {
        (Running, Some(part)) => {
            let percent = (part * 100.) as u32;
            tr!("Downloading {percent}%")
        }
        (Running, None) => tr!("Downloading").into(),
        (Waiting, _) => tr!("Waiting for its turn").into(),
        (Held(hold), _) => held_words(*hold).into(),
        (Failed(_), _) => tr!("Download stopped").into(),
    }
}
/// What a download that stands still waits for.
pub(super) fn held_words(hold: backend::Hold) -> &'static str {
    match hold {
        backend::Hold::Film => tr!("Paused while the film loads"),
        backend::Hold::Metered => tr!("Waiting for Wi-Fi"),
    }
}
/// The same on its card, over the foot of the poster.
pub(super) fn coming(
    p: &Painter,
    r: Rect,
    radius: f32,
    job: &backend::DownloadProgress,
    lamp: C,
    u: f32,
) {
    let clip = p.with_clip_rect(r.intersect(p.clip_rect()));
    tv_search::foot_shade(&clip, r, 0.5, C::from_black_alpha(238), radius);
    let ink = if job.failed().is_some() { AMBER } else { WHITE };
    let words = limited(
        p,
        &coming_words(job),
        strong(21. * u),
        ink,
        r.width() - 28. * u,
        2,
    );
    let at = pos2(r.left() + 14. * u, r.bottom() - 20. * u - words.size().y);
    p.galley(at, words, ink);
    if let Some(part) = job.part() {
        let track = Rect::from_min_max(
            r.left_bottom() + vec2(14. * u, -12. * u),
            r.right_bottom() + vec2(-14. * u, -7. * u),
        );
        p.rect_filled(track, 2. * u, white(0.25));
        let here = track.with_max_x(track.left() + track.width() * part);
        p.rect_filled(here, 2. * u, lamp);
    }
}
/// One action of a card's panel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) enum Act {
    Open,
    /// Of a title that has several: which one.
    Downloads,
    PlayDownload,
    DeleteDownload,
    StopDownload,
    RetryDownload,
    /// A download that failed, off the list.
    DropDownload,
    Forget,
    /// A series seen to the end of its last episode: nothing of it is lost.
    Aside,
    Save,
    Unsave,
    Watched,
    Unwatched,
    SortFilter,
}
impl Act {
    fn label(self) -> &'static str {
        match self {
            Act::Open => tr!("Open"),
            Act::Downloads => tr!("Downloaded episodes"),
            Act::PlayDownload => tr!("Play download"),
            Act::DeleteDownload => tr!("Delete download"),
            Act::StopDownload => tr!("Stop the download"),
            Act::RetryDownload => tr!("Try the download again"),
            Act::DropDownload => tr!("Forget the download"),
            Act::Forget | Act::Aside => tr!("Remove from Continue watching"),
            Act::Save => tr!("Save"),
            Act::Unsave => tr!("Remove from Saved"),
            Act::Watched => tr!("Mark watched"),
            Act::Unwatched => tr!("Mark unwatched"),
            Act::SortFilter => tr!("Sort and filter"),
        }
    }
    /// What it asks before it acts (in the middle of the screen, Keep focused).
    fn ask(self, name: &str) -> Option<tv_confirm::Ask> {
        let ask = |title: &str, note: String, yes: &str| {
            Some(
                tv_confirm::Ask::new(ASKING, title, yes)
                    .note(note)
                    .no(tr!("Keep")),
            )
        };
        match self {
            Act::DeleteDownload => ask(
                tr!("Delete this download?"),
                tr!("{name} will be removed from this device."),
                tr!("Delete"),
            ),
            Act::StopDownload => ask(
                tr!("Stop this download?"),
                tr!("What is here of {name} so far goes with it."),
                tr!("Stop"),
            ),
            Act::Forget => ask(
                tr!("Remove from Continue watching?"),
                tr!("{name} and where you left it go. Saved and liked titles stay."),
                tr!("Remove"),
            ),
            _ => None,
        }
    }
}
/// The actions a card offers, in the panel's order.
fn acts_for(m: &Media, saved: Option<&Saved>, library: bool, goes_on: bool) -> Vec<Act> {
    let mut v = vec![Act::Open];
    v.extend(saved.iter().flat_map(|s| s.acts()));
    if backend::in_progress(m) {
        v.push(Act::Forget);
    } else if goes_on {
        v.push(Act::Aside);
    }
    v.push(if m.saved { Act::Unsave } else { Act::Save });
    if m.kind == "movie" {
        v.push(if m.watched {
            Act::Unwatched
        } else {
            Act::Watched
        });
    }
    if library {
        v.push(Act::SortFilter);
    }
    v
}
/// What the panel is showing (one at a time, so the card's size does not matter).
#[allow(clippy::large_enum_variant)]
pub(in crate::app) enum Menu {
    Card {
        film: Film,
        saved: Option<Saved>,
        acts: Vec<Act>,
        panel: TvPanel,
    },
    /// A title's downloads, where there are several.
    Downloads {
        film: Film,
        list: Vec<Saved>,
        /// The one chosen is played, if it is here; else what can be done about it is asked.
        plays: bool,
        panel: TvPanel,
    },
    Sort(TvPanel),
}
fn downloads_panel(name: &str, list: &[Saved]) -> TvPanel {
    let row = |s: &Saved| {
        let named = Some(s.words()).filter(|w| !w.is_empty());
        let row = Row::new(named.unwrap_or(name));
        match s {
            Saved::Here(_) => row,
            Saved::Coming(job) => row.sub(coming_words(job)),
        }
    };
    TvPanel::new(name, list.iter().map(row).collect())
}
fn card_panel(name: &str, acts: &[Act]) -> TvPanel {
    let rows = acts.iter().map(|a| Row::new(a.label())).collect();
    TvPanel::new(name, rows)
}
const SORTS: [(Sort, &str); 3] = [
    (Sort::Newest, word!("Newest first")),
    (Sort::Title, word!("Title A–Z")),
    (Sort::Year, word!("Year")),
];
const KINDS: [(Kind, &str); 3] = [
    (Kind::All, word!("Films and series")),
    (Kind::Films, word!("Films")),
    (Kind::Series, word!("Series")),
];
fn sort_panel(o: Opts) -> TvPanel {
    let mut rows: Vec<Row> = SORTS
        .iter()
        .map(|(s, name)| {
            Row::new(say(name))
                .sub(tr!("Order"))
                .end(RowEnd::Check(o.sort == *s))
        })
        .collect();
    rows.extend(KINDS.iter().map(|(k, name)| {
        Row::new(say(name))
            .sub(tr!("Show"))
            .end(RowEnd::Check(o.kind == *k))
    }));
    TvPanel::new(tr!("Sort and filter"), rows).at_current()
}
impl App {
    /// More (or MENU) on a Channels screen: `film` is the row's card, `shelf` its row.
    pub(super) fn tv_menu_open(&mut self, film: Film, shelf: &str) {
        let library = self.on(Page::Library);
        let film = self.known(&film);
        let mut list = match shelf {
            DOWNLOADS => all_saved(&film),
            _ => vec![],
        };
        let several = list.len() > 1;
        let saved = list.pop().filter(|_| !several);
        let goes_on = self.going().iter().any(|m| same(m, &film));
        let mut acts = acts_for(&film, saved.as_ref(), library, goes_on);
        if several {
            acts.insert(1, Act::Downloads);
        }
        let mut panel = card_panel(&film.title(), &acts);
        panel.note = saved.as_ref().map(Saved::note).unwrap_or_default();
        self.tv.menu = Some(Menu::Card {
            film,
            saved,
            acts,
            panel,
        });
    }
    /// Do `a` for `film`, once it was asked about where it cannot be undone.
    pub(super) fn tv_do(&mut self, ctx: &Context, a: Act, film: Film, saved: Option<Saved>) {
        // (Which episode of a series it is about.)
        let words = saved.as_ref().map(Saved::words);
        let name = match words.filter(|w| is_episodic(&film.kind) && !w.is_empty()) {
            Some(words) => format!("{} {words}", film.title()),
            None => film.title().into_owned(),
        };
        match a.ask(&name) {
            Some(ask) => {
                tv_confirm::ask(ctx, ask);
                self.tv.asking = Some((a, film, saved));
            }
            None => self.tv_act(ctx, a, film, saved),
        }
    }
    /// Play a finished download of `m`, if this device has one; of several, the one chosen then.
    pub(super) fn tv_play_download(&mut self, m: &Film) -> bool {
        let list = all_saved(m);
        if !list.iter().any(|s| matches!(s, Saved::Here(_))) {
            return false;
        }
        match list.as_slice() {
            [Saved::Here(d)] => self.tv_play_entry(d),
            _ => self.tv_downloads(m, list, true),
        }
        true
    }
    fn tv_play_entry(&mut self, d: &backend::DownloadEntry) {
        if d.path.is_file() {
            self.play_download(d);
        } else {
            self.notify(tr!("That download is no longer on this device."));
        }
    }
    fn tv_downloads(&mut self, m: &Film, list: Vec<Saved>, plays: bool) {
        self.tv.menu = Some(Menu::Downloads {
            film: m.clone(),
            panel: downloads_panel(&m.title(), &list),
            list,
            plays,
        });
    }
    /// The open panel, drawn over the page.
    pub(super) fn tv_menu(&mut self, ctx: &Context) {
        // An action that asked first, answered.
        if let Some(yes) = tv_confirm::take_answer(ctx, ASKING) {
            if let Some((a, film, saved)) = self.tv.asking.take().filter(|_| yes) {
                self.tv_act(ctx, a, film, saved);
            }
        }
        if self.tv.menu.is_none() {
            return;
        }
        let keys = self.tv.keys.take(ctx);
        self.tv.keys.claim();
        let lamp = self.accent;
        let mut close = false;
        let mut done: Option<(Act, Film, Option<Saved>)> = None;
        let mut sort: Option<usize> = None;
        let mut picked: Option<(Film, Saved, bool)> = None;
        match self.tv.menu.as_mut() {
            Some(Menu::Downloads {
                film,
                list,
                plays,
                panel,
            }) => match panel.show(ctx, Id::unique("tv-downloads-menu"), &keys, lamp) {
                Some(PanelOut::Chosen(i)) => {
                    close = true;
                    picked = list.get(i).map(|s| (film.clone(), s.clone(), *plays));
                }
                Some(PanelOut::Closed) => close = true,
                None => {}
            },
            Some(Menu::Card {
                film,
                saved,
                acts,
                panel,
            }) => match panel.show(ctx, Id::unique("tv-card-menu"), &keys, lamp) {
                Some(PanelOut::Chosen(i)) => {
                    // (The panel gives way to a question.)
                    close = acts[i] != Act::SortFilter;
                    done = Some((acts[i], film.clone(), saved.clone()));
                }
                Some(PanelOut::Closed) => close = true,
                None => {}
            },
            Some(Menu::Sort(panel)) => {
                match panel.show(ctx, Id::unique("tv-sort-menu"), &keys, lamp) {
                    Some(PanelOut::Chosen(i)) => sort = Some(i),
                    Some(PanelOut::Closed) => close = true,
                    None => {}
                }
            }
            None => {}
        }
        if let Some(i) = sort {
            if let Some((s, _)) = SORTS.get(i) {
                self.tv.library.sort = *s;
            } else if let Some((k, _)) = KINDS.get(i - SORTS.len()) {
                self.tv.library.kind = *k;
            }
            if let Some(Menu::Sort(p)) = self.tv.menu.as_mut() {
                // The same drawer with its checks moved: it does not slide in again.
                let since = p.since;
                *p = sort_panel(self.tv.library);
                (p.at, p.since) = (i, since);
            }
        }
        if close {
            self.tv.menu = None;
        }
        if let Some((a, film, saved)) = done {
            self.tv_do(ctx, a, film, saved);
        }
        match picked {
            Some((_, Saved::Here(d), true)) => self.tv_play_entry(&d),
            Some((film, saved, _)) => {
                let acts = saved.acts();
                let mut panel = card_panel(saved.words(), &acts);
                panel.note = saved.note();
                self.tv.menu = Some(Menu::Card {
                    film,
                    saved: Some(saved),
                    acts,
                    panel,
                });
            }
            None => {}
        }
    }
    /// Do a card's action.
    fn tv_act(&mut self, ctx: &Context, a: Act, film: Film, saved: Option<Saved>) {
        match a {
            Act::Open => self.open(film),
            Act::Downloads => self.tv_downloads(&film, all_saved(&film), false),
            Act::PlayDownload => {
                if let Some(Saved::Here(d)) = &saved {
                    self.tv_play_entry(d);
                }
            }
            Act::DeleteDownload => {
                if let Some(Saved::Here(d)) = saved {
                    if backend::remove_download(&d.key).is_ok() {
                        self.notify(tr!("Download deleted."));
                    } else {
                        self.notify(tr!("Couldn’t delete that download."));
                    }
                }
            }
            Act::StopDownload | Act::DropDownload => {
                if let Some(Saved::Coming(job)) = saved {
                    backend::cancel_download(&job.key);
                }
            }
            Act::RetryDownload => {
                let key = match &saved {
                    Some(Saved::Coming(job)) => job.key.as_str(),
                    _ => "",
                };
                if backend::retry_download(key).is_err() {
                    self.notify(tr!("Retry unavailable."));
                }
            }
            Act::Forget | Act::Aside => self.not_going_on(&film),
            Act::Save | Act::Unsave => self.change(&film, Change::Saved),
            Act::Watched | Act::Unwatched => self.change(&film, Change::Watched),
            Act::SortFilter => {
                self.tv.menu = Some(Menu::Sort(sort_panel(self.tv.library)));
            }
        }
        ctx.request_repaint();
    }
}
/// All the downloads of `m`, on their way and finished: a series in the order of its episodes.
fn all_saved(m: &Media) -> Vec<Saved> {
    let coming = backend::active_downloads().into_iter().map(Saved::Coming);
    let here = backend::list_downloads().into_iter().map(Saved::Here);
    let mut list: Vec<Saved> = coming.chain(here).filter(|s| s.is_of(m)).collect();
    list.sort_by_cached_key(Saved::place);
    list
}
impl Saved {
    fn is_of(&self, m: &Media) -> bool {
        match self {
            Self::Here(d) => same(&d.media, m),
            Self::Coming(job) => same(&job.media, m),
        }
    }
}
/// The key a card's confirmation answers under.
const ASKING: &str = "tv-card-act";
/// The Library shelf of downloads, on their way and finished.
pub(in crate::app) const DOWNLOADS: &str = word!("Downloads");

#[cfg(test)]
mod tests {
    use super::*;
    fn film(kind: &str, name: &str, year: i64) -> Film {
        Arc::new(
            Media::from_json(
                &serde_json::json!({ "id": name, "type": kind, "name": name, "year": year }),
                "test",
            )
            .unwrap(),
        )
    }
    #[test]
    fn the_library_filters_and_sorts() {
        let films = vec![
            film("movie", "b", 2001),
            film("series", "a", 2020),
            film("movie", "c", 1990),
        ];
        let o = Opts {
            sort: Sort::Title,
            kind: Kind::Films,
        };
        let names: Vec<String> = o
            .apply(films.clone(), false)
            .iter()
            .map(|m| m.name.clone())
            .collect();
        assert_eq!(names, ["b", "c"]);
        let o = Opts {
            sort: Sort::Year,
            kind: Kind::All,
        };
        let names: Vec<String> = o
            .apply(films.clone(), false)
            .iter()
            .map(|m| m.name.clone())
            .collect();
        assert_eq!(names, ["a", "b", "c"]);
        // Continue watching keeps its own order.
        let names: Vec<String> = o
            .apply(films, true)
            .iter()
            .map(|m| m.name.clone())
            .collect();
        assert_eq!(names, ["b", "a", "c"]);
    }
    #[test]
    fn removing_asks_first_and_the_votes_are_never_offered() {
        let m = film("movie", "x", 2000);
        let here = Saved::Here(backend::DownloadEntry {
            key: "x".into(),
            media: (*m).clone(),
            video_id: "x".into(),
            title: "x".into(),
            subtitle: String::new(),
            path: "x.mkv".into(),
            captions: None,
            bytes: 1,
            downloaded_at: 0,
        });
        let acts = acts_for(&m, Some(&here), true, false);
        assert_eq!(acts[0], Act::Open);
        // A series that goes on is put aside, which takes nothing away.
        let aside = acts_for(&film("series", "y", 2000), None, false, true);
        assert!(aside.contains(&Act::Aside) && Act::Aside.ask("y").is_none());
        assert!(acts.contains(&Act::DeleteDownload));
        // Deleting, stopping and forgetting ask first, Keep the safe answer; nothing else asks.
        for a in [Act::DeleteDownload, Act::StopDownload, Act::Forget] {
            let ask = a.ask("x").expect("asks");
            assert_eq!(ask.no, "Keep");
        }
        assert!(Act::Save.ask("x").is_none() && Act::Open.ask("x").is_none());
        assert!(acts.iter().all(|a| !a.label().contains("Like")));
    }

    /// Regression: a download could not be seen, stopped or tried again on a television.
    #[test]
    fn a_download_on_its_way_says_where_it_stands_and_can_be_stopped() {
        use backend::DownloadState::{Failed, Running, Waiting};
        let m = film("movie", "x", 2000);
        let job = |state, downloaded| backend::DownloadProgress {
            key: "x".into(),
            media: m.clone(),
            title: "x".into(),
            words: String::new(),
            downloaded,
            total: Some(1000),
            state,
        };
        assert_eq!(coming_words(&job(Running, 349)), "Downloading 34%");
        assert_eq!(coming_words(&job(Waiting, 349)), "Waiting for its turn");
        let acts = |state| acts_for(&m, Some(&Saved::Coming(job(state, 0))), true, false);
        assert!(acts(Running).contains(&Act::StopDownload));
        let failed = acts(Failed("no space".into()));
        assert!(failed.contains(&Act::RetryDownload) && failed.contains(&Act::DropDownload));
        assert!(!failed.contains(&Act::StopDownload));
        assert_eq!(
            Saved::Coming(job(Failed("no space".into()), 0)).note(),
            "no space"
        );
    }

    /// Regression: of several episodes downloaded on a television only the last one could be
    /// played or deleted.
    #[test]
    fn every_downloaded_episode_can_be_reached() {
        let m = film("series", "tt1", 2000);
        let entry = |video: &str, words: &str| {
            Saved::Here(backend::DownloadEntry {
                key: format!("{}|{video}", m.key()),
                media: (*m).clone(),
                video_id: video.into(),
                title: "Show".into(),
                subtitle: words.into(),
                path: "x.mkv".into(),
                captions: None,
                bytes: 1,
                downloaded_at: 0,
            })
        };
        let coming = Saved::Coming(backend::DownloadProgress {
            key: format!("{}|tt1:1:2", m.key()),
            media: m.clone(),
            title: "Show".into(),
            words: "S1 E2".into(),
            downloaded: 340,
            total: Some(1000),
            state: backend::DownloadState::Running,
        });
        let mut list = vec![
            entry("tt1:1:10", "S1 E10"),
            coming,
            entry("tt1:1:1", "S1 E1"),
        ];
        list.sort_by_cached_key(Saved::place);
        let panel = downloads_panel("Show", &list);
        let rows: Vec<(&str, &str)> = (panel
            .rows
            .iter()
            .map(|r| (r.label.as_str(), r.sub.as_str())))
        .collect();
        assert_eq!(
            rows,
            [("S1 E1", ""), ("S1 E2", "Downloading 34%"), ("S1 E10", "")]
        );
        assert_eq!(list[0].acts(), [Act::PlayDownload, Act::DeleteDownload]);
        assert_eq!(list[1].acts(), [Act::StopDownload]);
    }
}
