//! Online subtitles for the player's subtitle sheet: one search per video
//! through the add-ons (and OpenSubtitles), a language filter, and a download
//! (see `fetch`) that core validates and that is put in step with the film
//! before the engine is handed a local file.
//!
//! Network work runs on the backend runtime and never blocks a frame; each
//! finished job asks egui for a repaint. A newer request (another video or
//! another row) cancels the older job and its late answer is dropped. Which
//! row is "selected" comes from the engine's own state (external file in use
//! and subtitles enabled), so turning subtitles off or picking an embedded
//! track clears the check mark. A file the engine confirms is switched on,
//! since the engine keeps an earlier "subtitles off" across loads.
//!
//! Privacy: subtitle URLs stay inside this module and are only passed to
//! `fetch`; errors are reduced to fixed English statuses and
//! never logged or shown. Engine errors are kept only as an in-memory hash
//! (to notice a new one), never as text.

use super::fetch::{self, Fetched, Offer};
use crate::backend::{self, OnlineSubtitle};
use std::{
    collections::hash_map::DefaultHasher,
    future::Future,
    hash::{Hash, Hasher},
    sync::{mpsc, Arc},
    time::{Duration, Instant},
};
use veylo_player::engine::{EngineCommand as Cmd, PlayerHandle};

/// Rows shown at most, like the Flutter sheet (the preferred language, ranked
/// first by the backend, usually fills them).
const MAX_ROWS: usize = 60;
/// After this long without the engine reporting the external file, give up.
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(5);
/// With an older external file already shown, the switch counts as done
/// once this much time passed (and the engine published a newer state)
/// without a new load error.
const CONFIRM_SETTLE: Duration = Duration::from_millis(750);
/// Longest provider text kept in a row label.
const MAX_LABEL_CHARS: usize = 80;
/// The engine's warning for a file it could not read starts like this.
const LOAD_ERROR_PREFIX: &str = "loading subtitles";

const SEARCHING: &str = word!("Searching online subtitles…");
const LOADING: &str = word!("Loading subtitle…");
const UNAVAILABLE: &str = word!("Online subtitles are unavailable");
const NONE_AVAILABLE: &str = word!("No online subtitles available");
const NONE_IN_LANGUAGE: &str = word!("No subtitles in that language for this video");
const LOAD_FAILED: &str = word!("Could not load subtitle");
/// The engine cannot tell this load's outcome apart from an earlier failure.
const NOT_CONFIRMED: &str = word!("Could not confirm the subtitle");

/// A job on the backend runtime. Dropping it cancels the work.
pub(super) struct Job<T> {
    generation: u64,
    rx: mpsc::Receiver<T>,
    task: tokio::task::JoinHandle<()>,
}

impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(super) enum Taken<T> {
    Pending,
    Done(T),
    /// The task ended without an answer (cancelled or panicked).
    Lost,
}

impl<T: Send + 'static> Job<T> {
    pub(super) fn spawn(
        generation: u64,
        ctx: &egui::Context,
        work: impl Future<Output = T> + Send + 'static,
    ) -> Option<Self> {
        let runtime = backend::runtime().ok()?;
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let task = runtime.spawn(async move {
            let out = work.await;
            if tx.send(out).is_ok() {
                ctx.request_repaint();
            }
        });
        Some(Self {
            generation,
            rx,
            task,
        })
    }

    pub(super) fn take(&self) -> Taken<T> {
        match self.rx.try_recv() {
            Ok(value) => Taken::Done(value),
            Err(mpsc::TryRecvError::Empty) => Taken::Pending,
            Err(mpsc::TryRecvError::Disconnected) => Taken::Lost,
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
enum Phase {
    #[default]
    Idle,
    Searching,
    Ready,
    Failed,
}

/// A non-reversible marker of an engine error: enough to notice that the
/// error changed, never its text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct ErrorMark {
    fingerprint: u64,
    /// The error is the engine's "could not read a subtitle file".
    load: bool,
}

impl ErrorMark {
    fn of(error: &str) -> Self {
        let mut hasher = DefaultHasher::new();
        error.hash(&mut hasher);
        Self {
            fingerprint: hasher.finish(),
            load: error.starts_with(LOAD_ERROR_PREFIX),
        }
    }
}

/// A file handed to the engine, waiting for its state to show it.
struct Confirm {
    index: usize,
    /// It was put in step with the film, or is.
    in_step: bool,
    sent_rev: u64,
    error_before: Option<ErrorMark>,
    had_external: bool,
    was_using: bool,
    at: Instant,
}

/// The few engine state fields this module reads.
#[derive(Clone, Copy)]
struct View<'a> {
    rev: u64,
    has_external: bool,
    using_external: bool,
    subtitles_enabled: bool,
    error: Option<&'a str>,
}

/// Pending automatic subtitle pick once a search finishes.
struct AutoPick {
    lang_key: String,
    lang_label: String,
    forced_only: bool,
}

/// Online subtitle search and download for one player session.
#[derive(Default)]
pub(super) struct Online {
    /// `(kind, video id)` of the search the list belongs to.
    key: Option<(String, String)>,
    phase: Phase,
    list: Vec<OnlineSubtitle>,
    language: Option<String>,
    /// The viewer's preferred subtitle language from Settings, as a display name ("Italian");
    /// the filter starts on it once a search answers with rows in it.
    preferred: Option<String>,
    search_generation: u64,
    fetch_generation: u64,
    search_job: Option<Job<Result<Vec<OnlineSubtitle>, ()>>>,
    fetch_job: Option<(usize, Job<Option<Fetched>>)>,
    /// That one chooses among several for the player.
    fetches_any: bool,
    /// A validated local file to hand to the engine on the next poll.
    ready: Option<Fetched>,
    confirm: Option<Confirm>,
    /// The row whose file the engine holds as its external subtitle.
    active: Option<usize>,
    /// The engine shows its external subtitle right now (in use and enabled).
    showing_external: bool,
    /// Somebody asked for this list; else the player did, at the start of the film.
    asked: bool,
    /// Pending automatic pick once the search finishes.
    auto_pick: Option<AutoPick>,
    /// Display label and forced flag of an auto-downloaded subtitle waiting for confirmation.
    auto_label: Option<(String, bool)>,
    /// One-shot OSD flash when an auto-downloaded subtitle is confirmed loaded.
    flash: Option<String>,
    note: Option<String>,
    ctx: Option<egui::Context>,
    /// The file that plays, and when its own lines begin, for subtitles in step with it.
    film: backend::SubtitlesFor,
    said: Arc<[f64]>,
}

