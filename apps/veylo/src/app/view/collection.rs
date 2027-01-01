use super::*;
pub(super) mod account_view;

const TABS: [&str; 7] = [
    word!("All"),
    word!("Movies"),
    word!("Series"),
    word!("In progress"),
    word!("Watched"),
    word!("Saved"),
    word!("Downloads"),
];
/// The icon a library filter wears on its section head and its empty state.
fn emblem_of(tab: usize) -> &'static icons::Icon {
    match tab {
        0 => &icons::GRID,
        1 => &icons::FILM,
        2 => &icons::TV,
        3 => &icons::CLOCK,
        4 => &icons::CHECK,
        5 => &icons::BOOKMARK,
        _ => &icons::DOWNLOAD,
    }
}
/// Library order first: the core lists the library by its last change, newest first.
const ORDERS: [&str; 4] = [
    word!("Recent"),
    word!("A–Z"),
    word!("Newest"),
    word!("Oldest"),
];
const ORDER_HINTS: [&str; 4] = [
    word!("Most recently changed first"),
    word!("By title"),
    word!("By release year, newest first"),
    word!("By release year, oldest first"),
];
/// Settings keep to a readable lane in the middle of the room.
const LANE: f32 = 860.;
/// Room between the navigation bar and a page's title.
const TOP: f32 = 6.;
/// The sections of Settings, as the pills that choose between them. The first shows all.
const CATEGORIES: [(&str, &icons::Icon); 6] = [
    (word!("All"), &icons::SLIDERS),
    (word!("Account"), &icons::USERS),
    (word!("Playback"), &icons::CLAPPER),
    (word!("Providers"), &icons::STACK),
    (word!("Display"), &icons::TV),
    (word!("Privacy & About"), &icons::LOCK),
];
/// The version this client shows and reports: the crate's own, kept level with the released
/// client it replaces.
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const PRIVACY_URL: &str = "https://github.com/Aleinto97/veylo-releases/blob/main/PRIVACY.md";
const TVMAZE_URL: &str = "https://www.tvmaze.com/";
/// "Video output" (Android): the player's `VideoOutputPref` keys and their names.
#[cfg(target_os = "android")]
const VIDEO_OUTPUTS: [(&str, &str); 3] = [
    ("auto", word!("Automatic")),
    ("gpu", word!("GPU")),
    ("direct", word!("Direct")),
];
/// Max streaming bitrate cap choices (`backend::Settings::max_bitrate_mbps`).
const BITRATES: [(&str, &str, Option<u32>); 7] = [
    ("auto", word!("Auto"), None),
    ("unlimited", word!("Unlimited"), Some(0)),
    ("80", word!("80 Mbps"), Some(80)),
    ("40", word!("40 Mbps"), Some(40)),
    ("20", word!("20 Mbps"), Some(20)),
    ("10", word!("10 Mbps"), Some(10)),
    ("5", word!("5 Mbps"), Some(5)),
];
/// Dialogue boost steps in dB (`backend::Settings::rust_dialogue_boost_db`).
const DIALOGUE_STEPS: [(f32, &str); 5] = [
    (0.0, word!("Off")),
    (3.0, word!("+3 dB")),
    (6.0, word!("+6 dB")),
    (9.0, word!("+9 dB")),
    (12.0, word!("+12 dB")),
];
/// HDR target peak nits presets (`backend::Settings::rust_hdr_target_nits`).
const HDR_NITS: [(f32, &str); 5] = [
    (100.0, "100"),
    (203.0, "203"),
    (400.0, "400"),
    (600.0, "600"),
    (1000.0, "1000"),
];
/// Contrast recovery presets (`backend::Settings::rust_contrast_recovery`).
const CONTRAST_STEPS: [(f32, &str); 4] = [
    (0.0, word!("Off")),
    (0.3, "30%"),
    (0.6, "60%"),
    (1.0, "100%"),
];
/// 5-step percentage presets for CAS sharpness & debanding.
const LEVEL_STEPS: [(f32, &str); 5] = [
    (0.0, word!("Off")),
    (0.25, "25%"),
    (0.5, "50%"),
    (0.75, "75%"),
    (1.0, "100%"),
];
/// Embedded open-source licences shown in Privacy & About.
const VEYLO_LICENSE: &str = include_str!("../../../../../LICENSE");
const THIRD_PARTY_LICENSES: &str = include_str!("../../../../../THIRD_PARTY_LICENSES.md");

/// The step a value stands at; past the last one when it is between two (the player's own sheet has
/// finer ones), so that no word is lit and any can be pressed.
fn step_of(val: f32, steps: &[(f32, &str)]) -> usize {
    let at = steps.iter().position(|(s, _)| (val - s).abs() < 0.01);
    at.unwrap_or(steps.len())
}
/// What a setting does, and where it stands when that is no step of its own.
fn about_step(about: &str, on_step: bool, now: impl std::fmt::Display) -> String {
    if on_step {
        about.to_owned()
    } else {
        format!("{about} {}", tr!("Now: {now}."))
    }
}
fn bitrate_key(cap: Option<u32>) -> String {
    match BITRATES.iter().find(|(_, _, v)| *v == cap) {
        Some((k, _, _)) => (*k).to_owned(),
        None => cap.unwrap_or(0).to_string(),
    }
}
/// The caps to choose from: one set in an earlier version, which had others, stands among them for
/// as long as it counts.
fn bitrate_choices(cap: Option<u32>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = BITRATES
        .iter()
        .map(|(k, n, _)| ((*k).into(), say(n).into()))
        .collect();
    if let Some(own) = cap.filter(|c| BITRATES.iter().all(|(_, _, v)| *v != Some(*c))) {
        let lower = |(_, _, v): &(&str, &str, Option<u32>)| v.is_some_and(|v| v > 0 && v < own);
        let at = BITRATES.iter().position(lower).unwrap_or(out.len());
        out.insert(at, (own.to_string(), format!("{own} Mbps")));
    }
    out
}
fn parse_bitrate_key(key: &str) -> Option<u32> {
    match BITRATES.iter().find(|(k, _, _)| *k == key) {
        Some((_, _, v)) => *v,
        None => key.parse().ok(),
    }
}
/// Every language the add-ons know, as (key, name).
fn language_choices() -> Vec<(String, String)> {
    crate::addons::LANGUAGES
        .iter()
        .map(|l| (l.key.to_owned(), say(l.label).to_owned()))
        .collect()
}
/// The name shown for a stored choice, or the first option's when it is unknown.
fn choice_name<'a>(options: &'a [(String, String)], key: &str) -> &'a str {
    options
        .iter()
        .find(|(k, _)| k == key)
        .or(options.first())
        .map_or("", |(_, name)| name.as_str())
}
/// A setting with many choices: its name and the current one on a pill; pressing the pill
/// opens every choice in a drawer under the row. Returns the key the viewer picked.
fn choice_row(
    ui: &mut Ui,
    key: &str,
    label: &str,
    about: &str,
    options: &[(String, String)],
    current: &str,
) -> Option<String> {
    // A television opens the choices in a panel at the right edge instead.
    if crate::is_tv() {
        if let Some(v) = super::tv_kit::take_choice(ui.ctx(), key) {
            return Some(v);
        }
        let mut ask = false;
        row(ui, key, label, about, |ui| {
            let it = Pill::new(choice_name(options, current))
                .size(Size::Small)
                .min_width(180.);
            ask = activate(pill(ui, MIST, it));
        });
        if ask {
            super::tv_kit::ask_choice(
                ui.ctx(),
                super::tv_kit::ChoiceAsk {
                    key: key.to_owned(),
                    title: label.to_owned(),
                    options: options.to_vec(),
                    current: current.to_owned(),
                },
            );
        }
        return None;
    }
    let open_id = Id::unique(("choice-open", key));
    let open = ui.data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
    let mut flip = false;
    row(ui, key, label, about, |ui| {
        let name = choice_name(options, current);
        let it = Pill::new(name).size(Size::Small).on(open).min_width(180.);
        flip = activate(pill(ui, MIST, it));
    });
    let mut picked = None;
    if open {
        drawer(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8., 8.);
                for (k, name) in options {
                    if tab(ui, name, k == current) {
                        picked = Some(k.clone());
                    }
                }
            });
        });
    }
    if flip || picked.is_some() {
        ui.data_mut(|d| d.insert_temp(open_id, !open));
    }
    picked
}
/// Use `glass::switch` for two-way On/Off settings. Set to `false` to revert to compact segments.
const ON_OFF_SWITCH: bool = true;
/// A setting row whose control is a compact On/Off switch: on desktop it uses the standard
/// `row` layout; on phone widths the switch sits on the row's right, level with the title.
fn toggle_row(ui: &mut Ui, key: &str, label: &str, about: &str, control: impl FnOnce(&mut Ui)) {
    let w = ui.available_width();
    if w >= 520. {
        row(ui, key, label, about, control);
        return;
    }
    let id = Id::unique(("toggle-row", key));
    let pad: f32 = 15.;
    let sw_w = SWITCH_SIZE.x;
    let gap = 16.;
    let copy_w = (w - sw_w - gap).max(80.);
    let copy_h: f32 = ui.data(|d| d.get_temp(id)).unwrap_or(44.);
    // 44 px touch target centred on the 32 px track, placed level with the title line.
    let sw_top = (pad - 11.).max(2.);
    let row_h = (copy_h + pad * 2.).max(sw_top + SWITCH_TOUCH_H + 4.);
    let (rect, _) = ui.allocate_exact_size(vec2(w, row_h), Sense::hover());
    let left = Rect::from_min_size(pos2(rect.left(), rect.top() + pad), vec2(copy_w, copy_h));
    let mut words = ui.new_child(
        UiBuilder::new()
            .max_rect(left)
            .id_salt(id.with("copy"))
            .layout(Layout::top_down(Align::Min)),
    );
    words.set_width(left.width());
    words.label(RichText::new(label).font(strong(15.)).color(WHITE));
    if !about.is_empty() {
        words.add_space(4.);
        words.label(
            RichText::new(about)
                .font(FontId::proportional(13.))
                .line_height(Some(19.))
                .color(GREY),
        );
    }
    let right = Rect::from_min_size(
        pos2(rect.right() - sw_w, rect.top() + sw_top),
        vec2(sw_w, SWITCH_TOUCH_H),
    );
    let mut controls = ui.new_child(
        UiBuilder::new()
            .max_rect(right)
            .id_salt(id.with("control"))
            .layout(Layout::left_to_right(Align::Center)),
    );
    control(&mut controls);
    let now_h = words.min_rect().height();
    if (now_h - copy_h).abs() > 0.5 {
        ui.data_mut(|d| d.insert_temp(id, now_h));
        ui.ctx()
            .request_discard("a settings toggle row was measured");
        ui.ctx().request_repaint();
    }
}
/// An on/off setting; returns the new value when the viewer changed it.
fn switch_row(
    ui: &mut Ui,
    key: &str,
    label: &str,
    about: &str,
    now: bool,
    words: [&str; 2],
) -> Option<bool> {
    if ON_OFF_SWITCH && words == ["On", "Off"] {
        let mut changed = None;
        toggle_row(ui, key, label, about, |ui| {
            if activate(switch(ui, key, label, now)) {
                changed = Some(!now);
            }
        });
        return changed;
    }
    let mut changed = None;
    row(ui, key, label, about, |ui| {
        if let Some(i) = segmented(ui, key, &words, if now { 0 } else { 1 }, true) {
            changed = Some(i == 0);
        }
    });
    changed
}

