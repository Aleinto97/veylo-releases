//! A card's actions on the television's Channels screens, and the Library's sort and filter.
//!
//! More beside Play, or MENU on a card, opens a panel at the right edge: Open, then what suits the title (Remove
//! from Continue watching, Save or Remove from Saved, Mark watched, a download's Play and
//! Delete), and on Library Sort and filter. What cannot be undone asks again first, with
//! Keep focused. Neither a held OK nor Play/Pause removes anything by itself.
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
                Sort::Title => v.sort_by_key(|m| m.title().to_lowercase()),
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
/// One action of a card's panel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) enum Act {
    Open,
    PlayDownload,
    DeleteDownload,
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
            Act::PlayDownload => tr!("Play download"),
            Act::DeleteDownload => tr!("Delete download"),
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
fn acts_for(m: &Media, download: bool, library: bool, goes_on: bool) -> Vec<Act> {
    let mut v = vec![Act::Open];
    if download {
        v.extend([Act::PlayDownload, Act::DeleteDownload]);
    }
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
        download: Option<backend::DownloadEntry>,
        acts: Vec<Act>,
        panel: TvPanel,
    },
    Sort(TvPanel),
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
        let download = (shelf == DOWNLOADS)
            .then(|| {
                backend::list_downloads()
                    .into_iter()
                    .find(|d| d.media.key() == film.key())
            })
            .flatten();
        let goes_on = self.going().iter().any(|m| same(m, &film));
        let acts = acts_for(&film, download.is_some(), library, goes_on);
        let panel = card_panel(&film.title(), &acts);
        self.tv.menu = Some(Menu::Card {
            film,
            download,
            acts,
            panel,
        });
    }
    /// Play a finished download of `m`, if this device has one.
    pub(super) fn tv_play_download(&mut self, m: &Media) -> bool {
        let Some(d) = backend::list_downloads()
            .into_iter()
            .find(|d| d.media.key() == m.key())
        else {
            return false;
        };
        if d.path.is_file() {
            let title = if d.subtitle.is_empty() {
                d.title.clone()
            } else {
                format!("{} · {}", d.title, d.subtitle)
            };
            self.open_video(d.path.to_string_lossy().into_owned(), title);
        } else {
            self.notify(tr!("That download is no longer on this device."));
        }
        true
    }
    /// The open panel, drawn over the page.
    pub(super) fn tv_menu(&mut self, ctx: &Context) {
        // An action that asked first, answered.
        if let Some(yes) = tv_confirm::take_answer(ctx, ASKING) {
            if let Some((a, film, download)) = self.tv.asking.take().filter(|_| yes) {
                self.tv_act(ctx, a, film, download);
            }
        }
        if self.tv.menu.is_none() {
            return;
        }
        let keys = if self.tv.pointer.on {
            vec![]
        } else {
            self.tv.keys.take(ctx)
        };
        self.tv.keys.claim();
        let lamp = self.accent;
        let mut close = false;
        let mut done: Option<(Act, Film, Option<backend::DownloadEntry>)> = None;
        let mut sort: Option<usize> = None;
        match self.tv.menu.as_mut() {
            Some(Menu::Card {
                film,
                download,
                acts,
                panel,
            }) => {
                if let Some(PanelOut::Chosen(i)) =
                    panel.show(ctx, Id::unique("tv-card-menu"), &keys, lamp)
                {
                    let a = acts[i];
                    if let Some(ask) = a.ask(&film.title()) {
                        // The panel gives way to the question.
                        tv_confirm::ask(ctx, ask);
                        self.tv.asking = Some((a, film.clone(), download.clone()));
                        close = true;
                    } else {
                        done = Some((a, film.clone(), download.clone()));
                        close = a != Act::SortFilter;
                    }
                }
            }
            Some(Menu::Sort(panel)) => {
                if let Some(PanelOut::Chosen(i)) =
                    panel.show(ctx, Id::unique("tv-sort-menu"), &keys, lamp)
                {
                    sort = Some(i);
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
        if let Some((a, film, download)) = done {
            self.tv_act(ctx, a, film, download);
        }
    }
    /// Do a card's action.
    fn tv_act(
        &mut self,
        ctx: &Context,
        a: Act,
        film: Film,
        download: Option<backend::DownloadEntry>,
    ) {
        match a {
            Act::Open => self.open(film),
            Act::PlayDownload => {
                self.tv_play_download(&film);
            }
            Act::DeleteDownload => {
                if let Some(d) = download {
                    if backend::remove_download(&d.key).is_ok() {
                        self.notify(tr!("Download deleted."));
                    } else {
                        self.notify(tr!("Couldn’t delete that download."));
                    }
                    self.tv.channels.rebuild();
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
/// The key a card's confirmation answers under.
const ASKING: &str = "tv-card-act";
/// The Library shelf of finished downloads.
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
        let acts = acts_for(&m, true, true, false);
        assert_eq!(acts[0], Act::Open);
        // A series that goes on is put aside, which takes nothing away.
        let aside = acts_for(&film("series", "y", 2000), false, false, true);
        assert!(aside.contains(&Act::Aside) && Act::Aside.ask("y").is_none());
        assert!(acts.contains(&Act::DeleteDownload));
        // Deleting and forgetting ask first, Keep the safe answer; nothing else asks.
        for a in [Act::DeleteDownload, Act::Forget] {
            let ask = a.ask("x").expect("asks");
            assert_eq!(ask.no, "Keep");
        }
        assert!(Act::Save.ask("x").is_none() && Act::Open.ask("x").is_none());
        assert!(acts.iter().all(|a| !a.label().contains("Like")));
    }
}