/// Which of the files on offer an automatic pick is made of.
#[derive(Clone, Copy, PartialEq)]
enum Of {
    Any,
    ThisOne,
}

/// The preferred subtitle language from Settings as a display name ("Italian"), `None` for
/// "same as audio" or when unset.
pub(super) fn preferred_language() -> Option<String> {
    let key = preferred_language_key()?;
    crate::addons::language(&key).map(|l| l.label.to_owned())
}

/// The preferred subtitle language from Settings as its key ("italian"), `None` for "same as
/// audio" or when unset.
pub(super) fn preferred_language_key() -> Option<String> {
    backend::shared_settings().subtitle_language.clone()
}

impl Online {
    /// A search that starts filtered on `preferred` (a language display name) when it has rows.
    pub(super) fn with_preferred(preferred: Option<String>) -> Self {
        Self {
            preferred: preferred
                .map(|p| p.trim().to_owned())
                .filter(|p| !p.is_empty()),
            ..Self::default()
        }
    }

    /// Which file they are for from now on, and when its own lines begin.
    pub(super) fn for_film(&mut self, film: backend::SubtitlesFor, said: Arc<[f64]>) {
        (self.film, self.said) = (film, said);
    }

    /// Collects finished jobs, hands a downloaded file to the engine and
    /// reads which subtitle the engine shows. Call once per frame. Returns a
    /// short OSD message when an auto-downloaded subtitle is confirmed on screen.
    pub(super) fn poll(&mut self, handle: &PlayerHandle) -> Option<String> {
        self.collect();
        if self.phase == Phase::Ready
            && self.auto_pick.is_some()
            && self.fetch_job.is_none()
            && self.ready.is_none()
            && self.confirm.is_none()
            && self.active.is_none()
        {
            if let Some(ctx) = self.ctx.clone() {
                self.try_auto_pick(&ctx);
            }
        }
        let state = handle.state_arc();
        let view = View {
            rev: handle.state_rev(),
            has_external: state.has_external_subtitle,
            using_external: state.using_external_subtitle,
            subtitles_enabled: state.subtitle_enabled,
            // A file the engine could not read is a recoverable `warning`.
            error: state.warning.as_deref(),
        };
        if let Some(it) = self.ready.take() {
            if it.fits.is_some() {
                // It is in step as it is: a delay set by hand was another file's.
                let _ = handle.send(Cmd::SetSubtitleDelay(0.));
            }
            if handle.send(Cmd::LoadExternalSubtitle(it.file)).is_ok() {
                self.sent(it.row, it.fits.is_some(), view, Instant::now());
            } else {
                self.auto_label = None;
                self.note = Some(LOAD_FAILED.into());
            }
        }
        if self.observe(view, Instant::now()) {
            // The engine carries an earlier "off" over to a new file.
            let _ = handle.send(Cmd::SetSubtitleEnabled(true));
        }
        if self.confirm.is_some() {
            if let Some(ctx) = &self.ctx {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        }
        self.flash.take()
    }

    /// Searches online subtitles and automatically loads the first row in
    /// `lang_key` (e.g. `"italian"`). When `forced_only` is true, only forced /
    /// foreign-parts rows qualify (otherwise nothing is loaded). Cancelled
    /// immediately if the viewer makes any manual subtitle choice.
    pub(super) fn auto_download(
        &mut self,
        kind: &str,
        video: &str,
        lang_key: &str,
        lang_label: &str,
        forced_only: bool,
        ctx: &egui::Context,
    ) {
        self.ctx = Some(ctx.clone());
        self.preferred = Some(lang_label.to_owned());
        self.auto_pick = Some(AutoPick {
            lang_key: lang_key.to_owned(),
            lang_label: lang_label.to_owned(),
            forced_only,
        });
        let same = self
            .key
            .as_ref()
            .is_some_and(|(k, v)| k == kind.trim() && v == video.trim());
        if same && self.phase == Phase::Ready {
            self.try_auto_pick(ctx);
        } else {
            self.search(kind, video, false, ctx);
        }
    }

    /// Searches once per video; asking again for the same video while a
    /// search runs or after it answered does nothing (a failed one retries,
    /// and one somebody `asked` for comes after the player's own, which
    /// does not wait for what tells the file from others).
    pub(super) fn search(&mut self, kind: &str, video: &str, asked: bool, ctx: &egui::Context) {
        self.ctx = Some(ctx.clone());
        let Some(generation) = self.begin_search(kind, video, asked) else {
            return;
        };
        let (kind, video) = (kind.trim().to_owned(), video.trim().to_owned());
        let film = self.film.clone();
        let work = async move {
            let found = backend::online_subtitles(&kind, &video, &film).await;
            found.map_err(|_| ())
        };
        match Job::spawn(generation, ctx, work) {
            Some(job) => self.search_job = Some(job),
            None => self.finish_search(generation, Err(())),
        }
    }

    /// A fixed, short line for the sheet (never a provider error or URL).
    pub(super) fn status(&self) -> Option<&str> {
        if self.fetch_job.is_some() || self.ready.is_some() || self.confirm.is_some() {
            return Some(LOADING);
        }
        if self.phase == Phase::Searching {
            return Some(SEARCHING);
        }
        if let Some(note) = &self.note {
            return Some(note);
        }
        match self.phase {
            Phase::Failed if self.list.is_empty() => Some(UNAVAILABLE),
            Phase::Ready if self.matches().next().is_none() => Some(if self.language.is_some() {
                NONE_IN_LANGUAGE
            } else {
                NONE_AVAILABLE
            }),
            _ => None,
        }
    }

    /// Rows for the sheet under the language filter: original index (for
    /// [`select`](Self::select)), label and whether the engine shows it.
    pub(super) fn results(&self) -> Vec<(usize, String, bool)> {
        self.matches()
            .take(MAX_ROWS)
            .map(|(i, sub)| {
                let selected = self.showing_external && self.active == Some(i);
                (i, label(sub), selected)
            })
            .collect()
    }

    /// Downloads one row through core and shows it once validated. Picking
    /// the row being loaded or already shown does nothing; picking another
    /// cancels the earlier download.
    pub(super) fn select(&mut self, index: usize, ctx: &egui::Context) {
        self.auto_pick = None;
        self.auto_label = None;
        if self.fetches_any {
            // What the player was choosing gives way, also where this one was among them.
            self.cancel_fetch();
        }
        self.fetch_best(vec![index], Of::ThisOne, ctx);
    }

    /// Fetches the one of these rows (the best guess first) that fits the film best.
    fn fetch_best(&mut self, rows: Vec<usize>, of: Of, ctx: &egui::Context) {
        self.ctx = Some(ctx.clone());
        let Some(index) = rows.first().copied() else {
            return;
        };
        let Some(generation) = self.begin_fetch(index) else {
            return;
        };
        let offers = rows
            .into_iter()
            .filter_map(|row| offer(row, self.list.get(row)?));
        self.fetches_any = of == Of::Any;
        let work = fetch::best(offers.collect(), self.said.clone());
        match Job::spawn(generation, ctx, work) {
            Some(job) => self.fetch_job = Some((index, job)),
            None => self.finish_fetch(generation, index, None),
        }
    }

    fn try_auto_pick(&mut self, ctx: &egui::Context) {
        let Some(pick) = self.auto_pick.take() else {
            return;
        };
        let titles = &self.film.titles;
        let mut rows = in_language(&self.list, &pick.lang_key, pick.forced_only, titles);
        if pick.forced_only {
            // Their few lines do not tell whether they fit.
            rows.truncate(1);
        }
        if rows.is_empty() {
            return;
        }
        self.auto_label = Some((pick.lang_label, pick.forced_only));
        self.fetch_best(rows, Of::Any, ctx);
    }

    /// Languages offered, most subtitles first; empty when there is only one.
    pub(super) fn languages(&self) -> Vec<String> {
        let mut counts: Vec<(String, usize)> = Vec::new();
        for sub in &self.list {
            let language = sub.language.trim();
            if language.is_empty() {
                continue;
            }
            match counts.iter_mut().find(|(l, _)| l == language) {
                Some((_, n)) => *n += 1,
                None => counts.push((language.to_owned(), 1)),
            }
        }
        if counts.len() < 2 {
            return Vec::new();
        }
        counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        counts.into_iter().map(|(l, _)| l).collect()
    }

    /// Filters the rows to a language (`None` or blank shows all). A name
    /// the list carries exactly is matched exactly ("Portuguese" leaves out
    /// "Portuguese (Brazil)"); other text matches names and codes loosely.
    pub(super) fn set_language(&mut self, language: Option<String>) {
        self.language = language
            .map(|l| l.trim().to_owned())
            .filter(|l| !l.is_empty());
    }

    /// The file the engine holds has the foreign parts only.
    pub(super) fn holds_forced(&self) -> bool {
        let row = self.active.and_then(|i| self.list.get(i));
        row.is_some_and(|r| is_online_forced(r, &self.film.titles))
    }

    /// The language code of the file the engine holds.
    pub(super) fn active_language(&self) -> Option<&str> {
        let row = self.active.and_then(|i| self.list.get(i))?;
        Some(row.code.trim()).filter(|c| !c.is_empty())
    }

    /// The language filter in use.
    pub(super) fn language(&self) -> Option<&str> {
        self.language.as_deref()
    }

    /// The viewer chose Off or an embedded track: any download, file not yet
    /// sent or unconfirmed load is dropped, so a late answer neither switches
    /// the subtitle back nor turns subtitles on.
    pub(super) fn cancel_selection(&mut self) {
        self.auto_pick = None;
        self.auto_label = None;
        self.flash = None;
        if self.confirm.is_some() {
            // The engine may already hold the new file: which row it holds is unknown.
            self.active = None;
        }
        self.cancel_fetch();
        self.note = None;
    }

    // ------------------------------------------------------------ internals

    fn collect(&mut self) {
        if let Some(job) = &self.search_job {
            let generation = job.generation;
            match job.take() {
                Taken::Pending => {}
                Taken::Done(result) => self.finish_search(generation, result),
                Taken::Lost => self.finish_search(generation, Err(())),
            }
        }
        if let Some((index, job)) = &self.fetch_job {
            let (index, generation) = (*index, job.generation);
            match job.take() {
                Taken::Pending => {}
                Taken::Done(result) => self.finish_fetch(generation, index, result),
                Taken::Lost => self.finish_fetch(generation, index, None),
            }
        }
    }

    /// Starts a search unless the same video is already searched; returns
    /// the search's generation.
    fn begin_search(&mut self, kind: &str, video: &str, asked: bool) -> Option<u64> {
        let (kind, video) = (kind.trim(), video.trim());
        if video.is_empty() {
            return None;
        }
        let same = self
            .key
            .as_ref()
            .is_some_and(|(k, v)| k == kind && v == video);
        let anew = asked && !self.asked;
        if same && matches!(self.phase, Phase::Searching | Phase::Ready) && !anew {
            return None;
        }
        if !same {
            // Another video: nothing of the last one applies any more.
            self.key = Some((kind.to_owned(), video.to_owned()));
            self.language = None;
            self.cancel_fetch();
            self.active = None;
            self.list.clear();
        }
        // (The list there is stays until the new one is here.)
        self.asked = asked;
        self.search_job = None;
        self.note = None;
        self.search_generation += 1;
        self.phase = Phase::Searching;
        Some(self.search_generation)
    }

    fn finish_search(&mut self, generation: u64, result: Result<Vec<OnlineSubtitle>, ()>) {
        if generation != self.search_generation || self.phase != Phase::Searching {
            return;
        }
        self.search_job = None;
        match result {
            Ok(list) => {
                self.renew(list);
                self.phase = Phase::Ready;
                if self.language.is_none() {
                    // Start on the preferred language, named as the rows name it, when any
                    // row is in it; otherwise every language stays listed.
                    self.language = self.preferred.as_deref().and_then(|p| {
                        self.languages()
                            .into_iter()
                            .find(|l| l.eq_ignore_ascii_case(p))
                    });
                }
            }
            // (What an earlier one found can still be had.)
            Err(()) if !self.list.is_empty() => {
                self.asked = false;
                self.phase = Phase::Ready;
                self.note = Some(UNAVAILABLE.into());
            }
            Err(()) => self.phase = Phase::Failed,
        }
    }

    /// Another list for the same film. The file on screen, or on its way there, keeps its row:
    /// at the end where the new one does not have it.
    fn renew(&mut self, list: Vec<OnlineSubtitle>) {
        let old = std::mem::replace(&mut self.list, list);
        let mut place = |row: usize| -> Option<usize> {
            let sub = old.get(row)?;
            let known = self.list.iter().position(|s| s.url == sub.url);
            Some(known.unwrap_or_else(|| {
                self.list.push(sub.clone());
                self.list.len() - 1
            }))
        };
        self.active = self.active.and_then(&mut place);
        if let Some(confirm) = &mut self.confirm {
            confirm.index = place(confirm.index).unwrap_or(confirm.index);
        }
        // One still being fetched would come back with a row of the old list.
        if self.fetch_job.is_some() || self.ready.is_some() {
            self.auto_label = None;
            self.cancel_fetch();
        }
    }

    /// Starts a download unless that row is loading or shown already;
    /// returns its generation.
    fn begin_fetch(&mut self, index: usize) -> Option<u64> {
        if self.phase != Phase::Ready {
            return None;
        }
        if offer(index, self.list.get(index)?).is_none() {
            self.note = Some(LOAD_FAILED.into());
            return None;
        }
        let loading = self.fetch_job.as_ref().map(|(i, _)| *i) == Some(index)
            || self.ready.as_ref().map(|f| f.row) == Some(index)
            || self.confirm.as_ref().map(|c| c.index) == Some(index);
        let shown = self.showing_external && self.active == Some(index);
        if loading || shown {
            return None;
        }
        self.cancel_fetch();
        self.note = None;
        Some(self.fetch_generation)
    }

    fn finish_fetch(&mut self, generation: u64, index: usize, result: Option<Fetched>) {
        let current = self.fetch_job.as_ref().map(|(i, job)| (*i, job.generation));
        let pending_here = current.is_none_or(|c| c == (index, generation));
        if generation != self.fetch_generation || !pending_here {
            return;
        }
        self.fetch_job = None;
        self.ready = result;
        if self.ready.is_none() {
            self.auto_label = None;
            self.note = Some(LOAD_FAILED.into());
        }
    }

    /// Drops any download, file waiting to be sent or confirmation, so their
    /// late answers are ignored.
    fn cancel_fetch(&mut self) {
        self.fetch_generation += 1;
        self.fetches_any = false;
        self.fetch_job = None;
        self.ready = None;
        self.confirm = None;
    }

    fn sent(&mut self, index: usize, in_step: bool, view: View, now: Instant) {
        self.confirm = Some(Confirm {
            index,
            in_step,
            sent_rev: view.rev,
            error_before: view.error.map(ErrorMark::of),
            had_external: view.has_external,
            was_using: view.has_external && view.using_external,
            at: now,
        });
    }

    /// Reads the engine state; returns `true` when the requested file was
    /// just confirmed while subtitles are off, so the caller turns them on.
    fn observe(&mut self, view: View, now: Instant) -> bool {
        self.showing_external = view.using_external && view.subtitles_enabled;
        if !view.has_external && self.confirm.is_none() {
            // No external file in this engine (a new source): nothing of ours is loaded.
            self.active = None;
        }
        let Some(confirm) = &self.confirm else {
            return false;
        };
        let mark = view.error.map(ErrorMark::of);
        let failed = mark.is_some_and(|m| m.load && Some(m) != confirm.error_before);
        let waited = now.saturating_duration_since(confirm.at);
        let using = view.has_external && view.using_external;
        // The engine's state changed in a way only a successful load causes.
        let strong = using && (!confirm.had_external || !confirm.was_using);
        // An external file was already in use and the engine still shows an
        // earlier load error: a new failure would leave the state unchanged,
        // so success cannot be told apart from it.
        let blind = confirm.was_using && confirm.error_before.is_some_and(|m| m.load);
        let settled = waited >= CONFIRM_SETTLE && view.rev > confirm.sent_rev;
        let weak = using && !blind && settled;
        let (index, in_step) = (confirm.index, confirm.in_step);
        let mut enable = false;
        if failed {
            self.confirm = None;
            self.auto_label = None;
            self.note = Some(LOAD_FAILED.into());
        } else if strong || weak {
            self.confirm = None;
            self.loaded(index, in_step);
            enable = !view.subtitles_enabled;
        } else if blind && using && settled {
            self.confirm = None;
            self.auto_label = None;
            // The engine shows this file or the previous one: mark neither.
            self.active = None;
            self.note = Some(NOT_CONFIRMED.into());
        } else if waited >= CONFIRM_TIMEOUT {
            let had_external = confirm.had_external;
            self.confirm = None;
            if view.has_external && !had_external {
                // Loaded, but subtitles were turned off meanwhile.
                self.loaded(index, in_step);
            } else {
                self.auto_label = None;
                self.note = Some(LOAD_FAILED.into());
            }
        }
        if !view.has_external && self.confirm.is_none() {
            self.active = None;
        }
        enable
    }

    fn loaded(&mut self, index: usize, in_step: bool) {
        self.active = Some(index);
        let language = self
            .list
            .get(index)
            .map(|s| language_label(&s.language))
            .unwrap_or_else(|| tr!("Subtitle").into());
        if let Some((label, forced)) = self.auto_label.take() {
            self.flash = Some(if forced {
                tr!("Subtitles: {label} (forced, downloaded)")
            } else {
                tr!("Subtitles: {label} (downloaded)")
            });
        }
        self.note = Some(if in_step {
            tr!("Subtitles: {language}, in step with the film")
        } else {
            tr!("Subtitles: {language}")
        });
    }

    fn matches(&self) -> impl Iterator<Item = (usize, &OnlineSubtitle)> + '_ {
        let query = self.language.as_deref().map(str::to_lowercase);
        let exact = query
            .as_deref()
            .is_some_and(|q| self.list.iter().any(|s| named(s, q)));
        self.list
            .iter()
            .enumerate()
            .filter(move |(_, sub)| match query.as_deref() {
                None => true,
                Some(q) if exact => named(sub, q),
                Some(q) => {
                    sub.language.to_lowercase().contains(q)
                        || sub.code.trim().eq_ignore_ascii_case(q)
                }
            })
    }
}