/// The order of a library list, as a compact switch; each word explains itself on hover.
fn sort(ui: &mut Ui, order: &mut usize) {
    let salt = "library-order";
    if let Some(i) = segmented(ui, salt, &ORDERS, *order, true) {
        *order = i;
    }
    // The shared switch keeps its words to itself; they are found again by the ids it gives them.
    let words = ui.scope_id().with(("segmented", salt));
    for (i, hint) in ORDER_HINTS.iter().enumerate() {
        if let Some(word) = ui.ctx().read_response(words.with(i)) {
            word.tip(say(hint));
        }
    }
}
#[derive(Clone, Copy, PartialEq, Debug)]
enum DownloadAct {
    Play,
    Delete,
}
/// What a finished download is called: its own title, else the film's.
fn download_title(d: &backend::DownloadEntry) -> String {
    if d.title.trim().is_empty() || d.title == d.media.name {
        d.media.title().into_owned()
    } else {
        d.title.trim().to_owned()
    }
}
/// "1.4 GB", "812 MB", "3 MB"; nothing for an unknown size.
fn size_label(bytes: u64) -> String {
    const MB: f64 = 1_000_000.;
    let mb = bytes as f64 / MB;
    if bytes == 0 {
        String::new()
    } else if mb >= 1000. {
        format!("{:.1} GB", mb / 1000.)
    } else if mb >= 1. {
        format!("{} MB", mb.round() as u64)
    } else {
        "<1 MB".into()
    }
}
/// The second line of a finished download: "S2 E4 · 1.4 GB".
fn download_line(d: &backend::DownloadEntry) -> String {
    [d.subtitle.trim().to_owned(), size_label(d.bytes)]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" \u{b7} ")
}
/// Sorts anything that wraps a title by the library's order (0 keeps the given order).
fn sort_by_order<T>(items: &mut [T], order: usize, media: impl Fn(&T) -> &Media) {
    match order {
        1 => items.sort_by_cached_key(|t| crate::atlas::fold(&media(t).title())),
        2 => items.sort_by_key(|t| year(media(t)).map_or((1, 0), |y| (0, -y))),
        3 => items.sort_by_key(|t| year(media(t)).map_or((1, 0), |y| (0, y))),
        _ => {}
    }
}
fn year(m: &Media) -> Option<i32> {
    m.year
        .trim()
        .chars()
        .take(4)
        .collect::<String>()
        .parse()
        .ok()
}
fn film_count(n: usize) -> String {
    if n == 1 {
        tr!("{n} film")
    } else {
        tr!("{n} films")
    }
}
/// Counts from the viewer's own library: liked, watched, saved, and their leading genre.
fn taste(lib: &[Film]) -> (usize, usize, usize, Option<String>) {
    let mut genres = std::collections::HashMap::<&str, usize>::new();
    for m in lib.iter().filter(|m| m.liked > 0 || m.watched) {
        for g in m.genres.iter().filter(|g| !g.trim().is_empty()) {
            *genres.entry(g.as_str()).or_default() += 1;
        }
    }
    let top = genres
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(a.0)))
        .map(|(g, _)| g.to_owned());
    (
        lib.iter().filter(|m| m.liked > 0).count(),
        lib.iter().filter(|m| m.watched).count(),
        lib.iter().filter(|m| m.saved).count(),
        top,
    )
}
/// The finished downloads as they were last looked at (see [`App::downloads_here`]).
#[derive(Default)]
pub(in crate::app) struct DownloadsHere {
    asked: (u64, i64),
    keys: Vec<String>,
    number: u64,
}
/// What Library's lists were built from (see [`LibraryLists`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::app) struct ListsKey {
    library: u64,
    history: u64,
    /// The finished downloads on this device, by number (see [`App::downloads_here`]).
    downloads: u64,
    filter: usize,
    order: usize,
    query: String,
    hour: i64,
}
/// Library's lists as the page shows them. Built once per change, not every frame: the page
/// used to copy the whole history several times and check every download on disk each frame.
pub(in crate::app) struct LibraryLists {
    key: ListsKey,
    /// The line under the page's title.
    header: String,
    /// How many titles each filter pill holds.
    counts: [usize; 7],
    /// The finished downloads, saved titles and history the filter and the words keep, in the
    /// chosen order; the history split into this week's and the months before.
    downloads: Vec<backend::DownloadEntry>,
    saved: Films,
    history: Vec<backend::Seen>,
    week: Vec<backend::Seen>,
    months: Vec<(String, Films)>,
}
/// A pasted text longer than this is not shown, only counted.
const LONG_PASTE: usize = 50_000;
impl LibraryLists {
    fn build(
        key: ListsKey,
        library: &[Film],
        history_all: &[backend::Seen],
        downloads: Vec<backend::DownloadEntry>,
        now: i64,
    ) -> Self {
        let header = library_subtitle(library, history_all, &downloads);
        let saved_all: Films = library.iter().filter(|m| m.saved).cloned().collect();
        let unique = |keep: &dyn Fn(&Media) -> bool| {
            let mut keys: HashSet<String> = saved_all
                .iter()
                .filter(|m| keep(m))
                .map(|m| m.key())
                .collect();
            keys.extend(
                history_all
                    .iter()
                    .filter(|s| keep(&s.media))
                    .map(|s| s.media.key()),
            );
            keys.len()
        };
        let counts = [
            unique(&|_| true),
            unique(&|m| m.kind == "movie"),
            unique(&|m| m.kind != "movie"),
            history_all
                .iter()
                .filter(|s| backend::in_progress(&s.media))
                .count(),
            history_all.iter().filter(|s| s.media.watched).count(),
            saved_all.len(),
            downloads.len(),
        ];
        let (f, order) = (key.filter, key.order);
        // What the page shows is what is found: the title in the interface's language and the
        // catalog's, accents or not, and the genre by the name it goes by here.
        let words = crate::atlas::fold(&key.query);
        let words: Vec<&str> = words.split_whitespace().collect();
        let fits = |hay: String| {
            let hay = crate::atlas::fold(&hay);
            words.iter().all(|w| hay.contains(w))
        };
        let of = |m: &Media| {
            let genres: Vec<&str> = m.genres.iter().flat_map(|g| [g.as_str(), say(g)]).collect();
            format!("{} {} {} {}", m.name, m.title(), m.year, genres.join(" "))
        };
        let text_match = |m: &Media| words.is_empty() || fits(of(m));
        let dl: Vec<backend::DownloadEntry> = downloads
            .into_iter()
            .filter(|d| {
                let own = || format!("{} {} {}", d.title, d.subtitle, of(&d.media));
                words.is_empty() || fits(own())
            })
            .collect();
        let mut saved: Films = saved_all
            .into_iter()
            .filter(|m| lib_matches(m, f) && text_match(m))
            .collect();
        sort_by_order(&mut saved, order, |m| m);
        let history: Vec<backend::Seen> = history_all
            .iter()
            .filter(|s| lib_matches(&s.media, f) && text_match(&s.media))
            .cloned()
            .collect();
        let mut week = Vec::new();
        let mut months: Vec<(String, Films)> = Vec::new();
        for s in &history {
            if is_this_week(s.at, now) {
                week.push(s.clone());
                continue;
            }
            let label = month_group_label(s.at);
            match months.iter_mut().find(|(l, _)| *l == label) {
                Some((_, list)) => list.push(s.media.clone()),
                None => months.push((label, vec![s.media.clone()])),
            }
        }
        Self {
            key,
            header,
            counts,
            downloads: dl,
            saved,
            history,
            week,
            months,
        }
    }
}
/// The line under Library's title: what was watched, is under way, kept and downloaded, or,
/// with none of that yet, what the likes say.
fn library_subtitle(
    library: &[Film],
    history: &[backend::Seen],
    downloads: &[backend::DownloadEntry],
) -> String {
    let wm = history
        .iter()
        .filter(|s| s.media.kind == "movie" && s.media.watched)
        .count();
    let ws = history
        .iter()
        .filter(|s| s.media.kind != "movie" && s.media.watched)
        .count();
    let ip = history
        .iter()
        .filter(|s| backend::in_progress(&s.media))
        .count();
    let saved = library.iter().filter(|m| m.saved).count();
    let dl_bytes: u64 = downloads.iter().map(|d| d.bytes).sum();
    let mut parts = vec![];
    if wm > 0 {
        parts.push(if wm == 1 {
            tr!("{wm} film watched")
        } else {
            tr!("{wm} films watched")
        });
    }
    if ws > 0 {
        parts.push(if ws == 1 {
            tr!("{ws} series finished##one")
        } else {
            tr!("{ws} series finished")
        });
    }
    if ip > 0 {
        parts.push(tr!("{ip} in progress"));
    }
    if saved > 0 {
        parts.push(if saved == 1 {
            tr!("{saved} saved##one")
        } else {
            tr!("{saved} saved")
        });
    }
    if dl_bytes > 0 {
        let sz = size_label(dl_bytes);
        if !sz.is_empty() {
            parts.push(tr!("{sz} offline"));
        }
    }
    if parts.is_empty() {
        let (liked, watched, _, top) = taste(library);
        if liked > 0 {
            parts.push(if liked == 1 {
                tr!("{liked} liked##one")
            } else {
                tr!("{liked} liked")
            });
        }
        if watched > 0 {
            parts.push(if watched == 1 {
                tr!("{watched} watched##one")
            } else {
                tr!("{watched} watched")
            });
        }
        if let Some(genre) = top.filter(|_| !parts.is_empty()) {
            let genre = say(&genre);
            parts.push(tr!("Your taste leans {genre}"));
        }
    }
    parts.join(" · ")
}
fn lib_matches(m: &Media, tab: usize) -> bool {
    match tab {
        0 => true,
        1 => m.kind == "movie",
        2 => m.kind != "movie",
        3 => backend::in_progress(m),
        4 => m.watched,
        5 => m.saved,
        _ => false,
    }
}

fn is_this_week(seen_at: i64, now: i64) -> bool {
    seen_at > 0 && now.saturating_sub(seen_at) < 7 * 86_400
}

fn month_group_label(seen_at: i64) -> String {
    if seen_at <= 0 {
        return tr!("Earlier").to_owned();
    }
    let (y, m, _, _) = backend::civil(seen_at + backend::local_offset(seen_at));
    format!("{} {y}", say(backend::month_name(m)))
}

