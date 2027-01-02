//! The film page under the hero, in the order the Flutter client keeps: the synopsis,
//! the studios, a series' seasons and episodes, clips, cast, what to watch next, the
//! crew and the collection. Then what only this client knows: stills and a card of
//! facts. Each section appears once its free source has answered.
use super::*;
/// The synopsis (and single-column Details card) keep a reading measure; wide windows
/// split into main and side columns at `TWO_COL_MIN_SCREEN`.
const COLUMN: f32 = 760.;
const TWO_COL_MIN_SCREEN: f32 = 1100.;
/// Whether a title's second row of actions stands below its picture instead of on it.
fn actions_below(screen: f32) -> bool {
    screen < 980.
}
/// Column widths `(main_w, side_w, gap)` for a wide body of `avail` points,
/// or `None` when the window should stay single-column.
fn body_columns(screen: f32, avail: f32, has_side: bool) -> Option<(f32, f32, f32)> {
    if !has_side || screen < TWO_COL_MIN_SCREEN || avail < 900. {
        return None;
    }
    let gap = if avail >= 1600. {
        48.
    } else if avail >= 1200. {
        40.
    } else {
        32.
    };
    let side = (avail * 0.28).round().clamp(360., 420.);
    let main = (avail - side - gap).floor();
    (main >= 520.).then_some((main, side, gap))
}
/// Which slice of a season's episodes is shown in the grid.
/// Collapsed: two rows on multi-column layouts, four cards in a single column, starting
/// at the next episode's row (clamped so the window stays full at the end). `anchor` is
/// where the window started last frame: it is kept while the next episode is still in it,
/// so marking episodes watched does not slide the grid under the pointer.
fn episode_window(
    total: usize,
    columns: usize,
    next_idx: Option<usize>,
    expanded: bool,
    anchor: Option<usize>,
) -> std::ops::Range<usize> {
    let cols = columns.max(1);
    let visible_rows = if cols == 1 { 4 } else { 2 };
    let limit = visible_rows * cols;
    if expanded || total <= limit {
        return 0..total;
    }
    let last_row = total.div_ceil(cols).saturating_sub(visible_rows);
    let window = |row: usize| {
        let start = row.min(last_row) * cols;
        start..(start + limit).min(total)
    };
    let next = next_idx.filter(|&i| i < total);
    if let Some(at) = anchor {
        let kept = window(at.min(total) / cols);
        if next.is_none_or(|i| kept.contains(&i)) {
            return kept;
        }
    }
    window(next.map_or(0, |i| i / cols))
}
/// Pixel-snapped tile rect in an episode grid row; the last column meets `line.right()`.
fn episode_tile_rect(line: Rect, col: usize, columns: usize, wide: f32, gap: f32) -> Rect {
    let left = (line.left() + col as f32 * (wide + gap)).round();
    let right = if col + 1 == columns {
        line.right()
    } else {
        (line.left() + col as f32 * (wide + gap) + wide).round()
    };
    Rect::from_min_max(pos2(left, line.top()), pos2(right, line.bottom()))
}
fn season_episode_label(total: usize) -> String {
    if total == 1 {
        tr!("1 episode").to_owned()
    } else {
        tr!("{total} episodes")
    }
}
/// IMDb's rating (`known`: the one the title's artwork came with) and the critics' two.
fn title_scores<'a>(
    m: &'a Film,
    t: &'a TitleMeta,
    known: Option<&'a str>,
    depth: Option<&Depth>,
) -> (Option<&'a str>, Option<u8>, Option<u8>) {
    let imdb = known
        .or_else(|| m.raw.get("imdbRating").and_then(|v| v.as_str()))
        .filter(|s| !s.is_empty())
        .or_else(|| (!t.rating.is_empty()).then_some(t.rating.as_str()))
        .map(str::trim)
        .filter(|v| v.parse::<f32>().is_ok());
    let tomato = depth.and_then(|d| d.scores.tomatometer);
    let meta = depth.and_then(|d| d.scores.metascore);
    (imdb, tomato, meta)
}
fn paint_ident(ui: &mut Ui, name: &str, tex: Option<&egui::TextureHandle>) {
    let (r, resp) = ui.allocate_exact_size(vec2(104., 24.), Sense::hover());
    resp.widget_info(|| WidgetInfo::labeled(Role::Image, true, name));
    if let Some(tex) = tex {
        let size = tex.resolution_vec2() * (r.size() / tex.resolution_vec2()).min_elem();
        let at = Rect::from_min_size(pos2(r.left(), r.center().y - size.y / 2.), size);
        ui.painter()
            .image(tex.id(), at, art::full(), WHITE.gamma_multiply(0.72));
    }
    resp.tip(name);
}
fn draw_idents(ui: &mut Ui, marks: &[(String, Option<egui::TextureHandle>)], wrapped: bool) {
    if marks.is_empty() {
        return;
    }
    if wrapped {
        let cols = (((ui.available_width() + 20.) / 124.).floor() as usize).max(1);
        for (i, row) in marks.chunks(cols).enumerate() {
            if i > 0 {
                ui.add_space(14.);
            }
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 20.;
                for (name, tex) in row {
                    paint_ident(ui, name, tex.as_ref());
                }
            });
        }
    } else {
        ui.add_space(22.);
        strip(ui, "idents", 28., |ui| {
            for (name, tex) in marks {
                paint_ident(ui, name, tex.as_ref());
            }
        });
    }
}
// A hosted watch page is not a playable stream. Keep trailers in the native player.
fn trailer_link(list: &[backend::Trailer]) -> Option<String> {
    list.iter().filter_map(|t| t.url.as_deref()).find_map(|s| {
        let url = veylo_base::url::Url::parse(s).ok()?;
        let path = url.path().to_ascii_lowercase();
        (url.scheme() == "https"
            && [".mp4", ".mkv", ".webm", ".mov"]
                .iter()
                .any(|ext| path.ends_with(ext)))
        .then(|| s.to_owned())
    })
}
/// A title's YouTube trailers and clips for the in-app theatre: the free sources' videos
/// first (named, with their kind), then the add-on's own YouTube trailers not already listed.
fn trailer_clips(
    videos: &[(backend::Video, String)],
    trailers: &[backend::Trailer],
) -> Vec<TrailerClip> {
    let mut clips: Vec<TrailerClip> = videos
        .iter()
        .map(|(v, id)| TrailerClip {
            id: id.clone(),
            name: v.name.trim().to_owned(),
            kind: v.kind.trim().to_owned(),
        })
        .collect();
    for id in trailers
        .iter()
        .filter_map(|t| t.youtube.as_deref().and_then(crate::youtube::extract_id))
    {
        if !clips.iter().any(|c| c.id == id) {
            clips.push(TrailerClip {
                id,
                name: String::new(),
                kind: "Trailer".into(),
            });
        }
    }
    clips
}
/// The clip the page's Trailer button opens: the first official-looking trailer, else the first.
pub(super) fn lead_trailer(clips: &[TrailerClip]) -> usize {
    clips
        .iter()
        .position(|c| c.kind.eq_ignore_ascii_case("trailer"))
        .unwrap_or(0)
}
/// "en" -> "English" for the languages a catalogue meets most; others stay as written.
fn language_name(code: &str) -> String {
    let name = match code.to_ascii_lowercase().as_str() {
        "en" => word!("English"),
        "fr" => word!("French"),
        "de" => word!("German"),
        "it" => word!("Italian"),
        "es" => word!("Spanish"),
        "pt" => word!("Portuguese"),
        "ja" => word!("Japanese"),
        "ko" => word!("Korean"),
        "zh" | "cn" => word!("Chinese"),
        "hi" => word!("Hindi"),
        "ru" => word!("Russian"),
        "sv" => word!("Swedish"),
        "da" => word!("Danish"),
        "no" | "nb" => word!("Norwegian"),
        "fi" => word!("Finnish"),
        "nl" => word!("Dutch"),
        "pl" => word!("Polish"),
        "tr" => word!("Turkish"),
        "th" => word!("Thai"),
        "ar" => word!("Arabic"),
        "fa" => word!("Persian"),
        "he" => word!("Hebrew"),
        "el" => word!("Greek"),
        "cs" => word!("Czech"),
        "hu" => word!("Hungarian"),
        "id" => word!("Indonesian"),
        "ta" => word!("Tamil"),
        "te" => word!("Telugu"),
        "ml" => word!("Malayalam"),
        "tl" => word!("Tagalog"),
        "uk" => word!("Ukrainian"),
        "ro" => word!("Romanian"),
        "is" => word!("Icelandic"),
        _ => return code.to_uppercase(),
    };
    name.into()
}
/// The width of a season's poster.
const SEASON: f32 = 102.;
/// Progress fraction (`0.0..=1.0`) for an individual episode from the store's playback map.
pub(super) fn episode_progress_fraction(
    map: Option<&std::collections::HashMap<String, backend::VideoPlace>>,
    ep: &backend::Episode,
) -> Option<f32> {
    let map = map?;
    let place = map.get(&ep.id).or_else(|| {
        let suffix = format!(":{}:{}", ep.season, ep.number);
        map.iter()
            .find(|(k, _)| k.ends_with(&suffix))
            .map(|(_, v)| v)
    })?;
    if place.start() <= 0. || place.of <= 0 {
        return Some(0.);
    }
    Some((place.at as f64 / place.of as f64).clamp(0., 1.) as f32)
}