/// Where a row's file is, and the language to read it in.
fn offer(row: usize, sub: &OnlineSubtitle) -> Option<Offer> {
    let words = [sub.code.trim(), sub.language.trim()];
    let lang = words.into_iter().find(|l| !l.is_empty());
    let url = sub.url.trim();
    (!url.is_empty()).then(|| Offer {
        row,
        url: url.to_owned(),
        lang: lang.map(str::to_owned),
    })
}

/// The rows in a language (a key of `addons::LANGUAGES`): those with every line, or any where
/// there is none of those; with `forced` those with the foreign parts only.
fn in_language(list: &[OnlineSubtitle], key: &str, forced: bool, titles: &[String]) -> Vec<usize> {
    let speaks = |sub: &OnlineSubtitle| {
        !sub.url.trim().is_empty()
            && crate::playback::config::track_speaks(&sub.code, &sub.language, key)
    };
    let all: Vec<usize> = (0..list.len()).filter(|i| speaks(&list[*i])).collect();
    let (parts, full): (Vec<_>, Vec<_>) =
        (all.iter()).partition(|i| is_online_forced(&list[**i], titles));
    if forced {
        parts
    } else if full.is_empty() {
        all
    } else {
        full
    }
}

/// Those with every line in the first of `languages` (keys of `addons::LANGUAGES`) there are any in.
/// `titles`: the film's names.
pub(super) fn offers(list: &[OnlineSubtitle], languages: &[&str], titles: &[String]) -> Vec<Offer> {
    let full = |key: &&str| -> Vec<Offer> {
        (in_language(list, key, false, titles).into_iter())
            .filter(|i| !is_online_forced(&list[*i], titles))
            .filter_map(|i| offer(i, &list[i]))
            .collect()
    };
    let mut found = languages.iter().map(full);
    found.find(|offers| !offers.is_empty()).unwrap_or_default()
}