fn week_card_subtitle(seen: &backend::Seen, now: i64) -> String {
    let mut parts = Vec::new();
    if let Some(ep) = seen.episode.as_deref().filter(|e| !e.is_empty()) {
        parts.push(ep.to_owned());
    }
    if backend::in_progress(&seen.media) {
        parts.extend(backend::remaining_label(&seen.media));
    }
    if seen.at > 0 {
        parts.push(backend::when_label(seen.at, now));
    }
    parts.join(" · ")
}
/// Provider and settings background work + transient form text (never persisted or logged).
#[derive(Default)]
struct Work {
    busy: Option<String>,
    checking_updates: bool,
    bundle_input: String,
    stremio_email: String,
    stremio_pass: String,
    dir_url: String,
    hist_import: String,
}
type Shared = Arc<std::sync::Mutex<Work>>;
/// All of the pasted add-ons are here: the box is for the next ones.
pub(in crate::app) fn imported(ctx: &Context) {
    if let Ok(mut w) = work(ctx).lock() {
        w.bundle_input.clear();
    }
}
fn work(ctx: &Context) -> Shared {
    ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<Shared>(Id::unique("veylo-provider-work"))
            .clone()
    })
}
impl App {
    /// The number of the list of finished downloads on this device: another one when it changed. A
    /// file removed behind the app's back is noticed within a few seconds.
    fn downloads_here(&mut self, now: i64) -> u64 {
        let asked = (backend::downloads_revision(), now / 5);
        if self.downloads.asked != asked {
            self.downloads.asked = asked;
            let keys: Vec<String> = backend::list_downloads()
                .into_iter()
                .map(|d| d.key)
                .collect();
            if self.downloads.keys != keys {
                self.downloads.keys = keys;
                self.downloads.number += 1;
            }
        }
        self.downloads.number
    }
    /// Library's lists for the filter `f`, the order and the words, from the cache while the
    /// library, the history, the downloads and the hour stay the same.
    fn library_lists(&mut self, f: usize, order: usize, query: &str) -> Arc<LibraryLists> {
        let now = backend::now_secs();
        let key = ListsKey {
            library: self.library.revision(),
            history: self.viewing_history.revision(),
            downloads: self.downloads_here(now),
            filter: f,
            order,
            query: query.to_owned(),
            hour: now / 3600,
        };
        if let Some(lists) = self.library_lists.as_ref().filter(|l| l.key == key) {
            return lists.clone();
        }
        let lists = Arc::new(LibraryLists::build(
            key,
            &self.library,
            &self.viewing_history,
            backend::list_downloads(),
            now,
        ));
        self.library_lists = Some(lists.clone());
        lists
    }
    /// The filter pills and, at the far end of their line (under them when narrow),
    /// the field that narrows the chosen list.
    fn library_toolbar(&mut self, ui: &mut Ui, counts: &[usize; 7], f: usize) {
        let w = ui.available_width();
        let screen = ui.ctx().content_rect().width();
        let one_line = screen > 680. && w >= 886.;
        let field_w = if one_line {
            (w - 666.).clamp(220., 300.)
        } else if screen <= 680. {
            w
        } else {
            w.clamp(220., 300.)
        };
        let pills = |this: &mut Self, ui: &mut Ui, width: f32| {
            pill_strip(ui, "library-tabs", width, |ui| {
                for (i, label) in TABS.iter().enumerate() {
                    if counted(ui, label, counts[i], f == i) {
                        this.filter = i;
                    }
                }
            });
        };
        let seek = |this: &mut Self, ui: &mut Ui| {
            let long = tr!("Filter by title, year or genre");
            let hint = if text_width(ui, long, FontId::proportional(14.)) <= field_w - 60. {
                long
            } else {
                tr!("Filter library…")
            };
            field(
                ui,
                Id::unique("library-filter"),
                &mut this.library_query,
                hint,
                false,
                field_w,
                Some(&icons::SEARCH),
                Some(tr!("Clear filter")),
            );
        };
        if one_line {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 16.;
                pills(self, ui, w - 16. - field_w);
                seek(self, ui);
            });
        } else {
            pills(self, ui, w);
            ui.add_space(12.);
            seek(self, ui);
        }
    }
    /// A 16:9 landscape history card for Library's "This week" section, with two-step Remove.
    fn week_card(
        &mut self,
        ui: &mut Ui,
        seen: &backend::Seen,
        size: Vec2,
        now: i64,
        armed: &mut Option<String>,
    ) -> bool {
        let f = seen.media.clone();
        let card_id = format!("week-{}", f.key());
        let (outer, resp) = ui.allocate_exact_size(size, Sense::click());
        if !ui.is_rect_visible(outer.expand(24.)) {
            reveal(&resp);
            return false;
        }
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, f.title().into_owned()));
        let is_armed = armed.as_deref() == Some(card_id.as_str());
        let pointer_in = ui.is_enabled() && ui.rect_contains_pointer(outer);
        let hot = ui.ctx().animate_bool_with_time(
            resp.id.with("hot"),
            resp.hovered() || resp.has_focus() || pointer_in || is_armed,
            ui.style().animation_time,
        );
        let r = outer;
        let p = ui.painter();
        shadow(
            p,
            r,
            14.,
            C::from_black_alpha((84. + 64. * hot) as u8),
            20,
            8,
        );
        p.rect_filled(r, 14., SEAT);
        let pic = if f.backdrop().is_empty() {
            &f.poster
        } else {
            f.backdrop()
        };
        if let Some((tex, _)) = self.art.get(ui.ctx(), pic, 640) {
            art::cover(p, r, &tex, 14);
        }
        let veil = Rect::from_min_max(pos2(r.left(), r.top() + r.height() * 0.30), r.max);
        art::gradient(
            &p.with_clip_rect(r.shrink2(vec2(0., 14.)).intersect(p.clip_rect())),
            veil,
            C::from_black_alpha(0),
            C::from_black_alpha(228),
            true,
        );
        p.rect_filled(
            Rect::from_min_max(pos2(r.left(), r.bottom() - 14.), r.max),
            egui::CornerRadius {
                nw: 0,
                ne: 0,
                sw: 14,
                se: 14,
            },
            C::from_black_alpha(228),
        );
        let sub = week_card_subtitle(seen, now);
        let name = limited(p, &f.title(), head(18.), WHITE, r.width() - 28., 1);
        let bottom_pad = if backend::in_progress(&seen.media) {
            18.
        } else {
            12.
        };
        let sub_h = if sub.is_empty() { 0. } else { 18. };
        let name_y = r.bottom() - bottom_pad - sub_h - name.size().y;
        p.galley(pos2(r.left() + 14., name_y), name, WHITE);
        if !sub.is_empty() {
            let sub_g = limited(p, &sub, strong(12.5), GREY, r.width() - 28., 1);
            p.galley(
                pos2(r.left() + 14., r.bottom() - bottom_pad - sub_g.size().y),
                sub_g,
                GREY,
            );
        }
        if backend::in_progress(&seen.media) {
            let frac = backend::progress_fraction(&seen.media) as f32;
            if frac > 0. {
                let track = Rect::from_min_max(
                    pos2(r.left() + 14., r.bottom() - 9.),
                    pos2(r.right() - 14., r.bottom() - 6.),
                );
                p.rect_filled(track, 1.5, white(0.18));
                let mut lit = track;
                lit.set_width(track.width() * frac);
                p.rect_filled(lit, 1.5, self.accent);
            }
        }
        p.rect_stroke(
            r,
            14.,
            Stroke::new(1.0_f32, edge().lerp_to_gamma(white(0.26), hot)),
            StrokeKind::Inside,
        );
        if resp.has_focus() {
            ring(p, r, 14.);
        }

        let show_corner = is_armed || pointer_in || corner_wanted(ui, &resp);
        if !is_armed && delete_pressed(ui, &resp) {
            *armed = Some(card_id.clone());
        }
        let mut removed = false;
        let mut corner_hit = false;
        if show_corner {
            let cid = resp.id.with(CORNER);
            if is_armed {
                let keep = card_orb(
                    ui,
                    pos2(r.right() - 24., r.top() + 24.),
                    cid.with("keep"),
                    &icons::CLOSE,
                    tr!("Keep"),
                    34.,
                    15.,
                );
                let yes = card_danger_pill(
                    ui,
                    r,
                    pos2(r.right() - 46., r.top() + 7.),
                    cid.with("yes"),
                    tr!("Remove"),
                );
                if sure(yes) {
                    removed = true;
                    corner_hit = true;
                    *armed = None;
                } else if activate(keep) {
                    corner_hit = true;
                    *armed = None;
                }
            } else {
                let trash = card_orb(
                    ui,
                    pos2(r.right() - 24., r.top() + 24.),
                    cid.with("arm"),
                    &icons::TRASH,
                    tr!("Remove from history"),
                    34.,
                    15.,
                );
                if activate(trash) {
                    corner_hit = true;
                    *armed = Some(card_id);
                }
            }
        }
        if !corner_hit && activate(resp) {
            if is_armed {
                *armed = None;
            } else {
                self.open(f);
            }
        }
        removed
    }
    /// A poster grid where each card offers a corner two-step Unsave or Remove action.
    fn removable_grid(
        &mut self,
        ui: &mut Ui,
        prefix: &str,
        items: &[Film],
        action_label: &str,
        armed: &mut Option<String>,
    ) -> Option<Film> {
        let w = ui.available_width();
        let gap = 16.;
        let width = poster_width(ui);
        let n = (((w + gap) / (width + gap)).floor() as usize).max(2);
        let row_height = card_height(width) + GRID_LEAD;
        let mut act: Option<Film> = None;
        for (i, row) in items.chunks(n).enumerate() {
            let outer = Rect::from_min_size(ui.next_widget_position(), vec2(w, row_height));
            if !ui.is_rect_visible(outer.expand(row_height)) {
                ui.allocate_space(outer.size());
                continue;
            }
            ui.push_id((prefix, i), |ui| {
                ui.allocate_ui_with_layout(
                    vec2(w, row_height),
                    Layout::left_to_right(Align::Min),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        for f in row {
                            let cid = format!("{prefix}-{}", f.key());
                            if self.poster_with_remove(ui, f, width, &cid, action_label, armed) {
                                act = Some(f.clone());
                            }
                        }
                    },
                )
            });
        }
        act
    }
    pub(super) fn library_view(&mut self, ui: &mut Ui) {
        let was_armed = armed(ui.ctx());
        let mut armed = was_armed.clone();
        let mut to_unsave: Option<Film> = None;
        let mut to_forget: Option<Film> = None;
        let mut pick_from_saved = false;

        inset(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.;
            let active_jobs = backend::active_downloads();
            let f = self.filter.min(TABS.len() - 1);
            let order = self.library_order.min(ORDERS.len() - 1);
            let query = self.library_query.trim().to_lowercase();
            let mut lists = self.library_lists(f, order, &query);
            ui.add_space(TOP);
            page_head(ui, tr!("Library"), &lists.header, false);
            ui.add_space(15.);

            let prev_f = f;
            self.library_toolbar(ui, &lists.counts, f);
            if self.filter != prev_f {
                armed = None;
            }
            let f = self.filter.min(TABS.len() - 1);
            let mut order = order;
            let query = self.library_query.trim().to_lowercase();
            if f != prev_f || query != lists.key.query {
                lists = self.library_lists(f, order, &query);
            }
            let dl_entries = &lists.downloads;
            let filtered_saved = &lists.saved;
            let filtered_history = &lists.history;

            let show_downloads =
                f == 6 || (f == 0 && (!dl_entries.is_empty() || !active_jobs.is_empty()));
            let show_saved = matches!(f, 0 | 1 | 2 | 5);
            let show_history = !matches!(f, 5 | 6);

            let mut anything_shown = false;

            // Active & finished downloads section
            if show_downloads {
                if !active_jobs.is_empty() {
                    anything_shown = true;
                    ui.add_space(22.);
                    group(
                        ui,
                        Some(&icons::DOWNLOAD),
                        tr!("Downloading"),
                        Some(active_jobs.len()),
                    );
                    ui.add_space(10.);
                    for job in &active_jobs {
                        self.download_row(ui, job);
                        ui.add_space(8.);
                    }
                }
                if !dl_entries.is_empty() {
                    anything_shown = true;
                    ui.add_space(22.);
                    group(
                        ui,
                        Some(&icons::DOWNLOAD),
                        tr!("Downloads"),
                        Some(dl_entries.len()),
                    );
                    ui.add_space(10.);
                    self.finished_downloads(ui, dl_entries);
                }
            }

            // Saved section with "Pick from Saved" and card-level two-step Unsave
            if show_saved && !filtered_saved.is_empty() {
                anything_shown = true;
                let beside = ui.available_width() >= 680.;
                ui.add_space(22.);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(10., 8.);
                    group(
                        ui,
                        Some(&icons::BOOKMARK),
                        tr!("Saved"),
                        Some(filtered_saved.len()),
                    );
                    // As many as the duel would show: it leaves out what "Hide watched" hides.
                    let hide = backend::shared_settings().picks_hide_watched;
                    let pickable = filtered_saved.iter().filter(|m| !hide || !m.watched);
                    if pickable.count() >= 2 {
                        let pick_pill = Pill::new(tr!("Pick from Saved"))
                            .icon(&icons::SPARKLES)
                            .size(Size::Small);
                        if activate(pill(ui, self.accent, pick_pill)) {
                            pick_from_saved = true;
                        }
                    }
                    if beside && f == 5 {
                        let need = segmented_width(ui, &ORDERS);
                        ui.add_space((ui.available_width() - need).max(0.));
                        sort(ui, &mut order);
                    }
                });
                if !beside && f == 5 {
                    ui.add_space(10.);
                    ui.horizontal_wrapped(|ui| sort(ui, &mut order));
                }
                ui.add_space(6.);
                if let Some(m) =
                    self.removable_grid(ui, "saved", filtered_saved, tr!("Unsave"), &mut armed)
                {
                    to_unsave = Some(m);
                }
            }

            // History: "This week" 16:9 landscape cards + Month-grouped poster sections
            if show_history && !filtered_history.is_empty() {
                anything_shown = true;
                let now = backend::now_secs();
                let week = &lists.week;
                if !week.is_empty() {
                    ui.add_space(24.);
                    group(ui, Some(&icons::CLOCK), tr!("This week"), Some(week.len()));
                    ui.add_space(12.);
                    let w = ui.available_width();
                    let cols = ((w / 340.).floor() as usize).clamp(1, 4);
                    let gap = 18.;
                    let card_w = ((w - gap * (cols - 1) as f32) / cols as f32).floor();
                    let card_h = (card_w * 9. / 16.).round();
                    for (ri, row) in week.chunks(cols).enumerate() {
                        if ri > 0 {
                            ui.add_space(gap);
                        }
                        ui.push_id(("week-row", ri), |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = gap;
                                for s in row {
                                    if self.week_card(ui, s, vec2(card_w, card_h), now, &mut armed)
                                    {
                                        to_forget = Some(s.media.clone());
                                    }
                                }
                            });
                        });
                    }
                }
                for (mi, (month_label, items)) in lists.months.iter().enumerate() {
                    ui.add_space(26.);
                    group(ui, Some(&icons::CALENDAR), month_label, Some(items.len()));
                    ui.add_space(6.);
                    let prefix = format!("hist-{mi}");
                    if let Some(m) =
                        self.removable_grid(ui, &prefix, items, tr!("Remove"), &mut armed)
                    {
                        to_forget = Some(m);
                    }
                }
            }

            if !anything_shown {
                if !query.is_empty() {
                    ui.add_space(26.);
                    if empty_card(
                        ui,
                        &icons::SEARCH,
                        &tr!(
                            "Nothing in {} fits \u{201c}{}\u{201d}",
                            say(TABS[f]),
                            clip(self.library_query.trim(), 40)
                        ),
                        tr!("Try a shorter word, a year or a genre."),
                        Some((tr!("Clear the filter"), &icons::UNDO)),
                    ) {
                        self.library_query.clear();
                    }
                    ui.add_space(28.);
                } else {
                    self.library_empty(ui, f);
                }
            } else {
                let total_shown = filtered_saved.len() + filtered_history.len();
                let per_row = ((ui.available_width() / 162.).floor() as usize).max(2);
                if f != 6 && query.is_empty() && total_shown < per_row {
                    let mut shown: HashSet<String> = HashSet::new();
                    if show_saved {
                        shown.extend(filtered_saved.iter().map(|m| m.key()));
                    }
                    if show_history {
                        shown.extend(filtered_history.iter().map(|s| s.media.key()));
                    }
                    if show_downloads {
                        shown.extend(dl_entries.iter().map(|d| d.media.key()));
                    }
                    self.tonight(ui, &shown);
                }
                ui.add_space(28.);
            }
            if self.library_order != order {
                self.library_order = order;
                backend::update_settings(|s| s.library_order = order);
            }
        });

        rearm(ui.ctx(), was_armed, armed);
        if let Some(m) = to_unsave {
            self.change(&m, Change::Saved);
        }
        if let Some(m) = to_forget {
            self.forget_title(&m);
        }
        if pick_from_saved {
            self.go(Page::Picks);
            self.picks_saved_only = true;
            // Every saved title takes part, with no mood left in the ranking either.
            self.duel.clear_filters();
            self.start_new_night();
        }
    }
    /// Finished downloads as rows: what it is, how big, Play (the local file, in the player)
    /// and Delete (two presses: the second, in red, removes the file).
    fn finished_downloads(&mut self, ui: &mut Ui, entries: &[backend::DownloadEntry]) {
        let seat_id = Id::unique("veylo-download-seat");
        let was_armed = armed(ui.ctx());
        let mut confirming = was_armed.clone();
        let mut seat = ui.data(|d| d.get_temp::<bool>(seat_id)).unwrap_or(false);
        let mut action: Option<(DownloadAct, backend::DownloadEntry)> = None;
        for entry in entries {
            // A television asked in the middle of the screen (see `tv_confirm`).
            let ask_key = format!("delete-download:{}", entry.key);
            if tv_confirm::take_answer(ui.ctx(), &ask_key) == Some(true) {
                action = Some((DownloadAct::Delete, entry.clone()));
            }
            Frame::NONE
                .fill(glass(MIST, 0.))
                .stroke(Stroke::new(1.0_f32, edge()))
                .corner_radius(16)
                .inner_margin(Margin {
                    left: 18,
                    right: 14,
                    top: 12,
                    bottom: 12,
                })
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    split(
                        ui,
                        ("download-done", &entry.key),
                        0.,
                        |ui| {
                            ui.add(
                                Label::new(
                                    RichText::new(clip(&download_title(entry), 70))
                                        .font(strong(15.))
                                        .color(WHITE),
                                )
                                .truncate(),
                            );
                            let line = download_line(entry);
                            if !line.is_empty() {
                                ui.add_space(2.);
                                line13(ui, &line, GREY);
                            }
                        },
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 8.;
                            if confirming.as_ref() == Some(&ask_key) {
                                ui.spacing_mut().item_spacing.x = 6.;
                                let yes = confirm(ui, tr!("Delete"));
                                if seat {
                                    yes.request_focus();
                                    seat = false;
                                }
                                let keep = Orb {
                                    size: 36.,
                                    ..Default::default()
                                };
                                let no = orb(ui, MIST, &icons::CLOSE, tr!("Keep"), keep);
                                if sure(yes) {
                                    action = Some((DownloadAct::Delete, entry.clone()));
                                    confirming = None;
                                } else if activate(no) {
                                    confirming = None;
                                }
                            } else {
                                let play = Pill::new(tr!("Play")).size(Size::Small);
                                let play = play.look(Look::Accent);
                                if activate(pill(ui, MIST, play)) {
                                    action = Some((DownloadAct::Play, entry.clone()));
                                }
                                let bin = Orb {
                                    size: 38.,
                                    ..Default::default()
                                };
                                if activate(orb(
                                    ui,
                                    MIST,
                                    &icons::TRASH,
                                    tr!("Delete download"),
                                    bin,
                                )) {
                                    if crate::is_tv() {
                                        tv_confirm::ask(
                                            ui.ctx(),
                                            tv_confirm::Ask::new(
                                                ask_key.clone(),
                                                tr!("Delete this download?"),
                                                tr!("Delete"),
                                            )
                                            .note(tr!(
                                                "{} will be removed from this device.",
                                                entry.media.title()
                                            ))
                                            .no(tr!("Keep")),
                                        );
                                    } else {
                                        confirming = Some(ask_key.clone());
                                        seat = true;
                                    }
                                }
                            }
                        },
                    );
                });
            ui.add_space(8.);
        }
        rearm(ui.ctx(), was_armed, confirming);
        ui.data_mut(|d| d.insert_temp(seat_id, seat));
        match action {
            Some((DownloadAct::Play, entry)) => {
                if entry.path.is_file() {
                    self.play_download(&entry);
                } else {
                    self.notify(tr!("That download is no longer on this device."));
                }
            }
            Some((DownloadAct::Delete, entry)) => {
                if backend::remove_download(&entry.key).is_ok() {
                    self.notify(tr!("Download deleted."));
                } else {
                    self.notify(tr!("Couldn\u{2019}t delete that download."));
                }
            }
            None => {}
        }
    }
    fn download_row(&mut self, ui: &mut Ui, job: &backend::DownloadProgress) {
        let part = job.part();
        Frame::NONE
            .fill(glass(MIST, 0.))
            .stroke(Stroke::new(1.0_f32, edge()))
            .corner_radius(16)
            .inner_margin(Margin {
                left: 18,
                right: 14,
                top: 12,
                bottom: 14,
            })
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                split(
                    ui,
                    ("download", &job.key),
                    0.,
                    |ui| {
                        // (All the episodes of a series have its name.)
                        let named = job.media.title();
                        let title = match job.words.trim() {
                            words if is_episodic(&job.media.kind) && !words.is_empty() => {
                                format!("{named} \u{b7} {words}")
                            }
                            _ => named.into_owned(),
                        };
                        ui.add(
                            Label::new(
                                RichText::new(clip(&title, 90))
                                    .font(strong(15.))
                                    .color(WHITE),
                            )
                            .truncate(),
                        );
                        ui.add_space(2.);
                        match (&job.state, part) {
                            (backend::DownloadState::Running, Some(part)) => {
                                line13(ui, &format!("{}%", (part * 100.) as u32), GREY)
                            }
                            (backend::DownloadState::Running, None) => {
                                line13(ui, tr!("Downloading"), GREY)
                            }
                            (backend::DownloadState::Waiting, _) => {
                                line13(ui, tr!("Waiting for its turn"), GREY)
                            }
                            (backend::DownloadState::Held(hold), _) => {
                                line13(ui, tv_library::held_words(*hold), GREY)
                            }
                            (backend::DownloadState::Failed(why), _) => line13(ui, why, AMBER),
                        }
                    },
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 8.;
                        let metered = backend::DownloadState::Held(backend::Hold::Metered);
                        if job.state == metered {
                            let go = small(tr!("Continue now"), &icons::DOWNLOAD);
                            if activate(pill(ui, MIST, go)) {
                                backend::continue_download(&job.key);
                            }
                        }
                        match &job.state {
                            backend::DownloadState::Waiting
                            | backend::DownloadState::Held(_)
                            | backend::DownloadState::Running => {
                                // What is here already goes with it: asked first, once there is
                                // enough of it to be sorry for.
                                let ask = format!("cancel-download:{}", job.key);
                                if armed(ui.ctx()).as_ref() == Some(&ask) {
                                    ui.spacing_mut().item_spacing.x = 6.;
                                    if sure(confirm(ui, tr!("Cancel"))) {
                                        arm(ui.ctx(), None);
                                        backend::cancel_download(&job.key);
                                    }
                                    let keep = Orb {
                                        size: 36.,
                                        ..Default::default()
                                    };
                                    if activate(orb(ui, MIST, &icons::CLOSE, tr!("Keep"), keep)) {
                                        arm(ui.ctx(), None);
                                    }
                                } else if activate(pill(
                                    ui,
                                    MIST,
                                    small(tr!("Cancel"), &icons::CLOSE),
                                )) {
                                    if job.downloaded > 50_000_000 {
                                        arm(ui.ctx(), Some(ask));
                                    } else {
                                        backend::cancel_download(&job.key);
                                    }
                                }
                                ui.ctx().request_repaint_after(Duration::from_secs(1));
                            }
                            backend::DownloadState::Failed(_) => {
                                let retry = small(tr!("Retry"), &icons::REFRESH).look(Look::Accent);
                                if activate(pill(ui, MIST, retry))
                                    && backend::retry_download(&job.key).is_err()
                                {
                                    self.notify(tr!("Retry unavailable."));
                                }
                                if activate(pill(ui, MIST, small(tr!("Dismiss"), &icons::CLOSE))) {
                                    backend::cancel_download(&job.key);
                                }
                            }
                        }
                    },
                );
                ui.add_space(10.);
                progress(ui, part);
            });
    }
    /// The first catalog row with something new for the library, as a shelf for tonight.
    /// `shown` holds the titles the sections above already list.
    fn tonight(&mut self, ui: &mut Ui, shown: &HashSet<String>) {
        let hidden = |m: &Media| self.kept(&m.kind, &m.id).is_some() || shown.contains(&m.key());
        let row: Option<Films> = consider_for_tonight(self.rows.values().map(|(_, r)| r), hidden);
        if let Some(row) = row {
            // The shared shelf keeps the spacing it has on every other page.
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.y = 10.;
                ui.add_space(8.);
                self.shelf(ui, tr!("Consider for tonight"), &row);
            });
        }
    }
    fn library_empty(&mut self, ui: &mut Ui, f: usize) {
        let (liked, _, saved, _) = taste(&self.library);
        let (head, hint, go, to) = match f {
            0 => (
                tr!("Nothing watched yet"),
                tr!("Films and series you save, start or finish appear here.").into(),
                tr!("Find a film in Discover"),
                Page::Home,
            ),
            1 => (
                tr!("No movies in your library"),
                tr!("Save or watch a film and it lands here.").into(),
                tr!("Find a film in Discover"),
                Page::Home,
            ),
            2 => (
                tr!("No series in your library"),
                tr!("Save or start a series and it lands here.").into(),
                tr!("Find a series in Discover"),
                Page::Home,
            ),
            3 => (
                tr!("Nothing in progress"),
                tr!("Start a film or series and return here to resume where you stopped.").into(),
                tr!("Find something to start"),
                Page::Home,
            ),
            4 if saved > 0 => (
                tr!("No finished titles yet"),
                tr!(
                    "You have {} saved. Finish one or mark it watched and it lands here.",
                    film_count(saved)
                ),
                tr!("Find a film in Discover"),
                Page::Home,
            ),
            4 => (
                tr!("No finished titles yet"),
                tr!("Finish a film or mark it watched.").into(),
                tr!("Find a film in Discover"),
                Page::Home,
            ),
            5 if liked > 0 => (
                tr!("Nothing saved yet"),
                tr!(
                    "You liked {}. Save the ones you want to return to.",
                    film_count(liked)
                ),
                tr!("Open your picks"),
                Page::Picks,
            ),
            5 => (
                tr!("Nothing saved yet"),
                tr!("Bookmark any film or series to build your watchlist.").into(),
                tr!("Find a film in Discover"),
                Page::Home,
            ),
            _ => (
                tr!("No offline downloads yet"),
                tr!("Open any title\u{2019}s Sources list and tap Download to save it for offline playback.")
                    .into(),
                tr!("Find a film in Discover"),
                Page::Home,
            ),
        };
        let icon = if to == Page::Picks {
            &icons::SPARKLES
        } else {
            &icons::HOUSE
        };
        ui.add_space(26.);
        if empty_card(ui, emblem_of(f), head, &hint, Some((go, icon))) {
            self.go(to);
        }
        // The empty card lists no titles of its own, so nothing is held back.
        self.tonight(ui, &HashSet::new());
        ui.add_space(28.);
    }
    pub(super) fn settings(&mut self, ui: &mut Ui) {
        let shared = work(ui.ctx());
        if crate::is_tv() {
            self.tv_settings_body(ui, &shared);
            return;
        }
        inset(ui, |ui| {
            let w = ui.available_width().min(LANE);
            ui.with_layout(Layout::top_down(Align::Center), |ui| {
                ui.allocate_ui_with_layout(vec2(w, 0.), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(w);
                    ui.spacing_mut().item_spacing.y = 0.;
                    ui.add_space(TOP - 3.);
                    page_head(ui, tr!("Settings"), &tr!("v{APP_VERSION}"), true);
                    ui.add_space(16.);
                    let id = Id::unique("veylo-settings-category");
                    let mut chosen = ui
                        .data(|d| d.get_temp::<usize>(id))
                        .unwrap_or(0)
                        .min(CATEGORIES.len() - 1);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(8., 8.);
                        let acct_dot = self.has_account_attention();
                        let prov_dot = self.has_addon_updates();
                        let upd_dot = self.has_app_update();
                        for (i, (name, icon)) in CATEGORIES.iter().enumerate() {
                            let look = if chosen == i {
                                Look::Solid
                            } else {
                                Look::Glass
                            };
                            let it = Pill::new(say(name)).icon(icon).size(Size::Small).look(look);
                            let resp = pill(ui, MIST, it);
                            let has_dot =
                                (i == 1 && acct_dot) || (i == 3 && prov_dot) || (i == 5 && upd_dot);
                            if has_dot {
                                let at = pos2(resp.rect.right() - 7., resp.rect.top() + 7.);
                                ui.painter().circle_filled(at, 4.5, BLACK);
                                ui.painter().circle_filled(at, 3.2, AMBER);
                            }
                            if activate(resp) {
                                chosen = i;
                            }
                        }
                    });
                    ui.data_mut(|d| d.insert_temp(id, chosen));
                    if chosen == 0 || chosen == 1 {
                        ui.add_space(19.);
                        self.account_section(ui);
                    }
                    if chosen == 0 || chosen == 2 {
                        ui.add_space(if chosen == 0 { 21. } else { 19. });
                        group(ui, Some(&icons::CLAPPER), tr!("Playback"), None);
                        ui.add_space(5.);
                        card(ui, |ui| self.playback_body(ui));
                    }
                    if chosen == 0 || chosen == 3 {
                        ui.add_space(if chosen == 0 { 21. } else { 19. });
                        self.providers_section(ui, &shared);
                    }
                    if chosen == 0 || chosen == 4 {
                        ui.add_space(if chosen == 0 { 21. } else { 19. });
                        group(ui, Some(&icons::TV), tr!("Display & Discovery"), None);
                        ui.add_space(5.);
                        card(ui, |ui| self.display_body(ui));
                    }
                    if chosen == 0 || chosen == 5 {
                        ui.add_space(if chosen == 0 { 21. } else { 19. });
                        group(ui, Some(&icons::LOCK), tr!("Privacy & About"), None);
                        ui.add_space(5.);
                        card(ui, |ui| self.about_body(ui));
                    }
                    ui.add_space(40.);
                });
            });
        });
    }
    /// The television's right pane: the category the list has chosen (see `tv_settings`).
    fn tv_settings_body(&mut self, ui: &mut Ui, shared: &Shared) {
        ui.spacing_mut().item_spacing.y = 0.;
        let cat = self.tv.settings.cat.min(CATEGORIES.len() - 2);
        let (_, icon) = CATEGORIES[cat + 1];
        match cat {
            0 => self.account_section(ui),
            1 => {
                group(ui, Some(icon), tr!("Playback"), None);
                ui.add_space(5.);
                card(ui, |ui| self.playback_body(ui));
            }
            2 => self.providers_section(ui, shared),
            3 => {
                group(ui, Some(icon), tr!("Display & Discovery"), None);
                ui.add_space(5.);
                card(ui, |ui| self.display_body(ui));
            }
            _ => {
                group(ui, Some(icon), tr!("Privacy & About"), None);
                ui.add_space(5.);
                card(ui, |ui| self.about_body(ui));
            }
        }
    }
    /// Providers: the heading with Check updates, and the installed add-ons.
    fn providers_section(&mut self, ui: &mut Ui, shared: &Shared) {
        let checking = shared.lock().ok().is_some_and(|w| w.checking_updates);
        let mut do_check = false;
        ui.horizontal(|ui| {
            group(ui, Some(&icons::STACK), tr!("Providers"), None);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                // Room for the remote's ring.
                if crate::is_tv() {
                    ui.add_space(8.);
                }
                let lbl = if checking {
                    tr!("Checking\u{2026}")
                } else {
                    tr!("Check updates")
                };
                let btn = small(lbl, &icons::REFRESH);
                if ui
                    .add_enabled_ui(!checking, |ui| activate(pill(ui, MIST, btn)))
                    .inner
                {
                    do_check = true;
                }
            });
        });
        if do_check {
            if let Ok(mut w) = shared.lock() {
                w.checking_updates = true;
            }
            let sh = shared.clone();
            let generation = self.catalog_id;
            self.jobs.run(async move {
                let (_, note) = addons::check().await;
                let ov = addons::overview().await;
                if let Ok(mut w) = sh.lock() {
                    w.checking_updates = false;
                }
                Msg::ProvidersChecked(generation, ov.addons, note)
            });
        }
        ui.add_space(5.);
        card(ui, |ui| self.providers_body(ui, shared));
    }
    fn playback_body(&mut self, ui: &mut Ui) {
        let cfg = backend::shared_settings();
        let languages = language_choices();
        let audio = cfg
            .stream_language
            .clone()
            .unwrap_or_else(|| backend::DEFAULT_LANGUAGE.into());
        if let Some(key) = choice_row(
            ui,
            "audio-language",
            tr!("Audio language"),
            tr!("Smart Play prefers streams and embedded audio tracks in this language."),
            &languages,
            &audio,
        ) {
            if crate::addons::language(&key).is_some() {
                backend::update_settings(|s| s.stream_language = Some(key));
            }
        }
        rule(ui);
        let mut subtitles = vec![(String::new(), tr!("Same as audio").to_owned())];
        subtitles.extend(languages);
        let now = cfg.subtitle_language.clone().unwrap_or_default();
        if let Some(key) = choice_row(
            ui,
            "subtitle-language",
            tr!("Subtitle language"),
            tr!("The language to look for first when you search for subtitles."),
            &subtitles,
            &now,
        ) {
            backend::update_settings(|s| s.subtitle_language = Some(key).filter(|k| !k.is_empty()));
        }
        rule(ui);
        let br_opts = bitrate_choices(cfg.max_bitrate_mbps);
        let br_about = match backend::connection_mbps() {
            Some(mbps) if mbps > 0.5 => tr!(
                "Cap Smart Play stream bitrate. Auto matches your connection (recently ~{:.0} Mbps).",
                mbps
            ),
            _ => tr!("Cap Smart Play stream bitrate. Auto matches your connection speed.").into(),
        };
        if let Some(key) = choice_row(
            ui,
            "max-bitrate",
            tr!("Max streaming bitrate"),
            &br_about,
            &br_opts,
            &bitrate_key(cfg.max_bitrate_mbps),
        ) {
            let cap = parse_bitrate_key(&key);
            backend::update_settings(|s| s.max_bitrate_mbps = cap);
        }
        rule(ui);
        if let Some(on) = switch_row(
            ui,
            "night-mode",
            tr!("Night mode"),
            tr!("Compress loud scenes so dialogue stays clear at low speaker volume."),
            cfg.audio_night_mode,
            ["On", "Off"],
        ) {
            backend::update_settings(|s| s.audio_night_mode = on);
        }
        rule(ui);
        let dlg_labels: Vec<&str> = DIALOGUE_STEPS.iter().map(|(_, n)| *n).collect();
        let dlg_idx = step_of(cfg.rust_dialogue_boost_db, &DIALOGUE_STEPS);
        let dlg_about = tr!("Lift the centre dialogue channel on surround tracks.");
        let db = cfg.rust_dialogue_boost_db;
        let on_step = dlg_idx < DIALOGUE_STEPS.len();
        row(
            ui,
            "dialogue-boost",
            tr!("Dialogue boost"),
            &about_step(dlg_about, on_step, format!("+{db:.0} dB")),
            |ui| {
                if let Some(i) = segmented(ui, "dialogue-boost", &dlg_labels, dlg_idx, true) {
                    let db = DIALOGUE_STEPS[i].0;
                    backend::update_settings(|s| s.rust_dialogue_boost_db = db);
                }
            },
        );
        rule(ui);
        if let Some(on) = switch_row(
            ui,
            "spatial-audio",
            tr!("Spatial audio"),
            tr!("Headphone-friendly surround downmix to stereo."),
            cfg.rust_spatial_audio,
            ["On", "Off"],
        ) {
            backend::update_settings(|s| s.rust_spatial_audio = on);
        }
        rule(ui);
        if let Some(on) = switch_row(
            ui,
            "up-next",
            tr!("Up Next countdown"),
            tr!("Show a short countdown to the next episode at credits or episode end."),
            cfg.auto_next,
            ["On", "Off"],
        ) {
            backend::update_settings(|s| s.auto_next = on);
        }
        rule(ui);
        if let Some(on) = switch_row(
            ui,
            "skip-intros",
            tr!("Skip intros automatically"),
            tr!("Skips intros and recaps the first time they play; a button lets you undo."),
            cfg.auto_skip_intro,
            ["On", "Off"],
        ) {
            backend::update_settings(|s| s.auto_skip_intro = on);
        }
        rule(ui);
        if let Some(on) = switch_row(
            ui,
            "scenes",
            tr!("Scenes to come back to"),
            tr!("Keeps a few small frames of what you watch on this device: Continue watching shows the one you stopped at, and after some days away the last scenes come back while the film opens."),
            cfg.scenes,
            ["On", "Off"],
        ) {
            backend::update_settings(|s| s.scenes = on);
            if !on {
                backend::trail_clear();
            }
        }
        rule(ui);
        if let Some(on) = switch_row(
            ui,
            "say-again",
            tr!("Subtitles when you step back"),
            tr!("Go back a few seconds and the lines you missed play again with subtitles, which then go by themselves."),
            cfg.say_again,
            ["On", "Off"],
        ) {
            backend::update_settings(|s| s.say_again = on);
        }
        // Where nothing else decodes films there is nothing to switch off.
        if backend::plays_in_software() || cfg.hwdec_mode == "no" {
            rule(ui);
            if let Some(on) = switch_row(
                ui,
                "hardware",
                tr!("Hardware video decoding"),
                tr!("Off decodes films on the processor, for a graphics driver that shows them wrong. It takes a fast computer."),
                cfg.hwdec_mode != "no",
                ["On", "Off"],
            ) {
                self.hardware = on;
                let mode = if on { "auto" } else { "no" };
                backend::update_settings(|s| s.hwdec_mode = mode.into());
            }
        }
        rule(ui);
        // A television has no disk to spare for it (`playback::config::television_memory`).
        if !crate::is_tv() {
            if let Some(on) = switch_row(
                ui,
                "ssd-cache",
                tr!("SSD ring cache"),
                tr!("Keep stream read-ahead in an on-disk ring buffer (256 MiB) for smoother seeking."),
                cfg.rust_ssd_cache,
                ["On", "Off"],
            ) {
                backend::update_settings(|s| s.rust_ssd_cache = on);
            }
            rule(ui);
        }
        if let Some(on) = switch_row(
            ui,
            "parallel-http",
            tr!("Parallel HTTP boost"),
            tr!("Fetch high-bitrate streams over several parallel HTTP range requests."),
            cfg.rust_parallel_http,
            ["On", "Off"],
        ) {
            backend::update_settings(|s| s.rust_parallel_http = on);
        }
        rule(ui);
        if let Some(on) = switch_row(
            ui,
            "prefetch-sources",
            tr!("Prefetch sources"),
            tr!("Query installed stream add-ons while browsing a title page (off by default for privacy)."),
            cfg.prefetch_sources,
            ["On", "Off"],
        ) {
            backend::update_settings(|s| s.prefetch_sources = on);
        }
        rule(ui);
        row(
            ui,
            "test-player",
            tr!("Test player"),
            tr!("Open the Sintel open-movie test stream to check decoding, audio and picture settings."),
            |ui| {
                let test_btn = Pill::new(tr!("Play Sintel")).size(Size::Small);
                let test_btn = test_btn.look(Look::Accent);
                if activate(pill(ui, MIST, test_btn)) {
                    self.open_video(
                        backend::DEMO_STREAM.to_owned(),
                        tr!("Sintel \u{b7} Test stream").to_owned(),
                    );
                }
            },
        );
        rule(ui);
        if let Some(on) = switch_row(
            ui,
            "motion",
            tr!("Reduce motion"),
            tr!("Turns off fades and animated transitions."),
            self.reduce_motion,
            ["On", "Off"],
        ) {
            self.reduce_motion = on;
            if backend::write_private_file(
                &backend::backend_data_dir().join("reduce-motion"),
                if self.reduce_motion { b"1" } else { b"0" },
            )
            .is_err()
            {
                self.notify(tr!("Motion preference applies to this session only."));
            }
        }
        if cfg!(target_os = "android") || crate::is_tv() {
            // No window to drop a file onto, and no path of another app's that opens.
            return;
        }
        rule(ui);
        // The field takes what the row can spare, measured here so the row's own
        // measurement of its controls stays stable.
        let play_w = pill_width(ui, tr!("Play"), true, Size::Small);
        let room = ui.available_width();
        let field_w = if room < 520. {
            room - play_w - 8.
        } else {
            (room * 0.64 - play_w - 8.).min(280.)
        };
        row(
            ui,
            "local",
            tr!("Play a file from this device"),
            tr!("Drop a video onto the window, or enter its path."),
            |ui| {
                ui.spacing_mut().item_spacing.x = 8.;
                let (field, _) = field(
                    ui,
                    Id::unique("local-path"),
                    &mut self.path,
                    tr!("Path to a video file"),
                    false,
                    field_w,
                    None,
                    None,
                );
                let ready = !self.path.trim().is_empty();
                let play = Pill::new(tr!("Play")).size(Size::Small).look(Look::Accent);
                let hit = ui
                    .add_enabled_ui(ready, |ui| activate(pill(ui, MIST, play)))
                    .inner;
                let enter = entered(ui, &field);
                if (hit || enter) && ready {
                    let path = self.path.trim().trim_matches(|c| c == '"' || c == '\'');
                    self.local(&std::path::PathBuf::from(path));
                }
            },
        );
    }
    /// The language of the interface: the system's, or the one chosen here.
    fn language_row(&mut self, ui: &mut Ui, cfg: &backend::Settings) {
        use crate::lang::Lang;
        const SYSTEM: &str = "system";
        let mut choices = vec![(
            SYSTEM.to_owned(),
            tr!("Automatic ({})", crate::lang::system().name()),
        )];
        choices.extend(Lang::ALL.map(|l| (l.key().to_owned(), l.name().to_owned())));
        let now = cfg.app_language.as_deref().unwrap_or(SYSTEM);
        if let Some(key) = choice_row(
            ui,
            "app-language",
            tr!("App language"),
            tr!("Menus, messages, and titles and descriptions where they exist in that language."),
            &choices,
            now,
        ) {
            backend::update_settings(|s| s.app_language = (key != SYSTEM).then_some(key));
        }
    }
    /// Picture and discovery preferences, with what this screen can do with HDR said plainly.
    fn display_body(&mut self, ui: &mut Ui) {
        let cfg = backend::shared_settings();
        // (Asked of the system once a second: on Windows that takes longer than a frame.)
        let asked = Id::unique("veylo-display-line");
        let now = ui.input(|i| i.time);
        let kept = ui.data(|d| d.get_temp::<(f64, String)>(asked));
        let status = match kept.filter(|(at, _)| now - at < 1.) {
            Some((_, status)) => status,
            None => {
                let (name, about) = crate::display::summary(crate::display::screen());
                let status = format!("{name} \u{b7} {about}");
                ui.data_mut(|d| d.insert_temp(asked, (now, status.clone())));
                status
            }
        };
        ui.add_space(12.);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.;
            let (icon_r, _) = ui.allocate_exact_size(vec2(16., 19.), Sense::hover());
            icons::paint(
                ui.painter(),
                Rect::from_center_size(icon_r.center(), Vec2::splat(15.)),
                &icons::INFO,
                GREY,
                false,
            );
            ui.add(
                Label::new(
                    RichText::new(status)
                        .font(FontId::proportional(13.))
                        .line_height(Some(19.))
                        .color(GREY),
                )
                .wrap(),
            );
        });
        ui.add_space(12.);
        rule(ui);
        self.language_row(ui, &cfg);
        rule(ui);
        #[cfg(target_os = "android")]
        {
            let outputs: Vec<(String, String)> = VIDEO_OUTPUTS
                .iter()
                .map(|(k, n)| ((*k).into(), say(n).into()))
                .collect();
            if let Some(key) = choice_row(
                ui,
                "video-output",
                tr!("Video output"),
                tr!("Direct sends the decoder's picture straight to the display; GPU draws it first, \
                 for the picture controls. Both keep HDR on an HDR display. Automatic picks \
                 Direct where it can."),
                &outputs,
                &cfg.video_output,
            ) {
                if VIDEO_OUTPUTS.iter().any(|(k, _)| *k == key) {
                    crate::player::apply_video_output(&key);
                    backend::update_settings(|s| s.video_output = key);
                }
            }
            rule(ui);
        }
        if crate::gpu::picture().any {
            self.picture_rows(ui, &cfg);
        }
        if let Some(on) = switch_row(
            ui,
            "better-posters",
            tr!("BetterPosters & charts"),
            tr!("Use BetterPosters (btttr.cc) for tagged posters and trending charts."),
            cfg.better_posters,
            ["On", "Off"],
        ) {
            backend::update_settings(|s| s.better_posters = on);
            self.extras.clear();
            self.refresh();
        }
        rule(ui);
        if let Some(on) = switch_row(
            ui,
            "picks-hide-watched",
            tr!("Hide watched in Picks"),
            tr!("Leave out films and series you already finished watching when choosing tonight\u{2019}s pairs."),
            cfg.picks_hide_watched,
            ["On", "Off"],
        ) {
            backend::update_settings(|s| s.picks_hide_watched = on);
            self.programme = None;
        }
        rule(ui);
        const RESET: &str = "reset-taste";
        let asked = armed(ui.ctx()).as_deref() == Some(RESET);
        let ctx = ui.ctx().clone();
        // A television asks in the middle of the screen instead (see `tv_confirm`).
        let mut do_reset = tv_confirm::take_answer(ui.ctx(), "reset-taste") == Some(true);
        row(
            ui,
            "reset-taste",
            tr!("Reset learned taste"),
            tr!("Forget every Picks duel vote and learned taste profile on this device. Your Library and watch history stay untouched."),
            |ui| {
                ui.spacing_mut().item_spacing.x = 6.;
                if asked {
                    if sure(confirm(ui, tr!("Reset taste"))) {
                        do_reset = true;
                        arm(&ctx, None);
                    }
                    let keep = Orb { size: 36., ..Default::default() };
                    if activate(orb(ui, MIST, &icons::CLOSE, tr!("Cancel"), keep)) {
                        arm(&ctx, None);
                    }
                } else if activate(pill(
                    ui,
                    MIST,
                    small(tr!("Reset taste"), &icons::UNDO).look(Look::Danger),
                )) {
                    if crate::is_tv() {
                        tv_confirm::ask(
                            ui.ctx(),
                            tv_confirm::Ask::new("reset-taste", tr!("Reset learned taste?"), tr!("Reset"))
                                .note(tr!("Every Picks vote and the taste learned on this device go. Your Library and history stay.")),
                        );
                    } else {
                        arm(&ctx, Some(RESET.into()));
                    }
                }
            },
        );
        if do_reset {
            crate::brain::reset();
            self.forget_taste();
            self.rank();
            self.notify(tr!("Learned taste reset."));
        }
    }
    /// How our own renderer shows the picture (the player's Picture sheet has the same ones).
    fn picture_rows(&mut self, ui: &mut Ui, cfg: &backend::Settings) {
        use crate::player::{OUTPUT_GAMUTS, TONE_MAPS};
        let curves: Vec<(String, String)> = TONE_MAPS
            .iter()
            .map(|(k, n)| ((*k).into(), say(n).into()))
            .collect();
        if let Some(key) = choice_row(
            ui,
            "tone-map",
            tr!("HDR tone mapping"),
            tr!("How HDR highlights are fitted to a screen that cannot show them. Spline suits most films."),
            &curves,
            &cfg.rust_hdr_tone_map,
        ) {
            if backend::is_rust_tone_map(&key) {
                backend::update_settings(|s| s.rust_hdr_tone_map = key);
            }
        }
        rule(ui);
        // A value of a few steps to choose from.
        let steps = |ui: &mut Ui,
                     key: &str,
                     label: &str,
                     about: &str,
                     (now, shown): (f32, String),
                     steps: &[(f32, &'static str)],
                     set: fn(&mut backend::Settings, f32)| {
            let words: Vec<&str> = steps.iter().map(|(_, n)| *n).collect();
            let at = step_of(now, steps);
            row(
                ui,
                key,
                label,
                &about_step(about, at < steps.len(), shown),
                |ui| {
                    if let Some(i) = segmented(ui, key, &words, at, true) {
                        backend::update_settings(|s| set(s, steps[i].0));
                    }
                },
            );
            rule(ui);
        };
        let percent = |v: f32| (v, format!("{:.0}%", v * 100.));
        let nits = cfg.rust_hdr_target_nits;
        steps(
            ui,
            "hdr-target-nits",
            tr!("HDR target brightness (nits)"),
            tr!("Reference peak brightness HDR highlights are tone-mapped to (203 nits is SDR reference white)."),
            (nits, format!("{nits:.0}")),
            &HDR_NITS,
            |s, v| s.rust_hdr_target_nits = v,
        );
        if crate::gpu::picture().shader {
            if let Some(on) = switch_row(
                ui,
                "dynamic-peak",
                tr!("Dynamic peak detection"),
                tr!("Follow each scene\u{2019}s measured peak brightness instead of static HDR metadata."),
                cfg.rust_dynamic_peak,
                ["On", "Off"],
            ) {
                backend::update_settings(|s| s.rust_dynamic_peak = on);
            }
            rule(ui);
            steps(
                ui,
                "contrast-recovery",
                tr!("HDR contrast recovery"),
                tr!("Preserve local highlight contrast after tone-mapping."),
                percent(cfg.rust_contrast_recovery),
                &CONTRAST_STEPS,
                |s, v| s.rust_contrast_recovery = v,
            );
        }
        if let Some(on) = switch_row(
            ui,
            "oklab-gamut",
            tr!("Perceptual gamut mapping (Oklab)"),
            tr!("Map out-of-gamut HDR colours perceptually in Oklab instead of hard clipping."),
            cfg.rust_perceptual_gamut,
            ["On", "Off"],
        ) {
            backend::update_settings(|s| s.rust_perceptual_gamut = on);
        }
        rule(ui);
        if !crate::playback::config::SYSTEM_MANAGES_COLOURS {
            let gamuts: Vec<&str> = OUTPUT_GAMUTS.iter().map(|(_, n)| *n).collect();
            let at = OUTPUT_GAMUTS
                .iter()
                .position(|(k, _)| *k == cfg.rust_output_gamut)
                .unwrap_or(0);
            row(
                ui,
                "gamut",
                tr!("SDR colour gamut"),
                tr!("Rec.709 suits most screens. Display P3 is for a wide-gamut screen that nothing else manages the colours of."),
                |ui| {
                    if let Some(i) = segmented(ui, "gamut", &gamuts, at, true) {
                        let key = OUTPUT_GAMUTS[i].0;
                        backend::update_settings(|s| s.rust_output_gamut = key.into());
                    }
                },
            );
            rule(ui);
        }
        if crate::gpu::picture().shader {
            steps(
                ui,
                "cas-sharpness",
                tr!("CAS sharpness"),
                tr!("Contrast Adaptive Sharpening filter during video playback."),
                percent(cfg.rust_sharpness),
                &LEVEL_STEPS,
                |s, v| s.rust_sharpness = v,
            );
            steps(
                ui,
                "deband",
                tr!("Deband"),
                tr!("Smooth compression colour banding in dark gradients."),
                percent(cfg.rust_deband),
                &LEVEL_STEPS,
                |s, v| s.rust_deband = v,
            );
        }
    }
    /// The history out of Veylo and into it.
    fn history_rows(&mut self, ui: &mut Ui, shared: &Shared) {
        let hist_open_id = Id::unique("veylo-hist-import-open");
        let mut hist_open = ui
            .data(|d| d.get_temp::<bool>(hist_open_id))
            .unwrap_or(false);
        row(
            ui,
            "watch-history-portability",
            tr!("Watch history export & import"),
            tr!("Save your history as a file, or bring one in: Veylo\u{2019}s own JSON, Trakt\u{2019}s, or IMDb\u{2019}s CSV."),
            |ui| {
                ui.spacing_mut().item_spacing.x = 8.;
                if activate(pill(ui, MIST, small(tr!("Export"), &icons::UPLOAD))) {
                    self.jobs.run(async {
                        Msg::HistoryExported(
                            backend::export_watch_history()
                                .await
                                .map_err(|e| backend::redact_diagnostic(&e.to_string())),
                        )
                    });
                }
                if activate(pill(
                    ui,
                    MIST,
                    small(tr!("Import"), &icons::DOWNLOAD).on(hist_open),
                )) {
                    hist_open = !hist_open;
                }
            },
        );
        if hist_open {
            drawer(ui, |ui| {
                let how = if cfg!(target_os = "android") {
                    tr!("Choose the file, or paste what is in it:")
                } else {
                    tr!("Drop the file on this window, or paste its path or what is in it:")
                };
                ui.label(RichText::new(how).size(13.).color(GREY));
                ui.add_space(8.);
                let field = Id::unique("veylo-hist-import-box");
                let mut text = shared
                    .lock()
                    .ok()
                    .map(|mut w| std::mem::take(&mut w.hist_import))
                    .unwrap_or_default();
                // Laid out, a few megabytes of text would take hundreds in memory: of a long one
                // only its size stands here.
                if ui.memory(|m| m.has_focus(field)) {
                    let long = |e: &Event| matches!(e, Event::Paste(t) if t.len() > LONG_PASTE);
                    let pasted = ui.input_mut(|i| {
                        let at = i.events.iter().position(long)?;
                        Some(i.events.remove(at))
                    });
                    if let Some(Event::Paste(pasted)) = pasted {
                        text = pasted;
                    }
                }
                if text.len() > LONG_PASTE {
                    let size = size_label(text.len() as u64);
                    line13(ui, &tr!("{size} of text pasted."), WHITE);
                } else {
                    ui.add(
                        TextEdit::multiline(&mut text)
                            .id(field)
                            .desired_rows(4)
                            .desired_width(ui.available_width())
                            .hint_text(tr!("Paste JSON or CSV here…")),
                    );
                }
                ui.add_space(8.);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8., 8.);
                    #[cfg(target_os = "android")]
                    if activate(pill(ui, MIST, small(tr!("Choose a file"), &icons::STACK)))
                        && !crate::android::files::pick()
                    {
                        self.notify(tr!("Android has no file picker here."));
                    }
                    #[cfg(target_os = "android")]
                    if activate(pill(ui, MIST, small(tr!("Paste"), &icons::COPY))) {
                        if let Some(clip_text) = crate::account::paste_from_clipboard() {
                            text = clip_text;
                        } else {
                            self.notify(tr!("Clipboard is empty."));
                        }
                    }
                    let ready = !text.trim().is_empty();
                    if pill_if(
                        ui,
                        ready,
                        MIST,
                        small(tr!("Import history"), &icons::CHECK).look(Look::Accent),
                    ) {
                        let raw = std::mem::take(&mut text);
                        hist_open = false;
                        // What a file manager copies of a file is where it is.
                        let path = std::path::PathBuf::from(raw.trim().trim_matches('"'));
                        if raw.len() < 4096 && path.is_absolute() && path.is_file() {
                            self.import_history(path);
                        } else {
                            self.jobs.run(async move {
                                Msg::HistoryImported(
                                    backend::import_watch_history(&raw)
                                        .await
                                        .map_err(|e| backend::redact_diagnostic(&e.to_string())),
                                )
                            });
                        }
                    }
                    if activate(pill(ui, MIST, small(tr!("Close"), &icons::CLOSE))) {
                        hist_open = false;
                    }
                });
                if let Ok(mut w) = shared.lock() {
                    w.hist_import = text;
                }
            });
        }
        ui.data_mut(|d| d.insert_temp(hist_open_id, hist_open));
        rule(ui);
    }
    /// Watch history portability, diagnostics, licences, policy and credits.
    fn about_body(&mut self, ui: &mut Ui) {
        let cfg = backend::shared_settings();
        let shared = work(ui.ctx());
        // The update the pill offers stays here after Later.
        if let Some(release) = self.update.clone() {
            let step = &self.update_step;
            let (line, action) =
                crate::updater::pill_copy(step, &release.version, crate::updater::progress());
            let working = *step == crate::updater::Step::Working;
            let mut start = false;
            row(ui, "app-update", tr!("App update"), &line, |ui| {
                let it = small(action, &icons::DOWNLOAD).look(Look::Accent);
                start = !action.is_empty()
                    && activate(ui.add_enabled_ui(!working, |ui| pill(ui, MIST, it)).inner);
            });
            if start {
                self.start_update();
            }
            rule(ui);
        }
        if !cfg!(target_os = "android") && !crate::is_tv() {
            row(
                ui,
                "keyboard-shortcuts",
                tr!("Keyboard shortcuts"),
                tr!("View keyboard shortcuts for browsing, search and playback (or press ? anytime)."),
                |ui| {
                    if activate(pill(ui, MIST, small(tr!("View"), &icons::KEYBOARD))) {
                        self.shortcuts_open = true;
                    }
                },
            );
            rule(ui);
        }
        // (Copied and pasted, neither of which a television can: the account brings the history.)
        if !crate::is_tv() {
            self.history_rows(ui, &shared);
        }
        if let Some(on) = switch_row(
            ui,
            "diagnostics-opt-in",
            tr!("Opt-in diagnostics"),
            tr!("Share redacted crash, playback and performance diagnostics to help improve Veylo. Add-on links, tokens and watch history are never sent."),
            cfg.telemetry_enabled,
            ["On", "Off"],
        ) {
            backend::update_settings(|s| s.telemetry_enabled = on);
        }
        rule(ui);
        let diag_open_id = Id::unique("veylo-diag-viewer-open");
        let mut diag_open = ui
            .data(|d| d.get_temp::<bool>(diag_open_id))
            .unwrap_or(false);
        row(
            ui,
            "diagnostics-report",
            tr!("Diagnostics report"),
            tr!("Inspect or copy a redacted report of recent playback and app events."),
            |ui| {
                ui.spacing_mut().item_spacing.x = 8.;
                let copies = !crate::is_tv();
                if copies && activate(pill(ui, MIST, small(tr!("Copy report"), &icons::COPY))) {
                    let report = backend::diagnostic_report();
                    if crate::account::copy_to_clipboard(ui.ctx(), "Veylo diagnostics", &report) {
                        self.notify(tr!("Redacted diagnostics copied."));
                    } else {
                        self.notify(tr!("Could not copy diagnostics."));
                    }
                }
                if activate(pill(
                    ui,
                    MIST,
                    small(
                        if diag_open { tr!("Hide") } else { tr!("View") },
                        &icons::INFO,
                    )
                    .on(diag_open),
                )) {
                    diag_open = !diag_open;
                }
            },
        );
        let made = Id::unique("veylo-diag-report");
        if !diag_open {
            ui.data_mut(|d| d.remove_temp::<Arc<String>>(made));
        }
        if diag_open {
            drawer(ui, |ui| {
                // As it was when it was opened: making it reads files and runs over every line.
                let kept = ui.data(|d| d.get_temp::<Arc<String>>(made));
                let report = kept.unwrap_or_else(|| {
                    let report = Arc::new(backend::diagnostic_report());
                    ui.data_mut(|d| d.insert_temp(made, report.clone()));
                    report
                });
                tvnav::reading_box(ui, "veylo-diag-scroll", 220., |ui| {
                    ui.add(
                        Label::new(
                            RichText::new(report.as_str())
                                .font(FontId::monospace(11.5))
                                .color(SYNOPSIS),
                        )
                        .wrap(),
                    );
                });
            });
        }
        ui.data_mut(|d| d.insert_temp(diag_open_id, diag_open));
        rule(ui);
        let lic_open_id = Id::unique("veylo-licences-open");
        let mut lic_open = ui
            .data(|d| d.get_temp::<bool>(lic_open_id))
            .unwrap_or(false);
        row(
            ui,
            "open-source-licences",
            tr!("Open-source licences"),
            tr!("Veylo\u{2019}s own licence and notices for third-party libraries and assets."),
            |ui| {
                if activate(pill(
                    ui,
                    MIST,
                    small(
                        if lic_open {
                            tr!("Hide licences")
                        } else {
                            tr!("View licences")
                        },
                        &icons::LIST,
                    )
                    .on(lic_open),
                )) {
                    lic_open = !lic_open;
                }
            },
        );
        if lic_open {
            drawer(ui, |ui| {
                tvnav::reading_box(ui, "veylo-licences-scroll", 280., |ui| {
                    ui.label(
                        RichText::new(tr!("Veylo License"))
                            .font(strong(14.))
                            .color(WHITE),
                    );
                    ui.add_space(4.);
                    ui.add(
                        Label::new(
                            RichText::new(VEYLO_LICENSE)
                                .font(FontId::monospace(11.5))
                                .color(SYNOPSIS),
                        )
                        .wrap(),
                    );
                    ui.add_space(12.);
                    ui.label(
                        RichText::new(tr!("Third-Party Notices"))
                            .font(strong(14.))
                            .color(WHITE),
                    );
                    ui.add_space(4.);
                    ui.add(
                        Label::new(
                            RichText::new(THIRD_PARTY_LICENSES)
                                .font(FontId::monospace(11.5))
                                .color(SYNOPSIS),
                        )
                        .wrap(),
                    );
                });
            });
        }
        ui.data_mut(|d| d.insert_temp(lic_open_id, lic_open));
        rule(ui);
        row(
            ui,
            "privacy",
            tr!("Privacy policy"),
            tr!("How Veylo handles your data."),
            |ui| {
                if activate(pill(ui, MIST, small(tr!("Open policy"), &icons::LINK))) {
                    self.open_page(tr!("Privacy policy"), PRIVACY_URL);
                }
            },
        );
        rule(ui);
        row(
            ui,
            "credits",
            tr!("Metadata and ratings"),
            tr!("This product uses the TMDB API but is not endorsed or certified by TMDB. IMDb, Rotten Tomatoes and Metacritic and their logos are trademarks of their owners, who do not endorse Veylo. TV data from TVmaze.com (CC BY-SA 4.0). The search index is made from Wikidata (CC0); biographies come from Wikipedia (CC BY-SA 4.0) and portraits from Wikimedia Commons. Veylo is independent and not affiliated with or endorsed by Stremio."),
            |ui| {
                if activate(pill(ui, MIST, small(tr!("TVmaze.com"), &icons::LINK))) {
                    self.open_page("TVmaze.com", TVMAZE_URL);
                }
            },
        );
    }
    fn providers_body(&mut self, ui: &mut Ui, shared: &Shared) {
        // The row whose Remove or Confirm pill takes the keyboard focus when it next appears,
        // so arming and disarming with a remote does not drop the focus.
        let seat_id = Id::unique("veylo-remove-focus");
        let was_armed = armed(ui.ctx());
        let mut confirming = was_armed.clone();
        let mut seat = ui.data(|d| d.get_temp::<String>(seat_id));
        let busy = shared.lock().ok().and_then(|w| w.busy.clone());
        if self.providers.is_empty() {
            ui.add_space(15.);
            ui.label(
                RichText::new(tr!("No providers installed yet."))
                    .size(13.5)
                    .color(GREY),
            );
            ui.add_space(15.);
        }
        let mut start: Option<(addons::Row, bool)> = None;
        let mut configure: Option<(String, String)> = None;
        for (i, row) in self.providers.iter().enumerate() {
            if i > 0 {
                rule(ui);
            }
            // A television asked in the middle of the screen (see `tv_confirm`).
            let row_key = row.key();
            let ask_key = format!("remove-provider:{row_key}");
            if tv_confirm::take_answer(ui.ctx(), &ask_key) == Some(true) {
                start = Some((row.clone(), true));
            }
            ui.push_id(("provider", i), |ui| {
                split(
                    ui,
                    ("provider", i),
                    14.,
                    |ui| {
                        // A wrapped row is as tall as a control unless told otherwise.
                        ui.spacing_mut().interact_size.y = 20.;
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(8., 4.);
                            ui.label(RichText::new(&row.name).font(strong(15.)).color(WHITE));
                            if !row.version.is_empty() {
                                tag(ui, &format!("v{}", row.version.trim_start_matches('v')));
                            }
                            if !row.removable() {
                                tag(ui, tr!("Built in"));
                            }
                        });
                        if !row.offers.is_empty() {
                            ui.add_space(2.);
                            ui.label(RichText::new(&row.offers).size(13.).color(GREY));
                        }
                    },
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 8.;
                        let seated = seat.as_deref() == Some(row_key.as_str());
                        if busy.as_deref() == Some(row_key.as_str()) {
                            ui.add_enabled_ui(false, |ui| {
                                pill(ui, MIST, small(tr!("Working…"), &icons::REFRESH))
                            });
                        } else if confirming.as_ref() == Some(&ask_key) {
                            ui.spacing_mut().item_spacing.x = 6.;
                            let yes = confirm(ui, tr!("Remove"));
                            if seated {
                                yes.request_focus();
                                seat = None;
                            }
                            let keep = Orb {
                                size: 36.,
                                ..Default::default()
                            };
                            let no = orb(ui, MIST, &icons::CLOSE, tr!("Keep"), keep);
                            let keyed = no.has_focus();
                            if sure(yes) {
                                start = Some((row.clone(), true));
                                confirming = None;
                            } else if activate(no) {
                                confirming = None;
                                seat = keyed.then(|| row_key.clone());
                            }
                        } else {
                            ui.add_enabled_ui(busy.is_none(), |ui| {
                                if row.configurable {
                                    let cfg_btn = small(tr!("Configure"), &icons::SLIDERS);
                                    if activate(pill(ui, MIST, cfg_btn)) {
                                        configure = row.configure_url().map(|u| (row.name.clone(), u));
                                    }
                                }
                                if let Some(update) = &row.update {
                                    let label = tr!("Update {}", clip(update, 14));
                                    let it = small(&label, &icons::REFRESH).look(Look::Accent);
                                    if activate(pill(ui, MIST, it)) {
                                        start = Some((row.clone(), false));
                                    }
                                }
                                if row.removable() {
                                    let it = small(tr!("Remove"), &icons::TRASH).look(Look::Danger);
                                    let remove = pill(ui, MIST, it);
                                    if seated {
                                        remove.request_focus();
                                        seat = None;
                                    }
                                    let keyed = remove.has_focus();
                                    if activate(remove) {
                                        if crate::is_tv() {
                                            tv_confirm::ask(
                                                ui.ctx(),
                                                tv_confirm::Ask::new(
                                                    ask_key.clone(),
                                                    tr!("Remove {}?", row.name),
                                                    tr!("Remove"),
                                                )
                                                .note(tr!("Its catalogs and sources leave Veylo. You can add it again later."))
                                                .no(tr!("Keep")),
                                            );
                                        } else {
                                            confirming = Some(ask_key.clone());
                                            seat = keyed.then(|| row_key.clone());
                                        }
                                    }
                                }
                            });
                        }
                    },
                );
            });
        }
        rearm(ui.ctx(), was_armed, confirming);
        ui.data_mut(|d| match &seat {
            Some(key) => {
                d.insert_temp(seat_id, key.clone());
            }
            None => {
                d.remove::<String>(seat_id);
            }
        });
        if let Some((name, page)) = configure {
            self.open_page(&name, &page);
        }
        if let Some((row, remove)) = start {
            if let Ok(mut w) = shared.lock() {
                w.busy = Some(row.key());
            }
            let shared = shared.clone();
            let generation = self.catalog_id;
            self.jobs.run(async move {
                let ok = if remove {
                    addons::remove(&row).await.is_ok()
                } else {
                    addons::update(&row).await.is_ok()
                };
                if let Ok(mut w) = shared.lock() {
                    w.busy = None;
                }
                Msg::ProviderChanged(remove, ok, generation, addons::overview().await.addons)
            });
        }
        rule(ui);
        drawer(ui, |ui| {
            let tab_id = Id::unique("veylo-addon-setup-tab");
            let mut setup_tab = ui.data(|d| d.get_temp::<usize>(tab_id)).unwrap_or(0).min(3);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(10., 8.);
                ui.label(
                    RichText::new(tr!("Add a provider"))
                        .font(strong(15.))
                        .color(WHITE),
                );
                // (A bundle is pasted, and a television has nothing to paste from.)
                let ways: Vec<(usize, &str)> = [
                    word!("Link"),
                    word!("Bundle"),
                    word!("Stremio"),
                    word!("Directory"),
                ]
                .into_iter()
                .enumerate()
                .filter(|(i, _)| *i != 1 || !crate::is_tv())
                .collect();
                let words: Vec<&str> = ways.iter().map(|(_, w)| *w).collect();
                let at = ways.iter().position(|(i, _)| *i == setup_tab).unwrap_or(0);
                setup_tab = ways[at].0;
                if let Some(i) = segmented(ui, "addon-setup-tabs", &words, at, true) {
                    setup_tab = ways[i].0;
                }
            });
            ui.data_mut(|d| d.insert_temp(tab_id, setup_tab));
            ui.add_space(8.);

            match setup_tab {
                0 => {
                    ui.label(
                        RichText::new(tr!("Add-ons bring catalogs and playback sources. Links are hidden while you type, and installed links are never displayed."))
                            .font(FontId::proportional(13.))
                            .line_height(Some(19.))
                            .color(GREY),
                    );
                    ui.add_space(10.);
                    let id = Id::unique("veylo-show-link");
                    let mut show = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
                    let room = ui.available_width();
                    let narrow = room < 520.;
                    ui.spacing_mut().interact_size.y = FIELD_HEIGHT;
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(8., 8.);
                        let (field, _) = field(
                            ui,
                            Id::unique("provider-link"),
                            &mut self.link,
                            if narrow {
                                tr!("Add-on link")
                            } else {
                                tr!("Paste an add-on manifest link")
                            },
                            !show,
                            if narrow { room } else { room.min(380.) },
                            Some(&icons::LINK),
                            None,
                        );
                        let word = if show { tr!("Hide") } else { tr!("Show") };
                        if activate(pill(ui, MIST, Pill::new(word).size(Size::Small))) {
                            show = !show;
                        }
                        #[cfg(target_os = "android")]
                        if activate(pill(ui, MIST, small(tr!("Paste"), &icons::COPY))) {
                            if let Some(text) = crate::account::paste_from_clipboard() {
                                self.link = text.trim().to_owned();
                            } else {
                                self.notify(tr!("Clipboard is empty."));
                            }
                        }
                        let working = Id::unique("veylo-installing-link");
                        let busy = ui.data(|d| d.get_temp::<String>(working));
                        let ready = !self.link.trim().is_empty() && busy.is_none();
                        let install = if busy.is_some() {
                            tr!("Installing\u{2026}")
                        } else {
                            tr!("Install")
                        };
                        let install = Pill::new(install)
                            .icon(&icons::PLUS)
                            .size(Size::Small)
                            .look(Look::Accent);
                        let hit = pill_if(ui, ready, MIST, install);
                        let enter = entered(ui, &field);
                        if (hit || enter) && ready {
                            // (The link stays in its field until it is installed.)
                            let link = self.link.trim().to_owned();
                            show = false;
                            let ctx = ui.ctx().clone();
                            ctx.data_mut(|d| d.insert_temp(working, link.clone()));
                            self.jobs.run(async move {
                                let done = addons::install_custom(link.clone()).await;
                                ctx.data_mut(|d| d.remove::<String>(working));
                                let done = done.map(|_| ());
                                let why = |e: veylo_base::error::Error| {
                                    backend::redact_diagnostic(&e.to_string())
                                };
                                Msg::Installed(link, done.map_err(why))
                            });
                        }
                    });
                    ui.data_mut(|d| d.insert_temp(id, show));
                }
                1 => {
                    ui.label(
                        RichText::new(tr!("Export your custom add-ons as a portable JSON bundle, or paste a Veylo bundle, Stremio collection, or one manifest link per line to import."))
                            .font(FontId::proportional(13.))
                            .line_height(Some(19.))
                            .color(GREY),
                    );
                    ui.add_space(10.);
                    if activate(pill(ui, MIST, small(tr!("Export bundle"), &icons::UPLOAD))) {
                        self.jobs.run(async {
                            Msg::BundleExported(
                                addons::export_bundle()
                                    .await
                                    .map_err(|e| backend::redact_diagnostic(&e.to_string())),
                            )
                        });
                    }
                    ui.add_space(10.);
                    let mut raw = shared
                        .lock()
                        .ok()
                        .map(|w| w.bundle_input.clone())
                        .unwrap_or_default();
                    // (Its links can carry keys: what is in the box is counted, not shown.)
                    let resp = ui.add(
                        TextEdit::multiline(&mut raw)
                            .id(Id::unique("provider-bundle-input"))
                            .password(true)
                            .desired_rows(3)
                            .desired_width(ui.available_width())
                            .hint_text(tr!("Paste bundle JSON or manifest links (one per line)…")),
                    );
                    if resp.changed() {
                        if let Ok(mut w) = shared.lock() {
                            w.bundle_input = raw.clone();
                        }
                    }
                    if !raw.trim().is_empty() {
                        let count = ui.data_mut(|d| {
                            let (len, count): (usize, usize) =
                                d.get_temp(resp.id).unwrap_or_default();
                            if len == raw.len() && !resp.changed() {
                                return count;
                            }
                            let count = addons::parse_bundle_urls(&raw).len();
                            d.insert_temp(resp.id, (raw.len(), count));
                            count
                        });
                        ui.add_space(4.);
                        let found = match count {
                            1 => tr!("{count} link").to_owned(),
                            _ => tr!("{count} links"),
                        };
                        line13(ui, &found, GREY);
                    }
                    ui.add_space(8.);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(8., 8.);
                        #[cfg(target_os = "android")]
                        if activate(pill(ui, MIST, small(tr!("Paste"), &icons::COPY))) {
                            if let Some(clip_text) = crate::account::paste_from_clipboard() {
                                if let Ok(mut w) = shared.lock() {
                                    w.bundle_input = clip_text.clone();
                                }
                                raw = clip_text;
                            } else {
                                self.notify(tr!("Clipboard is empty."));
                            }
                        }
                        let ready = !raw.trim().is_empty();
                        if pill_if(
                            ui,
                            ready,
                            MIST,
                            small(tr!("Import bundle"), &icons::DOWNLOAD).look(Look::Accent),
                        ) {
                            let payload = raw.clone();
                            self.jobs.run(async move {
                                Msg::BundleImported(
                                    addons::import_bundle(&payload)
                                        .await
                                        .map_err(|e| backend::redact_diagnostic(&e.to_string())),
                                )
                            });
                        }
                    });
                }
                2 => {
                    ui.label(
                        RichText::new(tr!("One-time on-device import of your own add-ons from your Stremio account. Your credentials are used only for this call and are never stored."))
                            .font(FontId::proportional(13.))
                            .line_height(Some(19.))
                            .color(GREY),
                    );
                    ui.add_space(10.);
                    let (mut email, mut pass) = shared
                        .lock()
                        .ok()
                        .map(|w| (w.stremio_email.clone(), w.stremio_pass.clone()))
                        .unwrap_or_default();
                    let room = ui.available_width();
                    let fw = if room < 520. {
                        room
                    } else {
                        (room * 0.46).min(280.)
                    };
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(8., 8.);
                        let (ef, _) = field(
                            ui,
                            Id::unique("stremio-email"),
                            &mut email,
                            tr!("Stremio email"),
                            false,
                            fw,
                            None,
                            None,
                        );
                        let (pf, _) = field(
                            ui,
                            Id::unique("stremio-pass"),
                            &mut pass,
                            tr!("Password"),
                            true,
                            fw,
                            None,
                            None,
                        );
                        if ef.changed() || pf.changed() {
                            if let Ok(mut w) = shared.lock() {
                                w.stremio_email = email.clone();
                                w.stremio_pass = pass.clone();
                            }
                        }
                        let ready = !email.trim().is_empty() && !pass.is_empty();
                        let go = pill_if(
                            ui,
                            ready,
                            MIST,
                            small(tr!("Import from Stremio"), &icons::DOWNLOAD).look(Look::Accent),
                        );
                        let enter = entered(ui, &pf);
                        if (go || enter) && ready {
                            let e = email.trim().to_owned();
                            let p = pass.clone();
                            if let Ok(mut w) = shared.lock() {
                                w.stremio_pass.clear();
                            }
                            self.jobs.run(async move {
                                Msg::BundleImported(
                                    addons::import_from_stremio(e, p).await.map_err(|err| {
                                        backend::redact_diagnostic(&err.to_string())
                                    }),
                                )
                            });
                        }
                    });
                }
                _ => {
                    ui.label(
                        RichText::new(tr!("Browse any user-supplied Stremio add-on directory JSON URL. Veylo ships with zero pre-installed stream directories."))
                            .font(FontId::proportional(13.))
                            .line_height(Some(19.))
                            .color(GREY),
                    );
                    ui.add_space(10.);
                    let mut dir_url = shared
                        .lock()
                        .ok()
                        .map(|w| w.dir_url.clone())
                        .unwrap_or_default();
                    let room = ui.available_width();
                    let narrow = room < 520.;
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(8., 8.);
                        let (df, _) = field(
                            ui,
                            Id::unique("provider-dir-url"),
                            &mut dir_url,
                            "https://…/addons.json",
                            false,
                            if narrow { room } else { room.min(380.) },
                            Some(&icons::GLOBE),
                            None,
                        );
                        if df.changed() {
                            if let Ok(mut w) = shared.lock() {
                                w.dir_url = dir_url.clone();
                            }
                        }
                        #[cfg(target_os = "android")]
                        if activate(pill(ui, MIST, small(tr!("Paste"), &icons::COPY))) {
                            if let Some(clip_text) = crate::account::paste_from_clipboard() {
                                if let Ok(mut w) = shared.lock() {
                                    w.dir_url = clip_text.trim().to_owned();
                                }
                                dir_url = clip_text.trim().to_owned();
                            } else {
                                self.notify(tr!("Clipboard is empty."));
                            }
                        }
                        let ready = !dir_url.trim().is_empty();
                        let hit = pill_if(
                            ui,
                            ready,
                            MIST,
                            small(tr!("Load"), &icons::REFRESH).look(Look::Accent),
                        );
                        let enter = entered(ui, &df);
                        if (hit || enter) && ready {
                            let url = dir_url.trim().to_owned();
                            self.jobs.run(async move {
                                Msg::DirectoryLoaded(
                                    addons::fetch_directory(url)
                                        .await
                                        .map_err(|e| backend::redact_diagnostic(&e.to_string())),
                                )
                            });
                        }
                    });
                    if !self.directory_entries.is_empty() {
                        ui.add_space(10.);
                        let entries = self.directory_entries.clone();
                        let mut install_url: Option<String> = None;
                        // A list of hundreds is shown a page at a time.
                        const PAGE: usize = 24;
                        let shown_id = Id::unique("veylo-directory-shown");
                        let shown = ui.data(|d| d.get_temp::<usize>(shown_id)).unwrap_or(PAGE);
                        for (idx, entry) in entries.iter().take(shown).enumerate() {
                            if idx > 0 {
                                rule(ui);
                            }
                            ui.push_id(("dir-entry", idx), |ui| {
                                split(
                                    ui,
                                    ("dir-entry-split", idx),
                                    8.,
                                    |ui| {
                                        ui.horizontal_wrapped(|ui| {
                                            ui.spacing_mut().item_spacing = vec2(6., 4.);
                                            ui.label(
                                                RichText::new(&entry.name)
                                                    .font(strong(14.))
                                                    .color(WHITE),
                                            );
                                            if !entry.version.is_empty() {
                                                tag(
                                                    ui,
                                                    &format!(
                                                        "v{}",
                                                        entry.version.trim_start_matches('v')
                                                    ),
                                                );
                                            }
                                        });
                                        // Its name and words are the list's own: where it
                                        // comes from says more.
                                        let host = entry.host();
                                        ui.label(
                                            RichText::new(tr!("Host: {host}"))
                                                .size(12.5)
                                                .color(GREY),
                                        );
                                        if !entry.description.is_empty() {
                                            ui.label(
                                                RichText::new(clip(&entry.description, 120))
                                                    .size(12.5)
                                                    .color(GREY),
                                            );
                                        }
                                    },
                                    |ui| {
                                        let here = |r: &addons::Row| r.is_at(&entry.manifest_url);
                                        if self.providers.iter().any(here) {
                                            ui.add_enabled_ui(false, |ui| {
                                                pill(
                                                    ui,
                                                    MIST,
                                                    small(tr!("Installed"), &icons::CHECK),
                                                )
                                            });
                                        } else if activate(pill(
                                            ui,
                                            MIST,
                                            small(tr!("Install"), &icons::PLUS).look(Look::Accent),
                                        )) {
                                            install_url = Some(entry.manifest_url.clone());
                                        }
                                    },
                                );
                            });
                        }
                        let rest = entries.len().saturating_sub(shown);
                        if rest > 0 {
                            ui.add_space(8.);
                            let more = tr!("Show {rest} more");
                            if activate(pill(ui, MIST, Pill::new(&more).size(Size::Small))) {
                                ui.data_mut(|d| d.insert_temp(shown_id, shown + 4 * PAGE));
                            }
                        }
                        if let Some(url) = install_url {
                            // Asked for here: what it is, and from where, is read right away.
                            self.addon_link = Some(addon_link::AddonLink::new(url));
                            self.inspect_link();
                        }
                    }
                }
            }
        });
    }
}
/// A small pill with an icon: every action inside a row.
fn small<'a>(label: &'a str, icon: &'static icons::Icon) -> Pill<'a> {
    Pill::new(label).icon(icon).size(Size::Small)
}
/// A second line under a name: 13 px, one row.
fn line13(ui: &mut Ui, text: &str, colour: C) {
    ui.label(RichText::new(text).size(13.).color(colour));
}

