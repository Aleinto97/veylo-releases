use crate::{
    addons, art,
    backend::{self, Media, TitleMeta},
    brain,
    lang::say,
    picks_rules::Style,
    playback::OpenTicket,
    player::{
        appearance::Appearance,
        choices::{ClipChoices, EpisodeChoices, SourceChoices},
        opening::{self, Effort},
        Lineup, Link, PlayerAction, Session,
    },
};
use crossbeam_channel::{Receiver, Sender};
use egui::*;
use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};
type Film = Arc<Media>;
type Films = Vec<Film>;
/// Home's shelves by their place: the name of each and its titles.
type Rows = BTreeMap<usize, (String, Films)>;
mod finder;
mod going;
mod places;
mod recall;
mod revised;
pub(crate) mod view;
mod watched;
use revised::Revised;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
enum Page {
    #[default]
    Home,
    Picks,
    Search,
    Library,
    Settings,
}
#[derive(Clone, Copy, PartialEq)]
enum Change {
    Saved,
    Like,
    Dislike,
    Watched,
}
enum Msg {
    /// The episodes the series one follows go on with, for this look at the library.
    NextUp(u64, std::collections::HashMap<String, going::NextUp>),
    Row(u64, usize, String, Films),
    /// The service of this shelf did not answer: what was there of it stays.
    RowFailed(u64, usize, String),
    /// The shelves the last launch saved, shown until the live ones arrive.
    SavedRows(u64, Vec<(usize, String, Films)>),
    /// Every live shelf of this load has answered (or failed).
    RowsDone(u64),
    /// A library reload: which one, the library, the history and the last title played. None: the
    /// store could not be read, and what is on screen stays.
    Library(u64, Option<(Films, Vec<backend::Seen>, Option<Film>)>),
    /// The films ranked, and the taste that did it; none when it could not.
    Picks(u64, Option<Box<(Films, brain::Brain)>>),
    /// The model has read titles that count since: a ranking now says more.
    PicksRead(u64),
    /// A projection fitted to the titles embedded since that ranking.
    PicksSpace(u64, Box<brain::Space>),
    MoodApplied(String, Option<crate::picks_ai::Vector>),
    /// What the catalogs found so far for a search that goes on.
    SoFar(u64, Films),
    /// The catalogs' answer to a search; `true` when TMDB is asked too.
    Results(u64, Result<(Films, Vec<String>), ()>, bool),
    /// What TMDB adds to it.
    Wider(u64, Films),
    /// What the index inside the app answers to the words in Search.
    Answer(Box<finder::Answer>),
    /// What the services add to a genre's or a person's page.
    Place(u64, places::More),
    /// The people Search shows before anything is typed.
    Faces(Vec<crate::atlas::Person>),
    /// The details of the title on a television's stage, for one whose entry says little.
    Stage(String, Box<TitleMeta>),
    /// A newer release was found.
    Update(crate::updater::Release),
    /// Install answered (the desktop app quits instead when the helper took over).
    UpdateDone(Result<crate::updater::Outcome, String>),
    /// Its file is here, or why it is not.
    UpdateFetched(Result<crate::updater::Ready, String>),
    /// A `stremio://` or `veylo://` add-on link's manifest, read for the confirmation dialog.
    LinkPreview(String, Result<addons::ManifestPreview, String>),
    /// The add-on from a link was installed (`Ok`) or why not.
    LinkInstalled(String, Result<(), String>),
    /// A title's details; None when nobody could be asked.
    Detail(String, Option<Box<TitleMeta>>),
    /// Pictures for the episodes the catalogue has none for, by their ids.
    Stills(String, std::collections::HashMap<String, String>),
    Scores(String, backend::Scores),
    /// A title's artwork, and whether everybody who has some of it answered.
    Extra(String, Box<Option<backend::Artwork>>, bool),
    Depth(String, Box<Depth>),
    Similar(String, Films),
    /// A title's sources to choose from, and the add-ons that did not answer; None: nobody could
    /// be asked.
    Sources(u64, Option<(Vec<backend::Source>, Vec<String>)>),
    /// Those of the add-ons that have answered, while others have not.
    SourcesSoFar(u64, Vec<backend::Source>),
    /// The source being opened did not play and the title's next one is tried.
    OpeningNext(u64),
    /// The service behind the source chosen has yet to fetch the file: it is asked again.
    StillFetching(u64),
    Playing(u64, Result<(Box<Session>, Launch), Refusal>),
    /// Play found out what a series goes on with: the episode, and its name.
    Chosen(u64, String, String),
    /// There is nothing more of the series to play: every episode that is out was seen.
    NothingNext(u64, Film),
    /// The episodes of a series that was opened before they were known.
    Episodes(String, EpisodeChoices),
    /// The title a link from outside named, or None when nobody knows it.
    Linked(Option<Film>),
    /// The add-ons were asked for their manifests at launch: true when their shelves changed.
    Refreshed(bool),
    /// The theatre's clip can't be played, which says nothing about the title's other clips.
    ClipUnavailable(u64, String),
    Changed(Film, Change, bool),
    Forgotten(bool),
    /// The source chosen for the film being opened (its number): what it says of itself.
    Found(u64, String),
    /// Something to tell the viewer about work done in the background.
    Note(&'static str),
    Providers(u64, Vec<addons::Row>),
    ProvidersChecked(u64, Vec<addons::Row>, String),
    /// The add-on of this link, typed or pasted, was installed (`Ok`), or why it was not.
    Installed(String, Result<(), String>),
    BundleExported(Result<(usize, String), String>),
    BundleImported(Result<(usize, usize), String>),
    DirectoryLoaded(Result<Vec<addons::DirectoryEntry>, String>),
    HistoryExported(Result<String, String>),
    HistoryImported(Result<usize, String>),
    /// A provider was removed (`true`) or updated, whether it worked, and the list afterwards.
    ProviderChanged(bool, bool, u64, Vec<addons::Row>),
    // --- per-episode watched state (see `watched.rs`) ---
    /// The series key, the store's watched episodes, and the ticket `Seen::begin` gave.
    Seen(String, HashSet<String>, watched::Ticket),
    /// Where each episode of the open series stands.
    EpisodeProgress(
        String,
        std::collections::HashMap<String, backend::VideoPlace>,
    ),
    /// Episodes marked in the store: the series key, which, watched or not, whether it
    /// worked, and the write number `Seen::set` gave.
    Marked(String, Vec<String>, bool, bool, u64),
}
/// How the playing session was opened: enough to open it again (Retry) or to open another
/// source of the same video. Kept in memory only; never logged or shown.
#[derive(Clone)]
struct Launch {
    link: Link,
    title: String,
    source: Option<(Film, String)>,
}
/// Why nothing plays, and the last of the title's sources that was tried.
struct Refusal {
    why: String,
    reached: Option<usize>,
}
impl<T: Into<String>> From<T> for Refusal {
    fn from(why: T) -> Self {
        Self {
            why: why.into(),
            reached: None,
        }
    }
}
const STREAMS_ONLY: &str = word!("This source streams only and can\u{2019}t be downloaded.");
/// What an open needs off the UI thread.
struct Opener {
    id: u64,
    ticket: OpenTicket,
    hardware: bool,
    presenter: crate::presenter::VideoPresenter,
    jobs: Jobs,
}
impl Opener {
    /// Opens `launch` at `start`, and with `others` the lineup's next sources when it does not
    /// open. The launch and the lineup handed back name the source that did.
    async fn open(
        self,
        launch: Launch,
        start: f64,
        mut lineup: Lineup,
        others: Option<Effort>,
        failed: &'static str,
    ) -> Msg {
        let id = self.id;
        let opened = tokio::task::spawn_blocking(move || {
            let mut launch = launch;
            let mut tried_others = false;
            let (held, length) = (lineup.held, lineup.length);
            let session = |l: &Launch, source: Option<&backend::Source>, cancel| {
                let opened = Session::open(
                    l.link.clone(),
                    l.title.clone(),
                    l.source.clone(),
                    start,
                    self.hardware,
                    &self.presenter,
                    self.jobs.1.clone(),
                    cancel,
                );
                let mut session = opened?;
                let least = source.map_or(0, backend::notice_below);
                if let Some(notice) = session.notice(least, length) {
                    return Err(notice.into());
                }
                if held {
                    session.hold();
                }
                Ok(session)
            };
            let opened = match others.filter(|_| lineup.sources.current().is_some()) {
                Some(effort) => opening::open_first(
                    &mut lineup.sources,
                    &effort,
                    &self.ticket,
                    |source, cancel| {
                        launch.link = Link::of(source);
                        session(&launch, Some(source), cancel)
                    },
                    Session::audio_tracks,
                    || {
                        tried_others = true;
                        self.jobs.post(Msg::OpeningNext(id));
                    },
                ),
                None => {
                    let source = lineup.sources.current_source();
                    let source = source.filter(|s| s.url == launch.link.url);
                    opening::open_when_ready(
                        &self.ticket,
                        backend::FETCHING_PAUSE,
                        |cancel| session(&launch, source, cancel),
                        || self.jobs.post(Msg::StillFetching(id)),
                    )
                }
            };
            match opened {
                Ok(mut p) => {
                    p.set_lineup(lineup);
                    Ok((Box::new(p), launch))
                }
                Err(e) => Err(Refusal {
                    why: match opening::reason(&e) {
                        _ if tried_others => tr!("None of the sources tried could be opened."),
                        said => said.unwrap_or(failed),
                    }
                    .into(),
                    reached: lineup.sources.current(),
                }),
            }
        })
        .await
        .unwrap_or_else(|_| Err(failed.into()));
        Msg::Playing(id, opened)
    }
}
/// The episode a series goes on with, as far as that can be told.
enum Follows {
    /// This one, and the list it was found in when that is newer than the one there was.
    Video(String, Option<EpisodeChoices>),
    /// Every episode that is out was seen.
    Nothing,
    /// Nobody could be asked for its episodes.
    Unknown,
}
/// What the series `m` goes on with, by the list at hand; what that one does not know is asked of
/// the title's add-on, for another episode may have come out since.
async fn what_follows(m: &Media, at_hand: Option<&EpisodeChoices>) -> Follows {
    use crate::picks_rules::{goes_on, GoesOn};
    let seen = backend::watched_episodes(m).await;
    let now = backend::now_secs();
    let next = |list: &[backend::Episode]| match goes_on(m, list, &seen, now) {
        GoesOn::Resume(video) => Some(video),
        GoesOn::Play { episode, .. } => Some(episode.id.clone()),
        GoesOn::Done | GoesOn::Unknown => None,
    };
    if let Some(video) = next(at_hand.map_or(&[], EpisodeChoices::list)) {
        return Follows::Video(video, None);
    }
    let Ok(meta) = backend::title_meta(m).await else {
        return Follows::Unknown;
    };
    match next(&meta.episodes) {
        Some(video) => {
            let list = EpisodeChoices::new(&meta.episodes, &video);
            Follows::Video(video, Some(list))
        }
        None if meta.episodes.is_empty() => Follows::Unknown,
        None => Follows::Nothing,
    }
}

/// What a download of `video` is called beside its title: which episode it is, or a film's year.
fn download_words(m: &Media, video: &str, page: Option<&TitleMeta>) -> String {
    if !is_episodic(&m.kind) {
        return m.year.clone();
    }
    let listed = page.and_then(|t| t.episodes.iter().find(|e| e.id == video));
    let tag = listed
        .map(backend::Episode::label)
        .or_else(|| backend::episode_label(video));
    match (
        tag,
        listed.map(|e| e.title.trim()).filter(|t| !t.is_empty()),
    ) {
        (Some(tag), Some(title)) => format!("{tag} \u{b7} {title}"),
        (Some(tag), None) => tag,
        (None, _) => m.year.clone(),
    }
}

/// A file as the player opens it: its path, or for one whose name is in no encoding text can hold
/// (an old disk's `caf\xe9.mkv`) the system's own name for the file held open.
fn local_address(path: &std::path::Path) -> Option<String> {
    if let Some(path) = path.to_str() {
        return Some(path.to_owned());
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::IntoRawFd;
        // Held for as long as the app runs: the player may open it again at any time.
        let file = std::fs::File::open(path).ok()?.into_raw_fd();
        Some(format!("/proc/self/fd/{file}"))
    }
    #[cfg(not(target_os = "linux"))]
    None
}

/// One YouTube trailer or clip of a title, as the film page lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TrailerClip {
    /// A well-formed 11-character YouTube video id.
    pub id: String,
    pub name: String,
    /// "Trailer", "Teaser", "Clip", "Featurette"…
    pub kind: String,
}
impl TrailerClip {
    /// The card's picture: YouTube's own frame of the clip.
    pub(crate) fn thumbnail(&self) -> String {
        format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", self.id)
    }
}
/// Where the in-app trailer theatre is: fetching the clip's stream, failed, or playing in the
/// native player (whose Trailers & Clips sheet then switches between the title's clips).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TheatrePhase {
    Loading,
    Failed(String),
    Playing,
}
/// The in-app Trailers / Theatre experience (Flutter's `TheatreScreen`): a title's YouTube
/// trailers and clips, resolved in Rust and played in Veylo's own player.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Theatre {
    /// The film or series the clips belong to.
    pub title: String,
    pub clips: Arc<[TrailerClip]>,
    /// The clip being opened or played.
    pub index: usize,
    pub phase: TheatrePhase,
    /// The clips that would not play so far, while any clip will do (the Trailer button). `None`:
    /// the viewer picked this very clip.
    pub tried: Option<Vec<usize>>,
}
/// How many clips of a title the Trailer button tries before it says that none plays.
const MAX_CLIPS_TRIED: usize = 4;
/// The clip to try once those in `tried` would not play: the next trailer, else the next clip.
fn next_clip_after_failure(clips: &[TrailerClip], tried: &[usize]) -> Option<usize> {
    if tried.len() >= MAX_CLIPS_TRIED {
        return None;
    }
    let left = || (0..clips.len()).filter(|i| !tried.contains(i));
    left()
        .find(|&i| clips[i].kind.eq_ignore_ascii_case("trailer"))
        .or_else(|| left().next())
}
impl Theatre {
    /// `None` without clips; an index past the end opens the first clip.
    pub(crate) fn new(title: String, clips: Vec<TrailerClip>, index: usize) -> Option<Self> {
        let clips: Vec<TrailerClip> = clips
            .into_iter()
            .filter(|c| crate::youtube::clip_link(&c.id).is_some())
            .collect();
        if clips.is_empty() {
            return None;
        }
        let index = if index < clips.len() { index } else { 0 };
        Some(Self {
            title,
            clips: clips.into(),
            index,
            phase: TheatrePhase::Loading,
            tried: None,
        })
    }
    /// The clip on the card would not play: the next one to try, if any clip will do.
    fn after_failure(&mut self) -> Option<usize> {
        let tried = self.tried.as_mut()?;
        tried.push(self.index);
        let next = next_clip_after_failure(&self.clips, tried);
        if next.is_none() {
            // None of them played: the card is about the title's trailer again.
            self.index = tried[0];
        }
        next
    }
    pub(crate) fn clip(&self) -> &TrailerClip {
        &self.clips[self.index]
    }
    /// "Dune · Official Trailer": what the player's title line says.
    pub(crate) fn clip_title(&self) -> String {
        let c = self.clip();
        let name = if c.name.trim().is_empty() {
            c.kind.trim()
        } else {
            c.name.trim()
        };
        let name = if name.is_empty() {
            tr!("Trailer")
        } else {
            name
        };
        if self.title.trim().is_empty() {
            name.to_owned()
        } else {
            format!("{} · {name}", self.title.trim())
        }
    }
    /// The player's Trailers & Clips list: every clip, the current one marked.
    pub(crate) fn lineup_clips(&self) -> ClipChoices {
        let list: Vec<backend::Trailer> = self
            .clips
            .iter()
            .map(|c| backend::Trailer {
                youtube: Some(c.id.clone()),
                url: crate::youtube::clip_link(&c.id),
            })
            .collect();
        let current = crate::youtube::clip_link(&self.clip().id);
        ClipChoices::new(&list, current.as_deref())
    }
    /// Which clip a link from the player's clip list stands for.
    pub(crate) fn index_of_link(&self, link: &str) -> Option<usize> {
        let id = crate::youtube::clip_id(link)?;
        self.clips.iter().position(|c| c.id == id)
    }
    /// The loading card and the error card show while the player is not up.
    pub(crate) fn overlay(&self) -> bool {
        self.phase != TheatrePhase::Playing
    }
}
/// What the theatre says when a clip could not be resolved (YouTube's reason stays verbatim).
fn trailer_error(e: &anyhow::Error) -> String {
    let reason = backend::redact_diagnostic(&e.to_string());
    tr!("This trailer could not be loaded. {reason}")
}
/// Slower, details-only facts from the keyless sources (Wikidata and friends).
#[derive(Default, Clone)]
pub(crate) struct Depth {
    pub scores: backend::Scores,
    /// Position in today's popularity chart, when the title is on it.
    pub rank: Option<u64>,
    /// Production companies with a logo picture.
    pub studios: Vec<backend::Studio>,
    /// The franchise or collection the film belongs to, in release order.
    pub collection: Option<(String, Films)>,
    /// Series broadcast status ("Ended", "Running", ...), from TVmaze.
    pub series_status: Option<String>,
    /// Wikidata's credits (music, cinematography, studios, certificate, language),
    /// folded into the film's artwork when they arrive.
    wiki: Option<backend::Artwork>,
}
/// Everything the free sources know about one film beyond its catalog entry.
#[derive(Default)]
pub(crate) struct Extra {
    /// The critics' scores, and whether they were asked for (a card in Picks shows only these of
    /// all that `depth` holds).
    pub scores: Option<backend::Scores>,
    scored: bool,
    /// Logo, tagline, cast portraits, crew, certificate, trailers, stills. `None` until it
    /// arrives; `Some(None)` when no source knows the title.
    /// Shared, so a frame that draws the film page borrows it instead of copying it.
    pub art: Option<Option<Arc<backend::Artwork>>>,
    pub depth: Option<Arc<Depth>>,
    deep: bool,
    /// When an answer came that somebody was missing from: it is asked for again after a while.
    part: Option<Instant>,
}
/// How long an answer that lacks something is good for: a service that was down, a set whose
/// network was still coming up, is no reason to go without a logo until the app ends.
const ASK_AGAIN: Duration = Duration::from_secs(90);
impl Extra {
    fn due(&self, now: Instant) -> bool {
        (self.part).is_some_and(|at| now.duration_since(at) >= ASK_AGAIN)
    }
    /// The artwork sources answered: what they lack this time and had before stays, and so does
    /// what the slower ones have added since.
    fn take(&mut self, art: Option<backend::Artwork>) {
        let had = self.art.take().flatten();
        let art = match (art, had) {
            (Some(new), Some(had)) => Some(backend::with_extras(new, Arc::unwrap_or_clone(had))),
            (new, had) => new.or(had.map(Arc::unwrap_or_clone)),
        };
        self.art = Some(art.map(Arc::new));
    }
}
/// How long after the `n`th time in vain the details of the title on the page are asked for again.
fn ask_again_in(n: u32) -> Duration {
    Duration::from_secs(60.min(6 << n.min(4)))
}
/// What a full artwork cache keeps: the film on the page, and answers still on their way
/// (dropping those would only ask for the same thing again next frame).
fn extra_kept(key: &str, e: &Extra, page: Option<&str>) -> bool {
    Some(key) == page || e.art.is_none()
}
/// [`Media::key`] written into `buf`: the same text, without a new allocation for each
/// lookup (the stage and the film page look films up on every frame they draw).
fn film_key<'a>(buf: &'a mut String, m: &Media) -> &'a str {
    use std::fmt::Write;
    buf.clear();
    let _ = write!(buf, "{}|{}|{}", m.kind, m.id, m.addon_url);
    buf
}
/// Home's place for the "From the archive" shelf, after the catalogues' (at most 16).
const ARCHIVE_ROW: usize = 90;
/// One ranking of `rec` (what the store suggests) and `pool` (what the shelves show) by the taste:
/// the one in use, else as it was written down. No model runs here.
async fn ranked_picks(
    library: Films,
    rec: Films,
    pool: Films,
    taste: Option<brain::Brain>,
    session: u64,
) -> Option<(Films, brain::Brain)> {
    let taste = tokio::task::spawn_blocking(move || {
        let mut taste = taste.unwrap_or_else(|| brain::load(session));
        taste.refresh_anchors();
        taste
    });
    let mut taste = taste.await.ok()?;
    if let Some(space) = brain::refresh_space(taste.space.clone(), taste.titles()).await {
        taste.set_space(Some(space));
    }
    let ranked = tokio::task::spawn_blocking(move || {
        let all = library.iter().chain(&rec).chain(&pool);
        taste.refresh_items(all.map(|m| &**m));
        taste.set_facts(brain::facts(library.iter().map(|m| &**m)));
        let done = library.iter().filter(|m| m.liked != 0 || m.watched);
        let mut seen: HashSet<String> = done.map(|m| brain::id(m)).collect();
        let fresh = rec.iter().chain(&pool).filter(|m| m.liked >= 0);
        let fresh: Films = fresh
            .filter(|m| seen.insert(brain::id(m)))
            .cloned()
            .collect();
        let mut ranked = taste.ranked(&fresh);
        ranked.truncate(90);
        for m in &mut ranked {
            if let Some(reason) = taste.home_reason(m) {
                Arc::make_mut(m).reason = reason;
            }
        }
        (ranked, taste)
    });
    ranked.await.ok()
}
fn films(items: Vec<Media>) -> Films {
    items.into_iter().map(Arc::new).collect()
}
/// How long a poster stays under the hand or the remote before its page is fetched ahead:
/// long enough that sweeping across a row asks for nothing.
const DWELL: f64 = 0.35;
/// The poster the viewer is resting on, since when, and whether its page was fetched ahead.
struct Dwell {
    id: Id,
    since: f64,
    fetched: bool,
}
/// One frame of resting on poster `id` at time `now`: `Some(0.)` once, when its page should be
/// fetched ahead; `Some(seconds)` still to wait before then; `None` once it was fetched.
fn dwell_step(slot: &mut Option<Dwell>, id: Id, now: f64) -> Option<f64> {
    let d = match slot {
        Some(d) if d.id == id => d,
        _ => slot.insert(Dwell {
            id,
            since: now,
            fetched: false,
        }),
    };
    if d.fetched {
        return None;
    }
    let left = DWELL - (now - d.since);
    if left > 0. {
        return Some(left);
    }
    d.fetched = true;
    Some(0.)
}
/// What Play on a title page plays, when that is known before the title's details arrive:
/// a film, or the episode a series is under way on.
fn play_video_ahead(f: &Media) -> Option<String> {
    if !is_episodic(&f.kind) {
        return Some(f.id.clone());
    }
    backend::in_progress(f)
        .then(|| f.last_video_id.clone())
        .flatten()
}
/// The app's fonts and style, for a test that draws outside this module.
#[cfg(test)]
pub(crate) fn setup_fonts_for_tests(ctx: &egui::Context) {
    view::setup(ctx);
}
/// Who has answered the words in Search: nothing found is said once everybody has.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Asked {
    catalogs: bool,
    tmdb: bool,
}
impl Asked {
    /// Whether anybody may still bring something to a page with nothing on it. `wider`: TMDB is
    /// asked too.
    fn waits(self, wider: bool, empty: bool) -> bool {
        !self.catalogs || wider && !self.tmdb && empty
    }
}