/// Whether an online subtitle row advertises itself as forced / foreign-parts only. `titles`: what
/// the film is called, which its release is too.
fn is_online_forced(sub: &OnlineSubtitle, titles: &[String]) -> bool {
    use crate::playback::config::{is_forced_name, is_forced_release};
    let release = sub.release.as_deref();
    is_forced_name(&sub.language) || release.is_some_and(|r| is_forced_release(r, titles))
}

/// The subtitle's language is exactly `query` (lower case).
fn named(sub: &OnlineSubtitle, query: &str) -> bool {
    sub.language.trim().to_lowercase() == query
}

/// "Italian · Movie.2024.1080p.WEB-DL", the release left out when it is
/// missing or looks like a link, or when it is certain that they fit.
fn label(sub: &OnlineSubtitle) -> String {
    let language = language_label(&sub.language);
    if sub.exact {
        return tr!("{language} · made for this file");
    }
    match sub.release.as_deref().and_then(safe_text) {
        Some(release) => format!("{language} · {release}"),
        None => language,
    }
}

/// The language as shown, "Subtitle" when missing or unsafe.
fn language_label(language: &str) -> String {
    safe_text(crate::lang::say(language.trim())).unwrap_or_else(|| tr!("Subtitle").into())
}

/// Provider text fit for a label: one clean, bounded line, or `None` when
/// empty or when it looks like a link or a path.
fn safe_text(text: &str) -> Option<String> {
    let text = clean(text);
    if text.is_empty() || looks_like_link(&text) {
        return None;
    }
    if text.chars().count() <= MAX_LABEL_CHARS {
        return Some(text);
    }
    let cut: String = text.chars().take(MAX_LABEL_CHARS - 1).collect();
    Some(format!("{}…", cut.trim_end()))
}