/// A list of names a catalog gives in English ("Italy, France"), each in the viewer's language.
fn say_list(names: &str) -> String {
    if !crate::lang::italian() {
        return names.to_owned();
    }
    let said: Vec<&str> = names.split(',').map(|n| say(n.trim())).collect();
    said.join(", ")
}
/// Label / value pairs, only for what the free sources actually provide.
fn notes(m: &Film, t: &TitleMeta, art: Option<&backend::Artwork>) -> Vec<(&'static str, String)> {
    let mut out = vec![];
    let mut add = |label: &'static str, v: String| {
        if !v.trim().is_empty() {
            out.push((label, v.trim().to_owned()));
        }
    };
    add(
        tr!("Certificate"),
        art.and_then(|a| a.certificate.clone()).unwrap_or_default(),
    );
    // Runtime and genre are already on the hero's meta line.
    add(tr!("Released"), backend::date_label(&t.released));
    add(tr!("Country"), say_list(&t.country));
    let language = if t.language.is_empty() {
        art.and_then(|a| a.language.clone()).unwrap_or_default()
    } else {
        t.language.clone()
    };
    let original = art
        .and_then(|a| a.original_language.clone())
        .filter(|c| !c.is_empty())
        .map(|c| language_name(&c))
        .filter(|o| {
            !language
                .split(',')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case(o)
        });
    add(tr!("Language"), say_list(&language));
    add(
        tr!("Original language"),
        say(&original.unwrap_or_default()).to_owned(),
    );
    add(tr!("Awards"), crate::lang::awards(&t.awards));
    let mut also: Vec<String> = vec![];
    for a in t
        .alt_titles
        .iter()
        .chain(art.map(|a| a.alt_titles.iter()).into_iter().flatten())
    {
        let a = a.trim();
        if !a.is_empty()
            && !a.eq_ignore_ascii_case(&m.name)
            && !also.iter().any(|x| x.eq_ignore_ascii_case(a))
        {
            also.push(a.to_owned());
        }
    }
    add(
        tr!("Also known as"),
        also.into_iter().take(3).collect::<Vec<_>>().join(" · "),
    );
    out
}
fn initials(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().collect();
    let first = |w: &&str| w.chars().next();
    words
        .first()
        .and_then(first)
        .into_iter()
        .chain(words.iter().skip(1).last().and_then(first))
        .collect::<String>()
        .to_uppercase()
}
/// Crew rows by job, the add-on's director and writers kept when the sources miss them.
fn crew(t: &TitleMeta, art: Option<&backend::Artwork>) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = art
        .map(|a| a.crew.as_slice())
        .unwrap_or_default()
        .iter()
        .filter(|(_, ps)| !ps.is_empty())
        .map(|(job, ps)| {
            (
                job.clone(),
                ps.iter().take(5).map(|p| p.name.clone()).collect(),
            )
        })
        .collect();
    let has = |out: &[(String, Vec<String>)], job: &str| {
        out.iter().any(|(j, _)| j.eq_ignore_ascii_case(job))
    };
    if !t.directors.is_empty() && !has(&out, "Directed by") {
        out.insert(
            0,
            (
                "Directed by".into(),
                t.directors.iter().take(5).cloned().collect(),
            ),
        );
    }
    if !t.writers.is_empty() && !has(&out, "Written by") && !has(&out, "Screenplay by") {
        let at = out.len().min(1);
        out.insert(
            at,
            (
                "Written by".into(),
                t.writers.iter().take(5).cloned().collect(),
            ),
        );
    }
    out
}
/// Where the film page keeps its [`Sections`] between frames.
const SECTIONS: &str = "film-page-sections";
/// A missing title page while the add-on answers: one shared empty page, not one per frame.
fn no_meta() -> Arc<TitleMeta> {
    static EMPTY: std::sync::OnceLock<Arc<TitleMeta>> = std::sync::OnceLock::new();
    EMPTY.get_or_init(Default::default).clone()
}
fn same_arc<T>(a: Option<&Arc<T>>, b: Option<&Arc<T>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}
/// Everything the film page derives from its sources (the film, its title page and its
/// artwork): worked out once when one of them answers, not on every frame the page is
/// drawn. The sources are held, so the identity check cannot be fooled by a reused address.
pub(super) struct Sections {
    film: Film,
    meta: Option<Arc<TitleMeta>>,
    art: Option<Arc<backend::Artwork>>,
    /// [`Media::key`] of the film.
    pub(super) key: String,
    /// The line under the stage's actions.
    reason: String,
    /// A series' regular episodes (what "Mark series watched" marks).
    pub(super) regular: watched::Regular,
    pub(super) trailer: Option<String>,
    /// The YouTube trailers and clips the in-app theatre plays, in the page's order.
    pub(super) clips: Vec<TrailerClip>,
    /// Season numbers in the strip's order, specials last.
    pub(super) seasons: Vec<i64>,
    videos: Vec<(backend::Video, String)>,
    pub(super) people: Vec<(String, String, Option<String>)>,
    /// The television's one row of people: who directed or created it, then the cast.
    pub(super) faces: Vec<(String, String, Option<String>)>,
    crew: Vec<(String, Vec<String>)>,
    stills: Vec<String>,
    facts: Vec<(&'static str, String)>,
    website: Option<(String, String)>,
}
impl Sections {
    fn new(m: &Film, meta: Option<&Arc<TitleMeta>>, art: Option<&Arc<backend::Artwork>>) -> Self {
        let empty = TitleMeta::default();
        let t = meta.map_or(&empty, |t| &**t);
        let a = art.map(|a| &**a);
        let reason = t
            .directors
            .first()
            .map(|d| tr!("Directed by {d}"))
            .unwrap_or_else(|| say(&backend::type_label(&m.kind)).to_owned());
        let mut seasons: Vec<i64> = vec![];
        for ep in &t.episodes {
            if !seasons.contains(&ep.season) {
                seasons.push(ep.season);
            }
        }
        seasons.sort_by_key(|s| *s <= 0);
        let videos = a
            .map(|a| a.videos.as_slice())
            .unwrap_or_default()
            .iter()
            .filter_map(|v| crate::youtube::extract_id(&v.youtube).map(|id| (v.clone(), id)))
            .take(12)
            .collect::<Vec<_>>();
        let clips = trailer_clips(&videos, &t.trailers);
        // The people: portraits and parts from the free sources, else the add-on's names.
        let mut people: Vec<(String, String, Option<String>)> = a
            .map(|a| a.cast.as_slice())
            .unwrap_or_default()
            .iter()
            .filter(|p| !p.name.trim().is_empty())
            .take(24)
            .map(|p| {
                (
                    p.name.clone(),
                    p.role.clone(),
                    p.photo.clone().filter(|u| u.starts_with("https://")),
                )
            })
            .collect();
        if people.is_empty() {
            people = t
                .cast
                .iter()
                .take(14)
                .map(|n| (n.clone(), String::new(), None))
                .collect();
        }
        // A name that came without a picture may have one in the index.
        let portrait = |name: &str| {
            if !crate::atlas::ready() {
                return None;
            }
            crate::atlas::person_of(m, name)?.portrait(330)
        };
        for (name, _, photo) in &mut people {
            if photo.is_none() {
                *photo = portrait(name);
            }
        }
        let crew = crew(t, a);
        let mut faces: Vec<(String, String, Option<String>)> = vec![];
        for (job, does) in [
            ("Directed by", tr!("Director")),
            ("Created by", tr!("Creator")),
        ] {
            let behind = crew.iter().find(|(j, _)| j.eq_ignore_ascii_case(job));
            for name in behind.iter().flat_map(|(_, names)| names).take(3) {
                if faces.iter().all(|(n, _, _)| n != name) {
                    faces.push((name.clone(), does.to_owned(), portrait(name)));
                }
            }
        }
        let behind = faces.len();
        for (name, part, photo) in &people {
            // Who also plays in it stands once, with the part.
            match faces[..behind].iter_mut().find(|(n, _, _)| n == name) {
                Some(face) if !part.is_empty() => face.1 = format!("{} · {part}", face.1),
                Some(_) => {}
                None => faces.push((name.clone(), part.clone(), photo.clone())),
            }
        }
        // Frames beyond the hero's own picture. The free sources give a film at most the
        // one Metahub frame, which is usually the hero itself, so a single frame that is
        // not a repeat is already worth the group.
        let hero = [
            m.backdrop(),
            a.and_then(|a| a.backdrop.as_deref()).unwrap_or_default(),
        ];
        let mut stills: Vec<String> = vec![];
        for s in a.map(|a| a.stills.as_slice()).unwrap_or_default() {
            if s.starts_with("https://")
                && !stills.contains(s)
                && !hero.contains(&s.as_str())
                && stills.len() < 16
            {
                stills.push(s.clone());
            }
        }
        // What the Flutter page leaves out: the film's facts, as one quiet card.
        let mut facts = notes(m, t, a);
        let studios: Vec<&str> = a
            .map(|a| {
                a.studios
                    .iter()
                    .map(|s| s.name.trim())
                    .filter(|n| !n.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        if !studios.is_empty() {
            facts.push((tr!("Production"), studios.join(" · ")));
        }
        let website = Some(t.website.as_str())
            .filter(|w| w.starts_with("https://"))
            .and_then(|url| {
                let host = veylo_base::url::Url::parse(url)
                    .ok()?
                    .host_str()?
                    .trim_start_matches("www.")
                    .to_owned();
                (!host.is_empty()).then(|| (host, url.to_owned()))
            });
        Self {
            film: m.clone(),
            meta: meta.cloned(),
            art: art.cloned(),
            key: m.key(),
            reason,
            regular: watched::Regular::new(&t.episodes, backend::now_secs()),
            trailer: trailer_link(&t.trailers),
            clips,
            seasons,
            videos,
            people,
            faces,
            crew,
            stills,
            facts,
            website,
        }
    }
    fn fits(
        &self,
        m: &Film,
        meta: Option<&Arc<TitleMeta>>,
        art: Option<&Arc<backend::Artwork>>,
    ) -> bool {
        Arc::ptr_eq(&self.film, m)
            && same_arc(self.meta.as_ref(), meta)
            && same_arc(self.art.as_ref(), art)
    }
}

/// What the source lists say of a stream under its file's name: whether this device plays it, its
/// size and codec, whether it is out of a whole season, and who has it.
pub(super) fn source_facts(s: &backend::Source) -> Vec<String> {
    let mut facts = vec![];
    facts.extend(s.doubt().map(str::to_owned));
    if s.filename.is_empty() {
        // (Without a file's name that is what tells it from the others.)
        let spoken: Vec<&str> = s.languages().map(crate::lang::say).collect();
        facts.extend(Some(spoken.join(", ")).filter(|l| !l.is_empty()));
    }
    if backend::is_undecodable(s) {
        facts.push(tr!("May not play here").to_owned());
    }
    if let Some(v) = s.size_bytes {
        facts.push(format!("{:.1} GB", v as f64 / 1e9));
    }
    if let Some(codec) = s.video_codec {
        let name = match codec {
            "avc" => "H.264",
            "hevc" => "HEVC",
            "av1" => "AV1",
            "vp9" => "VP9",
            "vp8" => "VP8",
            "vc1" => "VC-1",
            "mpeg2" => "MPEG-2",
            "mpeg4" => "MPEG-4",
            "msmpeg4" => "MS MPEG-4",
            "wmv" | "wmv3" => "WMV",
            other => other,
        };
        facts.push(name.to_owned());
    }
    if s.pack {
        facts.push(tr!("Season pack").into());
    }
    match s.kind {
        backend::SourceKind::Direct => {}
        backend::SourceKind::Torrent => facts.push(tr!("Torrent").into()),
        backend::SourceKind::External => facts.push(tr!("External").into()),
    }
    if !s.addon.trim().is_empty() {
        facts.push(s.addon.trim().to_owned());
    }
    facts
}

/// The name of a source's file, as far as it may be shown: an add-on's own label, its URL and its
/// request headers can carry secrets and never reach the screen.
fn file_name(s: &backend::Source) -> &str {
    let file = s.filename.rsplit(['/', '\\']).next().unwrap_or_default();
    match file.trim() {
        "" => tr!("Stream"),
        file => file,
    }
}
/// A file's name without the title it begins with, as all of a title's files do: what tells them
/// apart comes after it.
fn past_title<'a>(file: &'a str, titles: &[String]) -> &'a str {
    let words: HashSet<String> = titles
        .iter()
        .flat_map(|t| t.split(|c: char| !c.is_alphanumeric()))
        .map(str::to_lowercase)
        .collect();
    let mut at = 0;
    for word in file.split_inclusive(|c: char| !c.is_alphanumeric()) {
        let bare = word.trim_end_matches(|c: char| !c.is_alphanumeric());
        if !bare.is_empty() && !words.contains(&bare.to_lowercase()) {
            break;
        }
        at += word.len();
    }
    let rest = file[at..].trim_start_matches(|c: char| !c.is_alphanumeric());
    // (Not when next to nothing would be left of it.)
    if rest.chars().count() < 8 {
        file
    } else {
        rest
    }
}
/// One file in the sheet to choose from.
struct SourceRow<'a> {
    rect: Rect,
    item: &'a backend::Source,
    /// A phone: what tells the files apart stands under their chips, on lines of its own.
    narrow: bool,
    /// Where the focus is.
    hot: Option<Rect>,
    lamp: C,
    titles: &'a [String],
}
impl SourceRow<'_> {
    /// A small capsule with these words, its left end at `x` or its middle there.
    fn chip(&self, p: &Painter, words: &str, at: Pos2, lit: bool, middle: bool) -> f32 {
        let (size, pad, high) = if lit {
            (12., 16., 24.)
        } else {
            (11.5, 14., 22.)
        };
        let ink = if lit { C::BLACK } else { WHITE };
        let text = p.layout_no_wrap(words.to_owned(), strong(size), ink);
        let wide = text.size().x + pad;
        let left = if middle { at.x - wide / 2. } else { at.x };
        let r = Rect::from_min_size(pos2(left, at.y - high / 2.), vec2(wide, high));
        if lit {
            p.rect_filled(r, high / 2., WHITE);
        } else {
            p.rect_filled(r, high / 2., self.lamp.gamma_multiply(0.25));
            let edge = Stroke::new(1.0_f32, self.lamp.gamma_multiply(0.6));
            p.rect_stroke(r, high / 2., edge, StrokeKind::Inside);
        }
        p.galley(r.center() - text.size() / 2., text, ink);
        wide
    }
    /// Draws it; whether it is to be played, and to be kept. `first`: the list's first button.
    fn show(self, ui: &mut Ui, first: &mut Option<Id>) -> (bool, bool) {
        let (row, item) = (self.rect, self.item);
        let file = file_name(item);
        // By its link: others may come before it while a finger is on it.
        let n = Id::unique(("source-row", &item.url, &item.headers));
        // What it is taken for something else stands back.
        let ink = if item.off_title { GREY } else { WHITE };
        // The row itself plays under a pointer; keys go to its buttons. (On a phone it is the
        // button: there is no room for another one.)
        let sense = if self.narrow {
            Sense::click()
        } else {
            Sense::CLICK
        };
        let whole = ui.interact(row, n, sense);
        whole.widget_info(|| WidgetInfo::labeled(Role::Button, true, tr!("Play {}", file)));
        let lit = ui.rect_contains_pointer(row) || self.hot.is_some_and(|f| row.contains_rect(f));
        let k = warm(ui, n.with("hot"), lit);
        let p = ui.painter().clone();
        p.rect_filled(row, 18., white(0.05 + 0.035 * k));
        p.rect_stroke(
            row,
            18.,
            Stroke::new(1.0_f32, white(0.09 + 0.04 * k)),
            StrokeKind::Inside,
        );
        let facts = source_facts(item).join(" \u{b7} ");
        let small = FontId::proportional(13.);
        let play_w = if self.narrow {
            0.
        } else {
            pill_width(ui, tr!("Play"), false, Size::Small)
        };
        let mut cut = false;
        // What the picture is: its size in pearl, its HDR in the film's lamp.
        if self.narrow {
            let y = row.top() + 24.;
            let mut x = row.left() + 14.;
            if let Some(quality) = item.quality {
                x += self.chip(&p, quality, pos2(x, y), true, false) + 6.;
            }
            if let Some(hdr) = item.hdr {
                x += self.chip(&p, hdr, pos2(x, y), false, false) + 6.;
            }
            let facts = one(&p, &facts, small, GREY, row.right() - 14. - x);
            p.galley(pos2(x + 2., y - facts.size().y / 2.), facts, GREY);
            let room = row.width() - 28. - 48.;
            let name = past_title(file, self.titles);
            let name = limited(&p, name, strong(13.5), ink, room, 3);
            let top = row.top() + 42. + (54. - name.size().y).max(0.) / 2.;
            p.galley(pos2(row.left() + 14., top), name, ink);
        } else {
            let x = row.left() + 12. + 33.;
            let (quality, hdr) = (item.quality, item.hdr);
            let apart = if quality.is_some() && hdr.is_some() {
                14.
            } else {
                0.
            };
            if let Some(quality) = quality {
                self.chip(&p, quality, pos2(x, row.center().y - apart), true, true);
            }
            if let Some(hdr) = hdr {
                self.chip(&p, hdr, pos2(x, row.center().y + apart), false, true);
            }
            let left = row.left() + 12. + 66. + 12.;
            let room = (row.right() - 66. - play_w - left).max(60.);
            let title = one(&p, file, strong(15.), ink, room);
            let under = one(&p, &facts, small, GREY, room);
            cut = title.elided;
            let tall = title.size().y;
            let top = row.center().y - (tall + 2. + under.size().y) / 2.;
            p.galley(pos2(left, top), title, ink);
            p.galley(pos2(left, top + tall + 2.), under, GREY);
        }
        let y = if self.narrow {
            row.bottom() - 10. - 22.
        } else {
            row.center().y
        };
        let place = |ui: &mut Ui, salt: &str, x: f32, w: f32| {
            let r = Rect::from_center_size(pos2(x, y), vec2(w, 44.));
            let it = UiBuilder::new().id_salt((n, salt)).max_rect(r);
            ui.new_child(it.layout(Layout::left_to_right(Align::Center)))
        };
        let round = Orb {
            size: 38.,
            ..Default::default()
        };
        let mut at = place(ui, "download", row.right() - play_w - 36., 44.);
        let save = orb(&mut at, self.lamp, &icons::DOWNLOAD, tr!("Download"), round);
        let save = activate(save);
        if self.narrow {
            first.get_or_insert(whole.id);
            if whole.has_focus() {
                ring(&p, row, 18.);
            }
            return (!save && activate(whole), save);
        }
        let mut at = place(ui, "play", row.right() - 8. - play_w / 2., play_w);
        let word = Pill::new(tr!("Play")).size(Size::Small);
        let play = pill(&mut at, self.lamp, word.look(Look::Accent));
        first.get_or_insert(play.id);
        let whole = if cut { whole.tip(file) } else { whole };
        (!save && (activate(play) || press(whole)), save)
    }
}