/// How long after a load nobody answered Home is loaded again.
const NOBODY: Duration = Duration::from_secs(60);
/// Whether Home is to be loaded again behind what it shows: hours old, or never answered by
/// anybody (a set whose network was still coming up).
fn stale(loaded: Option<(Instant, usize)>, now: Instant) -> bool {
    const OLD: Duration = Duration::from_secs(4 * 3600);
    loaded.is_some_and(|(at, live)| {
        now.saturating_duration_since(at) >= if live == 0 { NOBODY } else { OLD }
    })
}

/// Home once every service has answered or failed: an `old` shelf no live one replaced is gone
/// (its catalogue was removed, or is empty now), but one whose service only failed to answer is
/// there again as it was `before`.
fn settle(rows: &mut Rows, old: HashSet<usize>, before: &Rows, failed: &[(usize, String)]) {
    rows.retain(|i, _| !old.contains(i));
    for (i, name) in failed {
        if let Some(was) = before.values().find(|(n, _)| n == name) {
            rows.entry(*i).or_insert_with(|| was.clone());
        }
    }
}

/// How long Picks still waits before it is ranked again, `since` what it is made of last changed;
/// None: until the shelves have settled, or the film is over (each of them asks for a frame).
fn rank_wait(since: Duration, rows_done: bool, busy: bool) -> Option<Duration> {
    /// While shelves are still coming in, one that hangs is not waited for longer than this.
    const LATE: Duration = Duration::from_secs(6);
    let wait = if rows_done {
        Duration::from_millis(330)
    } else {
        LATE
    };
    (!busy).then(|| wait.saturating_sub(since))
}

pub(crate) fn is_episodic(kind: &str) -> bool {
    kind == "series" || kind == "anime"
}