#[cfg(test)]
mod tests {
    use super::*;
    use veylo_base::json;

    /// One isolated store for every test here that needs the backend: nothing touches the
    /// owner's real data.
    fn store() -> std::path::PathBuf {
        crate::init_test_backend()
    }
    fn film(id: &str, name: &str, year: &str) -> Media {
        Media::from_json(
            &json!({"id": id, "type": "movie", "name": name, "releaseInfo": year, "addon_url": "https://catalog.invalid"}),
            "",
        )
        .unwrap()
    }
    fn key(filter: usize, order: usize, query: &str) -> ListsKey {
        ListsKey {
            library: 1,
            history: 1,
            downloads: 0,
            filter,
            order,
            query: query.into(),
            hour: 0,
        }
    }
    /// Library's lists are built once per change; what they hold is what the page showed when
    /// it rebuilt them every frame.
    #[test]
    fn library_lists_filter_count_and_split_the_history() {
        let now = 1_800_000_000;
        let saved = |id: &str, name: &str, year: &str| {
            let mut m = film(id, name, year);
            m.saved = true;
            Arc::new(m)
        };
        let library = vec![
            saved("tt1", "Zodiac", "2007"),
            saved("tt2", "Arrival", "2016"),
        ];
        let seen = |id: &str, name: &str, at: i64| backend::Seen {
            media: film(id, name, "1999").into(),
            at,
            played: at,
            episode: None,
        };
        let history = vec![
            seen("tt1", "Zodiac", now - 3_600),
            seen("tt3", "Heat", now - 40 * 86_400),
            seen("tt4", "Ronin", now - 41 * 86_400),
        ];
        let l = LibraryLists::build(key(0, 1, ""), &library, &history, vec![], now);
        // Zodiac is both saved and watched: counted once under All.
        assert_eq!(l.counts[0], 4);
        assert_eq!(l.counts[5], 2);
        let names = |v: &Films| v.iter().map(|m| m.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&l.saved), ["Arrival", "Zodiac"], "A–Z");
        assert_eq!(l.week.len(), 1);
        assert_eq!(l.week[0].media.name, "Zodiac");
        assert!(
            Arc::ptr_eq(&l.week[0].media, &history[0].media),
            "no copies"
        );
        assert_eq!(l.months.len(), 1);
        assert_eq!(names(&l.months[0].1), ["Heat", "Ronin"]);
        // The words narrow every list; Saved shows only what was kept.
        let l = LibraryLists::build(key(0, 0, "heat"), &library, &history, vec![], now);
        assert!(l.saved.is_empty() && l.week.is_empty());
        assert_eq!(l.history.len(), 1);
        // What the page shows is what is found: with or without accents, and a genre by the name
        // it goes by here.
        let mut amelie = film("tt5", "Am\u{e9}lie", "2001");
        amelie.genres = vec!["Comedy".into()];
        amelie.saved = true;
        let shelf = [Arc::new(amelie)];
        for (words, italian) in [
            ("amelie", false),
            ("comedy 2001", false),
            ("commedia", true),
        ] {
            crate::lang::TEST_LANG.set(italian.then_some(crate::lang::Lang::Italian));
            let l = LibraryLists::build(key(0, 0, words), &shelf, &[], vec![], now);
            crate::lang::TEST_LANG.set(None);
            assert_eq!(l.saved.len(), 1, "{words}");
        }
        let l = LibraryLists::build(key(5, 0, ""), &library, &history, vec![], now);
        assert_eq!(l.saved.len(), 2);
        assert!(l.history.is_empty());
        assert_eq!(l.header, "2 saved");
    }
    fn entry(
        name: &str,
        subtitle: &str,
        bytes: u64,
        file: &std::path::Path,
    ) -> backend::DownloadEntry {
        backend::DownloadEntry {
            key: format!("k|{name}"),
            media: film("tt1", name, "2001"),
            video_id: "tt1".into(),
            title: name.into(),
            subtitle: subtitle.into(),
            path: file.to_path_buf(),
            captions: None,
            bytes,
            downloaded_at: 1,
        }
    }
    #[test]
    fn settings_round_trip_through_the_store() {
        let dir = store();
        backend::update_settings(|s| {
            s.stream_language = Some("italian".into());
            s.auto_next = false;
            s.auto_skip_intro = false;
            s.rust_hdr_tone_map = "hable".into();
            s.rust_output_gamut = "p3".into();
        });
        let now = backend::load_settings();
        assert_eq!(now.stream_language.as_deref(), Some("italian"));
        assert!(!now.auto_next && !now.auto_skip_intro);
        // What is on disk, a moment later, is what a restart reads back.
        backend::flush_writes();
        let saved: json::Value =
            json::from_str(&std::fs::read_to_string(dir.join("settings.json")).unwrap()).unwrap();
        assert_eq!(saved["stream_language"], "italian");
        assert_eq!(saved["auto_next"], false);
        assert_eq!(saved["auto_skip_intro"], false);
        assert_eq!(saved["rust_hdr_tone_map"], "hable");
        assert_eq!(saved["rust_output_gamut"], "p3");
    }
    #[test]
    fn language_choices_are_known_and_named() {
        let all = language_choices();
        assert!(all.iter().any(|(k, n)| k == "english" && n == "English"));
        assert_eq!(choice_name(&all, "italian"), "Italian");
        assert_eq!(choice_name(&all, "nonsense"), all[0].1);
        use crate::player::{OUTPUT_GAMUTS, TONE_MAPS};
        assert!(TONE_MAPS.iter().all(|(k, _)| backend::is_rust_tone_map(k)));
        assert!(OUTPUT_GAMUTS
            .iter()
            .all(|(k, _)| backend::is_rust_output_gamut(k)));
        assert_eq!(bitrate_key(None), "auto");
        assert_eq!(bitrate_key(Some(0)), "unlimited");
        assert_eq!(bitrate_key(Some(40)), "40");
        assert_eq!(parse_bitrate_key("unlimited"), Some(0));
        assert_eq!(parse_bitrate_key("auto"), None);
        // One set in an earlier version, which had others, is shown as long as it counts.
        assert_eq!(bitrate_key(Some(8)), "8");
        assert_eq!(parse_bitrate_key("8"), Some(8));
        let caps = bitrate_choices(Some(8));
        assert_eq!(caps.len(), BITRATES.len() + 1);
        assert_eq!(caps[6], ("8".to_owned(), "8 Mbps".to_owned()));
        assert_eq!(bitrate_choices(Some(40)).len(), BITRATES.len());
        assert_eq!(step_of(203.0, &HDR_NITS), 1);
        assert_eq!(step_of(6.0, &DIALOGUE_STEPS), 2);
        // A value between two steps lights neither: "Off" was lit over a filter that ran.
        assert_eq!(step_of(0.1, &LEVEL_STEPS), LEVEL_STEPS.len());
        assert_eq!(about_step("Sharpens.", false, "10%"), "Sharpens. Now: 10%.");
        assert!(!VEYLO_LICENSE.is_empty() && !THIRD_PARTY_LICENSES.is_empty());
        // The version shown is the crate's: a release bump never needs a test change.
        assert!(
            crate::updater::newer(APP_VERSION, "0.14.12"),
            "{APP_VERSION}"
        );
    }
    #[test]
    fn download_rows_are_worded_and_sized() {
        let file = std::path::Path::new("/nowhere/a.mkv");
        assert_eq!(size_label(0), "");
        assert_eq!(size_label(400_000), "<1 MB");
        assert_eq!(size_label(812_400_000), "812 MB");
        assert_eq!(size_label(1_460_000_000), "1.5 GB");
        assert_eq!(
            download_line(&entry("Heat", "S2 E4", 1_460_000_000, file)),
            "S2 E4 \u{b7} 1.5 GB"
        );
        assert_eq!(
            download_line(&entry("Heat", "", 812_400_000, file)),
            "812 MB"
        );
        assert_eq!(download_line(&entry("Heat", " ", 0, file)), "");
        let mut e = entry("Heat", "", 1, file);
        assert_eq!(download_title(&e), "Heat");
        e.title = "  ".into();
        assert_eq!(download_title(&e), "Heat");
    }
    #[test]
    fn downloads_sort_by_the_library_order() {
        let file = std::path::Path::new("/nowhere/a.mkv");
        let mut list = vec![
            entry("Zodiac", "", 1, file),
            entry("Alien", "", 1, file),
            entry("Mid", "", 1, file),
        ];
        list[0].media.year = "2007".into();
        list[1].media.year = "1979".into();
        list[2].media.year = "".into();
        sort_by_order(&mut list, 1, |d| &d.media);
        assert_eq!(
            list.iter().map(|d| d.title.as_str()).collect::<Vec<_>>(),
            ["Alien", "Mid", "Zodiac"]
        );
        sort_by_order(&mut list, 2, |d| &d.media);
        assert_eq!(
            list.iter().map(|d| d.title.as_str()).collect::<Vec<_>>(),
            ["Zodiac", "Alien", "Mid"]
        );
        sort_by_order(&mut list, 3, |d| &d.media);
        assert_eq!(
            list.iter().map(|d| d.title.as_str()).collect::<Vec<_>>(),
            ["Alien", "Zodiac", "Mid"]
        );
    }
    #[test]
    fn library_filters_and_week_month_grouping() {
        let mut movie = film("tt1", "Heat", "1995");
        movie.saved = true;
        movie.watched = true;
        let mut series = film("tt2", "Severance", "2022");
        series.kind = "series".into();
        series.position_ms = 600_000;
        series.duration_ms = 2_400_000;
        assert!(lib_matches(&movie, 0) && lib_matches(&series, 0));
        assert!(lib_matches(&movie, 1) && !lib_matches(&series, 1));
        assert!(!lib_matches(&movie, 2) && lib_matches(&series, 2));
        assert!(!lib_matches(&movie, 3) && lib_matches(&series, 3));
        assert!(lib_matches(&movie, 4) && !lib_matches(&series, 4));
        assert!(lib_matches(&movie, 5) && !lib_matches(&series, 5));

        let now = 1_765_000_000;
        assert!(is_this_week(now - 3600, now));
        assert!(!is_this_week(now - 8 * 86_400, now));
        assert_eq!(month_group_label(0), "Earlier");
        assert!(month_group_label(now - 40 * 86_400).contains("202"));
    }

    #[test]
    fn a_finished_download_lists_plays_and_deletes() {
        let dir = store();
        let _turn = backend::downloads_test_turn();
        let files = dir.join("downloads");
        std::fs::create_dir_all(&files).unwrap();
        std::fs::write(files.join("a.mkv"), vec![7u8; 2048]).unwrap();
        std::fs::write(files.join("b.mkv"), vec![7u8; 4096]).unwrap();
        let item = |key: &str, name: &str, file: &str, at: i64| {
            json!({
                "key": key,
                "media": {"id": key, "type": "movie", "name": name, "addon_url": "https://catalog.invalid"},
                "video_id": key, "title": name, "subtitle": "", "path": file,
                "bytes": 0, "downloaded_at": at,
            })
        };
        std::fs::write(
            dir.join("downloads.json"),
            json!([
                item("one", "First", "a.mkv", 10),
                item("two", "Second", "b.mkv", 20)
            ])
            .to_string(),
        )
        .unwrap();
        let list = backend::list_downloads();
        assert_eq!(
            list.iter().map(|d| d.title.as_str()).collect::<Vec<_>>(),
            ["Second", "First"]
        );
        let first = list.iter().find(|d| d.key == "one").unwrap();
        assert_eq!(first.bytes, 2048);
        assert_eq!(download_line(first), "<1 MB");
        assert!(first.path.is_file() && first.path.ends_with("a.mkv"));
        assert_eq!(download_title(first), "First");
        // Delete removes the file and the row, and leaves the other one alone.
        backend::remove_download("one").unwrap();
        assert_eq!(backend::list_downloads().len(), 1);
        // (Its file goes where nobody waits for it.)
        for _ in 0..400 {
            if files.join("a.mkv").exists() {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        assert!(!files.join("a.mkv").exists());
        let left = backend::list_downloads();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].key, "two");
        assert!(files.join("b.mkv").exists());
    }
}