/// Lets the last film page's sections go once no film page is on screen.
pub(super) fn forget_sections(ctx: &Context) {
    ctx.data_mut(|d| d.remove::<Arc<Sections>>(Id::unique(SECTIONS)));
}
impl App {
    /// The film page's [`Sections`], rebuilt only when the film, its title page or its
    /// artwork has changed since the last frame.
    pub(super) fn sections(&mut self, ctx: &Context, m: &Film) -> Arc<Sections> {
        let art = self.extra_shared(m);
        let meta = self.meta.clone();
        let id = Id::unique(SECTIONS);
        if let Some(kept) = ctx
            .data(|d| d.get_temp::<Arc<Sections>>(id))
            .filter(|s| s.fits(m, meta.as_ref(), art.as_ref()))
        {
            return kept;
        }
        let made = Arc::new(Sections::new(m, meta.as_ref(), art.as_ref()));
        ctx.data_mut(|d| d.insert_temp(id, made.clone()));
        made
    }
    pub(super) fn detail_actions(&mut self, ui: &mut Ui, f: &Film) {
        // Secondary actions stay quiet: the one lit control on the page is Play.
        let accent = self.accent;
        let page = self.detail.clone().map(|d| self.sections(ui.ctx(), &d));
        if is_episodic(&f.kind) {
            // A series is watched when its episodes are: one press marks them all.
            let regular = page.as_ref().map(|s| s.regular.clone()).unwrap_or_default();
            let key = page.as_ref().map_or_else(|| f.key(), |s| s.key.clone());
            let all = self.seen.of(&key).is_some_and(|s| regular.all_in(s));
            let label = if all {
                tr!("Series watched")
            } else {
                tr!("Mark series watched")
            };
            let look = if all { Look::Solid } else { Look::Glass };
            if activate(pill(
                ui,
                accent,
                Pill::new(label).icon(&icons::CHECK).look(look).on(all),
            )) {
                if let Some(m) = self.detail.clone() {
                    self.mark_series(&m);
                }
            }
        } else {
            let mark = if f.watched {
                &icons::CHECK
            } else {
                &icons::EYE_OFF
            };
            if activate(pill(
                ui,
                accent,
                Pill::new(tr!("Already watched")).icon(mark).on(f.watched),
            )) {
                self.change(f, Change::Watched);
            }
        }
        if f.kind == "movie" {
            if activate(orb(
                ui,
                accent,
                &icons::DOWNLOAD,
                tr!("Download best source"),
                Orb::default(),
            )) {
                self.play(f, None, true);
            }
            if activate(orb(
                ui,
                accent,
                &icons::LAYERS,
                tr!("Choose a source"),
                Orb::default(),
            )) {
                self.choose_source(f.clone(), f.id.clone());
            }
        }
        // YouTube trailers open the in-app theatre (with every clip in the player's sheet);
        // an add-on's direct video file plays as it is.
        let clips: &[TrailerClip] = page.as_ref().map_or(&[], |s| &s.clips);
        if !clips.is_empty() {
            if action(ui, word!("Trailer"), false, accent, false) {
                self.play_any_trailer(f.title().into(), clips.to_vec(), lead_trailer(clips));
            }
        } else if let Some(link) = page.as_ref().and_then(|s| s.trailer.as_ref()) {
            if action(ui, word!("Trailer"), false, accent, false) {
                self.open_video(link.clone(), format!("{} · Trailer", f.title()));
            }
        }
    }
    /// Studio idents whose logo is ready or still loading. A studio without a usable mark
    /// is left to the Details card, which names every studio.
    fn studio_marks(
        &mut self,
        ctx: &Context,
        list: &[backend::Studio],
    ) -> Vec<(String, Option<egui::TextureHandle>)> {
        let mut marks = vec![];
        for s in list.iter().take(6) {
            match self.art.get(ctx, &s.logo, art::LOGO_SIZE) {
                Some((tex, _)) if self.art.scene(&tex).logo_ok => {
                    marks.push((s.name.clone(), Some(tex)))
                }
                None if !self.art.unavailable(&s.logo, art::LOGO_SIZE) => {
                    marks.push((s.name.clone(), None))
                }
                _ => {}
            }
        }
        marks
    }
    /// One season in the strip: its poster, its name, and how many episodes it has.
    fn season(
        &mut self,
        ui: &mut Ui,
        n: i64,
        count: watched::Count,
        poster: Option<&str>,
        on: bool,
    ) -> bool {
        let (w, ph) = (SEASON, 153.);
        let (r, resp) = ui.allocate_exact_size(vec2(w, 4. + ph + 6. + 38.), Sense::click());
        let name = if n > 0 {
            tr!("Season {n}")
        } else {
            tr!("Specials").to_owned()
        };
        resp.widget_info(|| {
            WidgetInfo::selected(Role::Button, true, on, format!("{name}, {}", count.said()))
        });
        if ui.is_rect_visible(r.expand(8.)) {
            let hot = warm(ui, resp.id.with("hot"), resp.hovered() || resp.has_focus());
            // The chosen season stands 4 px proud of the others.
            let up = 4. * warm(ui, resp.id.with("on"), on);
            let pic = Rect::from_min_size(r.min + vec2(0., 4. - up), vec2(w, ph));
            let p = ui.painter();
            p.rect_filled(pic, 12., white(0.06));
            match poster.and_then(|url| self.art.get(ui.ctx(), url, 342)) {
                Some((tex, _)) => picture(p, pic, &tex, 12, 0.),
                None => {
                    let mark = if n > 0 {
                        n.to_string()
                    } else {
                        "SP".to_owned()
                    };
                    p.text(
                        pic.center(),
                        Align2::CENTER_CENTER,
                        mark,
                        display(24.),
                        GREY,
                    );
                }
            }
            let line = if on {
                Stroke::new(2.0_f32, WHITE)
            } else {
                Stroke::new(1.0_f32, white(0.12 + 0.16 * hot))
            };
            p.rect_stroke(pic, 12., line, StrokeKind::Inside);
            // Partly watched: a thin bar of how far through the season is.
            if count.seen > 0 && !count.all() {
                let bar = Rect::from_min_max(
                    pos2(pic.left() + 1., pic.bottom() - 4.),
                    pos2(pic.right() - 1., pic.bottom() - 1.),
                );
                let low = CornerRadius {
                    nw: 0,
                    ne: 0,
                    sw: 11,
                    se: 11,
                };
                p.rect_filled(bar, low, C::from_black_alpha(140));
                let mut done = bar;
                done.set_width(bar.width() * count.fraction());
                p.rect_filled(
                    done,
                    CornerRadius {
                        nw: 0,
                        ne: 0,
                        sw: 11,
                        se: 0,
                    },
                    self.accent,
                );
            }
            if count.all() {
                // Every episode watched: a pearl badge with a check.
                let seal =
                    Rect::from_min_size(pic.right_top() + vec2(-6. - 26., 6.), vec2(26., 20.));
                p.rect_filled(seal, 10, WHITE);
                icons::paint(
                    p,
                    Rect::from_center_size(seal.center(), Vec2::splat(11.)),
                    &icons::CHECK,
                    C::BLACK,
                    false,
                );
            } else if count.seen > 0 {
                // Partly watched: keep the watched progress badge ("3/20") on the poster.
                plate(
                    p,
                    pic.right_top() + vec2(-6., 6.),
                    true,
                    &count.badge(),
                    10.5,
                    6.,
                    20.,
                );
            }
            let label = limited(p, &name, strong(13.5), WHITE, w, 1);
            let label_h = label.size().y;
            let ink = if on {
                WHITE
            } else {
                GREY.lerp_to_gamma(WHITE, hot)
            };
            // (The names of all stand on one line.)
            let under = pic.bottom() + up + 6.;
            p.galley_with_override_text_color(pos2(r.left(), under), label, ink);
            if count.total > 0 {
                let sub = season_episode_label(count.total);
                let episodes = limited(p, &sub, FontId::proportional(12.5), GREY, w, 1);
                p.galley_with_override_text_color(
                    pos2(r.left(), under + label_h + 2.),
                    episodes,
                    GREY,
                );
            }
            if resp.has_focus() {
                ring(p, pic, 12.);
            }
        }
        let resp = if count.seen > 0 {
            resp.tip(count.said())
        } else {
            resp
        };
        activate(resp) && !on
    }
    /// One episode as a tile: its frame with the play mark, its name and outline, and a
    /// footer with the date and the watched/sources buttons. Clicking or pressing OK on
    /// the thumbnail or copy plays the episode.
    #[allow(clippy::too_many_arguments)]
    fn episode(
        &mut self,
        ui: &mut Ui,
        tile: Rect,
        m: &Film,
        ep: &backend::Episode,
        next: bool,
        seen: bool,
        progress: f32,
    ) {
        let accent = self.accent;
        let id = Id::unique(("episode", ep.id.as_str()));
        let foot_h = 50.;
        let play_area = Rect::from_min_max(
            tile.min,
            pos2(tile.right(), (tile.bottom() - foot_h).max(tile.top() + 1.)),
        );
        let resp = ui.interact(play_area, id, Sense::click());
        let name: std::borrow::Cow<str> = if ep.title.trim().is_empty() {
            tr!("Episode {}", ep.number).into()
        } else {
            ep.title.as_str().into()
        };
        resp.widget_info(|| {
            WidgetInfo::labeled(
                Role::Button,
                true,
                tr!("Play episode {}: {name}", ep.number),
            )
        });
        let sources = id.with("sources");
        let marked = id.with("seen");
        // The watched and sources buttons sit in the footer, so the tile is lit by the
        // pointer or focus being anywhere over it.
        let lit = resp.has_focus()
            || ui.memory(|mem| mem.has_focus(sources) || mem.has_focus(marked))
            || (ui.is_enabled() && ui.rect_contains_pointer(tile));
        let hot = warm(ui, id.with("hot"), lit);
        let r = tile.translate(vec2(0., -3. * hot));
        let w = r.width();
        let thumb = Rect::from_min_size(r.min, vec2(w, (w * 9. / 16.).round()));
        let foot = r.bottom() - foot_h;
        let mut cut = None;
        if ui.is_rect_visible(tile.expand(48.)) {
            let p = ui.painter().clone();
            shadow(
                &p,
                r,
                20.,
                C::from_black_alpha((112. + 72. * hot) as u8),
                26,
                10,
            );
            // A faint sheet of glass, a little brighter at the top; the episode to watch
            // next takes more of the film's lamp.
            let glass = veil(ui.ctx(), "tile", &[(0., white(0.065)), (1., white(0.032))]);
            veiled(&p, r, 20, &glass);
            p.rect_filled(
                r,
                20.,
                accent.gamma_multiply(if next { 0.09 } else { 0.03 }),
            );
            let top = CornerRadius {
                nw: 20,
                ne: 20,
                sw: 0,
                se: 0,
            };
            match self.art.get(ui.ctx(), &ep.thumbnail, 480) {
                Some((tex, _)) => picture(&p, thumb, &tex, top, 0.5),
                None => {
                    p.rect_filled(thumb, top, mix(accent, (0x1A, 0x1C, 0x24, 1.), 0.12));
                    p.text(
                        thumb.center(),
                        Align2::CENTER_CENTER,
                        ep.number.to_string(),
                        display(44.),
                        white(0.14),
                    );
                }
            }
            // A watched episode sits back (62 % of its picture) until the hand is on it.
            if seen && !next {
                p.rect_filled(thumb, top, C::from_black_alpha((97. * (1. - hot)) as u8));
            }
            let scrim = veil(
                ui.ctx(),
                "episode",
                &[
                    (0., C::from_black_alpha(92)),
                    (0.35, C::TRANSPARENT),
                    (0.65, C::from_black_alpha(41)),
                    (1., C::from_rgba_unmultiplied(10, 11, 15, 219)),
                ],
            );
            veiled(&p, thumb, top, &scrim);
            badge(&p, thumb.min + vec2(10., 10.), &ep.label(), None);
            if next {
                let wide = p
                    .layout_no_wrap(tr!("Up next").to_owned(), strong(11.5), C::BLACK)
                    .size()
                    .x
                    + 18.;
                badge(
                    &p,
                    pos2(thumb.right() - 10. - wide, thumb.top() + 10.),
                    tr!("Up next"),
                    Some(accent),
                );
            } else if seen {
                // The watched chip: the dark seat of the other badges, a check and the word.
                let word = p.layout_no_wrap(tr!("Watched##title").to_owned(), strong(11.), WHITE);
                let wide = 8. + 12. + 4. + word.size().x + 8.;
                let chip = Rect::from_min_size(
                    pos2(thumb.right() - 10. - wide, thumb.top() + 10.),
                    vec2(wide, 24.),
                );
                p.rect_filled(chip, 12., C::from_rgba_unmultiplied(10, 11, 16, 184));
                p.rect_stroke(
                    chip,
                    12.,
                    Stroke::new(1.0_f32, white(0.14)),
                    StrokeKind::Inside,
                );
                icons::paint(
                    &p,
                    Rect::from_center_size(
                        pos2(chip.left() + 14., chip.center().y),
                        Vec2::splat(12.),
                    ),
                    &icons::CHECK,
                    WHITE,
                    false,
                );
                p.galley_with_override_text_color(
                    pos2(chip.left() + 24., chip.center().y - word.size().y / 2.),
                    word,
                    WHITE,
                );
            }
            if progress > 0. {
                let track = Rect::from_min_max(pos2(thumb.left(), thumb.bottom() - 3.), thumb.max);
                p.rect_filled(track, 0, white(0.14));
                let mut done = track;
                done.set_width(track.width() * progress.min(1.));
                p.rect_filled(done, 0, accent);
            }
            let room = w - 28.;
            let title_ink = if seen {
                C::from_rgb(242, 239, 234).gamma_multiply(0.74)
            } else {
                WHITE
            };
            let title = one(&p, &name, strong(15.5), title_ink, room);
            let mut y = thumb.bottom() + 10.;
            let tall = title.size().y;
            p.galley(pos2(r.left() + 14., y), title, title_ink);
            y += tall + 4.;
            let rows = ((foot - 6. - y) / 18.).floor();
            if !ep.overview.trim().is_empty() && rows >= 1. {
                let ink = C::from_rgb(226, 224, 220).gamma_multiply(0.74);
                let outline = copy(
                    &p,
                    ep.overview.trim(),
                    FontId::proportional(13.),
                    ink,
                    room,
                    (rows as usize).min(6),
                    1.4,
                );
                let at = pos2(r.left() + 14., y);
                cut = outline
                    .elided
                    .then(|| Rect::from_min_size(at, outline.size()));
                p.galley(at, outline, ink);
            }
            p.hline(r.x_range(), foot, Stroke::new(1.0_f32, white(0.06)));
            if !ep.released.is_empty() {
                text(
                    &p,
                    pos2(r.left() + 14., foot + 25.),
                    &backend::date_label(&ep.released),
                    12.5,
                    GREY,
                );
            }
            let line = if next {
                tint(accent, 0.18, 0.55)
            } else {
                edge().lerp_to_gamma(white(0.22), hot)
            };
            p.rect_stroke(r, 20., Stroke::new(1.0_f32, line), StrokeKind::Inside);
            if resp.has_focus() {
                ring(&p, r, 20.);
            }
        }
        let spoken = tr!("Sources for episode {}", ep.number);
        let src = dot(
            ui,
            pos2(r.right() - 26., foot + 25.),
            sources,
            &icons::LAYERS,
            &spoken,
            36.,
            16.,
            false,
        );
        // The mark-watched orb sits left of the sources one; it lights once the episode is watched.
        let said = if seen {
            tr!("Mark episode {} as not watched", ep.number)
        } else {
            tr!("Mark episode {} as watched", ep.number)
        };
        let mark = dot(
            ui,
            pos2(r.right() - 72., foot + 25.),
            marked,
            &icons::CHECK,
            &said,
            36.,
            16.,
            seen,
        );
        // The tile shows two or three lines of the outline; the rest is a hover away, or, under a
        // finger, a tap on them.
        if let Some(words) = cut.filter(|_| hand(ui.ctx()) == Hand::Touch) {
            let more = ui.interact(words.expand(4.), id.with("words"), Sense::click());
            more.widget_info(|| WidgetInfo::labeled(Role::Button, true, tr!("Read it all")));
            if press(more) {
                self.in_full = Some(InFull {
                    title: format!("{} \u{b7} {name}", ep.label()),
                    words: ep.overview.trim().to_owned(),
                    code: None,
                });
            }
        }
        let resp = if cut.is_some() {
            resp.tip(ep.overview.trim())
        } else {
            resp
        };
        let sources = activate(src);
        let toggle = activate(mark);
        let play = activate(resp);
        if toggle {
            self.mark_episodes(m, vec![ep.id.clone()], !seen);
        } else if sources {
            self.choose_source(m.clone(), ep.id.clone());
        } else if play {
            self.play_here(m, Some(ep.id.clone()));
        }
    }
    /// A series' seasons as a strip of posters, and the chosen season's episodes as a grid.
    fn seasons(&mut self, ui: &mut Ui, m: &Film, f: &Film, t: &TitleMeta, page: &Sections) {
        let art = page.art.as_deref();
        // Specials go after the seasons proper.
        let order = &page.seasons;
        // Where the viewer is: the episode Play goes on with, and its season.
        let (stands, next) = stage::up_next(f, &t.episodes, self.seen.of(&page.key));
        let counts = watched::season_counts(
            t.episodes.iter().map(|e| (e.season, e.id.as_str())),
            self.seen.of(&page.key).unwrap_or(&HashSet::new()),
        );
        let key = Id::unique(("season", m.kind.as_str(), m.id.as_str()));
        let expand_key = Id::unique(("season-expand", m.kind.as_str(), m.id.as_str()));
        let scroll_toggle_key =
            Id::unique(("season-toggle-scroll", m.kind.as_str(), m.id.as_str()));
        let mut chosen = ui
            .data(|d| d.get_temp::<i64>(key))
            .filter(|s| order.contains(s))
            .or(stands.filter(|s| order.contains(s)))
            .unwrap_or(order[0]);
        let mut expanded = ui
            .data(|d| d.get_temp::<(i64, bool)>(expand_key))
            .filter(|(s, _)| *s == chosen)
            .is_some_and(|(_, on)| on);
        // A page opened anew shows the season it stands in, however far along the strip that is.
        let strip_id = Id::unique("season-strip-seen");
        let first = ui.data_mut(|d| {
            let was = d.get_temp::<u64>(strip_id);
            d.insert_temp(strip_id, self.visit);
            was != Some(self.visit)
        });
        strip(ui, "seasons", 14., |ui| {
            for n in order {
                let at = ui.next_widget_position();
                if first && *n == chosen {
                    let card = Rect::from_min_size(at, vec2(SEASON, 1.));
                    let still = egui::style::ScrollAnimation::none();
                    ui.scroll_to_rect_animation(card, Some(Align::Center), still);
                }
                let count = counts.get(n).copied().unwrap_or_default();
                let poster = art
                    .and_then(|a| a.season_posters.get(n))
                    .map(String::as_str);
                if self.season(ui, *n, count, poster, *n == chosen) {
                    chosen = *n;
                    expanded = false;
                    ui.data_mut(|d| {
                        d.insert_temp(key, chosen);
                        d.insert_temp(expand_key, (chosen, false));
                    });
                }
            }
        });
        ui.add_space(12.);
        let list: Vec<&backend::Episode> =
            t.episodes.iter().filter(|e| e.season == chosen).collect();
        let w = ui.available_width();
        let columns = ((w / 280.).floor() as usize).clamp(1, 4);
        let gap = 18.;
        let wide = (w - gap * (columns - 1) as f32) / columns as f32;
        // The Flutter tile is 0.92 wide to tall; a single wide column would leave that
        // tile half empty, so it stops at what three lines of outline need.
        let tall = (wide / 0.92).min((wide * 9. / 16.).round() + 148.).round();
        let fallback_progress = if backend::in_progress(f) {
            backend::progress_fraction(f) as f32
        } else {
            0.
        };
        let next_idx = next
            .and_then(|n| list.iter().position(|e| e.id == n.id))
            .or_else(|| {
                let seen = self.seen.of(&page.key)?;
                let any_seen = list.iter().any(|e| seen.contains(&e.id));
                any_seen
                    .then(|| list.iter().position(|e| !seen.contains(&e.id)))
                    .flatten()
            });
        let anchor_key = Id::unique(("season-window", m.kind.as_str(), m.id.as_str()));
        let anchor = ui
            .data(|d| d.get_temp::<(i64, usize)>(anchor_key))
            .filter(|(s, _)| *s == chosen)
            .map(|(_, at)| at);
        let shown = episode_window(list.len(), columns, next_idx, expanded, anchor);
        if !expanded && anchor != Some(shown.start) {
            ui.data_mut(|d| d.insert_temp(anchor_key, (chosen, shown.start)));
        }
        // Expanded in place: the first card that was shown, and where it stood in the view.
        // The rows that appear above it move the page by their height, so it stays put.
        let hold_key = Id::unique(("season-expand-hold", m.kind.as_str(), m.id.as_str()));
        let hold = ui
            .data_mut(|d| d.remove_temp::<(usize, f32)>(hold_key))
            .filter(|_| expanded);
        let view_top = ui.clip_rect().top();
        let mut first_top = None;
        ui.push_id("episodes-grid", |ui| {
            for (i, row) in list[shown.clone()].chunks(columns).enumerate() {
                if i > 0 {
                    ui.add_space(gap);
                }
                let (line, _) = ui.allocate_exact_size(vec2(w, tall), Sense::hover());
                first_top.get_or_insert(line.top() - view_top);
                if let Some((_, was)) = hold.filter(|(at, _)| shown.start + i * columns == *at) {
                    let target =
                        Rect::from_min_size(pos2(line.left(), line.top() - was), vec2(1., 1.));
                    ui.scroll_to_rect_animation(
                        target,
                        Some(Align::TOP),
                        egui::style::ScrollAnimation::none(),
                    );
                }
                // Rows well out of view keep their place and are not laid out.
                if !ui.is_rect_visible(line.expand(tall)) {
                    continue;
                }
                for (j, ep) in row.iter().enumerate() {
                    let tile = episode_tile_rect(line, j, columns, wide, gap);
                    let up = next.is_some_and(|n| n.id == ep.id);
                    let seen = self.seen.has(&page.key, &ep.id);
                    let ep_map =
                        (self.episode_progress.0 == page.key).then_some(&self.episode_progress.1);
                    let prog = episode_progress_fraction(ep_map, ep).unwrap_or(if up {
                        fallback_progress
                    } else {
                        0.
                    });
                    self.episode(ui, tile, m, ep, up, seen, prog);
                }
            }
        });
        let limit = if columns == 1 { 4 } else { columns * 2 };
        if list.len() > limit {
            ui.add_space(16.);
            ui.push_id("episodes-toggle", |ui| {
                let label = if expanded {
                    tr!("Show fewer").to_owned()
                } else {
                    tr!("Show all {} episodes", list.len())
                };
                let resp = pill(ui, self.accent, Pill::new(&label));
                if ui
                    .data_mut(|d| d.remove_temp::<bool>(scroll_toggle_key))
                    .unwrap_or(false)
                    && !safe(ui.ctx()).contains_rect(resp.rect)
                {
                    ui.scroll_to_rect(resp.rect, Some(Align::Center));
                }
                if activate(resp) {
                    let next_expanded = !expanded;
                    let keys = hand(ui.ctx()) == Hand::Keys;
                    ui.data_mut(|d| {
                        d.insert_temp(expand_key, (chosen, next_expanded));
                        if !next_expanded || keys {
                            d.insert_temp(scroll_toggle_key, true);
                        } else if let Some(was) = first_top.filter(|_| shown.start > 0) {
                            d.insert_temp(hold_key, (shown.start, was));
                        }
                    });
                    ui.ctx().request_repaint();
                }
            });
        }
    }
    /// A trailer or clip: its frame with a play badge, what kind it is, its name under it.
    /// Pressing it (pointer, Enter or OK) plays it in Veylo's theatre.
    fn video(&mut self, ui: &mut Ui, v: &backend::Video, label: &str, id: &str) -> bool {
        let (w, th) = (260., 146.);
        let (r, resp) = ui.allocate_exact_size(vec2(w, 6. + th + 8. + 34.), Sense::click());
        let kind = if v.kind.trim().is_empty() {
            tr!("Video")
        } else {
            say(v.kind.trim())
        };
        resp.widget_info(|| {
            WidgetInfo::labeled(Role::Button, true, tr!("{label}, plays in Veylo"))
        });
        if ui.is_rect_visible(r.expand(24.)) {
            let hot = warm(ui, resp.id.with("hot"), resp.hovered() || resp.has_focus());
            let pic = Rect::from_min_size(r.min + vec2(0., 6. - 3. * hot), vec2(w, th));
            let p = ui.painter();
            shadow(
                p,
                pic,
                14.,
                C::from_black_alpha((89. + 77. * hot) as u8),
                16,
                6,
            );
            p.rect_filled(pic, 14., C::from_rgb(0x14, 0x15, 0x1A));
            let url = format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg");
            if let Some((tex, _)) = self.art.get(ui.ctx(), &url, 480) {
                picture(p, pic, &tex, 14, 0.5);
            }
            let scrim = veil(
                ui.ctx(),
                "clip",
                &[
                    (0., C::from_black_alpha(38)),
                    (1., C::from_black_alpha(140)),
                ],
            );
            veiled(p, pic, 14, &scrim);
            p.rect_stroke(
                pic,
                14.,
                Stroke::new(1.0_f32, edge().lerp_to_gamma(sheen(), hot)),
                StrokeKind::Inside,
            );
            // Lit under the hand: the picture itself is the button.
            p.rect_filled(pic, 14., white(0.1 * hot));
            // (Said once: "Trailer 2" is one.)
            if !label.to_lowercase().starts_with(&kind.to_lowercase()) {
                plate(p, pic.min + vec2(8., 8.), false, kind, 11., 8., 20.);
            }
            let name = one(p, label, strong(14.), WHITE, w);
            p.galley(pos2(r.left(), r.top() + 6. + th + 8.), name, WHITE);
            if resp.has_focus() {
                ring(p, pic, 14.);
            }
        }
        activate(resp.tip(tr!("Play in Veylo")))
    }
    /// A portrait with the actor and the part; initials when no photo exists. Pressing it
    /// (pointer, Enter or OK) opens their page.
    pub(super) fn person(
        &mut self,
        ui: &mut Ui,
        name: &str,
        role: &str,
        photo: Option<&str>,
    ) -> bool {
        let (w, ph) = (124., 186.);
        let (r, resp) = ui.allocate_exact_size(vec2(w, 6. + ph + 8. + 58.), Sense::click());
        resp.widget_info(|| {
            let said = if role.is_empty() {
                name.to_owned()
            } else {
                format!("{name}, {role}")
            };
            WidgetInfo::labeled(Role::Button, true, said)
        });
        if !ui.is_rect_visible(r) {
            return false;
        }
        let hot = warm(ui, resp.id.with("hot"), resp.hovered() || resp.has_focus());
        let p = ui.painter();
        let pic = Rect::from_min_size(r.min + vec2(0., 6. - 3. * hot), vec2(w, ph));
        p.rect_filled(pic, 12., white(0.08));
        match photo.and_then(|u| self.art.get(ui.ctx(), u, 342)) {
            Some((tex, _)) => picture(p, pic, &tex, 12, 0.),
            None if photo.is_none_or(|u| self.art.unavailable(u, 342)) => {
                p.text(
                    pic.center(),
                    Align2::CENTER_CENTER,
                    initials(name),
                    display(28.),
                    GREY,
                );
            }
            None => {}
        }
        p.rect_stroke(
            pic,
            12.,
            Stroke::new(1.0_f32, white(0.10).lerp_to_gamma(sheen(), hot)),
            StrokeKind::Inside,
        );
        let top = r.top() + 6. + ph + 8.;
        let who = limited(p, name, strong(14.), WHITE, w, 2);
        let tall = who.size().y;
        p.galley(pos2(r.left(), top), who, WHITE);
        if !role.is_empty() {
            let part = one(p, role, FontId::proportional(13.), GREY, w);
            p.galley(pos2(r.left(), top + tall + 4.), part, GREY);
        }
        if resp.has_focus() {
            ring(p, pic, 12.);
        }
        activate(resp.tip(tr!("What {name} made")))
    }
    /// A frame from the film, as a rounded card.
    fn still(&mut self, ui: &mut Ui, url: &str) {
        let (r, resp) = ui.allocate_exact_size(vec2(260., 6. + 146. + 6.), Sense::hover());
        resp.widget_info(|| WidgetInfo::labeled(Role::Image, true, tr!("Still")));
        if !ui.is_rect_visible(r) {
            return;
        }
        let pic = Rect::from_min_size(r.min + vec2(0., 6.), vec2(260., 146.));
        let p = ui.painter();
        p.rect_filled(pic, 14., C::from_rgb(0x14, 0x15, 0x1A));
        if let Some((tex, _)) = self.art.get(ui.ctx(), url, 780) {
            picture(p, pic, &tex, 14, 0.5);
        }
        p.rect_stroke(pic, 14., Stroke::new(1.0_f32, edge()), StrokeKind::Inside);
    }
    /// A shelf of posters under a group name (the shared poster card, no heading of its own).
    fn posters(&mut self, ui: &mut Ui, salt: &str, items: &[Film]) {
        shelf_scroll(ui, salt, |ui| self.poster_row(ui, items));
        // Room for the posters' shadow before the next group.
        ui.add_space(22.);
    }
    pub(super) fn details(&mut self, ui: &mut Ui, m: &Film) {
        let f = self.known(m);
        // Shared handles: the page borrows its sources and their sections, nothing is copied.
        let page = self.sections(ui.ctx(), m);
        self.hero(ui, m, &page.reason, true, &[]);
        self.motion.mark(ui.painter(), Part::Words(1));
        let depth = self.depth_shared(m);
        let t = self.meta.clone().unwrap_or_else(no_meta);
        let similar = self.similar.clone();
        inset(ui, |ui| {
            self.body(ui, m, &f, &t, &page, depth.as_deref(), &similar)
        });
    }
    /// The lead of the body: the actions that did not fit the hero row, the synopsis and,
    /// for a series, its seasons and episodes. In one column the studio idents sit under
    /// the synopsis, as on the Flutter page; so do they and the crew credits beside a side
    /// column when there are no episodes to fill this one (`credits`).
    #[allow(clippy::too_many_arguments)]
    fn body_lead(
        &mut self,
        ui: &mut Ui,
        m: &Film,
        f: &Film,
        t: &TitleMeta,
        page: &Sections,
        marks: &[(String, Option<egui::TextureHandle>)],
        wide: f32,
        single_column: bool,
        credits: bool,
        asked: &mut Option<String>,
    ) {
        let loading = self.meta.is_none();
        let still = self.reduce_motion || self.software_ui;
        // The page's own width, as the hero measures it: one of the two has the actions.
        let bars = system_insets(ui.ctx());
        let screen = ui.ctx().content_rect().width() - bars.left - bars.right;
        // Secondary actions move below the hero where a single row would overflow.
        if single_column && actions_below(screen) {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.y = 10.;
                self.detail_actions(ui, f)
            });
            ui.add_space(16.);
        }
        // Each section sits in its own id scope, present or not, so the sections after
        // it keep their widget ids (and keyboard focus) as slower sources answer.
        let desc = self.synopsis(ui.ctx(), m, Some(t));
        ui.push_id("synopsis", |ui| {
            if desc.is_empty() {
                return;
            }
            ui.set_max_width(wide.min(COLUMN));
            let words = RichText::new(desc)
                .size(17.)
                .line_height(Some(26.))
                .color(SYNOPSIS);
            let body = ui.add(Label::new(words).wrap());
            landing(ui, &body, "Synopsis");
        });
        if single_column || credits {
            ui.push_id("idents", |ui| {
                draw_idents(ui, marks, false);
            });
        }
        if credits {
            ui.push_id("crew", |ui| {
                if page.crew.is_empty() {
                    return;
                }
                ui.add_space(28.);
                let (block, name) = makers(ui, wide, &page.crew);
                landing(ui, &block, "Made by");
                *asked = asked.take().or(name);
            });
        }
        ui.push_id("episodes", |ui| {
            if loading && self.unanswered > 0 {
                // Nobody told what it holds (they are asked again by themselves, too).
                ui.add_space(28.);
                let why = if is_episodic(&m.kind) {
                    tr!("The episodes could not be loaded.")
                } else {
                    tr!("The details of this title could not be loaded.")
                };
                line(ui, why);
                ui.add_space(10.);
                let again = Pill::new(tr!("Try again"))
                    .icon(&icons::REFRESH)
                    .size(Size::Small);
                if activate(pill(ui, self.accent, again)) {
                    self.unanswered = 0;
                    self.ask_details(m.clone(), Duration::ZERO);
                }
                return;
            }
            if loading {
                if is_episodic(&m.kind) {
                    ui.add_space(28.);
                    let column = wide.min(COLUMN);
                    skeleton(ui, vec2(column, 56.), 16., still);
                    ui.add_space(10.);
                    skeleton(ui, vec2(column, 56.), 16., still);
                }
                return;
            }
            let jump = std::mem::take(&mut self.jump_episodes);
            if t.episodes.is_empty() {
                if jump {
                    self.notify(tr!("No episodes are listed for this series."));
                }
                return;
            }
            ui.add_space(28.);
            if jump {
                // Bring the seasons to just under the navigation bar.
                ui.scroll_to_rect(
                    Rect::from_min_size(ui.next_widget_position() - vec2(0., 104.), vec2(1., 1.)),
                    Some(Align::TOP),
                );
            }
            self.seasons(ui, m, f, t, page);
        });
    }
    /// The shelves, across the whole body width under both columns: trailers and clips,
    /// cast, more like this, stills and the collection. In one column the crew credits and
    /// the Details card join them, in the Flutter page's order.
    #[allow(clippy::too_many_arguments)]
    fn body_shelves(
        &mut self,
        ui: &mut Ui,
        f: &Film,
        page: &Sections,
        depth: Option<&Depth>,
        similar: &[Film],
        wide: f32,
        single_column: bool,
        asked: &mut Option<String>,
    ) {
        let videos = &page.videos;
        ui.push_id("clips", |ui| {
            if videos.is_empty() {
                return;
            }
            let _ = section(
                ui,
                32.,
                &icons::FILM,
                tr!("Trailers & Clips"),
                Some(videos.len()),
                2.,
            );
            let mut chosen = None;
            strip(ui, "videos", 16., |ui| {
                for (i, (v, id)) in videos.iter().enumerate() {
                    let name = super::tv_title::clip_name(&page.clips, i);
                    if self.video(ui, v, &name, id) {
                        chosen = page.clips.iter().position(|c| c.id == *id);
                    }
                }
            });
            if let Some(index) = chosen {
                self.play_trailer(f.title().into(), page.clips.clone(), index);
            }
        });
        let people = &page.people;
        ui.push_id("cast", |ui| {
            if people.is_empty() {
                return;
            }
            let name = section(ui, 32., &icons::USERS, tr!("Cast"), None, 0.);
            landing(ui, &name, "Cast");
            strip(ui, "cast-strip", 16., |ui| {
                for (name, role, photo) in people {
                    if self.person(ui, name, role, photo.as_deref()) {
                        *asked = Some(name.clone());
                    }
                }
            });
        });
        ui.push_id("similar", |ui| {
            if !similar.is_empty() {
                let _ = section(ui, 28., &icons::SPARKLES, tr!("More like this"), None, 4.);
                self.posters(ui, "similar", similar);
            }
        });
        if single_column {
            let crew_rows = &page.crew;
            ui.push_id("crew", |ui| {
                if crew_rows.is_empty() {
                    return;
                }
                ui.add_space(28.);
                let (block, name) = makers(ui, wide, crew_rows);
                landing(ui, &block, "Made by");
                *asked = asked.take().or(name);
            });
            self.shelf_collection(ui, depth);
            self.shelf_stills(ui, page);
        } else {
            self.shelf_stills(ui, page);
            self.shelf_collection(ui, depth);
        }
        if single_column {
            let (rows, website) = (&page.facts, &page.website);
            ui.push_id("facts", |ui| {
                if rows.is_empty() && website.is_none() {
                    return;
                }
                let name = section(ui, 32., &icons::INFO, tr!("Details"), None, 12.);
                landing(ui, &name, "Details");
                ui.set_max_width(wide.min(COLUMN));
                card(ui, |ui| {
                    for (i, (label, value)) in rows.iter().enumerate() {
                        fact(ui, i == 0, label, value, None);
                    }
                    if let Some((host, url)) = website {
                        fact(ui, rows.is_empty(), tr!("Website"), host, Some(url));
                    }
                });
            });
        }
    }
    /// The other films of the collection this one belongs to, once extras have answered.
    fn shelf_collection(&mut self, ui: &mut Ui, depth: Option<&Depth>) {
        let collection = depth
            .and_then(|d| d.collection.as_ref())
            .filter(|(_, parts)| parts.len() > 1);
        ui.push_id("collection", |ui| {
            if let Some((name, parts)) = collection {
                let name = if name.trim().is_empty() {
                    tr!("Collection")
                } else {
                    name.trim()
                };
                let _ = section(ui, 28., &icons::STACK, name, Some(parts.len()), 4.);
                self.posters(ui, "collection", parts);
            }
        });
    }
    /// Frames from the film, in a strip.
    fn shelf_stills(&mut self, ui: &mut Ui, page: &Sections) {
        let stills = &page.stills;
        ui.push_id("stills", |ui| {
            if stills.is_empty() {
                return;
            }
            let name = section(
                ui,
                28.,
                &icons::CAMERA,
                tr!("Stills"),
                Some(stills.len()),
                6.,
            );
            landing(ui, &name, "Stills");
            strip(ui, "stills", 16., |ui| {
                for url in stills {
                    self.still(ui, url);
                }
            });
        });
    }
    /// The side column on wide windows, each group under its own heading: the Details
    /// card, critics' scores, crew credits and studio idents.
    #[allow(clippy::too_many_arguments)]
    fn body_side(
        &self,
        ui: &mut Ui,
        m: &Film,
        t: &TitleMeta,
        page: &Sections,
        depth: Option<&Depth>,
        marks: &[(String, Option<egui::TextureHandle>)],
        side_w: f32,
        credits: bool,
        asked: &mut Option<String>,
    ) {
        let loading = self.meta.is_none();
        let still = self.reduce_motion || self.software_ui;
        let (rows, website) = (&page.facts, &page.website);
        let extra = self.extras.get(&m.key());
        let extra = extra.and_then(|e| e.art.as_ref()?.as_deref());
        let known = extra.and_then(|a| a.rating.as_deref());
        let (imdb, tomato, metascore) = title_scores(m, t, known, depth);
        // The first group sits level with the synopsis; the rest keep the body's 28.
        let mut above = 0.;
        ui.push_id("facts", |ui| {
            if rows.is_empty() && website.is_none() {
                return;
            }
            let name = section(ui, above, &icons::INFO, tr!("Details"), None, 12.);
            landing(ui, &name, "Details");
            card(ui, |ui| {
                for (i, (label, value)) in rows.iter().enumerate() {
                    fact(ui, i == 0, label, value, None);
                }
                if let Some((host, url)) = website {
                    fact(ui, rows.is_empty(), tr!("Website"), host, Some(url));
                }
            });
            above = 28.;
        });
        ui.push_id("scores", |ui| {
            if imdb.is_none() && tomato.is_none() && metascore.is_none() {
                return;
            }
            let _ = section(ui, above, &icons::STAR, tr!("Scores"), None, 12.);
            scores_pill(ui, imdb, tomato, metascore);
            above = 28.;
        });
        ui.push_id("crew", |ui| {
            if credits || page.crew.is_empty() {
                return;
            }
            let name = section(ui, above, &icons::PEN, tr!("Crew"), None, 12.);
            let (_, person) = makers(ui, side_w, &page.crew);
            landing(ui, &name, "Made by");
            *asked = asked.take().or(person);
            above = 28.;
        });
        ui.push_id("idents", |ui| {
            if credits || marks.is_empty() {
                return;
            }
            let _ = section(ui, above, &icons::CLAPPER, tr!("Studios"), None, 12.);
            draw_idents(ui, marks, true);
            above = 28.;
        });
        if above == 0. && loading {
            skeleton(ui, vec2(side_w, 180.), 16., still);
        }
    }
    /// Everything under the hero. A wide window splits it into a main column (synopsis,
    /// seasons and episodes) beside a side column of facts, then runs the shelves across
    /// the full width under both; a narrow window or a television keeps one column.
    #[allow(clippy::too_many_arguments)]
    fn body(
        &mut self,
        ui: &mut Ui,
        m: &Film,
        f: &Film,
        t: &TitleMeta,
        page: &Sections,
        depth: Option<&Depth>,
        similar: &[Film],
    ) {
        let loading = self.meta.is_none();
        let screen = ui.ctx().content_rect().width();
        let avail = ui.available_width();
        let idents = depth.map(|d| d.studios.as_slice()).unwrap_or_default();
        let marks = self.studio_marks(ui.ctx(), idents);
        let extra = self.extra_shared(m);
        let known = extra.as_deref().and_then(|a| a.rating.as_deref());
        let (imdb, tomato, metascore) = title_scores(m, t, known, depth);
        // A film has no episodes to fill the main column, so its credits and studios join
        // the synopsis there and the side column keeps to the card of facts and scores.
        let credits = m.kind != "series";
        let has_side = !page.facts.is_empty()
            || page.website.is_some()
            || (!credits && (!page.crew.is_empty() || !marks.is_empty()))
            || imdb.is_some()
            || tomato.is_some()
            || metascore.is_some()
            || loading;
        // Every gap on this page is written out, as the Flutter page writes them.
        ui.spacing_mut().item_spacing.y = 0.;
        let mut asked: Option<String> = None;
        // A remote walks the page from top to bottom with Down, so a television keeps the
        // single column, where that walk visits every section in reading order.
        let columns = if crate::is_tv() {
            None
        } else {
            body_columns(screen, avail, has_side)
        };
        // (Actions that go on below the picture belong to those on it.)
        if columns.is_some() || !actions_below(screen) {
            ui.add_space(12.);
        }
        if let Some((main_w, side_w, col_gap)) = columns {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = col_gap;
                ui.allocate_ui_with_layout(vec2(main_w, 0.), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(main_w);
                    ui.spacing_mut().item_spacing.y = 0.;
                    self.body_lead(
                        ui, m, f, t, page, &marks, main_w, false, credits, &mut asked,
                    );
                });
                ui.allocate_ui_with_layout(vec2(side_w, 0.), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(side_w);
                    ui.spacing_mut().item_spacing.y = 0.;
                    self.body_side(ui, m, t, page, depth, &marks, side_w, credits, &mut asked);
                });
            });
        } else {
            self.body_lead(ui, m, f, t, page, &marks, avail, true, false, &mut asked);
        }
        self.body_shelves(
            ui,
            f,
            page,
            depth,
            similar,
            avail,
            columns.is_none(),
            &mut asked,
        );
        ui.add_space(20.);
        if let Some(name) = asked {
            let photo = page
                .people
                .iter()
                .find(|(n, _, _)| *n == name)
                .and_then(|p| p.2.clone());
            self.go_to_person(&name, photo);
        }
    }
    pub(super) fn show_sources(&mut self, ctx: &Context) {
        // Whatever had focus when the sheet opened gets it back when the sheet closes.
        let back = Id::unique("sources-return");
        let waited = Id::unique("sources-waited");
        let Some((video, items)) = &self.sources else {
            let from = ctx.data_mut(|d| {
                d.remove::<bool>(waited);
                d.remove_temp::<Option<Id>>(back)
            });
            if let Some(id) = from.flatten().filter(|_| self.detail.is_some()) {
                ctx.memory_mut(|m| m.request_focus(id));
            }
            return;
        };
        let Some(media) = self.detail.clone() else {
            return;
        };
        if ctx.data(|d| d.get_temp::<Option<Id>>(back)).is_none() {
            let from = ctx.memory(|m| m.focused());
            ctx.data_mut(|d| d.insert_temp(back, from));
        }
        let accent = self.accent;
        let episode = self
            .meta
            .as_ref()
            .and_then(|t| t.episodes.iter().find(|e| &e.id == video))
            .map(|e| (e.label(), e.title.trim().to_owned()));
        let screen = ctx.content_rect();
        // The frame's own hairline stands outside this width.
        let w = screen.width().min(900.) - 2.;
        let frame = sheet(28)
            .corner_radius(CornerRadius {
                nw: 28,
                ne: 28,
                sw: 0,
                se: 0,
            })
            .inner_margin(Margin::ZERO);

        // The sheet hangs from the screen's bottom edge: its last row keeps clear of a gesture bar.
        let foot = system_insets(ctx).bottom;
        let silence = self.silence();
        let more_come = self.more_sources;
        let titles = [media.name.clone(), media.title().into_owned()];
        let mut close = false;
        let mut ask_again = false;
        let mut chosen = None;
        let modal = Modal::new(Id::unique("sources"), Align2::CENTER_BOTTOM)
            .frame(frame)
            .backdrop_color(C::from_black_alpha(158))
            .show(ctx, |ui| {
                ui.set_width(w);
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                let (grab, _) = ui.allocate_exact_size(vec2(w, 18.), Sense::hover());
                ui.painter().rect_filled(
                    Rect::from_center_size(pos2(grab.center().x, grab.top() + 12.), vec2(40., 4.)),
                    2,
                    white(0.22),
                );
                let (bar, _) = ui.allocate_exact_size(vec2(w, 62.), Sense::hover());
                let p = ui.painter().clone();
                let room = w - 20. - 16. - 44. - 12.;
                let title = match &episode {
                    Some((tag, _)) => format!("{}  ·  {tag}", media.title()),
                    None => media.title().into_owned(),
                };
                let count = items.as_ref().map_or(0, |list| list.len());
                let found = match count {
                    0 => None,
                    1 => Some(tr!("{count} source")),
                    _ => Some(tr!("{count} sources")),
                };
                let note = [
                    episode
                        .as_ref()
                        .map(|e| e.1.clone())
                        .filter(|t| !t.is_empty()),
                    found,
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" · ");
                let mut job = heading(&title, head(19.5), WHITE);
                job.wrap.max_width = room;
                job.wrap.max_rows = 1;
                let name = p.layout_job(job);
                let under = (!note.is_empty())
                    .then(|| limited(&p, &note, FontId::proportional(13.), GREY, room, 1));
                let block = name.size().y + under.as_ref().map_or(0., |u| u.size().y + 1.);
                let top = bar.center().y - 5. - block / 2.;
                let tall = name.size().y;
                p.galley(pos2(bar.left() + 20., top), name, WHITE);
                if let Some(under) = under {
                    p.galley(pos2(bar.left() + 20., top + tall + 1.), under, GREY);
                }
                p.hline(
                    bar.x_range(),
                    bar.bottom() - 1.,
                    Stroke::new(1.0_f32, divider()),
                );
                let place = Rect::from_center_size(
                    pos2(bar.right() - 16. - 20., bar.center().y - 5.),
                    Vec2::splat(44.),
                );
                let mut corner = ui.new_child(UiBuilder::new().id_salt("close").max_rect(place));
                let shut = orb(
                    &mut corner,
                    accent,
                    &icons::CLOSE,
                    tr!("Close"),
                    Orb {
                        size: 40.,
                        ..Default::default()
                    },
                );
                let shut_id = shut.id;
                if activate(shut) {
                    close = true;
                }
                // With keys or a remote in hand, focus lives inside the sheet.
                let keys = hand(ui.ctx()) == Hand::Keys;
                let focused = ui.memory(|m| m.focused());
                let inside = focused
                    .and_then(|id| ui.ctx().read_response(id))
                    .is_some_and(|r| r.layer_id == ui.layer_id());
                // The press that brings focus in must not also travel: egui has already read
                // this arrow as a direction for the current pass, so focus is given on the next.
                let travel = ui.input(|i| {
                    [
                        Key::ArrowDown,
                        Key::ArrowUp,
                        Key::ArrowLeft,
                        Key::ArrowRight,
                        Key::Tab,
                    ]
                    .iter()
                    .any(|k| i.key_pressed(*k))
                });
                let land = |ui: &Ui, id: Id| {
                    if travel {
                        ui.ctx().request_repaint();
                    } else {
                        ui.memory_mut(|m| m.request_focus(id));
                    }
                };
                let Some(items) = items else {
                    ui.data_mut(|d| d.insert_temp(waited, true));
                    ui.vertical_centered(|ui| {
                        ui.add_space(34.);
                        ui.add(Spinner::new().color(WHITE).size(18.));
                        ui.add_space(12.);
                        line(ui, tr!("Checking your providers…"));
                        ui.add_space(38. + foot);
                    });
                    if keys && !inside {
                        land(ui, shut_id);
                    }
                    return;
                };
                if items.is_empty() {
                    let why = silence.clone();
                    Frame::NONE
                        .inner_margin(Margin::symmetric(24, 30))
                        .show(ui, |ui| {
                            ui.set_width(w - 48.);
                            ui.vertical_centered(|ui| {
                                let none = tr!(
                                    "No matching direct streams. Check your providers in Settings."
                                );
                                line(ui, why.as_deref().unwrap_or(none));
                                ui.add_space(14.);
                                let again = Pill::new(tr!("Try again"));
                                let again = again.icon(&icons::REFRESH).size(Size::Small);
                                ask_again = activate(pill(ui, accent, again));
                            });
                        });
                    ui.add_space(foot);
                    if keys && !inside {
                        land(ui, shut_id);
                    }
                    return;
                }
                let hot = focused
                    .and_then(|id| ui.ctx().read_response(id))
                    .map(|r| r.rect);
                let mut first = None;
                // The sheet hangs from the bottom of the screen, so the list is given its
                // height outright: as tall as its rows, up to 82% of the screen with the header.
                let narrow = w < 560.;
                let high = |i: &backend::Source| match (narrow, i.hdr.is_some()) {
                    (true, _) => 104.,
                    (false, true) => 66.,
                    (false, false) => 60.,
                };
                let rows: f32 = items.iter().map(|i| high(i) + 8.).sum();
                let more = if silence.is_some() || more_come {
                    60.
                } else {
                    0.
                };
                let tall = (rows + 30. + more).min((screen.height() * 0.82 - 80. - foot).max(160.));
                scroller(ui, ScrollArea::vertical())
                    .max_height(tall)
                    .min_scrolled_height(tall)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.add_space(14.);
                        // Rows out of view keep their place and are not laid out (the first one is:
                        // a remote starts on it). There may be two thousand of them: what lies
                        // between is one space.
                        let (mut y, mut between) = (ui.cursor().top(), 0.);
                        let seen = ui.clip_rect().y_range();
                        for (n, item) in items.iter().enumerate() {
                            let high = high(item);
                            let top = y;
                            y += high + 8.;
                            if n > 0 && (top - high > seen.max || y + high < seen.min) {
                                between += high + 8.;
                                continue;
                            }
                            ui.add_space(std::mem::take(&mut between));
                            let (slot, _) = ui.allocate_exact_size(vec2(w, high), Sense::hover());
                            ui.add_space(8.);
                            let row = SourceRow {
                                rect: slot.shrink2(vec2(16., 0.)),
                                item,
                                narrow,
                                hot,
                                lamp: accent,
                                titles: &titles,
                            };
                            let (play, save) = row.show(ui, &mut first);
                            if play || save {
                                chosen = Some((item.clone(), save));
                            }
                        }
                        ui.add_space(between - 8.);
                        if more_come {
                            ui.add_space(20.);
                            ui.horizontal(|ui| {
                                ui.add_space(20.);
                                ui.spacing_mut().item_spacing.x = 12.;
                                ui.add(Spinner::new().color(GREY).size(14.));
                                let still = RichText::new(tr!("Checking your providers…"));
                                ui.label(still.size(13.).color(GREY));
                            });
                        } else if let Some(why) = &silence {
                            ui.add_space(12.);
                            ui.horizontal_wrapped(|ui| {
                                ui.add_space(20.);
                                ui.spacing_mut().item_spacing.x = 12.;
                                let again = Pill::new(tr!("Try again")).size(Size::Small);
                                ask_again = activate(pill(ui, accent, again));
                                ui.label(RichText::new(why).size(13.).color(GREY));
                            });
                        }
                        ui.add_space(24.);
                    });
                ui.add_space(foot);
                // The list has just answered: a remote starts on the first source's Play.
                let arrived = ui
                    .data_mut(|d| d.remove_temp::<bool>(waited))
                    .unwrap_or(false);
                if keys && (!inside || (arrived && focused == Some(shut_id))) {
                    if let Some(id) = first {
                        land(ui, id);
                    }
                }
            });
        if modal.should_close() {
            close = true;
        }
        let video = video.clone();
        if ask_again {
            self.choose_source(media, video);
        } else if let Some((source, download)) = chosen {
            self.play_source(&media, Some(video), download, Some(source));
            close = true;
        }
        if close {
            self.sources = None;
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_flow_in_rows() {
        let (at, high) = flow(&[100., 100., 100.], 230., 10., 18., 4.);
        assert_eq!(at, [vec2(0., 0.), vec2(110., 0.), vec2(0., 22.)]);
        assert_eq!(high, 40.);
        assert_eq!(flow(&[], 230., 10., 18., 4.), (vec![], 0.));
        // A name wider than the row still takes a row of its own.
        let (at, _) = flow(&[400., 50.], 380., 10., 18., 4.);
        assert_eq!(at, [vec2(0., 0.), vec2(0., 22.)]);
    }
    fn ep(id: &str, season: i64, number: i64) -> backend::Episode {
        backend::Episode {
            id: id.into(),
            season,
            number,
            title: String::new(),
            original_title: String::new(),
            thumbnail: String::new(),
            overview: String::new(),
            released: String::new(),
        }
    }
    fn series() -> Film {
        let v = veylo_base::json!({"id": "tt0903747", "type": "series", "name": "Breaking Bad", "background": "https://example.invalid/hero.jpg"});
        Arc::new(Media::from_json(&v, "test").unwrap())
    }
    #[test]
    fn sections_are_worked_out_from_the_sources() {
        let m = series();
        let meta = Arc::new(TitleMeta {
            directors: vec!["Vince Gilligan".into()],
            episodes: vec![
                ep("s0e1", 0, 1),
                ep("s1e1", 1, 1),
                ep("s1e2", 1, 2),
                ep("s2e1", 2, 1),
            ],
            website: "https://www.example.invalid/show".into(),
            cast: vec!["Add-on Name".into()],
            ..Default::default()
        });
        let art = Arc::new(backend::Artwork {
            cast: vec![
                backend::Person {
                    name: "Bryan Cranston".into(),
                    role: "Walter White".into(),
                    photo: Some("https://example.invalid/p.jpg".into()),
                    ..Default::default()
                },
                backend::Person {
                    name: "  ".into(),
                    ..Default::default()
                },
                backend::Person {
                    name: "Aaron Paul".into(),
                    photo: Some("http://insecure.invalid/p.jpg".into()),
                    ..Default::default()
                },
            ],
            stills: vec![
                "https://example.invalid/hero.jpg".into(),
                "https://example.invalid/a.jpg".into(),
                "https://example.invalid/a.jpg".into(),
                "http://example.invalid/b.jpg".into(),
            ],
            videos: vec![
                backend::Video {
                    youtube: "abcdefgh123".into(),
                    name: "Trailer".into(),
                    ..Default::default()
                },
                backend::Video {
                    youtube: "abcdefgh".into(),
                    name: "Too short".into(),
                    ..Default::default()
                },
                backend::Video {
                    youtube: "bad id!".into(),
                    ..Default::default()
                },
            ],
            studios: vec![backend::Studio {
                name: "AMC".into(),
                logo: String::new(),
            }],
            ..Default::default()
        });
        let page = Sections::new(&m, Some(&meta), Some(&art));
        assert_eq!(page.key, m.key());
        assert_eq!(page.reason, "Directed by Vince Gilligan");
        // Specials after the seasons proper; the regular episodes only.
        assert_eq!(page.seasons, [1, 2, 0]);
        assert_eq!(page.regular.aired, ["s1e1", "s1e2", "s2e1"]);
        // Portraits from the free sources (blank names out, only https photos kept).
        assert_eq!(page.people.len(), 2);
        assert_eq!(
            page.people[0],
            (
                "Bryan Cranston".into(),
                "Walter White".into(),
                Some("https://example.invalid/p.jpg".into())
            )
        );
        // The address that is not safe is not used; the index may have a portrait of its own.
        let photo = page.people[1].2.as_deref();
        assert!(photo.is_none_or(|u| u.starts_with("https://commons.wikimedia.org/")));
        let first = &page.faces[0];
        assert_eq!(
            (first.0.as_str(), first.1.as_str()),
            ("Vince Gilligan", "Director")
        );
        assert_eq!(page.faces.len(), 3, "then the cast");
        // The hero's own frame and repeats are not stills.
        assert_eq!(page.stills, ["https://example.invalid/a.jpg"]);
        assert_eq!(page.videos.len(), 1);
        assert_eq!(page.videos[0].1, "abcdefgh123");
        assert_eq!(page.clips.len(), 1);
        assert_eq!(page.clips[0].name, "Trailer");
        assert!(page
            .facts
            .iter()
            .any(|(l, v)| *l == "Production" && v == "AMC"));
        assert_eq!(
            page.website,
            Some((
                "example.invalid".into(),
                "https://www.example.invalid/show".into()
            ))
        );
        assert_eq!(page.crew[0].0, "Directed by");
        // Without the free sources, the add-on's names stand in.
        let bare = Sections::new(&m, Some(&meta), None);
        assert_eq!(
            bare.people,
            [("Add-on Name".to_owned(), String::new(), None)]
        );
        // Still loading: the kind of title stands in for the director.
        let loading = Sections::new(&m, None, None);
        assert_eq!(loading.reason, backend::type_label("series"));
        assert!(loading.seasons.is_empty() && loading.regular.aired.is_empty());
    }
    #[test]
    fn sections_are_rebuilt_only_when_a_source_changes() {
        let m = series();
        let meta = Arc::new(TitleMeta::default());
        let art = Arc::new(backend::Artwork::default());
        let page = Sections::new(&m, Some(&meta), Some(&art));
        assert!(page.fits(&m, Some(&meta), Some(&art)));
        // The same film and sources: kept. A new answer (even an equal one) or a source
        // arriving or leaving: built again.
        assert!(!page.fits(&m, Some(&Arc::new(TitleMeta::default())), Some(&art)));
        assert!(!page.fits(
            &m,
            Some(&meta),
            Some(&Arc::new(backend::Artwork::default()))
        ));
        assert!(!page.fits(&m, None, Some(&art)));
        assert!(!page.fits(&m, Some(&meta), None));
        assert!(!page.fits(&series(), Some(&meta), Some(&art)));
        // The page that is still loading shares one empty title page.
        assert!(Arc::ptr_eq(&no_meta(), &no_meta()));
    }
    #[test]
    fn crew_keeps_every_name_for_search() {
        let t = TitleMeta {
            directors: vec!["A One".into(), "B Two".into()],
            writers: vec!["C Three".into()],
            ..Default::default()
        };
        let rows = crew(&t, None);
        assert_eq!(
            rows[0],
            (
                "Directed by".to_owned(),
                vec!["A One".to_owned(), "B Two".to_owned()]
            )
        );
        assert_eq!(
            rows[1],
            ("Written by".to_owned(), vec!["C Three".to_owned()])
        );
        // Five names at most per job, as the Flutter page.
        let many = TitleMeta {
            directors: (0..9).map(|i| format!("P{i}")).collect(),
            ..Default::default()
        };
        assert_eq!(crew(&many, None)[0].1.len(), 5);
    }
    #[test]
    fn the_theatre_lists_page_videos_then_the_add_ons_youtube_trailers() {
        let video = |id: &str, name: &str, kind: &str| {
            (
                backend::Video {
                    youtube: id.into(),
                    name: name.into(),
                    kind: kind.into(),
                    official: true,
                },
                id.to_owned(),
            )
        };
        let videos = [
            video("aaaaaaaaaaa", "Behind the scenes", "Featurette"),
            video("bbbbbbbbbbb", "Official Trailer", "Trailer"),
        ];
        let trailers = [
            backend::Trailer {
                youtube: Some("bbbbbbbbbbb".into()),
                url: None,
            },
            backend::Trailer {
                youtube: Some("https://youtu.be/ccccccccccc".into()),
                url: None,
            },
            backend::Trailer {
                youtube: Some("not an id".into()),
                url: None,
            },
            backend::Trailer {
                youtube: None,
                url: Some("https://cdn.example.invalid/t.mp4".into()),
            },
        ];
        let clips = trailer_clips(&videos, &trailers);
        let ids: Vec<&str> = clips.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["aaaaaaaaaaa", "bbbbbbbbbbb", "ccccccccccc"]);
        assert_eq!(clips[2].kind, "Trailer");
        // The Trailer button opens the trailer, not the featurette before it.
        assert_eq!(lead_trailer(&clips), 1);
        assert_eq!(lead_trailer(&clips[..1]), 0);
    }
    #[test]
    fn body_columns_split_on_wide_windows_and_fill_the_margin() {
        // Below 1100 stays one column.
        assert_eq!(body_columns(390., 350., true), None);
        assert_eq!(body_columns(800., 720., true), None);
        assert_eq!(body_columns(1099., 1003., true), None);
        assert_eq!(body_columns(1440., 1344., false), None);
        // 1100, 1440, TV 1536 and 1920 split cleanly with a 360..=420 side column meeting avail.
        for (screen, avail) in [
            (1100., 1004.),
            (1440., 1344.),
            (1536., 1440.),
            (1920., 1824.),
        ] {
            let (main, side, gap) = body_columns(screen, avail, true).unwrap();
            assert!((360. ..=420.).contains(&side), "side {side} at {screen}");
            assert_eq!(
                main + gap + side,
                avail,
                "fills to right margin at {screen}"
            );
        }
    }
    #[test]
    fn episode_window_collapses_around_the_next_episode() {
        // Multi-column (3 cols -> 2 rows = 6 cards)
        assert_eq!(episode_window(20, 3, None, false, None), 0..6);
        assert_eq!(episode_window(20, 3, Some(2), false, None), 0..6);
        assert_eq!(episode_window(20, 3, Some(3), false, None), 3..9);
        assert_eq!(episode_window(20, 3, Some(10), false, None), 9..15);
        // Near the end: clamped so two full rows stay visible and include the next episode.
        assert_eq!(episode_window(20, 3, Some(19), false, None), 15..20);
        // Expanded shows all episodes; short seasons never collapse.
        assert_eq!(episode_window(20, 3, Some(3), true, None), 0..20);
        assert_eq!(episode_window(6, 3, Some(4), false, None), 0..6);
        // Single-column phone: 4 cards, starting at the next episode.
        assert_eq!(episode_window(20, 1, None, false, None), 0..4);
        assert_eq!(episode_window(20, 1, Some(7), false, None), 7..11);
        assert_eq!(episode_window(20, 1, Some(18), false, None), 16..20);
        assert_eq!(episode_window(4, 1, Some(2), false, None), 0..4);
    }
    #[test]
    fn episode_window_stays_put_while_the_next_episode_is_in_it() {
        // Marking episodes 1..3 watched moves the next episode to 4: still shown, no slide.
        assert_eq!(episode_window(20, 3, Some(3), false, Some(0)), 0..6);
        assert_eq!(episode_window(20, 3, Some(5), false, Some(0)), 0..6);
        // Once it leaves the window, the window follows it.
        assert_eq!(episode_window(20, 3, Some(6), false, Some(0)), 6..12);
        // An anchor from a wider layout is realigned to the current row width.
        assert_eq!(episode_window(20, 2, Some(5), false, Some(3)), 2..6);
        // An anchor past the end is clamped to the last full window.
        assert_eq!(episode_window(20, 3, None, false, Some(40)), 15..20);
    }
    #[test]
    fn episode_grid_last_column_meets_right_margin() {
        let line = Rect::from_min_size(pos2(48., 100.), vec2(928., 310.));
        let wide = (928. - 18. * 2.) / 3.;
        let r0 = episode_tile_rect(line, 0, 3, wide, 18.);
        let r1 = episode_tile_rect(line, 1, 3, wide, 18.);
        let r2 = episode_tile_rect(line, 2, 3, wide, 18.);
        assert_eq!(r0.left(), 48.);
        assert_eq!(r2.right(), 48. + 928.);
        assert_eq!(r1.left() - r0.right(), 18.);
        assert_eq!(r2.left() - r1.right(), 18.);
    }
    #[test]
    fn season_episode_labels_name_the_unit() {
        assert_eq!(season_episode_label(1), "1 episode");
        assert_eq!(season_episode_label(20), "20 episodes");
    }

    #[test]
    fn a_phone_reads_what_tells_the_files_apart() {
        let titles = ["Dune: Part Two".to_owned(), "Dune - Parte due".to_owned()];
        let past = |file: &'static str| past_title(file, &titles);
        assert_eq!(
            past("Dune.Part.Two.2024.2160p.UHD.BluRay.REMUX-GRP.mkv"),
            "2024.2160p.UHD.BluRay.REMUX-GRP.mkv"
        );
        assert_eq!(past("Dune Parte due (2024) ITA.mkv"), "2024) ITA.mkv");
        // Nothing would be left of it, or it is called something else.
        assert_eq!(past("Dune.Part.Two.mkv"), "Dune.Part.Two.mkv");
        assert_eq!(past("Other.Film.2024.mkv"), "Other.Film.2024.mkv");
    }
}