fn same(a: &Media, b: &Media) -> bool {
    a.id == b.id && a.kind == b.kind
}
#[derive(Clone)]
struct Jobs(Sender<Msg>, Context);
impl Jobs {
    fn post(&self, msg: Msg) {
        let _ = self.0.send(msg);
        self.1.request_repaint();
    }
    fn run(&self, f: impl std::future::Future<Output = Msg> + Send + 'static) {
        let j = self.clone();
        backend::runtime()
            .unwrap()
            .spawn(async move { j.post(f.await) });
    }
}
pub struct App {
    /// Draws the video into eframe's GL context (zero-copy through EGL where it can).
    presenter: crate::presenter::VideoPresenter,
    software_ui: bool,
    auto_zoom: f32,
    profile: Option<Vec<u64>>,
    jobs: Jobs,
    rx: Receiver<Msg>,
    art: art::Cache,
    page: Page,
    rows: Rows,
    /// What the viewer kept, liked or watched (its revision moves with every change).
    library: Revised<Films>,
    /// Full viewing history with timestamps (newest first) for Library's "This week" & months.
    viewing_history: Revised<Vec<backend::Seen>>,
    /// The newest library reload asked for: an older one that answers late is dropped.
    library_asked: std::cell::Cell<u64>,
    /// The library reload on show.
    library_applied: u64,
    /// The most recently watched/started title for the top-bar quick-resume pill.
    last_played: Option<Film>,
    /// Narrow Picks to the viewer's Saved titles (from Library's "Pick from Saved" or Picks filter).
    picks_saved_only: bool,
    library_query: String,
    library_order: usize,
    /// Library's lists, kept until what they are made of changes.
    library_lists: Option<Arc<view::collection::LibraryLists>>,
    downloads: view::collection::DownloadsHere,
    search_films: bool,
    search_short: bool,
    catalog_id: u64,
    programme: Option<Arc<view::discovery::Programme>>,
    accent: Color32,
    /// The artwork wash behind the page (see `art::Scene::wash`) and how far it has come up.
    wash: Option<([[u8; 3]; 24], f32)>,
    picks: Films,
    /// Tonight's two-card Picks duel: votes, shortlist, filters, moods and what was passed over.
    duel: view::discovery::Duel,
    /// What the duel shows of the taste, kept from frame to frame.
    reading: view::discovery::Reading,
    /// Learned Picks taste model (kept in sync with votes, moods, and New night).
    brain: Option<brain::Brain>,
    /// Tonight, as the taste's log names it (`brain::new_night`).
    picks_session: u64,
    /// What was said in Picks before the taste had loaded, and on which night.
    untaught: Vec<(u64, brain::Lesson)>,
    /// What Search shows: the index's titles and the catalogs', in one order (see `finder`).
    results: Films,
    /// The catalogs' own answer to `submitted`, and what TMDB knows by those words.
    online: Films,
    wider: Films,
    /// The index's answer to the words typed.
    answer: Arc<finder::Answer>,
    /// People to meet before anything is typed, and the library revision they were chosen for.
    faces: (Option<u64>, Arc<Vec<crate::atlas::Person>>),
    /// A genre's or a person's page, over the section it was opened from.
    place: Option<places::Place>,
    place_id: u64,
    /// The titles' pages Back returns through.
    trail: Vec<places::Step>,
    /// How one page gives way to the next.
    motion: view::Motion,
    /// The dark room, from Play until the film's first picture.
    lights: Option<view::Lights>,
    /// The episodes the series one follows go on with, by series, and the last look for them.
    next_up: std::collections::HashMap<String, going::NextUp>,
    follows: u64,
    /// What the viewer may have slept through of the film on screen.
    slept: Option<recall::Recall>,
    /// The frames on the cards of Continue watching, by title.
    left_at: std::collections::HashMap<String, view::LeftAt>,
    /// The details of the title on a television's stage (see [`App::stage_meta`]).
    staged: (String, Option<Arc<TitleMeta>>),
    /// Shared with the film page's frame (see `view::details`), never copied per frame.
    similar: Arc<Films>,
    detail: Option<Film>,
    jump_episodes: bool,
    meta: Option<Arc<TitleMeta>>,
    /// Scratch for [`film_key`].
    key_buf: String,
    dwell: Option<Dwell>,
    extras: std::collections::HashMap<String, Extra>,
    /// The film whose title slot is on stage, and since when (logo hold).
    titled: Option<(String, Instant)>,
    feature: usize,
    focus: bool,
    query: String,
    vibe: bool,
    searching: bool,
    search_id: u64,
    submitted: String,
    search_job: Option<tokio::task::JoinHandle<()>>,
    /// Live search-as-you-type debounce timer `(typed_at, trimmed_query)`.
    search_debounce: Option<(Instant, String)>,
    /// Add-ons that timed out or failed on the latest search, for the retry banner.
    search_failed_addons: Vec<String>,
    /// Keyboard shortcuts overlay (`?` or top-bar Keyboard orb).
    shortcuts_open: bool,
    /// Words opened in full over the page.
    in_full: Option<view::InFull>,
    /// How much of the window the on-screen keyboard covered last frame.
    keyboard: f32,
    /// A text field had the focus in the frame before.
    typed: bool,
    /// The number of this visit of a title's page: each has its own place on it.
    visit: u64,
    /// The pages' pictures were let go for the film that plays.
    rested: bool,
    /// Available app update from GitHub public releases, and where its pill is.
    update: Option<crate::updater::Release>,
    update_step: crate::updater::Step,
    /// The update that waits until no film is on.
    update_ready: Option<crate::updater::Ready>,
    /// The version that was put in place last time and did not start.
    update_failed: Option<String>,
    /// An add-on link Veylo was opened with, waiting for the viewer to confirm.
    addon_link: Option<view::addon_link::AddonLink>,
    rank_id: u64,
    toast: Option<(Instant, String)>,
    player: Option<Box<Session>>,
    /// How the session on screen was opened.
    launch: Option<Launch>,
    /// Picture levels and caption style, kept from one session to the next.
    look: Appearance,
    /// How loud the player was left, and whether it was muted.
    loudness: Option<(f64, bool)>,
    /// The in-app trailer theatre, while a title's trailers are loading, failed or playing.
    theatre: Option<Theatre>,
    opening: bool,
    /// What Play chose did not open: the title's next source is being tried.
    opening_next: bool,
    play_job: Option<tokio::task::JoinHandle<()>>,
    /// Ends the open under way: aborting `play_job` does not stop the thread it waits for.
    open_ticket: OpenTicket,
    source_id: u64,
    sources: Option<(String, Option<Vec<backend::Source>>)>,
    /// Some add-ons have yet to answer.
    more_sources: bool,
    /// Who did not answer when those were asked for (none named: nobody could be asked).
    silent: Option<Vec<String>>,
    play_id: u64,
    hardware: bool,
    link: String,
    providers: Vec<addons::Row>,
    directory_entries: Vec<addons::DirectoryEntry>,
    path: String,
    history: backend::History,
    /// The ranking under way, and whether another was asked for meanwhile.
    ranking: Option<tokio::task::JoinHandle<()>>,
    rank_again: bool,
    /// What the last one still does behind the screen (see `rank`).
    warming: Option<tokio::task::JoinHandle<()>>,
    /// The titles a change of which is being stored, and what else was asked of them meanwhile.
    pending: std::collections::HashMap<String, std::collections::VecDeque<Change>>,
    filter: usize,
    channel: Option<usize>,
    reduce_motion: bool,
    revealed: Option<(TextureId, Instant)>,
    lookup: std::collections::HashMap<String, std::collections::HashMap<String, Film>>,
    rank_at: Option<Instant>,
    loading_since: Instant,
    /// Home: shelves still showing what the last launch saved (or the load before this one), live
    /// shelves that arrived in this load, whether all of them have answered, and whether a live
    /// Home has loaded since launch.
    saved_rows: HashSet<usize>,
    live_rows: usize,
    /// What Home showed when this load began, and the shelves whose service did not answer it.
    before: Rows,
    failed_rows: Vec<(usize, String)>,
    /// The Home load under way (aborted when another replaces it).
    shelf_load: Option<tokio::task::JoinHandle<()>>,
    rows_done: bool,
    home_loaded: bool,
    selection: Option<Film>,
    anchor: Option<Film>,
    /// Watched episodes of the series on the page.
    seen: watched::Seen,
    /// The series marked as watched with one press in this run, and what of them had been before.
    marked_whole: std::collections::HashMap<String, HashSet<String>>,
    /// Where each episode of the open series stands.
    episode_progress: (
        String,
        std::collections::HashMap<String, backend::VideoPlace>,
    ),
    /// The episodes that came for a video before its player did.
    late_episodes: Option<(String, EpisodeChoices)>,
    /// How often the details of the title on the page were asked for in vain.
    unanswered: u32,
    /// The last load of the shelves: when it was over, and how many of them answered.
    loaded: Option<(Instant, usize)>,
    /// The add-ons were asked for their manifests once in this launch.
    asked_addons: bool,
    /// Who has answered the search on its way.
    asked: Asked,
    /// Account & Sync state (Google Sign-In, QR phone-link, E2EE recovery key).
    account: crate::account::AccountState,
    /// Touch scrolling on the pages (see `touch`).
    touch: crate::touch::TouchScroller,
    /// Mouse wheel and trackpad scrolling on the pages (see `wheel`).
    wheel: crate::wheel::WheelScroller,
    /// The television's Channels screen, spine and pointer mode.
    tv: view::Tv,
    /// The language the kept words (shelves, facts, counts) were made in.
    spoken: crate::lang::Lang,
}
impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        presenter: crate::presenter::VideoPresenter,
    ) -> Self {
        #[cfg(any(windows, target_os = "linux"))]
        crate::instance::open();
        view::setup(&cc.egui_ctx);
        let (tx, rx) = crossbeam_channel::unbounded();
        let jobs = Jobs(tx, cc.egui_ctx.clone());
        #[cfg(target_os = "android")]
        {
            crate::video_layer_android::init(&cc.egui_ctx);
            crate::android::wake_on_links(&cc.egui_ctx);
            crate::player::apply_video_output(&backend::load_settings().video_output);
        }
        let mut a = Self {
            // Review captures on a software rasterizer still want the full lighting.
            software_ui: presenter.is_software_gl() && std::env::var_os("VEYLO_EFFECTS").is_none(),
            auto_zoom: 1.,
            profile: crate::profile_enabled().then(|| {
                eprintln!("{}", presenter.profile_line());
                Vec::with_capacity(60)
            }),
            presenter,
            jobs,
            rx,
            art: Default::default(),
            page: Page::Home,
            rows: Default::default(),
            library: Default::default(),
            viewing_history: Default::default(),
            library_asked: std::cell::Cell::new(0),
            library_applied: 0,
            last_played: None,
            picks_saved_only: false,
            library_query: String::new(),
            library_order: backend::shared_settings().library_order,
            library_lists: None,
            downloads: Default::default(),
            search_films: false,
            search_short: false,
            catalog_id: 0,
            programme: None,
            accent: crate::light::LAMP,
            wash: None,
            picks: vec![],
            duel: Default::default(),
            reading: Default::default(),
            brain: None,
            picks_session: brain::new_night(),
            untaught: vec![],
            results: vec![],
            online: vec![],
            wider: vec![],
            answer: Default::default(),
            faces: Default::default(),
            place: None,
            place_id: 0,
            trail: vec![],
            motion: Default::default(),
            lights: None,
            next_up: Default::default(),
            follows: 0,
            slept: None,
            left_at: std::collections::HashMap::new(),
            staged: Default::default(),
            similar: Default::default(),
            detail: None,
            jump_episodes: false,
            meta: None,
            key_buf: String::new(),
            dwell: None,
            extras: Default::default(),
            titled: None,
            feature: 0,
            focus: false,
            query: String::new(),
            vibe: false,
            searching: false,
            search_id: 0,
            submitted: String::new(),
            search_job: None,
            search_debounce: None,
            search_failed_addons: vec![],
            shortcuts_open: false,
            in_full: None,
            keyboard: 0.,
            typed: false,
            visit: 0,
            rested: false,
            update: None,
            update_step: crate::updater::Step::Offer,
            update_ready: None,
            update_failed: crate::updater::came_back(),
            addon_link: None,
            rank_id: 0,
            toast: None,
            player: None,
            launch: None,
            look: Appearance::from_settings(&backend::load_settings()),
            loudness: None,
            theatre: None,
            opening: false,
            opening_next: false,
            play_job: None,
            open_ticket: OpenTicket::default(),
            source_id: 0,
            sources: None,
            more_sources: false,
            silent: None,
            play_id: 0,
            hardware: backend::load_settings().hwdec_mode != "no",
            link: String::new(),
            providers: vec![],
            directory_entries: vec![],
            path: String::new(),
            history: backend::load_history(),
            ranking: None,
            rank_again: false,
            warming: None,
            pending: Default::default(),
            filter: 0,
            channel: None,
            reduce_motion: std::env::var_os("VEYLO_REDUCE_MOTION").is_some()
                || std::fs::read(backend::backend_data_dir().join("reduce-motion"))
                    .is_ok_and(|v| v == b"1"),
            revealed: None,
            lookup: Default::default(),
            rank_at: None,
            loading_since: Instant::now(),
            saved_rows: HashSet::new(),
            live_rows: 0,
            before: Rows::new(),
            failed_rows: vec![],
            shelf_load: None,
            rows_done: false,
            home_loaded: false,
            selection: None,
            anchor: None,
            seen: Default::default(),
            marked_whole: Default::default(),
            episode_progress: (String::new(), Default::default()),
            late_episodes: None,
            unanswered: 0,
            loaded: None,
            asked_addons: false,
            asked: Asked::default(),
            account: crate::account::AccountState::new(&cc.egui_ctx),
            touch: Default::default(),
            wheel: Default::default(),
            tv: Default::default(),
            spoken: crate::lang::current(),
        };
        // (Any name a file may have, in whatever encoding.)
        if let Some(path) = std::env::args_os()
            .nth(1)
            .map(std::path::PathBuf::from)
            .filter(|path| path.is_file())
        {
            a.local(&path);
        }
        backend::resume_downloads();
        backend::learn_decoders();
        a.refresh();
        a.take_link();
        // The search index is made ready once Home has had the processor to itself.
        if let Ok(runtime) = backend::runtime() {
            runtime.spawn(async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                let _ = tokio::task::spawn_blocking(crate::atlas::warm).await;
            });
        }
        // Only a release build installed the way releases install looks for updates: a build run
        // from its build folder never offers to replace itself (`updater::enabled`). A development build can show the pill's
        // states for a look (`VEYLO_UPDATE_PREVIEW=offer|working|permission|failed`); that
        // release has no file or checksum, so Update fails closed without fetching anything.
        let preview = std::env::var("VEYLO_UPDATE_PREVIEW")
            .ok()
            .and_then(|s| crate::updater::Step::preview(&s))
            .filter(|_| !crate::updater::enabled());
        if let Some(step) = preview {
            a.update = Some(crate::updater::Release::preview("9.9.9"));
            a.update_step = step;
            a.tell_update();
        } else if crate::updater::enabled() {
            let jobs = a.jobs.clone();
            if let Ok(runtime) = backend::runtime() {
                runtime.spawn(crate::updater::watch(move |release| {
                    jobs.post(Msg::Update(release))
                }));
            }
        }
        a
    }
    /// The link Veylo was opened with, or that reached it while it runs; not over another one that
    /// is still being asked about.
    fn take_link(&mut self) {
        if self.addon_link.is_none() {
            if let Some(link) = crate::take_launch_link() {
                self.follow_link(link);
            }
        }
    }
    /// What a link from outside asks for.
    fn follow_link(&mut self, link: addons::Link) {
        match link {
            addons::Link::Addon(url) => {
                self.addon_link = Some(view::addon_link::AddonLink::new(url));
            }
            addons::Link::Title(kind, id) => self.jobs.run(async move {
                Msg::Linked(backend::title_by_id(&kind, &id).await.map(Arc::new))
            }),
            addons::Link::Search(words) => {
                self.nav(Page::Search);
                self.query = words;
                self.search();
            }
        }
    }
    /// Home is old, or nobody answered when it was loaded: its shelves are asked for again behind
    /// the ones on show. What the viewer chose on them (a mood, the film on the stage) stays.
    fn freshen(&mut self) {
        let away = self.player.is_some() || self.opening || self.shelf_load_runs();
        if !away && stale(self.loaded, Instant::now()) {
            self.loaded = None;
            self.load_shelves();
            self.reload_library();
        }
    }
    fn shelf_load_runs(&self) -> bool {
        !self.rows_done
    }
    fn refresh(&mut self) {
        self.channel = None;
        self.programme = None;
        self.selection = None;
        self.picks.clear();
        // (The same night: what was said and kept in Picks stays.)
        self.feature = 0;
        self.drop_ranking();
        self.load_shelves();
        self.reload_library();
    }
    /// Asks for every shelf of Home.
    fn load_shelves(&mut self) {
        self.loading_since = Instant::now();
        self.catalog_id += 1;
        let generation = self.catalog_id;
        // The shelves on show stay until this load replaces them (each as it answers, the rest
        // when every catalogue has: see `RowsDone`), so Home does not go blank on a provider
        // change or an account sync.
        self.saved_rows = self.rows.keys().copied().collect();
        self.before = self.rows.clone();
        self.failed_rows.clear();
        self.live_rows = 0;
        self.rows_done = false;
        // Until a live Home has loaded (an account sync can start a second load at launch), the
        // shelves the last launch saved show straight away.
        if !self.home_loaded {
            self.jobs.run(async move {
                let rows = tokio::task::spawn_blocking(backend::saved_home_rows)
                    .await
                    .unwrap_or_default();
                let rows = rows
                    .into_iter()
                    .map(|(i, name, items)| (i, name, films(items)))
                    .collect();
                Msg::SavedRows(generation, rows)
            });
        }
        self.jobs
            .run(async move { Msg::Providers(generation, addons::overview().await.addons) });
        let jobs = self.jobs.clone();
        // The load this one replaces stops asking: its answers would be dropped anyway.
        if let Some(task) = self.shelf_load.take() {
            task.abort();
        }
        self.shelf_load = Some(backend::runtime().unwrap().spawn(async move {
            let mut shelves = tokio::task::JoinSet::new();
            let j = jobs.clone();
            shelves.spawn(async move {
                let mut list = backend::discover_candidates(
                    vec![],
                    Some("movie".into()),
                    Style::Both,
                    Some(1940),
                    Some(1999),
                    vec![1, 2],
                )
                .await;
                list.retain(|m| m.first_year().is_some_and(|y| y < 2000));
                list.truncate(48);
                j.post(Msg::Row(
                    generation,
                    ARCHIVE_ROW,
                    word!("From the archive").into(),
                    films(list),
                ));
            });
            let rows = backend::home_rows().await.unwrap_or_default();
            let cap = Arc::new(tokio::sync::Semaphore::new(4));
            for (i, row) in rows.into_iter().take(16).enumerate() {
                let j = jobs.clone();
                let guard = cap.clone();
                shelves.spawn(async move {
                    let name = row.title.clone();
                    // New digital releases waits for proof that its films are out (`releases`):
                    // it takes no turn from the other shelves.
                    let _permit = if name == backend::NEW_DIGITAL_RELEASES {
                        None
                    } else {
                        let Ok(permit) = guard.acquire().await else {
                            return;
                        };
                        Some(permit)
                    };
                    match backend::catalog(row).await {
                        Ok(mut items) => {
                            items.truncate(50);
                            if !items.is_empty() {
                                j.post(Msg::Row(generation, i, name, films(items)));
                            }
                        }
                        Err(_) => j.post(Msg::RowFailed(generation, i, name)),
                    }
                });
            }
            while shelves.join_next().await.is_some() {}
            jobs.post(Msg::RowsDone(generation));
        }));
    }
    /// The language changed (Settings, or another device through sync): everything kept in words
    /// is made again, and what the sources said in the old one is asked for in the new.
    fn relabel(&mut self) {
        self.programme = None;
        self.library_lists = None;
        self.reading = Default::default();
        self.tv.channels.rebuild();
        self.extras.clear();
        self.answer = Default::default();
        self.staged = Default::default();
        backend::forget_worded();
        self.look_up();
        if let Some(m) = self.detail.clone() {
            self.ask_details(m, Duration::ZERO);
        }
    }
    /// The words typed have their whole answer on the page.
    fn answered_whole(&self) -> bool {
        self.asked.catalogs && self.submitted == self.query.trim()
    }
    /// Asks for the details of `m`, after a while.
    fn ask_details(&self, m: Film, after: Duration) {
        self.jobs.run(async move {
            tokio::time::sleep(after).await;
            Msg::Detail(m.key(), backend::title_meta(&m).await.ok().map(Box::new))
        });
    }
    fn reload_library(&self) {
        let asked = self.library_asked.get() + 1;
        self.library_asked.set(asked);
        self.jobs.run(async move {
            backend::flush_progress().await;
            let read = tokio::join!(backend::library(), backend::viewing_history());
            let (Ok(library), Ok(mut history)) = read else {
                return Msg::Library(asked, None);
            };
            let library = films(library);
            // One copy of each title is held, the library's: the history says when.
            let kept: std::collections::HashMap<_, _> = library
                .iter()
                .map(|m| ((m.kind.as_str(), m.id.as_str()), m))
                .collect();
            for s in &mut history {
                let own = kept.get(&(s.media.kind.as_str(), s.media.id.as_str()));
                if let Some(own) = own.copied().cloned() {
                    s.media = own;
                }
            }
            // (Marking something watched is not playing it.)
            let last = history.iter().filter(|s| s.played > 0);
            let last_played = last.max_by_key(|s| s.played).map(|s| s.media.clone());
            Msg::Library(asked, Some((library, history, last_played)))
        });
    }
    /// A library reload asked for earlier is still out.
    fn library_loading(&self) -> bool {
        self.library_asked.get() > self.library_applied
    }
    fn reload_providers(&self) {
        let generation = self.catalog_id;
        self.jobs
            .run(async move { Msg::Providers(generation, addons::overview().await.addons) });
    }
    /// The ranking under way, and what the last one still does, are of use to nobody any more.
    fn drop_ranking(&mut self) {
        self.rank_id += 1;
        for task in [self.ranking.take(), self.warming.take()]
            .into_iter()
            .flatten()
        {
            task.abort();
        }
        self.rank_at = None;
        self.rank_again = false;
    }
    /// Ranks Picks anew. One ranking at a time: what is asked for meanwhile comes right after it,
    /// for a ranking under way cannot be stopped, only left to work for nobody.
    fn rank(&mut self) {
        if self.ranking.is_some() {
            self.rank_again = true;
            return;
        }
        if let Some(task) = self.warming.take() {
            task.abort();
        }
        self.rank_id += 1;
        let id = self.rank_id;
        let library: Films = self.library.iter().cloned().collect();
        let pool: Films = self
            .rows
            .values()
            .flat_map(|(_, list)| list.iter().take(32).cloned())
            .collect();
        let (session, taste) = (self.picks_session, self.brain.clone());
        let jobs = self.jobs.clone();
        self.ranking = Some(backend::runtime().unwrap().spawn(async move {
            let rec = films(backend::picks().await.map(|p| p.items).unwrap_or_default());
            let made =
                ranked_picks(library.clone(), rec.clone(), pool.clone(), taste, session).await;
            let known = made
                .as_ref()
                .map(|(_, taste)| (taste.space.clone(), taste.titles()));
            jobs.post(Msg::Picks(id, made.map(Box::new)));
            // The model reads behind the screen (see `picks_ai::warm`), first what the taste is
            // made of and the top of each shelf: with those read the ranking is worth making
            // again. A title without an embedding follows no mood; what else is read counts from
            // the next vote, mood or ranking on, and the films on screen stay where they are.
            let tv = crate::is_tv();
            let says = |m: &&Film| brain::says(m);
            if tv && !library.iter().any(|m| brain::says(m)) {
                return;
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
            let first = library.iter().filter(says).take(16);
            let first: Films = first.chain(pool.iter().take(32)).cloned().collect();
            if crate::picks_ai::warm(first, 48).await > 0 {
                jobs.post(Msg::PicksRead(id));
                return;
            }
            // (A television has no moods to tap.)
            if !tv {
                crate::picks_ai::warm_moods().await;
            }
            let kept = library.iter().filter(says);
            let rest: Films = kept.chain(&rec).chain(&pool).cloned().collect();
            crate::picks_ai::warm(rest, if tv { 32 } else { 240 }).await;
            // Moods need a projection fitted to all that: at once where there are moods to tap,
            // else at the next ranking.
            if let Some((space, titles)) = known.filter(|_| !tv) {
                if let Some(space) = brain::refresh_space(space, titles).await {
                    jobs.post(Msg::PicksSpace(id, Box::new(space)));
                }
            }
        }));
    }
    /// Tell the taste something said in Picks. Before it has loaded, the word is kept for it
    /// (see `Msg::Picks`). The pool is ranked again, so what was said shows in the next films.
    fn teach(&mut self, lesson: brain::Lesson) {
        match self.brain.as_mut() {
            Some(b) => {
                let event = b.take(&lesson);
                brain::persist(b, &event);
            }
            None => self.untaught.push((self.picks_session, lesson)),
        }
        self.programme = None;
    }
    fn notify(&mut self, text: impl Into<String>) {
        self.toast = Some((Instant::now(), text.into()));
    }
    fn has_addon_updates(&self) -> bool {
        self.providers.iter().any(|r| r.update.is_some())
    }
    /// Nothing is synced until this is settled: the key is missing, or whose library is here is
    /// still to be said.
    fn has_account_attention(&self) -> bool {
        self.account.snap.key_needed || self.account.snap.library_question
    }
    fn has_app_update(&self) -> bool {
        self.update.is_some()
    }
    /// Android hands three things over through the activity: an add-on link that reaches the
    /// running app, a file that was picked, and an installer that refused an update after the
    /// hand-off. Asked when the
    /// window regains focus (back from the installer or a browser) and every few seconds of frames.
    #[cfg(target_os = "android")]
    fn poll_android(&mut self, ctx: &Context) {
        static LAST: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
        let focused = ctx.input(|i| {
            i.events
                .iter()
                .any(|e| matches!(e, Event::WindowFocused(true)))
        });
        let Ok(mut last) = LAST.lock() else { return };
        let link = crate::android::link_arrived();
        if !focused && !link && last.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
            return;
        }
        *last = Some(Instant::now());
        drop(last);
        self.take_link();
        if let Some(path) = crate::android::picked_file() {
            self.import_history(path);
        }
        // Test builds only: `veylo://debug-play?url=...` opens one stream in the player.
        if let Some(target) = crate::video_layer_android::take_debug_play() {
            self.open_video(target, "Test clip".into());
        }
        use crate::updater::Step;
        if self.update.is_some() && matches!(self.update_step, Step::Working | Step::Later) {
            if let Some(end) = crate::android::update_error() {
                self.update_step = end.map_or(Step::Offer, Step::Failed);
            }
        }
    }
    /// A television has no update pill (its buttons would be out of the remote's reach): it is
    /// told once where the update is, and Settings wears a dot.
    fn tell_update(&mut self) {
        if let Some(release) = self.update.as_ref().filter(|_| crate::is_tv()) {
            let line = tr!(
                "Veylo {} is available in Settings, Privacy & About",
                release.version
            );
            self.notify(line);
        }
    }
    /// Update pressed (the pill, or Settings): download, verify and install the offered release.
    fn start_update(&mut self) {
        let Some(release) = self.update.clone() else {
            return;
        };
        if self.update_step == crate::updater::Step::Working || cfg!(feature = "webos") {
            return;
        }
        if let Some(ready) = self.update_ready.take() {
            return self.apply_update(ready);
        }
        self.update_step = crate::updater::Step::Working;
        self.jobs.run(async move {
            let fetched = crate::updater::fetch(release).await;
            Msg::UpdateFetched(fetched.map_err(|e| backend::redact_diagnostic(&e.to_string())))
        });
    }
    /// The update is here. It closes Veylo (or covers it with the installer's question), so one that
    /// comes during a film waits: until its button is pressed, or Veylo is closed.
    fn update_fetched(&mut self, fetched: Result<crate::updater::Ready, String>) {
        match fetched {
            Ok(ready) if self.player.is_some() || self.opening => {
                self.update_step = crate::updater::Step::Ready;
                self.update_ready = Some(ready);
            }
            Ok(ready) => self.apply_update(ready),
            Err(why) => self.update_step = crate::updater::Step::Failed(why),
        }
    }
    fn apply_update(&mut self, ready: crate::updater::Ready) {
        self.update_step = crate::updater::Step::Working;
        self.jobs.run(async move {
            let applied = crate::updater::apply(ready).await;
            Msg::UpdateDone(applied.map_err(|e| backend::redact_diagnostic(&e.to_string())))
        });
    }
    fn has_settings_dot(&self) -> bool {
        self.has_addon_updates() || self.has_account_attention() || self.has_app_update()
    }
    fn search(&mut self) {
        self.search_inner(true);
    }
    fn search_inner(&mut self, record_history: bool) {
        self.search_debounce = None;
        if let Some(old) = self.search_job.take() {
            old.abort();
        }
        self.search_id += 1;
        let id = self.search_id;
        let query = self.query.trim().to_owned();
        if query.is_empty() {
            self.submitted.clear();
            self.forget_answers();
            self.searching = false;
            return;
        }
        self.look_up();
        self.asked = Asked::default();
        // One letter names nothing, and on a television each letter is a pause in the typing: the
        // index inside the app has an answer to it, the add-ons are not asked.
        if query.chars().count() < 2 && !self.vibe {
            self.submitted = query;
            self.asked.catalogs = true;
            self.searching = false;
            return;
        }
        // Keep stale results visible (dimmed) while refining a live query; only replace
        // them when the new answer lands.
        self.searching = true;
        if record_history {
            backend::remember_query(&mut self.history, &query, self.vibe);
        }
        let vibe = self.vibe;
        // (Worked out with the index's answer to these words, when that one is here.)
        let beyond = self.beyond(&query);
        let jobs = self.jobs.clone();
        self.search_job = Some(backend::runtime().unwrap().spawn(async move {
            let mut wider = false;
            let result = if vibe {
                // The model on this device reads English: a prompt of ours goes to it in English.
                backend::semantic_search(crate::lang::english(&query).to_owned())
                    .await
                    .map(|list| (list, Vec::new()))
            } else {
                let beyond = match beyond {
                    Some(known) => known,
                    None => {
                        let words = query.clone();
                        tokio::task::spawn_blocking(move || finder::Beyond::typed(&words))
                            .await
                            .unwrap_or_default()
                    }
                };
                wider = beyond.unsure;
                // Slower than the catalogs, so their answer does not wait for it; given up with
                // this search, as everything in here is.
                let mut beside = tokio::task::JoinSet::new();
                if wider {
                    let (jobs, words) = (jobs.clone(), query.clone());
                    beside.spawn(async move {
                        let more = films(backend::tmdb_search(words).await);
                        jobs.post(Msg::Wider(id, more));
                    });
                }
                let ranked = {
                    let query = query.clone();
                    move |results| -> Films {
                        let ranked = backend::rank_search_results(&query, results);
                        ranked.into_iter().map(|(_, m)| Arc::new(m)).collect()
                    }
                };
                // Each add-on's titles are shown as they come.
                let so_far = || {
                    let (jobs, ranked) = (jobs.clone(), ranked.clone());
                    move |some: backend::SearchOutcome| {
                        jobs.post(Msg::SoFar(id, ranked(some.results)));
                    }
                };
                let mut answer = backend::search(query.clone(), so_far()).await;
                // A misspelt name means nothing to a catalog: it is asked for the right one.
                if let Some(read) = beyond.read_as {
                    if answer.as_ref().is_ok_and(|a| a.results.is_empty()) {
                        answer = backend::search(read, so_far()).await;
                    }
                }
                let answer = answer.map(|r| (ranked(r.results), r.failed));
                jobs.post(Msg::Results(id, answer.map_err(|_| ()), wider));
                while beside.join_next().await.is_some() {}
                return;
            };
            jobs.post(Msg::Results(id, result.map_err(|_| ()), wider));
        }));
    }
    fn open(&mut self, m: Film) {
        self.settle_page();
        self.visit += 1;
        if self.page == Page::Search {
            self.keep_words();
            backend::remember_item(&mut self.history, &m);
        }
        self.sources = None;
        self.meta = None;
        self.episode_progress = (String::new(), Default::default());
        self.similar = Default::default();
        self.detail = Some(m.clone());
        self.jump_episodes = false;
        self.unanswered = 0;
        self.load_seen();
        // With browsing prefetch on (Settings), the add-ons are asked for what Play would play
        // now, so Play joins a list already on its way.
        if let Some(video) = play_video_ahead(&self.known(&m)) {
            backend::prefetch_sources(&m.kind, &video);
        }
        if let Ok(rt) = backend::runtime() {
            let film = m.clone();
            rt.spawn(async move { backend::learn_localized_titles(&film).await });
        }
        self.ask_details(m.clone(), Duration::ZERO);
        // (What was disliked is known here: the store is not read through for it.)
        let disliked = backend::disliked_among(self.library.iter().map(|m| &**m));
        self.jobs.run(async move {
            Msg::Similar(m.key(), films(backend::similar_titles(&m, &disliked).await))
        });
    }
    /// Call each frame a poster is under the hand or the remote: once it has rested there for
    /// [`DWELL`], its page's details and artwork are fetched ahead, so opening it paints at once.
    fn dwell(&mut self, ctx: &Context, m: &Film) {
        let id = Id::unique(film_key(&mut self.key_buf, m));
        match dwell_step(&mut self.dwell, id, ctx.input(|i| i.time)) {
            Some(0.) => backend::prefetch_title(m),
            Some(left) => ctx.request_repaint_after(Duration::from_secs_f64(left)),
            None => {}
        }
    }
    /// The details of the title on a television's stage, when its entry says little about it (one
    /// of the index's own): asked for once the remote has come to rest on it.
    fn stage_meta(&mut self, m: &Film) -> Option<Arc<TitleMeta>> {
        if !m.description.is_empty() {
            return None;
        }
        if self.staged.0 != film_key(&mut self.key_buf, m) {
            let kept = backend::cached_title_meta(m).map(Arc::new);
            self.staged = (m.key(), kept.clone());
            if kept.is_none() {
                let (jobs, m) = (self.jobs.clone(), m.clone());
                if let Ok(runtime) = backend::runtime() {
                    runtime.spawn(async move {
                        // (Nobody there: once or twice more, for a set that is just waking up.)
                        for pause in [0, 4, 20] {
                            tokio::time::sleep(Duration::from_secs(pause)).await;
                            if let Ok(meta) = backend::title_meta(&m).await {
                                return jobs.post(Msg::Stage(m.key(), Box::new(meta)));
                            }
                        }
                    });
                }
            }
        }
        self.staged.1.clone()
    }
    /// Free keyless artwork and credits for a film (BetterPosters, TVmaze, ElfHosted's TMDB
    /// mirror), fetched once and shared by the feature stage and the film page. Returns
    /// `None` while the first answer is on its way.
    fn extra(&mut self, m: &Film) -> Option<&backend::Artwork> {
        self.extra_shared(m);
        self.extras
            .get(film_key(&mut self.key_buf, m))?
            .art
            .as_ref()?
            .as_deref()
    }
    /// [`App::extra`], as a handle the caller can keep while it draws with `&mut self`.
    fn extra_shared(&mut self, m: &Film) -> Option<Arc<backend::Artwork>> {
        if let Some(e) = self.extras.get_mut(film_key(&mut self.key_buf, m)) {
            if e.due(Instant::now()) {
                // Somebody was missing: asked again, behind what there is.
                e.part = None;
                let n = m.clone();
                self.jobs.run(async move {
                    let (art, whole) = backend::title_artwork_fast(&n).await;
                    Msg::Extra(n.key(), Box::new(art), whole)
                });
            }
            return e.art.clone().flatten();
        }
        // A long browsing session should not grow without bound.
        if self.extras.len() > 240 {
            let keep = self.detail.as_ref().map(|d| d.key());
            self.extras.retain(|k, e| extra_kept(k, e, keep.as_deref()));
        }
        let key = m.key();
        self.extras.insert(key.clone(), Extra::default());
        let n = m.clone();
        self.jobs.run(async move {
            let (art, whole) = backend::title_artwork_fast(&n).await;
            Msg::Extra(key, Box::new(art), whole)
        });
        None
    }
    /// True once the artwork sources have answered for this film, found or not.
    fn extra_settled(&mut self, m: &Film) -> bool {
        self.extras
            .get(film_key(&mut self.key_buf, m))
            .is_some_and(|e| e.art.is_some())
    }
    /// Critics' scores, chart rank, studio logos and the collection: details page only.
    fn depth(&mut self, m: &Film) -> Option<&Depth> {
        self.depth_shared(m);
        self.extras
            .get(film_key(&mut self.key_buf, m))?
            .depth
            .as_deref()
    }
    /// [`App::depth`], as a handle the caller can keep while it draws with `&mut self`.
    fn depth_shared(&mut self, m: &Film) -> Option<Arc<Depth>> {
        self.extra_shared(m);
        // `extra_shared` made the entry, so a frame finds it without building a key.
        let entry = self.extras.get_mut(film_key(&mut self.key_buf, m))?;
        if !entry.deep {
            // Studios come with the artwork, so wait for it before asking for their logos.
            if let Some(art) = &entry.art {
                entry.deep = true;
                let key = m.key();
                let mut studios = art.as_ref().map(|a| a.studios.clone()).unwrap_or_default();
                let n = m.clone();
                self.jobs.run(async move {
                    let (scores, rank, wiki, collection, series, series_status) = tokio::join!(
                        backend::review_scores(&n),
                        backend::today_rank(&n),
                        backend::open_wikidata(&n),
                        backend::collection_parts(&n),
                        // TVmaze's frames, season posters and cast for a series: the fast
                        // sources have none of them, and nothing else asked for them.
                        backend::open_series_free(&n),
                        async {
                            if is_episodic(&n.kind) {
                                backend::series_status(&n).await
                            } else {
                                None
                            }
                        },
                    );
                    let wiki = match (series, wiki) {
                        (Some(s), Some(w)) => Some(backend::with_extras(s, w)),
                        (s, w) => s.or(w),
                    };
                    for st in wiki.iter().flat_map(|w| &w.studios) {
                        if studios.len() < 4
                            && !studios
                                .iter()
                                .any(|x| x.name.eq_ignore_ascii_case(&st.name))
                        {
                            studios.push(st.clone());
                        }
                    }
                    let studios = backend::idents(studios).await;
                    Msg::Depth(
                        key,
                        Box::new(Depth {
                            scores,
                            rank,
                            studios,
                            collection: collection.map(|c| (c.name, films(c.parts))),
                            series_status,
                            wiki,
                        }),
                    )
                });
            }
        }
        entry.depth.clone()
    }
    /// The critics' scores alone: one question, where a title's page asks five services.
    fn scores(&mut self, m: &Film) -> Option<backend::Scores> {
        self.extra_shared(m);
        let entry = self.extras.get_mut(film_key(&mut self.key_buf, m))?;
        if let Some(depth) = &entry.depth {
            return Some(depth.scores);
        }
        if !std::mem::replace(&mut entry.scored, true) {
            let (key, m) = (m.key(), m.clone());
            self.jobs
                .run(async move { Msg::Scores(key, backend::review_scores(&m).await) });
        }
        entry.scores
    }
    /// The library's copy of a title, if it holds one.
    fn kept(&self, kind: &str, id: &str) -> Option<&Film> {
        self.lookup.get(kind)?.get(id)
    }
    fn known(&self, m: &Film) -> Film {
        self.kept(&m.kind, &m.id).unwrap_or(m).clone()
    }
    fn change(&mut self, m: &Film, action: Change) {
        let mut item = (*self.known(m)).clone();
        // One change of a title at a time: what is asked for meanwhile comes right after it.
        if let Some(waiting) = self.pending.get_mut(&item.key()) {
            waiting.push_back(action);
            return;
        }
        self.pending.insert(item.key(), Default::default());
        self.jobs.run(async move {
            let res = match action {
                Change::Like | Change::Dislike => {
                    let v = if action == Change::Like { 1 } else { -1 };
                    item.liked = if item.liked == v { 0 } else { v };
                    backend::feedback(&item, item.liked).await
                }
                Change::Saved => {
                    item.saved = !item.saved;
                    backend::set_saved(&item, item.saved).await
                }
                Change::Watched => {
                    item.watched = !item.watched;
                    // (Marked, it is over; unmarked, its end is no place to go on from.)
                    item.again = false;
                    backend::set_watched(&item, item.watched).await
                }
            };
            Msg::Changed(Arc::new(item), action, res.is_ok())
        });
    }
    /// Remove `m` from Continue Watching and viewing history (keeps saved/liked intact if any,
    /// then reloads from the core store).
    fn forget_title(&mut self, m: &Film) {
        let item = (*self.known(m)).clone();
        // Optimistically drop from local viewing history and clear in-progress state right away.
        self.viewing_history.retain(|s| !same(&s.media, &item));
        if self.last_played.as_ref().is_some_and(|l| same(l, &item)) {
            self.last_played = self.viewing_history.first().map(|s| s.media.clone());
        }
        let mut updated = Vec::with_capacity(self.library.len());
        for f in &self.library {
            if same(f, &item) {
                if f.saved || f.liked != 0 {
                    let mut copy = (**f).clone();
                    copy.watched = false;
                    copy.video_watched = false;
                    (copy.again, copy.anew, copy.seen_videos) = (false, false, 0);
                    copy.position_ms = 0;
                    copy.duration_ms = 0;
                    copy.last_video_id = None;
                    let arc = Arc::new(copy);
                    self.lookup
                        .entry(arc.kind.clone())
                        .or_default()
                        .insert(arc.id.clone(), arc.clone());
                    updated.push(arc);
                } else if let Some(by_kind) = self.lookup.get_mut(&f.kind) {
                    by_kind.remove(&f.id);
                }
            } else {
                updated.push(f.clone());
            }
        }
        self.library = updated.into();
        self.programme = None;
        self.jobs.run(async move {
            backend::flush_progress().await;
            let ok = backend::forget(&item).await.is_ok();
            Msg::Forgotten(ok)
        });
    }
    fn cancel_open(&mut self) {
        if let Some(job) = self.play_job.take() {
            job.abort();
        }
        std::mem::take(&mut self.open_ticket).cancel();
        self.play_id += 1;
        self.opening = false;
        self.opening_next = false;
        // A trailer still loading (or its error card) goes with it; a playing one keeps its clips.
        if self.player.is_none() {
            self.theatre = None;
        }
    }
    /// The film page's Trailer button: clip `index` of `clips` in the in-app theatre, or the
    /// title's next one when YouTube does not play that one here.
    pub(crate) fn play_any_trailer(
        &mut self,
        title: String,
        clips: Vec<TrailerClip>,
        index: usize,
    ) {
        self.open_theatre(title, clips, index, Some(vec![]));
    }
    /// A Trailers & Clips card: that clip in the in-app theatre, and no other.
    pub(crate) fn play_trailer(&mut self, title: String, clips: Vec<TrailerClip>, index: usize) {
        self.open_theatre(title, clips, index, None);
    }
    fn open_theatre(
        &mut self,
        title: String,
        clips: Vec<TrailerClip>,
        index: usize,
        tried: Option<Vec<usize>>,
    ) {
        match Theatre::new(title, clips, index) {
            Some(mut t) => {
                t.tried = tried;
                let index = t.index;
                self.theatre = Some(t);
                self.open_theatre_clip(index);
            }
            None => self.notify(tr!("No playable trailer for this title.")),
        }
    }
    /// The theatre's error card: try again.
    pub(crate) fn retry_trailer(&mut self) {
        if let Some(t) = self.theatre.as_mut() {
            if let Some(tried) = &mut t.tried {
                tried.clear();
            }
            let index = t.index;
            self.open_theatre_clip(index);
        }
    }
    /// The theatre's error card: the clip's YouTube page in the browser, and the card closes.
    pub(crate) fn trailer_in_browser(&mut self) {
        if let Some(Ok(url)) = self
            .theatre
            .as_ref()
            .map(|t| crate::youtube::watch_url(&t.clip().id))
        {
            crate::open_external(&url);
        }
        self.close_theatre();
    }
    /// Back, Escape or Close on the theatre's cards.
    pub(crate) fn close_theatre(&mut self) {
        if self.opening {
            self.cancel_open();
        }
        self.theatre = None;
    }
    /// Resolves clip `index` of the theatre with [`crate::youtube::resolve`] and opens its best
    /// stream in the native player (the next stream if one will not open), off the UI thread.
    /// From inside the player the new clip replaces the one playing; a failure says so there.
    fn open_theatre_clip(&mut self, index: usize) {
        let Some(mut t) = self.theatre.take() else {
            return;
        };
        if index >= t.clips.len() {
            self.theatre = Some(t);
            return;
        }
        t.index = index;
        let clip = t.clip().clone();
        let title = t.clip_title();
        let mut lineup = match self.player.as_ref() {
            Some(p) => Lineup {
                resumed_from: None,
                ..p.lineup().clone()
            },
            None => Lineup {
                clips: t.lineup_clips(),
                ..Lineup::default()
            },
        };
        if let Some(link) = crate::youtube::clip_link(&clip.id) {
            lineup.clips.mark_current(&link);
        }
        self.cancel_open();
        t.phase = if self.player.is_some() {
            TheatrePhase::Playing
        } else {
            TheatrePhase::Loading
        };
        self.theatre = Some(t);
        let id = self.play_id;
        self.opening = true;
        let hardware = self.hardware;
        let ctx_ui = self.jobs.1.clone();
        let presenter = self.presenter.clone();
        let ticket = self.open_ticket.clone();
        self.begin_open(async move {
            let resolved = match crate::youtube::resolve(&clip.id).await {
                Ok(r) => r,
                // Not when YouTube is out of reach: the other clips would fail alike.
                Err(e) if e.is::<crate::youtube::Unavailable>() => {
                    return Msg::ClipUnavailable(id, trailer_error(&e))
                }
                Err(e) => return Msg::Playing(id, Err(trailer_error(&e).into())),
            };
            // Best first; a stream that will not open hands over to the next one.
            for stream in resolved.streams {
                let launch = Launch {
                    link: Link {
                        url: stream.url,
                        address: None,
                        audio_url: stream.audio_url,
                        headers: stream.headers,
                    },
                    title: title.clone(),
                    source: None,
                };
                let l = launch.clone();
                let (presenter, ctx_ui) = (presenter.clone(), ctx_ui.clone());
                let ticket = ticket.clone();
                let session = tokio::task::spawn_blocking(move || {
                    ticket.open(|cancel| {
                        Session::open(
                            l.link, l.title, None, 0., hardware, &presenter, ctx_ui, cancel,
                        )
                    })
                })
                .await
                .ok()
                .and_then(Result::ok);
                if let Some(mut p) = session {
                    p.set_lineup(lineup);
                    return Msg::Playing(id, Ok((Box::new(p), launch)));
                }
            }
            Msg::ClipUnavailable(id, tr!("This trailer could not be played.").into())
        });
    }
    fn opener(&self) -> Opener {
        Opener {
            id: self.play_id,
            ticket: self.open_ticket.clone(),
            hardware: self.hardware,
            presenter: self.presenter.clone(),
            jobs: self.jobs.clone(),
        }
    }
    fn begin_open(&mut self, job: impl std::future::Future<Output = Msg> + Send + 'static) {
        let jobs = self.jobs.clone();
        self.play_job = Some(backend::runtime().unwrap().spawn(async move {
            jobs.post(job.await);
        }));
    }
    /// Why there may be more sources than those shown, or some although there are none.
    fn silence(&self) -> Option<String> {
        let names = self.silent.as_ref()?;
        Some(if names.is_empty() {
            tr!("Your providers did not answer. Check your connection, or try again in a moment.")
                .to_owned()
        } else {
            let names = names.join(", ");
            tr!("{names} did not answer.")
        })
    }
    fn choose_source(&mut self, media: Film, video: String) {
        self.source_id += 1;
        let id = self.source_id;
        self.sources = Some((video.clone(), None));
        (self.silent, self.more_sources) = (None, true);
        let jobs = self.jobs.clone();
        self.jobs.run(async move {
            // (Nothing here opens a torrent, or a page for a browser.)
            let direct = |mut list: Vec<backend::Source>| {
                list.retain(|s| s.kind == backend::SourceKind::Direct);
                list
            };
            let so_far = |list| {
                let list = direct(list);
                if !list.is_empty() {
                    jobs.post(Msg::SourcesSoFar(id, list));
                }
            };
            let found = backend::sources_as_they_come(&media, &video, so_far).await;
            Msg::Sources(id, found.ok().map(|(list, failed)| (direct(list), failed)))
        });
    }
    /// The sheet's list as it is by now. A remote stays on the source it stands on.
    fn list_sources(&mut self, list: Vec<backend::Source>) {
        let Some((_, items)) = &mut self.sources else {
            return;
        };
        if let Some((panel, old)) = self.tv.sources.as_mut().zip(items.as_ref()) {
            let on = old.get(panel.at).filter(|_| panel.at > 0);
            let at = on.and_then(|on| list.iter().position(|s| s.url == on.url));
            panel.at = at.unwrap_or(panel.at);
        }
        *items = Some(list);
    }
    fn local(&mut self, path: &std::path::Path) {
        if backend::is_history(path) && path.is_file() {
            return self.import_history(path.to_owned());
        }
        let Some(address) = local_address(path).filter(|_| path.is_file()) else {
            self.notify(tr!("Choose an existing video file."));
            return;
        };
        let title = path.file_stem().unwrap_or_default();
        let beside = backend::subtitles_beside(path);
        self.open_file(address, title.to_string_lossy().into_owned(), beside);
    }
    /// A file given to the window while something plays: subtitles for it. (Another film waits
    /// until this one is left.)
    fn given(&mut self, path: &std::path::Path) {
        match self.player.as_mut() {
            Some(p) if backend::is_subtitles(path) => p.show_file(path.to_owned()),
            Some(_) => {}
            None => self.local(path),
        }
    }
    /// Reads a history in from a file: one this app wrote, Trakt's or IMDb's.
    fn import_history(&mut self, path: std::path::PathBuf) {
        self.notify(tr!("Reading your history\u{2026}"));
        self.jobs.run(async move {
            let done = backend::import_history_file(path).await;
            Msg::HistoryImported(done.map_err(|e| backend::redact_diagnostic(&e.to_string())))
        });
    }
    fn open_video(&mut self, path: String, title: String) {
        self.open_file(path, title, None);
    }
    /// `captions`: the subtitles that lie beside it.
    fn open_file(&mut self, path: String, title: String, captions: Option<std::path::PathBuf>) {
        // A trailer of the film on the page brings its other clips along.
        let mut clips = self
            .meta
            .as_ref()
            .map(|t| ClipChoices::new(&t.trailers, Some(&path)))
            .unwrap_or_default();
        if clips.current().is_none() {
            clips = ClipChoices::default();
        }
        let launch = Launch {
            link: Link::to(path),
            title,
            source: None,
        };
        self.start_session(
            launch,
            0.,
            Lineup {
                clips,
                captions,
                ..Lineup::default()
            },
            None,
            tr!("Unable to play this file."),
        );
    }
    /// Opens `launch` at `start` with its lineup, off the UI thread. The new session replaces
    /// the one on screen when it is ready; a failure leaves that one and says so. `others`: how to
    /// go on with the title's next sources when this one does not open, if at all.
    fn start_session(
        &mut self,
        launch: Launch,
        start: f64,
        lineup: Lineup,
        others: Option<Effort>,
        failed: &'static str,
    ) {
        self.cancel_open();
        let opener = self.opener();
        self.opening = true;
        if self.player.is_none() {
            self.lights = Some(view::Lights::new(None, launch.title.clone(), String::new()));
        }
        self.begin_open(opener.open(launch, start, lineup, others, failed));
    }
    /// Plays a finished download as its title's page would: from where it was left, with its place
    /// kept, its next episode and its subtitles. (Play finds the file by itself.)
    fn play_download(&mut self, d: &backend::DownloadEntry) {
        let m = self.known(&Arc::new(d.media.clone()));
        self.play_with(&m, Some(d.video_id.clone()), None, None);
    }
    fn play(&mut self, m: &Film, episode: Option<String>, download: bool) {
        self.play_source(m, episode, download, None);
    }
    /// Plays what the page on show offers. Chosen from Picks, or on the page of a title opened
    /// there, it is the strongest yes there is; said once a night for each title.
    fn play_here(&mut self, m: &Film, episode: Option<String>) {
        if self.page == Page::Picks && self.duel.plays(m) {
            self.teach(brain::Lesson::Play(m.clone()));
        }
        self.play(m, episode, false);
    }
    fn play_source(
        &mut self,
        m: &Film,
        episode: Option<String>,
        download: bool,
        selected: Option<backend::Source>,
    ) {
        if download {
            self.download(m, episode, selected);
        } else {
            self.play_with(m, episode, selected, None);
        }
    }
    /// Keeps `selected` (or the best source that is a file) for offline. Not an open: going to
    /// another page, or playing something else, leaves it alone.
    fn download(&mut self, m: &Film, episode: Option<String>, selected: Option<backend::Source>) {
        let m = self.known(m);
        let video = episode
            .or_else(|| m.last_video_id.clone())
            .unwrap_or_else(|| m.id.clone());
        self.notify(tr!("Finding a source to download\u{2026}"));
        let words = download_words(&m, &video, self.meta.as_deref());
        self.jobs.run(async move {
            if backend::find_download(&m, &video).is_some() {
                return Msg::Note(tr!("Already available in Downloads."));
            }
            let source = match selected {
                Some(s) => s,
                None => {
                    let ctx = backend::autoplay_context_for_media(&m, &video, None);
                    let pick = backend::autoplay_for(&m.kind, &video, ctx).await;
                    // Without a best source nothing could be checked: not worth gigabytes.
                    if pick.best.is_none() {
                        return Msg::Note(backend::no_source_message(pick.debrid.as_deref()));
                    }
                    match SourceChoices::from_pick(&pick).first_file() {
                        Some(s) => s,
                        None => return Msg::Note(STREAMS_ONLY),
                    }
                }
            };
            if source.kind != backend::SourceKind::Direct {
                return Msg::Note(backend::no_source_message(None));
            }
            if backend::streams_only(source.opens_at()) {
                return Msg::Note(STREAMS_ONLY);
            }
            let least = backend::notice_below(&source);
            let started = backend::start_download(
                (*m).clone(),
                video,
                m.name.clone(),
                words,
                source.url,
                source.headers,
                Some(source.filename),
                least,
            );
            Msg::Note(match started {
                Ok(backend::Started::New) if backend::on_metered_line() => {
                    tr!("Download started, over mobile data.")
                }
                Ok(backend::Started::New) => tr!("Download started."),
                Ok(backend::Started::Already) => tr!("This title is being downloaded already."),
                Err(_) => tr!("Download unavailable."),
            })
        });
    }
    /// Play's choice (or `selected`) for `m`'s video, with the title's other sources and, for
    /// a series, its episodes in the player. `episodes`: the list the player already has.
    fn play_with(
        &mut self,
        m: &Film,
        episode: Option<String>,
        selected: Option<backend::Source>,
        episodes: Option<EpisodeChoices>,
    ) {
        self.play_at(m, episode, selected, episodes, None);
    }
    /// Plays `m`; `at` (ms): from there, whatever was saved.
    fn play_at(
        &mut self,
        m: &Film,
        episode: Option<String>,
        selected: Option<backend::Source>,
        episodes: Option<EpisodeChoices>,
        mut at: Option<i64>,
    ) {
        let m = self.known(m);
        let episodic = is_episodic(&m.kind);
        // Which episode a series goes on with is decided below, from what the store says by then.
        let decides = episodic && episode.is_none();
        let advance_next = decides && m.video_watched && !m.again;
        let mut video = episode
            .or_else(|| m.last_video_id.clone())
            .unwrap_or_else(|| m.id.clone());
        // The manual chooser's list, when the source came from it.
        let manual = selected.as_ref().and_then(|_| {
            self.sources
                .as_ref()
                .filter(|(v, _)| *v == video)
                .and_then(|(_, list)| list.clone())
        });
        // The page's episode list, when the series is the one on the page; else as it was when
        // the series was last watched.
        let known_episodes = episodes.or_else(|| {
            let meta = self.meta.as_ref();
            let on_page = self.detail.as_ref().is_some_and(|d| same(d, &m));
            let list = match meta.filter(|t| on_page && !t.episodes.is_empty()) {
                Some(meta) => meta.episodes.clone(),
                None if episodic => backend::known_episodes(&m),
                None => vec![],
            };
            (!list.is_empty()).then(|| EpisodeChoices::new(&list, &video))
        });
        let recalled = match at {
            None => self.recalled(&m, &video, advance_next, known_episodes.as_ref()),
            Some(_) => None,
        };
        // A source picked by hand is one of this video's: it goes on with no other.
        let same = |r: &recall::Recall| r.prints.last().is_some_and(|p| p.video == video);
        let recalled = recalled.filter(|r| selected.is_none() || r.before || same(r));
        // What may have been slept through waits until it is asked for, in the film.
        let (slept, recalled) = match recalled {
            Some(r) if r.how == recall::How::Offer => (Some(r), None),
            told => (None, told),
        };
        let offers = slept.is_some();
        self.slept = slept;
        // Told, or chosen among what was: the film waits until that is over.
        let held = at.is_some() || recalled.is_some();
        let mut decides = decides && at.is_none();
        if let Some(last) = recalled.as_ref().filter(|r| !r.before) {
            // Its last moment told is where it goes on: that one becomes the film.
            if let Some(last) = last.prints.last() {
                (video, at, decides) = (last.video.clone(), Some(last.at), false);
            }
        }
        self.cancel_open();
        self.late_episodes = None;
        let id = self.play_id;
        let opener = self.opener();
        self.opening = true;
        // Which episode it is, as far as that is known; what follows a watched one is not yet.
        let sure = !decides || backend::in_progress(&m);
        let named = known_episodes.as_ref().and_then(|e| e.line_of(&video));
        let line = named
            .or_else(|| backend::episode_label(&video).filter(|_| episodic))
            .filter(|_| sure)
            .unwrap_or_else(|| tr!("Finding the best source").to_owned());
        let line = recalled.as_ref().map_or(line, recall::Recall::line);
        let mut lights = view::Lights::new(Some(m.clone()), m.title().into_owned(), line);
        if sure {
            // (Else it is another one, not known yet.)
            lights.opens = (video.clone(), at.unwrap_or(0));
        }
        if let Some(recalled) = recalled {
            lights.tell(view::Prints::new(recalled, &m));
        }
        self.lights = Some(lights);
        let jobs = self.jobs.clone();
        self.begin_open(async move {
            let mut episodes = known_episodes;
            let mut video = video;
            if decides {
                // As the store has it now, everything the player reported written: the copy on
                // screen may be from before the episode that was just left.
                let now = m.standing_as(&backend::as_stored(&m).await);
                match what_follows(&now, episodes.as_ref()).await {
                    Follows::Video(next, list) => {
                        video = next;
                        episodes = list.or(episodes);
                    }
                    Follows::Nothing => return Msg::NothingNext(id, m),
                    Follows::Unknown => {
                        let why = tr!("The episodes could not be loaded. Try again.");
                        return Msg::Playing(id, Err(why.into()));
                    }
                }
                let line = episodes.as_ref().and_then(|e| e.line_of(&video));
                let line = line.or_else(|| backend::episode_label(&video));
                jobs.post(Msg::Chosen(id, video.clone(), line.unwrap_or_default()));
            }
            if let Some(e) = episodes.as_mut() {
                e.mark_current(&video);
            }
            let local = backend::find_download(&m, &video);
            let mut sources = SourceChoices::default();
            let mut why = backend::no_source_message(None);
            let mut others = None;
            let (mut captions, mut runs) = (None, None);
            let link = if let Some(d) = local.filter(|_| selected.is_none()) {
                captions = d.captions.clone();
                Link::to(d.path.to_string_lossy())
            } else {
                let source = if selected.is_some() {
                    if let Some(list) = manual {
                        sources = SourceChoices::from_chosen(list, selected.as_ref());
                    }
                    selected
                } else {
                    let ctx = backend::autoplay_context_for_media(&m, &video, None);
                    runs = ctx.expected_seconds.filter(|_| !episodic);
                    let pick = backend::autoplay_for(&m.kind, &video, ctx).await;
                    sources = SourceChoices::from_pick(&pick);
                    why = backend::no_source_message(pick.debrid.as_deref());
                    others = Some(Effort {
                        language: backend::stream_language(),
                        unchecked: pick.best.is_none(),
                    });
                    // Nothing could be checked in time: opening the sources tells which one works.
                    pick.best
                        .or_else(|| sources.get(0).map(|first| first.source))
                };
                let Some(src) = source.filter(|s| s.kind == backend::SourceKind::Direct) else {
                    return Msg::Playing(id, Err(why.into()));
                };
                let language = backend::stream_language();
                jobs.post(Msg::Found(id, opening::said(&src, language.as_deref())));
                sources.mark_current(&src.url);
                Link::of(&src)
            };
            // Films and episodes alike from the store, never from the copy on screen: Play
            // pressed right after leaving a film goes on from there.
            let place = backend::video_place(&m, &video).await;
            let start = at.map_or_else(|| place.start(), |at| at as f64 / 1000.);
            if episodic && episodes.is_none() {
                // The film does not wait for the player's list of episodes: it joins it.
                let (jobs, m, video) = (jobs.clone(), m.clone(), video.clone());
                jobs.clone().run(async move {
                    let meta = backend::title_meta(&m).await.unwrap_or_default();
                    let list = EpisodeChoices::new(&meta.episodes, &video);
                    Msg::Episodes(video, list)
                });
            }
            let lineup = Lineup {
                sources,
                episodes: episodes.unwrap_or_default(),
                clips: ClipChoices::default(),
                resumed_from: crate::player::resumable(start, place.of as f64 / 1000.)
                    .then_some(start),
                held,
                slept: offers,
                // As it was when it was played, else half of what its page says, which may mean
                // another cut of it.
                length: match place.of {
                    ms if ms > 0 => ms as f64 / 1000.,
                    _ => runs.unwrap_or(0.) / 2.,
                },
                captions,
                steps: 0,
            };
            let launch = Launch {
                link,
                title: m.title().into_owned(),
                source: Some((m, video)),
            };
            opener
                .open(
                    launch,
                    start,
                    lineup,
                    others,
                    tr!("This source could not be opened."),
                )
                .await
        });
    }
    /// What the film left behind that is told before it goes on with `video`; `after`: with the
    /// episode after that one (see `recall`).
    fn recalled(
        &self,
        m: &Film,
        video: &str,
        after: bool,
        episodes: Option<&EpisodeChoices>,
    ) -> Option<recall::Recall> {
        if self.player.is_some() || !backend::load_settings().scenes {
            return None;
        }
        let trail = backend::trail_of(m)?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        // Chosen in the list, it may still be the one that follows.
        let follows = || {
            let mut list = episodes?.clone();
            list.mark_current(&trail.video)?;
            list.next(now).filter(|e| e.video_id == video)
        };
        let next = if after {
            recall::Next::After(video)
        } else if video != trail.video && follows().is_some() {
            recall::Next::After(&trail.video)
        } else {
            let last = m.last_video_id.as_deref().unwrap_or(&m.id) == video;
            // Under way, or slept through to its end.
            if !(last && backend::in_progress(m) || trail.asleep) {
                return None;
            }
            recall::Next::Here(video, m.position_ms)
        };
        recall::recall(&trail, next, now, crate::player::hour_at(trail.seen))
    }
    /// The film goes on from this moment of it, of whichever episode that is.
    fn play_moment(&mut self, m: &Film, print: &backend::Print) {
        // One that was held for another moment was never heard of.
        if self.player.as_ref().is_some_and(|p| p.held()) {
            self.player = None;
            self.launch = None;
        }
        self.play_at(m, Some(print.video.clone()), None, None, Some(print.at));
    }
    /// These videos of `m` were played to nobody: they are not watched after all.
    fn unwatched(&mut self, m: &Film, videos: Vec<String>) {
        if videos.is_empty() {
            return;
        }
        let m = self.known(m);
        if let Ok(runtime) = backend::runtime() {
            runtime.spawn(async move {
                let _ = if is_episodic(&m.kind) {
                    backend::set_episodes_watched(&m, videos, false).await
                } else if m.watched {
                    backend::set_watched(&m, false).await
                } else {
                    Ok(())
                };
            });
        }
    }
    /// Nothing learned about the viewer is held any more (its files are gone, or another's).
    pub(in crate::app) fn forget_taste(&mut self) {
        self.brain = None;
        // (One that is being made has what was learned in it.)
        self.drop_ranking();
        self.untaught.clear();
        self.duel.reset();
        self.programme = None;
    }
    /// The film that was opened is given up before any of it was seen: nothing of it is noted.
    pub(in crate::app) fn give_up_film(&mut self) {
        if let Some(p) = self.player.as_mut() {
            p.unseen();
        }
        self.player_action(PlayerAction::Close);
    }
    /// Carries out what the viewer asked for inside the player.
    fn player_action(&mut self, action: PlayerAction) {
        match action {
            PlayerAction::CancelOpen => {
                self.cancel_open();
                if let Some(p) = self.player.as_mut() {
                    p.open_cancelled();
                }
            }
            PlayerAction::Close => {
                if let Some(p) = self.player.take() {
                    self.look = p.appearance();
                    self.keep_loudness(&p);
                }
                self.launch = None;
                self.theatre = None;
                if self.opening {
                    self.cancel_open();
                }
                self.reload_library();
                // What was played is written by now (the player flushed it): show it.
                self.load_seen();
            }
            PlayerAction::Remember => {
                let film = self.player.as_ref().and_then(|p| p.source.clone());
                let (Some(p), Some((film, video)), Some(slept)) =
                    (self.player.as_mut(), film, self.slept.take())
                else {
                    return;
                };
                p.hold();
                let asked = recall::Recall {
                    how: recall::How::Ask,
                    ..slept
                };
                let title = film.title().into_owned();
                let mut lights = view::Lights::new(Some(film.clone()), title, asked.line());
                lights.over(view::Prints::new(asked, &film), video);
                self.lights = Some(lights);
            }
            PlayerAction::Retry { at } => {
                let (Some(mut launch), Some(p)) = (self.launch.clone(), self.player.as_ref())
                else {
                    return;
                };
                // (Where its link led is what may have gone wrong.)
                launch.link.address = None;
                let lineup = p.lineup_again();
                self.start_session(
                    launch,
                    at,
                    lineup,
                    None,
                    tr!("This source could not be opened."),
                );
            }
            PlayerAction::SwitchSource { choice, at, others } => {
                let (Some(launch), Some(p)) = (self.launch.clone(), self.player.as_ref()) else {
                    return;
                };
                let mut lineup = p.lineup_again();
                lineup.sources.mark_current(&choice.source.url);
                let launch = Launch {
                    link: Link::of(&choice.source),
                    ..launch
                };
                let others = others.then(|| Effort {
                    language: backend::stream_language(),
                    unchecked: false,
                });
                self.start_session(
                    launch,
                    at,
                    lineup,
                    others,
                    tr!("This source could not be opened."),
                );
            }
            PlayerAction::PlayEpisode(ep) => {
                let Some(p) = self.player.as_ref() else {
                    return;
                };
                let episodes = p.lineup().episodes.clone();
                match p.source.clone() {
                    Some((media, _)) => {
                        self.play_with(&media, Some(ep.video_id), None, Some(episodes))
                    }
                    None => self.in_player_failure(tr!("This episode could not be opened."), None),
                }
            }
            PlayerAction::PlayClip(clip) if crate::youtube::clip_id(&clip.url).is_some() => {
                // A YouTube clip of the theatre: resolved first, then opened.
                match self
                    .theatre
                    .as_ref()
                    .and_then(|t| t.index_of_link(&clip.url))
                {
                    Some(index) => self.open_theatre_clip(index),
                    None => self.in_player_failure(tr!("This clip could not be opened."), None),
                }
            }
            PlayerAction::PlayClip(clip) => {
                let (Some(launch), Some(p)) = (self.launch.clone(), self.player.as_ref()) else {
                    return;
                };
                let mut lineup = Lineup {
                    resumed_from: None,
                    slept: false,
                    held: false,
                    ..p.lineup().clone()
                };
                lineup.clips.mark_current(&clip.url);
                let base = launch
                    .title
                    .split(" · Trailer")
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                let launch = Launch {
                    link: Link::to(clip.url),
                    title: format!("{base} · {}", clip.label),
                    source: None,
                };
                self.start_session(
                    launch,
                    0.,
                    lineup,
                    None,
                    tr!("This clip could not be opened."),
                );
            }
        }
    }
    /// How loud it was left is how loud the next film begins. (A television's own remote does that.)
    fn keep_loudness(&mut self, p: &Session) {
        let loudness = p.loudness().filter(|_| !crate::is_tv());
        self.loudness = loudness.or(self.loudness);
        if let Some((volume, _)) = loudness {
            let volume = (volume * 100.).round() / 100.;
            if (backend::load_settings().player_volume - volume).abs() > 0.005 {
                backend::update_settings(|s| s.player_volume = volume);
            }
        }
    }
    /// A failure to open something asked for inside the player: shown there, not as a toast.
    /// `reached`: the last of the title's sources that was tried.
    fn in_player_failure(&mut self, message: &str, reached: Option<usize>) {
        match self.player.as_mut() {
            Some(p) => p.open_failed(message, reached),
            None => self.notify(message.to_owned()),
        }
    }
    /// The theatre's clip would not open: the title's next one, or the error card (inside the
    /// player, its notice).
    fn clip_unavailable(&mut self, why: String) {
        self.play_job = None;
        self.opening = false;
        match self.theatre.as_mut().filter(|_| self.player.is_none()) {
            Some(t) => match t.after_failure() {
                Some(next) => self.open_theatre_clip(next),
                None => {
                    backend::report_playback_failure("trailer_unavailable");
                    t.phase = TheatrePhase::Failed(why);
                }
            },
            None => self.in_player_failure(&why, None),
        }
    }
    fn events(&mut self) {
        self.art.collect();
        while let Ok(event) = self.rx.try_recv() {
            match event {
                Msg::Row(generation, i, name, items) if generation == self.catalog_id => {
                    if !items.is_empty() {
                        self.programme = None;
                        let from_store = name == backend::NEW_DIGITAL_RELEASES;
                        self.rows.insert(i, (name, items));
                        self.saved_rows.remove(&i);
                        // The archive shelf and the digital releases can come from the local
                        // store: only another shelf proves the network answers.
                        if i != ARCHIVE_ROW && !from_store {
                            self.live_rows += 1;
                        }
                        self.rank_at = Some(Instant::now());
                    }
                }
                Msg::RowFailed(generation, i, name) if generation == self.catalog_id => {
                    self.failed_rows.push((i, name));
                }
                Msg::SavedRows(generation, rows) if generation == self.catalog_id => {
                    // Too late: every live shelf already answered.
                    if self.rows_done && self.live_rows > 0 {
                        continue;
                    }
                    for (i, name, items) in rows {
                        self.before
                            .entry(i)
                            .or_insert((name.clone(), items.clone()));
                        if let std::collections::btree_map::Entry::Vacant(e) = self.rows.entry(i) {
                            e.insert((name, items));
                            self.saved_rows.insert(i);
                        }
                    }
                    if !self.saved_rows.is_empty() {
                        self.programme = None;
                        self.rank_at = Some(Instant::now());
                    }
                }
                Msg::RowsDone(generation) if generation == self.catalog_id => {
                    self.rows_done = true;
                    self.loaded = Some((Instant::now(), self.live_rows));
                    if self.live_rows > 0 {
                        self.home_loaded = true;
                        if !self.saved_rows.is_empty() || !self.failed_rows.is_empty() {
                            let old = std::mem::take(&mut self.saved_rows);
                            settle(&mut self.rows, old, &self.before, &self.failed_rows);
                            self.programme = None;
                            self.rank_at = Some(Instant::now());
                        }
                        // What loaded is what the next launch shows.
                        let rows = self.rows.clone();
                        if let Ok(runtime) = backend::runtime() {
                            runtime.spawn_blocking(move || backend::save_home_rows(rows));
                        }
                    } else {
                        // Nobody answered: once the network is there, somebody may.
                        self.jobs.1.request_repaint_after(NOBODY);
                    }
                    self.before.clear();
                    if !std::mem::replace(&mut self.asked_addons, true) {
                        self.jobs
                            .run(async { Msg::Refreshed(addons::startup().await) });
                    }
                }
                Msg::Refreshed(changed) => {
                    if changed {
                        self.load_shelves();
                    }
                }
                // Only the newest reload: an older one that answers late would undo what came
                // after it (a change saved meanwhile, a title forgotten).
                Msg::Library(asked, None) => {
                    self.library_applied = self.library_applied.max(asked);
                }
                Msg::Library(asked, Some((list, history, last_played)))
                    if asked == self.library_asked.get() =>
                {
                    self.library_applied = asked;
                    self.programme = None;
                    self.viewing_history = history.into();
                    self.last_played = last_played;
                    self.lookup.clear();
                    for m in &list {
                        self.lookup
                            .entry(m.kind.clone())
                            .or_default()
                            .insert(m.id.clone(), m.clone());
                    }
                    self.library = list.into();
                    self.rank_at = Some(Instant::now());
                    self.follow();
                }
                Msg::NextUp(id, next) if id == self.follows => {
                    if next != self.next_up {
                        self.next_up = next;
                        self.programme = None;
                        self.tv.channels.rebuild();
                    }
                }
                Msg::Note(text) => self.notify(say(text)),
                Msg::Forgotten(ok) => {
                    if !ok {
                        self.notify(tr!("Could not remove from history."));
                    }
                    self.reload_library();
                }
                Msg::EpisodeProgress(k, map)
                    if self.detail.as_ref().is_some_and(|m| m.key() == k) =>
                {
                    self.episode_progress = (k, map);
                }
                Msg::Picks(id, made) if id == self.rank_id => {
                    self.warming = self.ranking.take();
                    if std::mem::take(&mut self.rank_again) {
                        self.rank_at = Some(Instant::now());
                    }
                    let Some((list, mut taste)) = made.map(|made| *made) else {
                        continue;
                    };
                    if self.page == Page::Picks
                        && self.feature == 0
                        && self.anchor.is_none()
                        && self.picks.is_empty()
                    {
                        self.selection = None;
                    }
                    // What was said while it was being made.
                    if let Some(old) = self.brain.take() {
                        taste.carry_on(old);
                    }
                    for (night, lesson) in std::mem::take(&mut self.untaught) {
                        taste.set_session(night);
                        let event = taste.take(&lesson);
                        brain::persist(&mut taste, &event);
                    }
                    taste.set_session(self.picks_session);
                    self.brain = Some(taste);
                    self.programme = None;
                    self.picks = list;
                }
                Msg::PicksRead(id) if id == self.rank_id => {
                    self.rank_at = Some(Instant::now());
                }
                Msg::PicksSpace(id, space) if id == self.rank_id => {
                    if let Some(b) = self.brain.as_mut() {
                        b.set_space(Some(*space));
                    }
                }
                // Not for a mood turned off (or a night cleared) while its words were embedded:
                // the taste would rank by a mood no chip shows.
                Msg::MoodApplied(label, emb) if self.duel.mood_at(&label).is_some() => {
                    // The films for that mood, not the pair it found.
                    self.duel.deal();
                    match emb {
                        Some(_) => self.teach(brain::Lesson::Mood(label, emb)),
                        // Words that could not be embedded steer by the words alone
                        // (see `build_programme`).
                        None => self.programme = None,
                    }
                }
                Msg::SoFar(id, list) if id == self.search_id && !self.vibe => {
                    self.submitted = self.query.trim().to_owned();
                    self.catalogs_so_far(list);
                }
                Msg::Results(id, result, wider) if id == self.search_id => {
                    self.asked.catalogs = true;
                    self.searching = false;
                    match result {
                        Ok((list, failed)) => {
                            self.submitted = self.query.trim().to_owned();
                            self.catalogs_answered(list);
                            self.search_failed_addons = failed;
                            // Nothing found is not said while TMDB may still have it.
                            self.searching = self.asked.waits(wider, self.results.is_empty());
                        }
                        // The index has answered already: the catalogs are not missed.
                        Err(_) if !self.vibe && !self.answer.is_empty() => {
                            self.submitted = self.query.trim().to_owned();
                        }
                        Err(_) => {
                            self.submitted.clear();
                            self.results.clear();
                            self.search_failed_addons.clear();
                            self.notify(if self.vibe {
                                tr!("Vibe search unavailable. Try a title instead.")
                            } else {
                                tr!("Catalog search unavailable. Try again.")
                            });
                        }
                    }
                }
                Msg::Wider(id, list) if id == self.search_id && !self.vibe => {
                    self.asked.tmdb = true;
                    self.tmdb_answered(list);
                    if self.asked.catalogs {
                        self.searching = false;
                    }
                }
                Msg::Answer(answer) => self.answered(*answer),
                Msg::Place(id, more) => self.place_answered(id, more),
                Msg::Faces(people) => self.faces.1 = Arc::new(people),
                Msg::Stage(key, meta) if self.staged.0 == key => {
                    self.staged.1 = Some(Arc::new(*meta));
                }
                Msg::Update(release) => {
                    if crate::updater::offer_found(&mut self.update, &mut self.update_step, release)
                    {
                        let version = self.update.as_ref().map(|r| &r.version);
                        match self
                            .update_failed
                            .take_if(|failed| Some(&*failed) == version)
                        {
                            Some(failed) => {
                                self.update_step = crate::updater::did_not_start(&failed);
                            }
                            None => self.tell_update(),
                        }
                    }
                }
                Msg::UpdateFetched(fetched) => self.update_fetched(fetched),
                Msg::UpdateDone(result) => {
                    self.update_step = crate::updater::Step::after(result);
                }
                Msg::LinkPreview(url, preview) => {
                    if let Some(link) = self.addon_link.as_mut().filter(|l| l.url == url) {
                        link.previewed(preview);
                    }
                }
                Msg::LinkInstalled(url, result) => {
                    if self.addon_link.as_ref().is_some_and(|l| l.url == url) {
                        match result {
                            Ok(()) => {
                                self.addon_link = None;
                                self.notify(tr!("Provider installed."));
                                self.refresh();
                            }
                            Err(e) => {
                                if let Some(link) = self.addon_link.as_mut() {
                                    link.failed(e);
                                }
                            }
                        }
                    }
                }
                Msg::Extra(k, art, whole) => {
                    let entry = self.extras.entry(k).or_default();
                    entry.take(*art);
                    entry.part = (!whole).then(Instant::now);
                }
                Msg::Scores(k, scores) => {
                    if let Some(entry) = self.extras.get_mut(&k) {
                        entry.scores = Some(scores);
                    }
                }
                Msg::Depth(k, mut depth) => {
                    // The film's entry was dropped while this was on its way (the cache was
                    // full): an entry made from this alone would hold the slow sources' artwork
                    // as if the fast ones had answered, and they would never be asked again.
                    let Some(entry) = self.extras.get_mut(&k) else {
                        continue;
                    };
                    if let Some(wiki) = depth.wiki.take() {
                        // Fills only what the fast sources lacked; the logo and backdrop stay put.
                        let art = entry
                            .art
                            .take()
                            .flatten()
                            .map(Arc::unwrap_or_clone)
                            .unwrap_or_default();
                        entry.art = Some(Some(Arc::new(backend::with_extras(art, wiki))));
                    }
                    entry.depth = Some(Arc::new(*depth));
                }
                Msg::Detail(k, meta) => {
                    let Some(m) = self.detail.clone().filter(|m| m.key() == k) else {
                        continue;
                    };
                    let whole = meta.as_ref().is_some_and(|t| t.whole);
                    if !whole {
                        // Nobody could be asked, or somebody was missing: once more in a while,
                        // for as long as the page is open.
                        self.ask_details(m.clone(), ask_again_in(self.unanswered));
                        self.unanswered += 1;
                    }
                    // What is there stays until something as good comes.
                    let had = self.meta.as_ref().is_some_and(|t| t.whole);
                    let Some(meta) = meta.filter(|_| whole || !had) else {
                        continue;
                    };
                    if is_episodic(&m.kind) {
                        // A series not under way plays an episode only its details name: ask
                        // ahead for that one now (`open` already did for the rest).
                        let f = self.known(&m);
                        if play_video_ahead(&f).is_none() {
                            let seen = self.seen.of(&k);
                            let (_, video) = view::series_primary_cta(&m, &f, Some(&meta), seen);
                            if let Some(video) = video {
                                backend::prefetch_sources(&m.kind, &video);
                            }
                        }
                        let episodes = meta.episodes.clone();
                        self.jobs.run(async move {
                            Msg::Stills(k, backend::missing_stills(&m, episodes).await)
                        });
                    }
                    self.meta = Some(Arc::from(meta));
                }
                Msg::Stills(k, pictures) if self.detail.as_ref().is_some_and(|m| m.key() == k) => {
                    if let Some(meta) = self.meta.as_mut().filter(|_| !pictures.is_empty()) {
                        for e in &mut Arc::make_mut(meta).episodes {
                            if let Some(picture) = pictures.get(&e.id) {
                                e.thumbnail.clone_from(picture);
                            }
                        }
                    }
                }
                Msg::Similar(k, list) if self.detail.as_ref().is_some_and(|m| m.key() == k) => {
                    // The remote may stand on this row: one Back brought back stays as it was.
                    if !crate::is_tv() || self.similar.is_empty() {
                        self.similar = Arc::new(list)
                    }
                }
                Msg::Sources(id, found) if id == self.source_id => {
                    let (list, failed) = match found {
                        Some((list, failed)) => (list, (!failed.is_empty()).then_some(failed)),
                        None => (vec![], Some(vec![])),
                    };
                    (self.silent, self.more_sources) = (failed, false);
                    self.list_sources(list);
                }
                Msg::SourcesSoFar(id, list) if id == self.source_id => self.list_sources(list),
                Msg::Found(id, line) if id == self.play_id && self.opening => {
                    if let Some(l) = self.lights.as_mut() {
                        l.at(view::LightStep::Found);
                        l.say(line);
                    }
                }
                Msg::OpeningNext(id) if id == self.play_id && self.opening => {
                    self.opening_next = true;
                    if let Some(l) = self.lights.as_mut() {
                        l.say(tr!("Trying another source").into());
                    }
                    if let Some(p) = self.player.as_mut() {
                        p.waits_for(tr!("Trying another source…"));
                    }
                }
                Msg::StillFetching(id) if id == self.play_id && self.opening => {
                    if let Some(l) = self.lights.as_mut() {
                        l.say(tr!("The source is still preparing the file").into());
                    }
                    if let Some(p) = self.player.as_mut() {
                        p.waits_for(tr!("The source is still preparing the file…"));
                    }
                }
                Msg::Chosen(id, video, line) if id == self.play_id && self.opening => {
                    if let Some(l) = self.lights.as_mut() {
                        l.opens = (video, 0);
                        l.say(line);
                    }
                }
                Msg::NothingNext(id, m) if id == self.play_id => {
                    // (The dark room opens on the page by itself.)
                    self.cancel_open();
                    // That page has all of them, to be watched again.
                    if !self.detail.as_ref().is_some_and(|d| same(d, &m)) {
                        self.open(m);
                    }
                    self.notify(tr!("You have seen every episode that is out."));
                }
                Msg::Episodes(video, list) => {
                    let plays = |p: &Session| p.source.as_ref().is_some_and(|(_, v)| *v == video);
                    match self.player.as_mut().filter(|p| plays(p)) {
                        Some(p) => p.set_episodes(list),
                        None => self.late_episodes = Some((video, list)),
                    }
                }
                Msg::Linked(Some(m)) => {
                    self.trail.clear();
                    self.open(m);
                }
                Msg::Linked(None) => self.notify(tr!("That title could not be found.")),
                Msg::ClipUnavailable(id, why) if id == self.play_id => self.clip_unavailable(why),
                Msg::Playing(id, r) if id == self.play_id => {
                    self.play_job = None;
                    self.opening = false;
                    self.opening_next = false;
                    // The new session takes the screen before the old one goes, so that one
                    // leaves the presenter and the window alone.
                    let r = r.and_then(|(mut p, launch)| match p.activate() {
                        Ok(()) => Ok((p, launch)),
                        Err(_) => Err(tr!("This source could not be opened.").into()),
                    });
                    match r {
                        Ok((mut p, launch)) => {
                            // The room keeps the colour of the film being watched, and the
                            // picture and captions keep the viewer's look.
                            if let Some(old) = self.player.take() {
                                p.light = old.light;
                                p.carry_over(&old);
                                self.look = old.appearance();
                            } else {
                                p.light = self.accent;
                                if !crate::is_tv() {
                                    let left = || (backend::load_settings().player_volume, false);
                                    p.set_loudness(self.loudness.unwrap_or_else(left));
                                }
                            }
                            p.set_appearance(self.look);
                            // Out of the dark comes the film alone: the controls wait for a key.
                            p.veil(self.lights.is_some());
                            if let Some(l) = self.lights.as_mut() {
                                l.arrived();
                            }
                            let video = p.source.as_ref().map(|(_, video)| video.as_str());
                            let late = self.late_episodes.take();
                            if let Some((_, list)) = late.filter(|(v, _)| Some(v.as_str()) == video)
                            {
                                p.set_episodes(list);
                            }
                            if let Some((m, video)) = &p.source {
                                backend::keep_sources_of(&m.kind, video);
                            }
                            self.launch = Some(launch);
                            p.go(&self.jobs.1);
                            self.player = Some(p);
                            if let Some(t) = self.theatre.as_mut() {
                                t.phase = TheatrePhase::Playing;
                            }
                        }
                        // A trailer that never reached the player: the theatre's error card.
                        Err(e) => match self.theatre.as_mut().filter(|_| self.player.is_none()) {
                            Some(t) => {
                                backend::report_playback_failure("trailer_not_opened");
                                t.phase = TheatrePhase::Failed(e.why);
                            }
                            None => self.in_player_failure(&e.why, e.reached),
                        },
                    }
                }

                Msg::Changed(m, change, ok) => {
                    let mut waiting = self.pending.remove(&m.key()).unwrap_or_default();
                    if ok {
                        // A reload asked before this change was stored may answer without it; and
                        // the history, which the Library shows, has to hear of what was watched.
                        if self.library_loading() || change == Change::Watched {
                            self.reload_library();
                        }
                        self.library.retain(|n| !same(n, &m));
                        self.lookup
                            .entry(m.kind.clone())
                            .or_default()
                            .insert(m.id.clone(), m.clone());
                        self.programme = None;
                        self.library.insert(0, m.clone());
                        if m.liked < 0 {
                            self.duel.drop_title(&m);
                            if self.detail.is_none() {
                                self.selection = None;
                                self.feature = 0;
                            }
                        }
                        self.rank_at = Some(Instant::now());
                    } else {
                        self.notify(tr!("Could not save this change."))
                    }
                    if let Some(next) = waiting.pop_front() {
                        self.change(&m, next);
                        if let Some(queue) = self.pending.get_mut(&m.key()) {
                            *queue = waiting;
                        }
                    }
                }
                Msg::Providers(generation, rows) if generation == self.catalog_id => {
                    self.providers = rows
                }
                Msg::ProvidersChecked(generation, rows, note) => {
                    if generation == self.catalog_id {
                        self.providers = rows;
                    }
                    self.notify(note);
                }
                Msg::BundleExported(res) => match res {
                    Ok((count, text)) => {
                        if count == 0 {
                            self.notify(tr!("No custom add-ons to export."));
                        } else if crate::account::copy_to_clipboard(
                            &self.jobs.1,
                            "Veylo add-ons bundle",
                            &text,
                        ) {
                            self.notify(if count == 1 {
                                tr!("Exported {count} add-on to clipboard & veylo-addons-bundle.json.")
                            } else {
                                tr!("Exported {count} add-ons to clipboard & veylo-addons-bundle.json.")
                            });
                        } else {
                            self.notify(if count == 1 {
                                tr!("Saved {count} add-on to veylo-addons-bundle.json.")
                            } else {
                                tr!("Saved {count} add-ons to veylo-addons-bundle.json.")
                            });
                        }
                    }
                    Err(e) => self.notify(e),
                },
                Msg::BundleImported(res) => match res {
                    Ok((ok, failed)) => {
                        if failed == 0 {
                            view::collection::imported(&self.jobs.1);
                        }
                        let msg = if ok > 0 && failed > 0 {
                            tr!("Imported {ok} add-ons ({failed} could not be installed).")
                        } else if ok == 1 {
                            tr!("Imported {ok} add-on.")
                        } else if ok > 0 {
                            tr!("Imported {ok} add-ons.")
                        } else if failed > 0 {
                            tr!("Could not install {failed} add-ons.")
                        } else {
                            tr!("All add-ons in that list are already installed.").into()
                        };
                        self.notify(msg);
                        if ok > 0 {
                            self.refresh();
                        }
                    }
                    Err(e) => self.notify(e),
                },
                Msg::DirectoryLoaded(res) => match res {
                    Ok(entries) => {
                        let n = entries.len();
                        self.directory_entries = entries;
                        self.notify(match n {
                            0 => tr!("No add-ons found in that directory.").into(),
                            1 => tr!("Loaded {n} add-on from directory."),
                            _ => tr!("Loaded {n} add-ons from directory."),
                        });
                    }
                    Err(e) => self.notify(e),
                },
                Msg::HistoryExported(res) => match res {
                    Ok(place) => self.notify(tr!("Your history is saved in {place}")),
                    Err(e) => self.notify(e),
                },
                Msg::HistoryImported(res) => match res {
                    Ok(n) => {
                        self.notify(match n {
                            0 => tr!("Nothing new to import: your history already has it all.")
                                .into(),
                            1 => tr!("Imported {n} title into your history."),
                            _ => tr!("Imported {n} titles into your history."),
                        });
                        if n > 0 {
                            self.reload_library();
                            self.load_seen();
                        }
                    }
                    Err(e) => self.notify(e),
                },
                Msg::ProviderChanged(removed, ok, generation, rows) => {
                    if generation == self.catalog_id {
                        self.providers = rows;
                    }
                    self.notify(match (removed, ok) {
                        (true, true) => tr!("Provider removed."),
                        (true, false) => tr!("Could not remove this provider."),
                        (false, true) => tr!("Provider updated."),
                        (false, false) => tr!("Could not update this provider."),
                    });
                    if ok {
                        self.refresh()
                    }
                }
                Msg::Seen(k, ids, ticket) => {
                    self.seen.load(&k, ticket, ids);
                }
                Msg::Marked(k, ids, watched, ok, write) => {
                    // The store's answer replaces the mark that was on its way; a failure
                    // falls back to what the store has. A write for a series no longer on
                    // the page leaves that page alone (it reads the store when it opens).
                    self.seen.settle(&k, write, &ids, watched, ok);
                    if !ok {
                        self.notify(tr!("Could not save this change."));
                    }
                    self.load_seen();
                    self.reload_library();
                }
                Msg::Installed(link, result) => match result {
                    Ok(()) => {
                        // (What was typed since then stays.)
                        if self.link.trim() == link {
                            self.link.clear();
                        }
                        self.notify(tr!("Provider installed."));
                        self.refresh()
                    }
                    Err(why) => self.notify(why),
                },
                _ => (),
            }
        }
        if let Some((typed_at, ref pending)) = self.search_debounce {
            let delay = Duration::from_millis(if self.vibe { 420 } else { 280 });
            if self.page != Page::Search || pending.is_empty() {
                self.search_debounce = None;
            } else if typed_at.elapsed() >= delay {
                let pending = pending.clone();
                self.search_debounce = None;
                if pending == self.query.trim() && !self.answered_whole() {
                    self.search_inner(false);
                }
            } else {
                self.jobs
                    .1
                    .request_repaint_after(delay.saturating_sub(typed_at.elapsed()));
            }
        }
        if let Some(at) = self.rank_at {
            // Not beside a film, nor while titles are rated one after the other: what it would
            // show is on no screen until that is over.
            let rating = self.tv.rate.is_some() && self.on(Page::Picks);
            let busy = self.player.is_some() || self.opening || rating;
            match rank_wait(at.elapsed(), self.rows_done, busy) {
                Some(Duration::ZERO) => {
                    self.rank_at = None;
                    self.rank()
                }
                Some(left) => self.jobs.1.request_repaint_after(left),
                None => {}
            }
        }
    }
    // --- per-episode watched state: the store is the truth, `seen` its picture on the page ---
    /// (Re)read which episodes of the series on the page were watched, and their playback progress.
    fn load_seen(&mut self) {
        let Some(m) = self.detail.clone().filter(|m| is_episodic(&m.kind)) else {
            return;
        };
        let key = m.key();
        let ticket = self.seen.begin(&key);
        let media = (*self.known(&m)).clone();
        let media2 = media.clone();
        let key2 = key.clone();
        self.jobs.run(async move {
            // Progress still on its way to the store counts too.
            backend::flush_progress().await;
            Msg::Seen(key, backend::watched_episodes(&media).await, ticket)
        });
        self.jobs.run(async move {
            backend::flush_progress().await;
            Msg::EpisodeProgress(key2, backend::episode_playback_map(&media2).await)
        });
    }
    /// Mark episodes of `m` watched or not: on the page at once, in the store right behind it.
    fn mark_episodes(&mut self, m: &Film, ids: Vec<String>, watched: bool) {
        if ids.is_empty() {
            return;
        }
        // (The page may know it from another add-on than the library.)
        let page = self.detail.as_ref().filter(|d| same(d, m));
        let key = page.unwrap_or(m).key();
        let write = self.seen.set(&key, &ids, watched);
        let media = (*self.known(m)).clone();
        self.jobs.run(async move {
            backend::flush_progress().await;
            let ok = backend::set_episodes_watched(&media, ids.clone(), watched)
                .await
                .is_ok();
            backend::flush_progress().await;
            Msg::Marked(key, ids, watched, ok, write)
        });
    }
    /// "Mark series watched": every episode that is out, or, once they all are, back to what was
    /// watched before that press (all of them cleared, if none was).
    fn mark_series(&mut self, m: &Film) {
        let list = self.meta.as_deref().map_or(&[][..], |t| &t.episodes);
        let regular = watched::Regular::new(list, backend::now_secs());
        if regular.aired.is_empty() {
            self.notify(regular.nothing());
            return;
        }
        let key = m.key();
        let seen = self.seen.of(&key).cloned().unwrap_or_default();
        let (ids, watched) = if regular.all_in(&seen) {
            let before = self.marked_whole.remove(&key).unwrap_or_default();
            let (mut ids, watched) = regular.press(true);
            ids.retain(|id| !before.contains(id));
            (ids, watched)
        } else {
            self.marked_whole.insert(key, seen);
            regular.press(false)
        };
        self.mark_episodes(m, ids, watched);
    }
    // --- end per-episode watched state ---
    /// Another page comes: what glided on the one before, or waited there for a second press,
    /// does not go on in it.
    fn settle_page(&mut self) {
        self.wheel.reset();
        self.touch.stop();
        view::disarm(&self.jobs.1);
    }
    fn nav(&mut self, page: Page) {
        self.settle_page();
        if self.opening {
            self.cancel_open();
        }
        self.programme = None;
        self.page = page;
        self.tv.rate = None;
        self.trail.clear();
        self.place = None;
        // The film page's facts go with it (episode lists can be long).
        self.close_title();
        self.feature = 0;
        self.selection = None;
        self.focus = page == Page::Search;
        self.anchor = None;
        self.filter = 0;
        self.channel = None;
        if page != Page::Picks {
            self.picks_saved_only = false;
        }
    }
}
impl eframe::App for App {
    /// Windows and macOS: the interface's surface is composed with alpha over the picture's own
    /// layer (a Direct3D 11 swap chain, the system video layer), so the window clears to nothing
    /// while that layer shows a picture and to opaque black otherwise (eframe's default is
    /// translucent, which an opaque surface never showed).
    #[cfg(any(windows, target_os = "macos"))]
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        if self.player.is_some() && self.presenter.under_layer_active() {
            [0.; 4]
        } else {
            [0., 0., 0., 1.]
        }
    }

    /// On a television the page takes Up and Down from egui (see `view::tvnav`): egui's cone
    /// sent Up from a right-hand poster to the bar, and Down from the Search field nowhere.
    ///
    /// On the pages a finger scrolls the way Android lists do (see `touch`); the player
    /// reads its own gestures from the raw touches.
    fn raw_input_hook(&mut self, ctx: &Context, raw_input: &mut RawInput) {
        // Android reports the back gesture and a remote's Back as the browser's Back key; every
        // screen takes Escape as "back".
        for e in &mut raw_input.events {
            if let Event::Key { key, .. } = e {
                if *key == Key::BrowserBack {
                    *key = Key::Escape;
                }
            }
        }
        if crate::is_tv() {
            let now = raw_input.time.unwrap_or_else(|| ctx.input(|i| i.time));
            self.tv.remote.follow(now, &mut raw_input.events);
            if self.player.is_some() || self.lights.as_ref().is_some_and(view::Lights::covers) {
                self.tv.pointer.forget(&mut raw_input.events);
                self.tv.remote.forget(&mut raw_input.events);
            }
        }
        if self.player.is_some() {
            self.wheel.reset();
            self.touch.reset(ctx, &mut raw_input.events);
        } else {
            // The wheel first, so the touch scroller's own wheel deltas are not boosted.
            let now = raw_input.time.unwrap_or_else(|| ctx.input(|i| i.time));
            self.wheel.hook(raw_input, now, self.reduce_motion);
            self.touch.hook(ctx, raw_input);
        }
        // Whoever presses on does not wait for a page still on its way.
        if raw_input.events.iter().any(|e| {
            matches!(
                e,
                Event::Key {
                    pressed: true,
                    repeat: false,
                    ..
                }
            ) || matches!(e, Event::PointerButton { pressed: true, .. })
        }) {
            self.motion.hurry();
        }
        // The moments told have the keys and the pointer, whatever is under them.
        if let Some(l) = self.lights.as_mut().filter(|l| l.covers()) {
            match l.prints() {
                Some(prints) => prints.hook(&mut raw_input.events),
                None => l.hook(&mut raw_input.events),
            }
        }
        let dark = self.lights.as_ref().is_some_and(view::Lights::covers);
        if self.player.is_none() && dark {
            // Only Back means something while a film opens.
            raw_input.events.retain(|e| match e {
                Event::Key { key, .. } => *key == Key::Escape,
                Event::Text(_) | Event::Paste(_) => false,
                _ => true,
            });
        } else if crate::is_tv() && self.player.is_none() {
            // Pointer mode first (it holds OK back to tell a long press from a click), then one
            // thing after the other: the spine, the page that moves its own focus (it claimed the
            // remote while it drew), Settings' rows.
            let screen = ctx.content_rect();
            let menu = self.tv.keys.take_menu();
            self.tv.pointer.hold = match cfg!(feature = "webos") {
                false => view::Hold::Arrow,
                true if menu => view::Hold::Menu,
                true => view::Hold::Ok,
            };
            if self
                .tv
                .pointer
                .hook(ctx, raw_input, screen, screen.height() / 1080.)
            {
                ctx.request_repaint();
            }
            if self.tv.remote.in_turn(&mut raw_input.events) {
                ctx.request_repaint();
            }
            // What pointer mode left are the remote's own presses: keys are in hand.
            crate::glass::keys_taken(ctx, &raw_input.events);
            self.tv_spine_keys(ctx, raw_input);
            self.tv.keys.hook(ctx, raw_input);
            view::swallow_travel(ctx, raw_input);
        }
    }
    /// Also called while the window is hidden, unlike `ui`.
    fn logic(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        #[cfg(not(target_os = "android"))]
        if crate::gpu::device_lost() {
            return self.start_anew();
        }
        #[cfg(target_os = "macos")]
        crate::links_macos::wakes(ctx);
        #[cfg(any(windows, target_os = "linux"))]
        use crate::instance::{self, Request};
        // Veylo was started again: this copy opens what that one was given, in front.
        #[cfg(any(windows, target_os = "linux"))]
        if let Some(request) = instance::take(ctx) {
            match request {
                Request::Show => {}
                Request::Link(raw) => {
                    if let Some(link) = addons::parse_deep_link(&raw) {
                        crate::keep_launch_link(link);
                    }
                }
                Request::File(path) => self.local(&path),
            }
            instance::raise(ctx);
        }
        #[cfg(not(target_os = "android"))]
        self.take_link();
        // A film goes on behind another window, and at its end the next episode begins there.
        if self.player.is_some() || self.opening {
            self.events();
        }
        if let Some(action) = self.player.as_mut().and_then(|p| p.hidden(ctx)) {
            self.player_action(action);
        }
    }
    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = &root.ctx().clone();
        let start = self.profile.as_ref().map(|_| Instant::now());
        // The video layer under the UI follows the window and the screen before anything is
        // painted, so the whole frame agrees on who shows the picture.
        #[cfg(target_os = "macos")]
        self.presenter.sync_under_layer(ctx);
        // A list still gliding after the finger lifted asks for its next frame; a settled
        // one asks for none.
        if self.touch.needs_frame() || self.wheel.needs_frame() {
            ctx.request_repaint();
        }
        // Scale large windows in logical points. Preserve manual zoom and OS DPI.
        let zoom = ctx.zoom_factor();
        let size = ctx.content_rect().size() * zoom;
        let desired = (size.x / 1720.).min(size.y / 970.).clamp(1., 2.);
        let desired = (desired * 8.).round() / 8.;
        if !crate::is_tv() && zoom == self.auto_zoom && desired != zoom {
            self.auto_zoom = desired;
            ctx.set_zoom_factor(desired);
        }
        // A television is read from the sofa: its type grows with the screen's height.
        if crate::is_tv() {
            let native = ctx.native_pixels_per_point().unwrap_or(1.);
            let high = ctx.content_rect().height() * ctx.pixels_per_point();
            if high > 0. {
                let tv = tv_zoom(high, native);
                if tv != zoom {
                    ctx.set_zoom_factor(tv);
                }
            }
        }
        // (Drawn for the third time, it is on the screen.)
        #[cfg(not(target_os = "android"))]
        if ctx.cumulative_frame_nr() >= 3 {
            crate::updater::shown();
        }
        self.events();
        if backend::take_download_trouble() {
            self.notify(tr!("Couldn\u{2019}t delete that download."));
        }
        if self.spoken != crate::lang::current() {
            self.spoken = crate::lang::current();
            self.relabel();
        }
        #[cfg(feature = "webos-dev")]
        if let Some(target) = crate::webos::take_open() {
            self.open_video(target, "Test clip".into());
        }
        crate::picks_ai::hold(self.player.is_some() || self.opening);
        // A set's memory is the film's for as long as it plays (see `art::Cache::let_go`).
        let small = crate::is_tv() || cfg!(target_os = "android");
        let plays = self.player.is_some() && self.lights.is_none();
        if small && plays && !std::mem::replace(&mut self.rested, plays) {
            self.art.let_go();
            self.left_at.clear();
        }
        self.rested &= plays;
        #[cfg(target_os = "android")]
        self.poll_android(ctx);
        let account_update = self.account.poll();
        if account_update.viewer {
            // Another viewer's library took this one's place: their taste and searches too.
            self.history = backend::load_history();
            self.forget_taste();
            self.next_up.clear();
            self.last_played = None;
        }
        if account_update.config {
            // Synced add-ons (including RD-configured ones) or settings arrived: reload providers,
            // catalogs, library and watched episodes right away.
            self.refresh();
            self.load_seen();
        } else if account_update.library {
            // A sync can bring watched episodes or add-ons from another device too.
            self.reload_library();
            self.reload_providers();
            self.load_seen();
        }
        if let Some(path) =
            ctx.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf()))
        {
            self.given(&path);
        }
        if self.player.is_none() {
            self.freshen();
        }
        // What the last film left in the graphics memory goes, now that it is over.
        if self.player.is_none() {
            let corner = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::splat(1.));
            if let Some(rest) = self.presenter.rest(corner) {
                root.painter().add(rest);
            }
        }
        // In the dark the page is not there: nothing of it is drawn, and nothing takes a key.
        let dark = self.lights.as_ref().is_some_and(view::Lights::covers);
        // Nor in the last frame before Veylo leaves a television's screen.
        #[cfg(target_os = "android")]
        let dark = if crate::android::leaves() && self.player.is_none() {
            self.art.let_all_go();
            true
        } else {
            dark
        };
        // A picture on a layer of its own under the window shows through a transparent panel.
        let under_layer = self.player.is_some() && self.presenter.under_layer_active();
        CentralPanel::default()
            .frame(Frame::NONE.fill(if under_layer {
                egui::Color32::TRANSPARENT
            } else {
                view::BLACK
            }))
            .show(root, |ui| {
                let action = match &mut self.player {
                    Some(session) => session.show(ui, &self.presenter, self.reduce_motion),
                    None if dark => None,
                    None => {
                        self.view(ui);
                        None
                    }
                };
                if let Some(action) = action {
                    self.player_action(action);
                }
            });
        self.lights(ctx);
        // A glide whose wheel no list took has reached the end of its list.
        let unconsumed = ctx.input(|i| i.smooth_scroll_delta);
        self.touch.after_frame(unconsumed);
        self.wheel.after_frame(unconsumed);
        if let (Some(t), Some(batch)) = (start, self.profile.as_mut()) {
            batch.push(t.elapsed().as_micros() as u64);
            if batch.len() == 60 {
                batch.sort_unstable();
                eprintln!(
                    "Veylo profile 60 UI updates (us) p50={} p95={}",
                    batch[29], batch[56]
                );
                batch.clear();
            }
        }
    }
    /// Android, webOS: the window's pixels carry alpha since the video layer sits under it (the
    /// interface is see-through only where the player screen opens it onto the picture), so a
    /// frame starts opaque instead of eframe's translucent default.
    #[cfg(any(target_os = "android", feature = "webos"))]
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0., 0., 0., 1.]
    }
    fn on_exit(&mut self, _gl: Option<&egui_glow::glow::Context>) {
        self.leave();
        #[cfg(not(target_os = "android"))]
        if let Some(ready) = self.update_ready.take() {
            crate::updater::apply_on_exit(&ready);
        }
        // The GL renderer goes while eframe's context is still current.
        self.presenter.destroy_gl();
    }
}
impl App {
    /// The graphics driver was replaced or fell over: Veylo starts anew, on the page of the film
    /// that was on.
    #[cfg(not(target_os = "android"))]
    fn start_anew(&mut self) {
        let on = self.launch.take().filter(|_| self.player.is_some());
        let (mut link, mut file) = (None, None);
        match on {
            Some(Launch {
                source: Some((m, _)),
                ..
            }) => {
                link = addons::title_link(&m.kind, &m.id);
            }
            Some(other) => {
                file = Some(std::path::PathBuf::from(other.link.url)).filter(|path| path.is_file());
            }
            None => {}
        }
        self.leave();
        crate::start_anew(link, file);
    }
    /// Everything is written that is to be there next time.
    fn leave(&mut self) {
        let leaves_film = self.player.is_some();
        #[cfg(any(windows, target_os = "linux"))]
        crate::instance::close();
        self.player = None;
        crate::player::moments::settle(Duration::from_millis(1500));
        backend::runtime().unwrap().block_on(async {
            backend::flush_progress().await;
            if leaves_film {
                backend::sync_soon();
            }
            // The device the film goes on with should find it where it was left here.
            backend::sync_before_leaving(Duration::from_secs(2)).await;
        });
        backend::flush_writes();
    }
}
/// A television's zoom: the screen is 540 points high whatever its pixels and the density it
/// reports (Google's own TV scale: 15-point type is 30 pixels at 1080p), in eighths. An LG
/// reports a density of 1 and an Android TV 2: both show the same page at the same size.
fn tv_zoom(height_px: f32, native_ppp: f32) -> f32 {
    let native = if native_ppp.is_finite() && native_ppp > 0. {
        native_ppp
    } else {
        1.
    };
    let raw = height_px / 540. / native;
    let eighths = (raw * 8.).round() / 8.;
    if eighths.is_finite() {
        eighths.clamp(0.5, 4.)
    } else {
        1.
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_television_zooms_with_its_height() {
        // The same 540 points high at 1080p, 4K and 720p, whatever density the set reports.
        assert_eq!(tv_zoom(1080., 1.), 2.);
        assert_eq!(tv_zoom(1080., 2.), 1.);
        assert_eq!(tv_zoom(2160., 1.), 4.);
        assert_eq!(tv_zoom(2160., 2.), 2.);
        assert_eq!(tv_zoom(2160., 4.), 1.);
        // In eighths: 720 / 540 = 1.33, so 1.375.
        assert_eq!(tv_zoom(720., 1.), 1.375);
        // Nonsense from the platform falls back to a density of 1, or to no zoom.
        assert_eq!(tv_zoom(1080., 0.), 2.);
        assert_eq!(tv_zoom(f32::NAN, 1.), 1.);
        assert_eq!(tv_zoom(1.0e9, 1.), 4.);
    }

    /// Regression: a full artwork cache dropped every entry but the page's, including answers
    /// still on their way, so each visible film was asked for again on the next frame.
    #[test]
    fn a_full_artwork_cache_keeps_answers_in_flight() {
        let waiting = Extra::default();
        let known = Extra {
            art: Some(None),
            ..Default::default()
        };
        assert!(extra_kept("a", &waiting, None));
        assert!(!extra_kept("a", &known, None));
        assert!(extra_kept("a", &known, Some("a")));
        assert!(!extra_kept("a", &known, Some("b")));
    }

    fn clips() -> Vec<TrailerClip> {
        vec![
            TrailerClip {
                id: "vKQi3bBA1y8".into(),
                name: "Official Trailer".into(),
                kind: "Trailer".into(),
            },
            TrailerClip {
                id: "bad id!".into(),
                name: "Broken".into(),
                kind: "Clip".into(),
            },
            TrailerClip {
                id: "Way9Dexny3w".into(),
                name: String::new(),
                kind: "Teaser".into(),
            },
        ]
    }

    #[test]
    fn a_theatre_keeps_only_youtube_clips_and_starts_loading() {
        assert!(Theatre::new("Dune".into(), vec![], 0).is_none());
        assert!(Theatre::new("Dune".into(), vec![clips()[1].clone()], 0).is_none());
        let t = Theatre::new("Dune".into(), clips(), 1).unwrap();
        assert_eq!(t.clips.len(), 2, "a malformed id is left out");
        assert_eq!((t.index, &t.phase), (1, &TheatrePhase::Loading));
        assert!(t.overlay());
        // The clip's name, else its kind, after the title.
        assert_eq!(t.clip_title(), "Dune · Teaser");
        assert_eq!(
            Theatre::new("Dune".into(), clips(), 0)
                .unwrap()
                .clip_title(),
            "Dune · Official Trailer"
        );
        assert_eq!(
            Theatre::new("Dune".into(), clips(), 9).unwrap().index,
            0,
            "past the end opens the first"
        );
        assert_eq!(
            t.clip().thumbnail(),
            "https://i.ytimg.com/vi/Way9Dexny3w/hqdefault.jpg"
        );
    }

    #[test]
    fn the_players_clip_list_switches_between_theatre_clips() {
        let mut t = Theatre::new("Dune".into(), clips(), 0).unwrap();
        let mut list = t.lineup_clips();
        assert!(
            list.has_alternatives(),
            "the player offers its Trailers & Clips sheet"
        );
        assert_eq!(list.current(), Some(0));
        // The sheet's second row (or the Next clip pill) names the second clip.
        let next = list.next().unwrap();
        assert_eq!(t.index_of_link(&next.url), Some(1));
        assert_eq!(list.get(0).and_then(|c| t.index_of_link(&c.url)), Some(0));
        assert_eq!(
            t.index_of_link("https://cdn.example.invalid/trailer.mp4"),
            None
        );
        // Once the new clip plays, the list marks it.
        t.index = 1;
        t.phase = TheatrePhase::Playing;
        assert!(!t.overlay());
        assert_eq!(list.mark_current(&next.url), Some(1));
        assert_eq!(t.lineup_clips().current(), Some(1));
    }

    #[test]
    fn a_clip_that_will_not_play_hands_over_to_the_next_trailer() {
        let clip = |id: &str, kind: &str| TrailerClip {
            id: id.into(),
            name: String::new(),
            kind: kind.into(),
        };
        let list = vec![
            clip("aaaaaaaaaaa", "Clip"),
            clip("bbbbbbbbbbb", "Trailer"),
            clip("ccccccccccc", "Teaser"),
            clip("ddddddddddd", "trailer"),
            clip("eeeeeeeeeee", "Clip"),
            clip("fffffffffff", "Clip"),
        ];
        let mut t = Theatre::new("Dune".into(), list, 1).unwrap();
        // A clip picked by hand is the only one tried.
        assert_eq!(t.after_failure(), None);
        assert_eq!(t.index, 1);
        // The Trailer button: the other trailer first, then the rest in their order, a few at most.
        t.tried = Some(vec![]);
        for next in [3, 0, 2] {
            assert_eq!(t.after_failure(), Some(next));
            t.index = next;
        }
        assert_eq!(t.after_failure(), None);
        assert_eq!(t.index, 1, "the card names the title's trailer again");
        // Every clip tried once, never twice.
        let mut two = Theatre::new("Dune".into(), clips(), 0).unwrap();
        two.tried = Some(vec![]);
        assert_eq!(two.after_failure(), Some(1));
        two.index = 1;
        assert_eq!(two.after_failure(), None);
    }

    #[test]
    fn a_trailer_error_keeps_youtubes_reason() {
        let e = anyhow::anyhow!("YouTube returned LOGIN_REQUIRED: Sign in to confirm your age");
        assert_eq!(
            trailer_error(&e),
            "This trailer could not be loaded. YouTube returned LOGIN_REQUIRED: Sign in to confirm your age"
        );
    }

    #[test]
    fn a_poster_is_fetched_ahead_once_after_resting_on_it() {
        let (a, b) = (Id::unique("a"), Id::unique("b"));
        let mut slot = None;
        assert_eq!(dwell_step(&mut slot, a, 10.), Some(DWELL));
        // Sweeping on to another poster starts its own wait.
        assert!(dwell_step(&mut slot, b, 10.2).is_some_and(|left| left > 0.));
        assert!(dwell_step(&mut slot, b, 10.3).is_some_and(|left| left > 0.));
        assert_eq!(dwell_step(&mut slot, b, 10.21 + DWELL), Some(0.));
        assert_eq!(dwell_step(&mut slot, b, 12.), None, "asked for once");
        // Coming back to the first poster waits again.
        assert_eq!(dwell_step(&mut slot, a, 12.), Some(DWELL));
    }

    #[test]
    fn play_is_known_ahead_for_films_and_series_under_way() {
        let media = |v: serde_json::Value| {
            Media::from_json(&v, "https://example.invalid/manifest.json").unwrap()
        };
        let film = media(serde_json::json!({"id": "tt1160419", "type": "movie"}));
        assert_eq!(play_video_ahead(&film).as_deref(), Some("tt1160419"));
        let fresh = media(serde_json::json!({"id": "tt11280740", "type": "series"}));
        assert_eq!(
            play_video_ahead(&fresh),
            None,
            "its details name the episode"
        );
    }

    #[test]
    fn film_key_matches_media_key_and_reuses_its_buffer() {
        let m = Media::from_json(
            &serde_json::json!({"id": "tt0903747", "type": "series"}),
            "https://example.invalid/manifest.json",
        )
        .unwrap();
        let mut buf = String::with_capacity(128);
        let at = buf.as_ptr();
        assert_eq!(film_key(&mut buf, &m), m.key());
        let other =
            Media::from_json(&serde_json::json!({"id": "tt1", "type": "movie"}), "test").unwrap();
        assert_eq!(film_key(&mut buf, &other), other.key());
        assert_eq!(buf.as_ptr(), at, "the scratch buffer is written in place");
    }

    fn film_of(v: serde_json::Value) -> Film {
        Arc::new(Media::from_json(&v, "https://example.invalid/manifest.json").unwrap())
    }

    /// Regression: when TMDB answered before the slowest catalogue and nobody had anything, Search
    /// said "Searching" for ever.
    #[test]
    fn a_search_waits_for_who_has_not_answered() {
        let asked = |catalogs, tmdb| Asked { catalogs, tmdb };
        assert!(asked(false, true).waits(true, true));
        assert!(asked(true, false).waits(true, true));
        assert!(!asked(true, true).waits(true, true));
        // TMDB is not asked, or there is something to show already.
        assert!(!asked(true, false).waits(false, true));
        assert!(!asked(true, false).waits(true, false));
    }

    #[test]
    fn home_is_asked_for_again_when_it_is_old_or_nobody_answered() {
        let now = Instant::now() + Duration::from_secs(10 * 3600);
        let ago = |secs| now - Duration::from_secs(secs);
        assert!(!stale(None, now), "still loading");
        assert!(!stale(Some((ago(3600), 9)), now));
        assert!(stale(Some((ago(5 * 3600), 9)), now));
        assert!(stale(Some((ago(61), 0)), now));
        assert!(!stale(Some((ago(20), 0)), now));
    }

    #[test]
    fn a_shelf_whose_service_failed_stays_as_it_was() {
        let row = |name: &str, id: &str| {
            let film = film_of(serde_json::json!({"id": id, "type": "movie"}));
            (name.to_owned(), vec![film])
        };
        let before = Rows::from([
            (0, row("Popular", "tt1")),
            (1, row("New episodes", "tt2")),
            (2, row("Gone", "tt3")),
        ]);
        // The first came anew; an add-on put in at the top has moved the other one down.
        let mut rows = before.clone();
        rows.insert(0, row("Another add-on", "tt4"));
        rows.insert(1, row("Popular", "tt5"));
        let failed = [(2, "New episodes".to_owned()), (3, "Never seen".to_owned())];
        settle(&mut rows, HashSet::from([2]), &before, &failed);
        let names: Vec<_> = rows.values().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["Another add-on", "Popular", "New episodes"]);
        assert_eq!(rows[&1].1[0].id, "tt5", "the live one");
        assert_eq!(rows[&2].1[0].id, "tt2", "the one from before");
    }

    #[test]
    fn picks_are_ranked_once_things_have_settled_and_nothing_plays() {
        let ms = Duration::from_millis;
        assert_eq!(rank_wait(ms(400), true, false), Some(Duration::ZERO));
        assert_eq!(rank_wait(ms(100), true, false), Some(ms(230)));
        // Shelves are still coming in: not at every one of them, but not never either.
        assert!(rank_wait(ms(400), false, false) > Some(Duration::ZERO));
        assert_eq!(rank_wait(ms(7000), false, false), Some(Duration::ZERO));
        assert_eq!(rank_wait(ms(7000), true, true), None, "a film is on");
    }

    #[test]
    fn artwork_that_lacks_something_is_asked_for_again_and_loses_nothing() {
        let now = Instant::now();
        let mut e = Extra {
            art: Some(None),
            part: Some(now),
            ..Default::default()
        };
        assert!(!e.due(now + ASK_AGAIN / 2) && e.due(now + ASK_AGAIN));
        let art = |logo: Option<&str>, tagline: Option<&str>| backend::Artwork {
            logo: logo.map(str::to_owned),
            tagline: tagline.map(str::to_owned),
            ..Default::default()
        };
        e.take(Some(art(None, Some("In space"))));
        e.take(Some(art(Some("logo"), None)));
        let kept = e.art.clone().unwrap().unwrap();
        assert_eq!(kept.logo.as_deref(), Some("logo"));
        assert_eq!(kept.tagline.as_deref(), Some("In space"));
        // Nobody answered this time: what is there stays.
        e.take(None);
        assert!(e.art.unwrap().unwrap().logo.is_some());
        assert!(ask_again_in(0) < ask_again_in(2) && ask_again_in(40) == Duration::from_secs(60));
    }

    #[test]
    fn a_downloaded_episode_says_which_one_it_is() {
        let show = serde_json::json!({"id": "tt0386676", "type": "series", "releaseInfo": "2005"});
        let show = film_of(show);
        assert_eq!(download_words(&show, "tt0386676:2:4", None), "S2 E4");
        let meta = TitleMeta {
            episodes: vec![backend::Episode {
                id: "tt0386676:2:4".into(),
                season: 2,
                number: 4,
                title: "The Fire".into(),
                original_title: String::new(),
                thumbnail: String::new(),
                overview: String::new(),
                released: String::new(),
            }],
            ..Default::default()
        };
        let words = download_words(&show, "tt0386676:2:4", Some(&meta));
        assert_eq!(words, "S2 E4 \u{b7} The Fire");
        let film =
            film_of(serde_json::json!({"id": "tt1", "type": "movie", "releaseInfo": "1999"}));
        assert_eq!(download_words(&film, "tt1", None), "1999");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_file_with_a_name_that_is_no_text_opens() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let odd = dir.path().join(std::ffi::OsStr::from_bytes(b"caf\xe9.mkv"));
        std::fs::write(&odd, b"film").unwrap();
        let address = local_address(&odd).unwrap();
        assert_eq!(std::fs::read(&address).unwrap(), b"film");
        let plain = dir.path().join("film.mkv");
        assert_eq!(local_address(&plain).as_deref(), plain.to_str());
    }
}