/// Provider text on one line, without control characters.
fn clean(text: &str) -> String {
    let joined: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    joined.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A link, query or local path, never shown as a label.
fn looks_like_link(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("://")
        || lower.contains("www.")
        || lower.contains('?')
        || lower.starts_with('/')
        || lower.starts_with("~/")
        || lower.contains('\\')
        || lower.starts_with("data:")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };

    fn sub(id: &str, code: &str, language: &str, release: Option<&str>) -> OnlineSubtitle {
        OnlineSubtitle {
            id: id.into(),
            url: format!("https://subs.example.invalid/{id}.srt?token=secret"),
            code: code.into(),
            language: language.into(),
            release: release.map(str::to_owned),
            ..Default::default()
        }
    }

    fn ready(list: Vec<OnlineSubtitle>) -> Online {
        let mut online = Online::default();
        let generation = online.begin_search("movie", "tt0000001", false).unwrap();
        online.finish_search(generation, Ok(list));
        online
    }

    fn sample() -> Vec<OnlineSubtitle> {
        vec![
            sub("0", "ita", "Italian", Some("Movie.2024.1080p.WEB-DL")),
            sub("1", "eng", "English", None),
            sub("2", "ita", "Italian", None),
            sub("3", "pob", "Portuguese (Brazil)", None),
            sub("4", "por", "Portuguese", None),
        ]
    }

    fn view(rev: u64, has: bool, using: bool, error: Option<&str>) -> View<'_> {
        View {
            rev,
            has_external: has,
            using_external: using,
            subtitles_enabled: true,
            error,
        }
    }

    /// The same with subtitles switched off in the engine.
    fn view_off(rev: u64, has: bool, using: bool, error: Option<&str>) -> View<'_> {
        View {
            subtitles_enabled: false,
            ..view(rev, has, using, error)
        }
    }

    fn selected(online: &Online) -> Vec<usize> {
        online
            .results()
            .iter()
            .filter(|r| r.2)
            .map(|r| r.0)
            .collect()
    }

    fn came(row: usize, file: &tempfile::NamedTempFile) -> Option<Fetched> {
        Some(Fetched {
            row,
            file: file.path().to_path_buf().into(),
            fits: None,
        })
    }

    fn local_file() -> tempfile::NamedTempFile {
        let mut file = tempfile::Builder::new().suffix(".vtt").tempfile().unwrap();
        std::io::Write::write_all(&mut file, b"WEBVTT\n\n").unwrap();
        file
    }

    #[test]
    fn languages_are_ranked_by_count_then_name() {
        let online = ready(sample());
        assert_eq!(
            online.languages(),
            ["Italian", "English", "Portuguese", "Portuguese (Brazil)"]
        );
        let single = ready(vec![sub("0", "eng", "English", None)]);
        assert!(single.languages().is_empty());
    }

    #[test]
    fn language_filter_keeps_original_indices() {
        let mut online = ready(sample());
        assert_eq!(online.results().len(), 5);
        online.set_language(Some("italian".into()));
        let rows: Vec<usize> = online.results().iter().map(|r| r.0).collect();
        assert_eq!(rows, [0, 2]);
        assert_eq!(online.results()[0].1, "Italian · Movie.2024.1080p.WEB-DL");
        assert_eq!(online.language(), Some("italian"));
    }

    #[test]
    fn exact_language_leaves_out_regions_but_loose_text_does_not() {
        let mut online = ready(sample());
        online.set_language(Some("Portuguese".into()));
        let rows: Vec<usize> = online.results().iter().map(|r| r.0).collect();
        assert_eq!(rows, [4]);
        online.set_language(Some("portu".into()));
        let rows: Vec<usize> = online.results().iter().map(|r| r.0).collect();
        assert_eq!(rows, [3, 4]);
        online.set_language(Some("pob".into()));
        let rows: Vec<usize> = online.results().iter().map(|r| r.0).collect();
        assert_eq!(rows, [3]);
    }

    #[test]
    fn filter_status_explains_empty_lists() {
        let mut online = ready(sample());
        assert_eq!(online.status(), None);
        online.set_language(Some("Klingon".into()));
        assert!(online.results().is_empty());
        assert_eq!(online.status(), Some(NONE_IN_LANGUAGE));
        online.set_language(Some("   ".into()));
        assert_eq!(online.language(), None);
        assert_eq!(online.results().len(), 5);
        let empty = ready(Vec::new());
        assert_eq!(empty.status(), Some(NONE_AVAILABLE));
    }

    #[test]
    fn searching_hides_rows_and_failure_is_a_fixed_status() {
        let mut online = Online::default();
        let generation = online
            .begin_search("series", "tt0000001:1:2", false)
            .unwrap();
        assert_eq!(online.status(), Some(SEARCHING));
        assert!(online.results().is_empty());
        online.finish_search(generation, Err(()));
        assert_eq!(online.status(), Some(UNAVAILABLE));
        // A failed search may be retried for the same video.
        assert!(online
            .begin_search("series", "tt0000001:1:2", false)
            .is_some());
    }

    #[test]
    fn duplicate_searches_are_skipped() {
        let mut online = Online::default();
        assert!(online.begin_search("movie", " ", false).is_none());
        let first = online.begin_search("movie", "tt0000001", false).unwrap();
        assert!(online.begin_search("movie", " tt0000001 ", false).is_none());
        online.finish_search(first, Ok(sample()));
        assert!(online.begin_search("movie", "tt0000001", false).is_none());
        assert_eq!(online.results().len(), 5);
    }

    #[test]
    fn stale_search_answers_are_dropped() {
        let mut online = Online::default();
        let old = online.begin_search("movie", "tt0000001", false).unwrap();
        online.set_language(Some("Italian".into()));
        let new = online.begin_search("movie", "tt0000002", false).unwrap();
        assert_eq!(online.language(), None, "a new video clears the filter");
        online.finish_search(old, Ok(sample()));
        assert_eq!(online.status(), Some(SEARCHING));
        assert!(online.results().is_empty());
        online.finish_search(new, Ok(vec![sub("9", "eng", "English", None)]));
        assert_eq!(online.results().len(), 1);
        online.finish_search(old, Err(()));
        assert_eq!(online.results().len(), 1, "late failure ignored too");
    }

    #[test]
    fn stale_downloads_are_dropped_and_duplicates_skipped() {
        let mut online = ready(sample());
        let file = local_file();
        let first = online.begin_fetch(0).unwrap();
        let of = offer(0, &online.list[0]).unwrap();
        assert!(of.url.starts_with("https://"));
        assert_eq!(of.lang.as_deref(), Some("ita"));
        let second = online.begin_fetch(2).unwrap();
        assert_ne!(first, second);
        online.finish_fetch(first, 0, came(0, &file));
        assert!(
            online.ready.is_none(),
            "the replaced download's file is not used"
        );
        online.finish_fetch(second, 2, came(2, &file));
        assert_eq!(online.ready.as_ref().map(|f| f.row), Some(2));
        assert_eq!(online.status(), Some(LOADING));
        assert!(
            online.begin_fetch(2).is_none(),
            "same row is already on its way"
        );
        assert!(online.begin_fetch(99).is_none());
    }

    #[test]
    fn a_new_video_cancels_its_downloads() {
        let mut online = ready(sample());
        let generation = online.begin_fetch(1).unwrap();
        online.begin_search("movie", "tt0000002", false).unwrap();
        online.finish_fetch(generation, 1, came(1, &local_file()));
        assert!(online.ready.is_none());
        assert!(online.confirm.is_none());
    }

    #[test]
    fn selection_follows_engine_state() {
        let mut online = ready(sample());
        let now = Instant::now();
        online.sent(2, false, view(10, false, false, None), now);
        online.observe(view(11, false, false, None), now);
        assert_eq!(online.status(), Some(LOADING));
        assert!(online.results().iter().all(|r| !r.2));
        online.observe(view(12, true, true, None), now);
        assert_eq!(online.status(), Some("Subtitles: Italian"));
        let selected: Vec<usize> = online
            .results()
            .iter()
            .filter(|r| r.2)
            .map(|r| r.0)
            .collect();
        assert_eq!(selected, [2]);
        assert!(online.begin_fetch(2).is_none(), "already shown");
        // An embedded track or Off: no check mark, and the row can be picked again.
        online.observe(view(13, true, false, None), now);
        assert!(online.results().iter().all(|r| !r.2));
        assert!(online.begin_fetch(2).is_some());
        // One that was put in step with the film says so.
        online.sent(2, true, view(14, true, false, None), now);
        online.observe(view(15, true, true, None), now);
        let said = "Subtitles: Italian, in step with the film";
        assert_eq!(online.status(), Some(said));
        // A new engine without the file forgets it.
        let mut online = ready(sample());
        online.sent(1, false, view(1, false, false, None), now);
        online.observe(view(2, true, true, None), now);
        online.observe(view(3, false, false, None), now);
        assert_eq!(online.active, None);
    }

    #[test]
    fn a_rejected_file_keeps_the_previous_selection() {
        let mut online = ready(sample());
        let now = Instant::now();
        online.sent(0, false, view(1, false, false, None), now);
        online.observe(view(2, true, true, None), now);
        assert_eq!(online.active, Some(0));
        online.sent(4, false, view(5, true, true, Some("old")), now);
        online.observe(view(5, true, true, Some("old")), now);
        assert!(online.confirm.is_some(), "the switch is not done yet");
        online.observe(
            view(6, true, true, Some("loading subtitles …/x.vtt: bad")),
            now,
        );
        assert_eq!(online.status(), Some(LOAD_FAILED));
        assert_eq!(online.active, Some(0));
        // Replacing a shown file without an error settles after a moment,
        // once the engine published a newer state.
        online.sent(4, false, view(7, true, true, None), now);
        online.observe(view(7, true, true, None), now + CONFIRM_SETTLE);
        assert!(online.confirm.is_some(), "nothing published since the send");
        online.observe(view(8, true, true, None), now + CONFIRM_SETTLE);
        assert_eq!(online.active, Some(4));
        // Nothing reported at all: give up.
        online.sent(1, false, view(9, false, false, None), now);
        online.active = None;
        online.observe(view(9, false, false, None), now + CONFIRM_TIMEOUT);
        assert_eq!(online.status(), Some(LOAD_FAILED));
        assert_eq!(online.active, None);
    }

    #[test]
    fn a_confirmed_file_turns_subtitles_on() {
        let mut online = ready(sample());
        let now = Instant::now();
        online.sent(1, false, view_off(1, false, false, None), now);
        assert!(!online.observe(view_off(1, false, false, None), now));
        // Loaded, but the engine kept the earlier "off": ask to turn it on.
        assert!(online.observe(view_off(2, true, true, None), now));
        assert_eq!(online.active, Some(1));
        assert!(selected(&online).is_empty(), "not shown while disabled");
        assert!(
            !online.observe(view(3, true, true, None), now),
            "asked once"
        );
        assert_eq!(selected(&online), [1]);
        // Already on: nothing to send.
        let mut online = ready(sample());
        online.sent(1, false, view(1, false, false, None), now);
        assert!(!online.observe(view(2, true, true, None), now));
    }

    #[test]
    fn disabled_subtitles_clear_the_check_mark() {
        let mut online = ready(sample());
        let now = Instant::now();
        online.sent(0, false, view(1, false, false, None), now);
        online.observe(view(2, true, true, None), now);
        assert_eq!(selected(&online), [0]);
        assert!(!online.observe(view_off(3, true, true, None), now));
        assert!(selected(&online).is_empty());
        assert_eq!(online.active, Some(0), "the engine still holds the file");
        assert!(
            online.begin_fetch(0).is_some(),
            "the row can be picked again"
        );
    }

    #[test]
    fn cancel_selection_drops_late_downloads_and_loads() {
        let file = local_file();
        let now = Instant::now();
        // A download still running.
        let mut online = ready(sample());
        let generation = online.begin_fetch(1).unwrap();
        online.cancel_selection();
        online.finish_fetch(generation, 1, came(1, &file));
        assert!(online.ready.is_none() && online.confirm.is_none());
        assert_eq!(online.status(), None);
        // A file waiting to be sent.
        let generation = online.begin_fetch(2).unwrap();
        online.finish_fetch(generation, 2, came(2, &file));
        assert!(online.ready.is_some());
        online.cancel_selection();
        assert!(online.ready.is_none());
        // A load the engine has not confirmed yet: no switch, no "on".
        online.sent(0, false, view(1, true, true, None), now);
        online.active = Some(4);
        online.cancel_selection();
        assert!(!online.observe(view_off(2, true, false, None), now + CONFIRM_SETTLE));
        assert_eq!(online.active, None, "unknown which file the engine holds");
        assert_eq!(online.status(), None);
        assert!(selected(&online).is_empty());
    }

    #[test]
    fn a_repeated_load_error_is_not_taken_for_success() {
        let mut online = ready(sample());
        let now = Instant::now();
        let stale = "loading subtitles …/online.srt: bad";
        online.active = Some(0);
        online.sent(4, false, view(5, true, true, Some(stale)), now);
        // Early rev bumps are no proof either.
        online.observe(view(9, true, true, Some(stale)), now);
        assert!(online.confirm.is_some());
        assert!(!online.observe(view(10, true, true, Some(stale)), now + CONFIRM_SETTLE));
        assert!(online.confirm.is_none());
        assert_eq!(online.status(), Some(NOT_CONFIRMED));
        assert_eq!(online.active, None);
        assert!(selected(&online).is_empty());
        // A different load error is still a plain failure.
        online.sent(3, false, view(11, true, true, Some(stale)), now);
        online.observe(
            view(12, true, true, Some("loading subtitles …/other.srt: bad")),
            now,
        );
        assert_eq!(online.status(), Some(LOAD_FAILED));
        // Not using the old file before: using it now is proof enough.
        online.sent(2, false, view(13, true, false, Some(stale)), now);
        online.observe(view(14, true, true, Some(stale)), now);
        assert_eq!(online.active, Some(2));
        assert_eq!(online.status(), Some("Subtitles: Italian"));
    }

    #[test]
    fn engine_errors_are_kept_only_as_a_mark() {
        let mut online = ready(sample());
        let raw = "loading subtitles …/secret-name.srt: token=abc";
        online.sent(0, false, view(1, true, true, Some(raw)), Instant::now());
        let mark = online
            .confirm
            .as_ref()
            .and_then(|c| c.error_before)
            .unwrap();
        assert!(mark.load);
        let shown = format!("{mark:?}");
        assert!(!shown.contains("secret") && !shown.contains("token"));
        assert_eq!(mark, ErrorMark::of(raw));
        assert_ne!(mark, ErrorMark::of("loading subtitles …/other.srt: bad"));
        assert!(!ErrorMark::of("decoder failed").load);
    }

    #[test]
    fn labels_are_bounded_and_drop_links_and_paths() {
        let long = "A".repeat(200);
        let list = vec![
            sub("0", "eng", "English", Some(&long)),
            sub("1", "eng", "English", Some("/home/user/subs/a.srt")),
            sub("2", "eng", "English", Some("C:\\subs\\a.srt")),
            sub("3", "eng", "www.example.invalid", Some("Movie.2024")),
            sub("4", "eng", "\t", Some(" \u{7}Movie\n2024 ")),
        ];
        let mut online = ready(list);
        let rows = online.results();
        assert_eq!(
            rows[0].1.chars().count(),
            "English · ".chars().count() + MAX_LABEL_CHARS
        );
        assert!(rows[0].1.ends_with('…'));
        assert_eq!(rows[1].1, "English");
        assert_eq!(rows[2].1, "English");
        assert_eq!(rows[3].1, "Subtitle · Movie.2024");
        assert_eq!(rows[4].1, "Subtitle · Movie 2024");
        online.sent(3, false, view(1, false, false, None), Instant::now());
        online.observe(view(2, true, true, None), Instant::now());
        assert_eq!(online.status(), Some("Subtitles: Subtitle"));
    }

    #[test]
    fn statuses_and_labels_never_carry_urls_or_errors() {
        let mut list = sample();
        list.push(sub(
            "5",
            "fre",
            "French\n",
            Some("https://cdn.example.invalid/a.srt?key=abc"),
        ));
        let mut online = ready(list);
        for (_, label, _) in online.results() {
            assert!(!label.contains("://") && !label.contains("secret") && !label.contains('\n'));
        }
        let generation = online.begin_fetch(5).unwrap();
        online.finish_fetch(generation, 5, None);
        assert!(online.ready.is_none());
        assert_eq!(online.status(), Some(LOAD_FAILED));
        let mut failed = Online::default();
        let generation = failed.begin_search("movie", "tt0000001", false).unwrap();
        failed.finish_search(generation, Err(()));
        for status in [failed.status(), online.status()].into_iter().flatten() {
            assert!(!status.contains("://") && !status.contains("token"));
        }
    }

    #[test]
    fn dropping_a_job_cancels_its_task() {
        struct Flag(Arc<AtomicBool>);
        impl Drop for Flag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let dropped = Arc::new(AtomicBool::new(false));
        let flag = Flag(dropped.clone());
        let ctx = egui::Context::default();
        let job = Job::spawn(1, &ctx, async move {
            let _flag = flag;
            tokio::time::sleep(Duration::from_secs(600)).await;
        })
        .expect("backend runtime");
        assert!(matches!(job.take(), Taken::Pending));
        drop(job);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !dropped.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(dropped.load(Ordering::SeqCst));
    }

    #[test]
    fn finished_jobs_are_collected_by_generation() {
        let ctx = egui::Context::default();
        let mut online = Online::default();
        let generation = online.begin_search("movie", "tt0000001", false).unwrap();
        online.search_job = Job::spawn(generation, &ctx, async { Ok(sample()) });
        let deadline = Instant::now() + Duration::from_secs(5);
        while online.phase == Phase::Searching && Instant::now() < deadline {
            online.collect();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(online.results().len(), 5);
        assert!(online.search_job.is_none());
    }

    #[test]
    fn the_preferred_language_filters_a_fresh_search() {
        let mut online = Online::with_preferred(Some("english".into()));
        let generation = online.begin_search("movie", "tt0000001", false).unwrap();
        online.finish_search(generation, Ok(sample()));
        // Named as the rows name it.
        assert_eq!(online.language(), Some("English"));
        assert!(online
            .results()
            .iter()
            .all(|(_, label, _)| label.starts_with("English")));
        // The viewer can still widen it.
        online.set_language(None);
        assert_eq!(online.language(), None);
    }

    #[test]
    fn a_preferred_language_without_rows_lists_everything() {
        let mut online = Online::with_preferred(Some("Japanese".into()));
        let generation = online.begin_search("movie", "tt0000001", false).unwrap();
        online.finish_search(generation, Ok(sample()));
        assert_eq!(online.language(), None);
        assert_eq!(online.results().len(), sample().len());
        // Blank preference is none.
        assert!(Online::with_preferred(Some("  ".into()))
            .preferred
            .is_none());
    }

    #[test]
    fn auto_pick_matches_language_forced_and_cancels_on_manual_choice() {
        let mut list = sample();
        list.push(OnlineSubtitle {
            id: "eng-forced".into(),
            url: "https://example.invalid/eng-forced.srt".into(),
            code: "eng".into(),
            language: "English".into(),
            release: Some("Film.2024.1080p.Forced".into()),
            ..Default::default()
        });
        let mut online = Online::default();
        let generation = online.begin_search("movie", "tt0000001", false).unwrap();
        online.finish_search(generation, Ok(list));
        // Full search picks non-forced rows first.
        let rows = |key: &str, forced: bool| in_language(&online.list, key, forced, &[]);
        assert_eq!(rows("italian", false), [0, 2]);
        assert_eq!(rows("english", false), [1]);
        assert!(rows("japanese", false).is_empty());
        // Forced-only search picks only rows marked forced and never falls back to full subs.
        assert_eq!(rows("english", true), [5]);
        assert!(rows("italian", true).is_empty());
        // The last lines again are read in the first language there are full ones in.
        let offered = |languages: &[&str]| -> Vec<usize> {
            offers(&online.list, languages, &[])
                .iter()
                .map(|o| o.row)
                .collect()
        };
        assert_eq!(offered(&["japanese", "italian", "english"]), [0, 2]);
        assert!(offered(&["japanese"]).is_empty());
        online.auto_pick = Some(AutoPick {
            lang_key: "italian".into(),
            lang_label: "Italian".into(),
            forced_only: false,
        });
        online.auto_label = Some(("Italian".into(), false));
        online.cancel_selection();
        assert!(online.auto_pick.is_none());
        assert!(online.auto_label.is_none());
    }

    /// Regression: "Search online" did nothing once the player's own search had ended, though that
    /// one does not ask for what was made for this very file.
    #[test]
    fn a_search_by_hand_comes_after_the_players_own() {
        let sub = |url: &str| OnlineSubtitle {
            url: url.into(),
            language: "Italian".into(),
            ..Default::default()
        };
        let mut online = Online::default();
        let own = online.begin_search("movie", "tt1", false).unwrap();
        online.finish_search(own, Ok(vec![sub("https://x/a"), sub("https://x/b")]));
        online.active = Some(1);
        online.showing_external = true;
        assert!(online.begin_search("movie", "tt1", false).is_none());
        let by_hand = online.begin_search("movie", "tt1", true).unwrap();
        // What was found stays until the answer is there; the file on screen keeps its row.
        assert_eq!(online.results().len(), 2);
        online.finish_search(by_hand, Ok(vec![sub("https://x/c"), sub("https://x/b")]));
        assert_eq!(online.active, Some(1));
        assert!(online.begin_search("movie", "tt1", true).is_none(), "once");
        // Gone from the new list, it is kept at its end.
        online.renew(vec![sub("https://x/c")]);
        assert_eq!((online.active, online.list.len()), (Some(1), 2));
        // Nobody answers: the old list is as good as before, and it can be asked for again.
        online.asked = false;
        let again = online.begin_search("movie", "tt1", true).unwrap();
        online.finish_search(again, Err(()));
        assert_eq!(online.results().len(), 2);
        assert_eq!(online.status(), Some(UNAVAILABLE));
        assert!(online.begin_search("movie", "tt1", true).is_some());
    }

    /// Regression: the row picked by hand was taken for the one the player had begun with, and
    /// another could come up.
    #[test]
    fn a_pick_by_hand_goes_before_the_players_own() {
        crate::init_test_backend();
        let ctx = egui::Context::default();
        let sub = |n: usize| OnlineSubtitle {
            url: format!("http://127.0.0.1:1/{n}"),
            ..Default::default()
        };
        let mut online = Online::default();
        let own = online.begin_search("movie", "tt1", false).unwrap();
        online.finish_search(own, Ok((0..3).map(sub).collect()));
        online.fetch_best(vec![0, 1, 2], Of::Any, &ctx);
        let players = online.fetch_generation;
        online.select(0, &ctx);
        assert!(online.fetch_generation > players && !online.fetches_any);
        // The same one pressed twice is fetched once.
        let ours = online.fetch_generation;
        online.select(0, &ctx);
        assert_eq!(online.fetch_generation, ours);
    }
}
