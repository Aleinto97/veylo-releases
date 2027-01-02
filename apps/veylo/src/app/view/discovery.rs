use super::*;

pub(super) fn minutes(value: &veylo_base::json::Value) -> Option<u64> {
    if let Some(n) = value.as_u64() {
        return Some(n);
    }
    let s = value.as_str()?.trim();
    if let Some((hours, rest)) = s.split_once('h') {
        let mins = rest.trim().split('m').next()?.trim();
        hours
            .trim()
            .parse::<u64>()
            .ok()?
            .checked_mul(60)?
            .checked_add(if mins.is_empty() {
                0
            } else {
                mins.parse().ok()?
            })
    } else {
        s.trim_end_matches("minutes")
            .trim_end_matches("min")
            .trim_end_matches('m')
            .trim()
            .parse()
            .ok()
    }
}
const SHORT: usize = 101;
const CLASSICS: usize = 102;
const SURPRISE: usize = 103;
const MOOD: usize = 105;
/// How many films the stage and its tray offer on Home.
const TONIGHT: usize = 4;

/// Materialize a view only when a catalog, a preference or a filter changes.
/// Hover, loading, scroll and animation frames reuse this order.
pub(in crate::app) struct Programme {
    /// The films the stage turns through: tonight's four on Home (a shelf of them on a
    /// television), the whole pool on Picks.
    pub(super) pool: Films,
    /// Picks only: available genres in the unfiltered Picks catalog.
    available_genres: Vec<String>,
    /// Picks only: the ways to narrow the pool (for Browse All fallback).
    channels: Vec<(Option<usize>, String)>,
    /// Home only: what is in progress, then each catalog as a shelf.
    pub(super) resume: Films,
    pub(super) shelves: Vec<(String, Films)>,
    has_taste: bool,
    /// Which build this is: every build gets a new number, so what is made from a programme
    /// (the TV shelves) can tell a rebuilt one from the one it was made from.
    pub(super) build: u64,
}
/// The number the next programme gets (see `Programme::build`).
static PROGRAMME_BUILDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
/// Tonight's films: the first of `pool`, and among them the one that is on the stage, in the place
/// it stands. The ranking arrives seconds after the page, and again whenever the taste learns
/// something: the film the viewer looks at does not go because of that.
fn tonight(pool: &mut Films, on_stage: Option<(usize, Film)>) {
    if let Some((at, film)) = on_stage {
        pool.retain(|m| !same(m, &film));
        pool.insert(at.min(TONIGHT - 1).min(pool.len()), film);
    }
    pool.truncate(TONIGHT);
}
fn current_calendar_year() -> i32 {
    let secs = backend::now_secs();
    1970 + (secs / 31_557_600) as i32
}
impl App {
    pub(super) fn build_programme(&self) -> Programme {
        let picks = self.page == Page::Picks;
        // (The setting itself, which another device may have changed.)
        let hide_watched = backend::shared_settings().picks_hide_watched;
        let mut available_genres = vec![];
        let mut pool = if picks {
            let wanted = |m: &Film| m.liked >= 0 && !(hide_watched && m.watched);
            let raw_pool: Films = if self.picks_saved_only {
                let saved = self.library.iter().filter(|m| m.saved && wanted(m));
                saved.cloned().collect()
            } else {
                let shelves = self.rows.values().flat_map(|(_, row)| row.iter().take(28));
                let kept = self.library.iter().filter(|m| m.saved || m.liked > 0);
                let all = self.picks.iter().chain(shelves).chain(kept);
                let all = all.map(|m| self.known(m)).filter(wanted);
                let mut combined = Films::new();
                crate::picks_rules::merge(&mut combined, all);
                // A card is its picture: a title without one has nothing to be chosen by.
                combined.retain(|m| !(m.poster.is_empty() && m.backdrop().is_empty()));
                combined
            };
            // Collect genre frequencies before applying genre filter so the popover always lists choices.
            let mut counts: std::collections::HashMap<String, usize> = Default::default();
            for m in &raw_pool {
                for g in crate::picks_rules::genre_choices(m) {
                    *counts.entry(g).or_default() += 1;
                }
            }
            let mut ranked_genres: Vec<(String, usize)> = counts.into_iter().collect();
            ranked_genres.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            available_genres = ranked_genres.into_iter().take(18).map(|(g, _)| g).collect();

            let (from_y, to_y) = self.duel.parsed_years();
            let filtered = if self.picks_saved_only {
                // What was saved is wanted: only the filters chosen here narrow it.
                let mut saved = raw_pool;
                saved.retain(|m| {
                    crate::picks_rules::matches_filters(
                        m,
                        self.duel.kind.as_deref(),
                        self.duel.style,
                        &self.duel.genres,
                        from_y,
                        to_y,
                        current_calendar_year(),
                    )
                });
                saved
            } else {
                crate::picks_rules::filter_picks(
                    &raw_pool,
                    self.duel.kind.as_deref(),
                    self.duel.style,
                    &self.duel.genres,
                    from_y,
                    to_y,
                    current_calendar_year(),
                )
            };
            let mut out: Films = match self.brain.as_ref() {
                Some(b) => b.ranked(&filtered),
                None => filtered,
            };
            // The words themselves decide for a mood the taste cannot rank by: it is not loaded
            // yet, or the model knows none of them.
            let unread = self.duel.moods_unread(self.brain.as_ref());
            if !unread.is_empty() {
                let terms: Vec<String> = unread
                    .iter()
                    .flat_map(|(l, p)| {
                        l.split_whitespace()
                            .chain(p.split_whitespace())
                            .map(|w| {
                                w.trim_matches(|c: char| !c.is_alphanumeric())
                                    .to_lowercase()
                            })
                            .filter(|w| w.len() >= 4)
                    })
                    .collect();
                out.sort_by_cached_key(|m| {
                    let hay = format!(
                        "{} {} {}",
                        m.name.to_lowercase(),
                        m.description.to_lowercase(),
                        m.genres.join(" ").to_lowercase()
                    );
                    let hits = terms.iter().filter(|t| hay.contains(t.as_str())).count();
                    std::cmp::Reverse(hits)
                });
            }
            out
        } else {
            let mut pool = self.picks.clone();
            let mut seen: HashSet<_> = pool
                .iter()
                .map(|m| (m.kind.as_str(), m.id.as_str()))
                .collect();
            let extra: Films = self
                .rows
                .values()
                .flat_map(|(_, row)| row.iter().take(10))
                .filter(|m| m.kind == "movie" && seen.insert((&m.kind, &m.id)))
                .cloned()
                .collect();
            pool.extend(extra);
            pool.retain(|m| {
                let f = self.known(m);
                !f.watched && f.liked >= 0
            });
            pool
        };
        let mut channels = vec![];
        let mut resume = vec![];
        let mut shelves = vec![];
        if picks {
            channels.push((None, tr!("For you").to_owned()));
            if self.channel == Some(SHORT) || pool.iter().any(|m| short(m)) {
                channels.push((Some(SHORT), tr!("Under 2 hours").into()));
            }
            channels.extend([
                (Some(CLASSICS), tr!("Before 2000").into()),
                (Some(SURPRISE), tr!("Off the beaten path").into()),
                (Some(MOOD), tr!("Explore a mood").into()),
            ]);
            if let Some(anchor) = &self.anchor {
                pool.retain(|m| !same(m, anchor));
                let like = crate::gist::likeness(anchor);
                let mut near: Vec<(f32, Film)> =
                    pool.iter().map(|m| (like(m), m.clone())).collect();
                near.sort_by(|a, b| b.0.total_cmp(&a.0));
                pool = near.into_iter().map(|(_, m)| m).collect();
            }
            match self.channel {
                Some(SHORT) => pool.retain(|m| short(m)),
                Some(CLASSICS) => pool.retain(|m| m.first_year().is_some_and(|y| y < 2000)),
                Some(SURPRISE) => {
                    let popular: HashSet<_> = self
                        .rows
                        .values()
                        .flat_map(|(_, r)| r.iter().take(10))
                        .map(|m| &m.id)
                        .collect();
                    pool.retain(|m| !popular.contains(&m.id));
                }
                _ => {}
            }
        } else {
            // Tonight's four lead the page; every catalog follows as a shelf of its own. A
            // television shows them as a shelf, which has room for more.
            if crate::is_tv() {
                pool.truncate(24);
            } else {
                let on = self.selection.as_ref().filter(|_| self.on(Page::Home));
                let on = on
                    .map(|m| self.known(m))
                    .filter(|m| !m.watched && m.liked >= 0);
                tonight(&mut pool, on.map(|m| (self.feature, m)));
            }
            resume = self.going();
            let mut rows: Vec<_> = self.rows.iter().collect();
            rows.sort_by_key(|(id, (name, _))| {
                let place = match name.as_str() {
                    backend::NEW_DIGITAL_RELEASES => 0,
                    "Popular movies" => 1,
                    "From the archive" => 2,
                    "Trending movies" => 3,
                    _ => 4,
                };
                (place, **id)
            });
            for (_, (name, row)) in rows {
                let films: Films = row
                    .iter()
                    .filter(|m| self.known(m).liked >= 0)
                    .take(40)
                    .cloned()
                    .collect();
                if !films.is_empty() {
                    shelves.push((name.clone(), films));
                }
            }
            // A film sits on one shelf; tonight's four and Continue watching are not touched.
            shelves = one_of_each(shelves, SHELF_MIN);
        }
        let has_taste = self.library.iter().any(|m| brain::says(m));
        Programme {
            pool,
            available_genres,
            channels,
            resume,
            shelves,
            has_taste,
            build: PROGRAMME_BUILDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        }
    }
    fn choose(&mut self, channel: Option<usize>) {
        if channel == Some(MOOD) {
            self.go(Page::Search);
            self.switch_search(true);
            return;
        }
        self.channel = channel;
        self.selection = None;
        self.feature = 0;
        self.programme = None;
    }
    pub(super) fn discovery(&mut self, ui: &mut Ui) {
        let picks = self.page == Page::Picks;
        let programme = if let Some(curr) = &self.programme {
            curr.clone()
        } else {
            let built = Arc::new(self.build_programme());
            self.programme = Some(built.clone());
            built
        };
        let Programme {
            pool,
            available_genres,
            channels,
            resume,
            shelves,
            has_taste,
            build,
        } = &*programme;
        if picks && !self.duel.browse {
            self.reading
                .refresh(*build, self.brain.as_ref(), &self.duel, pool);
            if let Some(pair) = self.duel.on_show(*build, pool) {
                self.duel_view(ui, pair, available_genres);
                return;
            }
            if self.duel.is_over(pool)
                || self.duel.has_active_filters()
                || self.picks_saved_only
                || !self.duel.moods.is_empty()
            {
                self.duel_empty_view(ui, pool, available_genres);
                return;
            }
        }
        if pool.is_empty() && shelves.is_empty() && resume.is_empty() {
            self.accent = MIST;
            let seen = self.loading_seen(ui.ctx());
            inset(ui, |ui| {
                ui.multiply_opacity(if self.channel.is_some() { 1. } else { seen });
                ui.add_space(134.);
                title(
                    ui,
                    if self.channel.is_some() {
                        tr!("No matching films")
                    } else if picks {
                        tr!("Finding your next film")
                    } else {
                        tr!("Discover films")
                    },
                );
                if self.channel.is_some() {
                    if btn(ui, word!("Show all"), true) {
                        self.choose(None);
                    }
                } else {
                    self.no_catalogs(ui);
                }
            });
            return;
        }
        if pool.is_empty() {
            // Everything tonight has been seen or passed over: the shelves still stand.
            self.accent = MIST;
            ui.add_space(if picks { 134. } else { 96. } + system_insets(ui.ctx()).top);
            if picks {
                inset(ui, |ui| {
                    title(ui, tr!("No matching films"));
                    self.filters(ui, channels);
                });
                return;
            }
        } else {
            let current = self
                .selection
                .as_ref()
                .and_then(|f| pool.iter().position(|m| same(m, f)))
                .unwrap_or(self.feature % pool.len());
            let m = pool[current].clone();
            self.selection = Some(m.clone());
            let reason = if let Some(anchor) = &self.anchor {
                anchor
                    .genres
                    .iter()
                    .find(|g| m.genres.contains(g))
                    .map_or_else(
                        || tr!("From your picks").into(),
                        |g| {
                            tr!(
                                "Because you liked {}: {}",
                                anchor.title(),
                                say(g).to_lowercase()
                            )
                        },
                    )
            } else if !m.reason.is_empty() && !m.reason.contains("cached catalogs") {
                crate::lang::reason(&m.reason)
            } else if !picks {
                String::new()
            } else if self.channel == Some(SURPRISE) {
                tr!("Beyond the top ten in your catalogs").into()
            } else if !*has_taste {
                tr!("Like a film to shape your picks").into()
            } else if self.picks.iter().any(|v| same(v, &m)) {
                tr!("Selected for you").into()
            } else {
                tr!("From your catalogs").into()
            };
            // The tray shows the four films around the one on stage.
            let first = current / TONIGHT * TONIGHT;
            let tray = &pool[first..(first + TONIGHT).min(pool.len())];
            let top = ui.next_widget_position();
            let turn = self.hero(ui, &m, &reason, false, tray);
            if matches!(turn, Some(stage::Turn::Choose(_))) {
                // The mouse goes along the filmstrip: that is no swipe over the picture.
                ui.data_mut(|d| d.remove_temp::<Pos2>(ui.scope_id().with(SWIPE)));
            }
            // Have the neighbours' logos ready before the viewer turns to them.
            for step in [1, pool.len().saturating_sub(1)] {
                let next = &pool[(current + step) % pool.len()];
                if let Some(url) = self.extra(next).and_then(|a| a.logo.clone()) {
                    let _ = self.art.get(ui.ctx(), &url, art::LOGO_SIZE);
                }
            }
            let stage = Rect::from_min_max(
                top,
                pos2(ui.max_rect().right(), ui.next_widget_position().y),
            );
            let mut go = None;
            match turn {
                Some(stage::Turn::Choose(i)) => go = Some(first + i),
                Some(stage::Turn::Next) => go = Some((current + 1) % pool.len()),
                None => {}
            }
            let mut shift = 0;
            if !crate::is_tv() && !self.covered() && !ui.memory(|m| m.focused().is_some()) {
                ui.input_mut(|i| {
                    if i.consume_key(Modifiers::NONE, Key::ArrowRight) {
                        shift = 1;
                    }
                    if i.consume_key(Modifiers::NONE, Key::ArrowLeft) {
                        shift = -1;
                    }
                    if i.consume_key(Modifiers::NONE, Key::Enter) {
                        self.open(m.clone());
                    }
                });
            }
            // Horizontal swipes over the feature leave vertical scrolling and
            // all press targets alone. The pointer gesture also works with a mouse.
            if let Some(dir) = swipe(ui, stage) {
                shift = dir;
            }
            if shift != 0 {
                go = Some((current as isize + shift).rem_euclid(pool.len() as isize) as usize);
            }
            if let Some(next) = go.filter(|_| self.page == Page::Home || picks) {
                self.feature = next;
                self.selection = Some(pool[next].clone());
            }
        }
        if !picks {
            inset(ui, |ui| {
                self.resume_shelf(ui, resume);
                for (name, films) in shelves {
                    self.shelf(ui, say(name), films);
                }
                if shelves.is_empty() && pool.is_empty() {
                    let seen = self.loading_seen(ui.ctx());
                    ui.multiply_opacity(seen);
                    ui.add_space(26.);
                    self.no_catalogs(ui);
                }
                ui.add_space(30.);
            });
            return;
        }
        inset(ui, |ui| {
            ui.add_space(8.);
            self.filters(ui, channels);
            if picks && self.duel.browse {
                ui.add_space(2.);
                if pool.len() >= 2 && tab(ui, tr!("Back to the duel"), false) {
                    self.duel.browse = false;
                }
            } else if picks && !pool.is_empty() {
                // Fewer than two films are left to pit against each other.
                ui.add_space(2.);
                line(
                    ui,
                    tr!("That is tonight\u{2019}s duel. Start a new night for fresh pairs."),
                );
                // The same new night as the header's: the moods go from the taste too, not
                // only from the chips.
                if tab(ui, tr!("New night"), false) {
                    self.start_new_night();
                }
            }
            if self.anchor.is_some() || self.library.iter().any(|f| f.liked > 0) {
                ui.add_space(2.);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8., 8.);
                    if self.anchor.is_some() && tab(ui, tr!("Clear influence"), false) {
                        self.anchor = None;
                        self.programme = None;
                        self.selection = None;
                        self.feature = 0;
                    }
                    for f in self.library.iter().filter(|f| f.liked > 0).take(4) {
                        if tab(
                            ui,
                            &tr!("More like {}", clip(&f.title(), 22)),
                            self.anchor.as_ref().is_some_and(|a| same(a, f)),
                        ) {
                            self.anchor = Some(f.clone());
                            self.programme = None;
                            self.feature = 0;
                            self.selection = None;
                        }
                    }
                });
            }
            ui.add_space(22.);
            ui.label(heading(tr!("More to explore"), head(20.), WHITE));
            ui.add_space(4.);
            self.grid(ui, pool);
        });
    }
}
pub(super) fn short(m: &Media) -> bool {
    m.kind == "movie" && minutes(&m.raw["runtime"]).is_some_and(|t| (1..120).contains(&t))
}
/// Where the press over the stage began.
const SWIPE: &str = "swipe-stage";
fn swipe(ui: &Ui, area: Rect) -> Option<isize> {
    let id = ui.scope_id().with(SWIPE);
    let (pressed, released, at) = ui.input(|i| {
        (
            i.pointer.primary_pressed(),
            i.pointer.primary_released(),
            i.pointer.interact_pos(),
        )
    });
    if pressed {
        if let Some(pt) = at.filter(|p| area.contains(*p)) {
            ui.data_mut(|d| d.insert_temp(id, pt));
        }
    }
    let turn =
        |delta: Vec2| {
            (delta.x.abs() > 58. && delta.x.abs() > delta.y.abs() * 1.8)
                .then_some(if delta.x < 0. { 1 } else { -1 })
        };
    // A finger's swipe is scrolling to `touch`, which lets egui's press go early; it
    // reports the whole swipe once the finger lifts.
    if let Some((origin, travel)) = crate::touch::swiped(ui.ctx()) {
        ui.data_mut(|d| d.remove_temp::<Pos2>(id));
        return area.contains(origin).then(|| turn(travel)).flatten();
    }
    if released {
        let origin = ui.data_mut(|d| d.remove_temp::<Pos2>(id))?;
        return turn(at? - origin);
    }
    None
}
impl App {
    /// How much is seen of the words that say that the catalogs are on their way: nothing at first,
    /// for as a rule what the last time showed is there before anybody could read them.
    pub(super) fn loading_seen(&self, ctx: &Context) -> f32 {
        const LATE: f32 = 0.4;
        let gone = self.loading_since.elapsed().as_secs_f32();
        let seen = ((gone - LATE) / 0.25).clamp(0., 1.);
        if seen < 1. {
            ctx.request_repaint_after(Duration::from_secs_f32((LATE - gone).max(0.)));
        }
        seen
    }
    /// What stands where the catalogs' titles will: that they are on their way, or that none came.
    fn no_catalogs(&mut self, ui: &mut Ui) {
        if self.loading_since.elapsed() < Duration::from_secs(12) {
            line(ui, tr!("Loading your catalogs…"));
            let size = vec2(ui.available_width().min(420.), 3.);
            let (r, _) = ui.allocate_exact_size(size, Sense::hover());
            ui.painter().rect_filled(r, 2, white(0.08));
            let period = self.loading_since.elapsed().as_secs_f32() * 2.2;
            let fraction = if self.reduce_motion {
                0.
            } else {
                (1. - period.cos()) * 0.39
            };
            let lit = Rect::from_min_size(
                r.min + vec2(r.width() * fraction, 0.),
                vec2(r.width() * 0.22, 3.),
            );
            ui.painter().rect_filled(lit, 2, MIST);
            ui.ctx().request_repaint_after(if self.reduce_motion {
                Duration::from_secs(1)
            } else {
                Duration::ZERO
            });
            return;
        }
        line(
            ui,
            tr!("No titles available. Check your connection or providers."),
        );
        ui.add_space(10.);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.;
            if btn(ui, word!("Try again"), true) {
                self.refresh()
            }
            if btn(ui, word!("Settings"), false) {
                self.go(Page::Settings)
            }
        });
    }
    /// The ways to narrow the picks, as a row of small pills.
    fn filters(&mut self, ui: &mut Ui, channels: &[(Option<usize>, String)]) {
        let chosen = self.channel;
        let mut pick = None;
        shelf_scroll(ui, "filters", |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.;
                for (id, name) in channels {
                    if tab(ui, name, *id == chosen) {
                        pick = Some(*id);
                    }
                }
            });
        });
        if let Some(id) = pick {
            self.choose(id);
        }
    }
    /// What is in progress: 16:9 cards that resume directly on tap, with corner Info and
    /// two-step Trash / Remove actions (matching Flutter's Continue Watching cards).
    fn resume_shelf(&mut self, ui: &mut Ui, items: &[Film]) {
        if items.is_empty() {
            ui.add_space(8.);
            return;
        }
        ui.add_space(14.);
        ui.label(heading(tr!("Continue watching"), head(20.), WHITE));
        ui.add_space(4.);
        let accent = self.accent;
        let size = vec2(312_f32.min(ui.available_width() - 24.), 176.);
        let was_armed = armed(ui.ctx());
        let mut armed = was_armed.clone();
        let mut forget: Option<Film> = None;
        let mut open_detail: Option<Film> = None;
        let mut resume_film: Option<Film> = None;
        let touch_device = cfg!(target_os = "android") || ui.input(|i| i.any_touches());
        shelf_scroll(ui, "continue", |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 18.;
                for f in items {
                    let key = format!("going-{}", f.key());
                    let (outer, resp) =
                        ui.allocate_exact_size(size + vec2(0., 22.), Sense::click());
                    if !ui.is_rect_visible(outer.expand(24.)) {
                        reveal(&resp);
                        continue;
                    }
                    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                    resp.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, tr!("Resume {}", f.title()))
                    });
                    let is_armed = armed.as_deref() == Some(key.as_str());
                    let pointer_in = ui.is_enabled() && ui.rect_contains_pointer(outer);
                    let hot = ui.ctx().animate_bool_with_time(
                        resp.id.with("hot"),
                        resp.hovered() || resp.has_focus() || pointer_in || is_armed,
                        ui.style().animation_time,
                    );
                    let r = Rect::from_min_size(outer.min + vec2(0., 6.), size);
                    let p = ui.painter();
                    let picture = if f.backdrop().is_empty() {
                        &f.poster
                    } else {
                        f.backdrop()
                    };
                    let status = self.known(f);
                    let next = self.next_up(&status).map(|n| n.picture.clone());
                    let next = next.and_then(|n| self.art.get(ui.ctx(), &n, 640));
                    let left = self.left_at(ui.ctx(), &status, 640);
                    let other = || next.or_else(|| self.art.get(ui.ctx(), picture, 640));
                    let other = left.is_none().then(other).flatten().map(|(tex, _)| tex);
                    let ink = C::from_black_alpha((92. + 72. * hot) as u8);
                    let over = left.as_ref().map(|l| &l.picture).or(other.as_ref());
                    art::seat(p, r, 14., (ink, 22, 10), over);
                    if let Some(left) = &left {
                        left.paint(p, r, 14, 0.);
                    } else if let Some(tex) = &other {
                        art::cover(p, r, tex, 14);
                    }
                    // Bottom scrim so the title and play line stay legible.
                    let veil =
                        Rect::from_min_max(pos2(r.left(), r.top() + r.height() * 0.30), r.max);
                    art::gradient(
                        &p.with_clip_rect(r.shrink2(vec2(0., 14.)).intersect(p.clip_rect())),
                        veil,
                        C::from_black_alpha(0),
                        C::from_black_alpha(230),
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
                        C::from_black_alpha(230),
                    );
                    // Another episode, or a film to go back in, has no progress of its own.
                    let going = backend::in_progress(&status);
                    let fraction = if going {
                        backend::progress_fraction(&status) as f32
                    } else {
                        0.
                    };
                    let sub_line = self.goes_on(&status);
                    let name = limited(p, &f.title(), head(19.), WHITE, r.width() - 28., 1);
                    let sub_y = r.bottom() - 18.;
                    let name_y = sub_y - 19. - name.size().y;
                    p.galley(pos2(r.left() + 14., name_y), name, WHITE);
                    // Where it goes on.
                    let sub_g = limited(p, &sub_line, strong(13.), GREY, r.width() - 28., 1);
                    p.galley(
                        pos2(r.left() + 14., sub_y - 7. - sub_g.size().y * 0.5),
                        sub_g,
                        GREY,
                    );
                    if fraction > 0. {
                        let track = Rect::from_min_max(
                            pos2(r.left() + 14., r.bottom() - 9.),
                            pos2(r.right() - 14., r.bottom() - 6.),
                        );
                        p.rect_filled(track, 1.5, white(0.18));
                        let mut lit = track;
                        lit.set_width(track.width() * fraction);
                        p.rect_filled(lit, 1.5, accent);
                    }
                    p.rect_stroke(
                        r,
                        14.,
                        Stroke::new(1.0_f32, edge().lerp_to_gamma(white(0.24), hot)),
                        StrokeKind::Inside,
                    );
                    if resp.has_focus() {
                        ring(p, r, 14.);
                    }

                    // Corner orbs: Info + Trash (or armed red Remove + Keep).
                    let show_corner =
                        is_armed || pointer_in || touch_device || corner_wanted(ui, &resp);
                    if !is_armed && delete_pressed(ui, &resp) {
                        armed = Some(key.clone());
                    }
                    let mut corner_hit = false;
                    if show_corner {
                        let cid = resp.id.with(CORNER);
                        if is_armed {
                            let keep = card_orb(
                                ui,
                                pos2(r.right() - 26., r.top() + 26.),
                                cid.with("keep"),
                                &icons::CLOSE,
                                tr!("Keep"),
                                36.,
                                16.,
                            );
                            let yes = card_danger_pill(
                                ui,
                                r,
                                pos2(r.right() - 50., r.top() + 9.),
                                cid.with("yes"),
                                tr!("Remove"),
                            );
                            if sure(yes) {
                                corner_hit = true;
                                armed = None;
                                forget = Some(f.clone());
                            } else if activate(keep) {
                                corner_hit = true;
                                armed = None;
                            }
                        } else {
                            let trash = card_orb(
                                ui,
                                pos2(r.right() - 26., r.top() + 26.),
                                cid.with("arm"),
                                &icons::TRASH,
                                tr!("Remove from Continue watching"),
                                36.,
                                16.,
                            );
                            let info = card_orb(
                                ui,
                                pos2(r.right() - 68., r.top() + 26.),
                                cid.with("info"),
                                &icons::INFO,
                                tr!("Details"),
                                36.,
                                17.,
                            );
                            if activate(trash) {
                                corner_hit = true;
                                armed = Some(key);
                            } else if activate(info) {
                                corner_hit = true;
                                armed = None;
                                open_detail = Some(f.clone());
                            }
                        }
                    }
                    if !corner_hit && activate(resp) {
                        if is_armed {
                            armed = None;
                        } else {
                            resume_film = Some(status);
                        }
                    }
                }
            });
        });
        rearm(ui.ctx(), was_armed, armed);
        if let Some(f) = forget {
            self.not_going_on(&f);
        } else if let Some(f) = open_detail {
            self.open(f);
        } else if let Some(f) = resume_film {
            self.play(&f, None, false);
        }
    }
}

/// Subtitle line for a Continue Watching card: `"S2 E5 · 23 min left"`, `"23 min left"`, or `"Continue"`.
pub(in crate::app) fn continue_subtitle(m: &Media) -> String {
    let ep = if is_episodic(&m.kind) {
        m.last_video_id.as_deref().and_then(backend::episode_label)
    } else {
        None
    };
    let left = backend::remaining_label(m);
    match (ep, left) {
        (Some(e), Some(l)) => format!("{e} · {l}"),
        (Some(e), None) => e,
        (None, Some(l)) => l,
        (None, None) => tr!("Continue").to_owned(),
    }
}

/// Space the duel keeps under its cards for the Skip / Neither row and the margin.
const DUEL_FOOTER: f32 = 110.;

/// Height of a duel card `cw` wide when `left` pixels remain on screen below the
/// header: the usual 0.9 ratio (300–460), growing to fill a tall window (a
/// portrait tablet) but never past 1.5 times the width.
fn duel_card_height(cw: f32, left: f32) -> f32 {
    let base = (cw * 0.9).clamp(300., 460.);
    base.max(left.min(cw * 1.5))
}

/// Which Picks header popover is open.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum PicksSlot {
    Mood,
    Filters,
}

/// Validate 4-digit From / To year inputs (matching Flutter's `_yearValidationError`).
pub(super) fn year_validation_error(from: &str, to: &str) -> Option<&'static str> {
    let f = from.trim();
    let t = to.trim();
    if !f.is_empty() && (f.len() != 4 || !f.bytes().all(|b| b.is_ascii_digit())) {
        return Some(tr!("Enter 4 digits"));
    }
    if !t.is_empty() && (t.len() != 4 || !t.bytes().all(|b| b.is_ascii_digit())) {
        return Some(tr!("Enter 4 digits"));
    }
    if !f.is_empty() && !t.is_empty() {
        let fi = f.parse::<i32>().ok()?;
        let ti = t.parse::<i32>().ok()?;
        if fi > ti {
            return Some(tr!("From must be ≤ To"));
        }
    }
    None
}

/// Tonight's duel on Picks: two titles side by side, keep the one you would rather watch,
/// plus Mood & Filters popovers, 5-bar lamp meter, leaning tags, and rich Shortlist.
///
/// A film is known here by [`brain::id`]: which add-on's entry stands for it can change from one
/// ranking to the next.
pub(in crate::app) struct Duel {
    /// The two on show. They stay until they are voted on or passed over, however often the pool is
    /// ranked again: a vote must not land on a film that has just appeared.
    shown: Option<[String; 2]>,
    /// The same two, as the programme of this number has them.
    dealt: Option<(u64, (Film, Film))>,
    /// Played tonight from Picks.
    played: HashSet<String>,
    /// Leave the duel for the plain list of picks.
    pub browse: bool,
    /// Passed over for the night: the loser of a vote, or both after Neither.
    seen: HashSet<String>,
    /// Skipped: they come back after every fresh film has been shown.
    later: Vec<String>,
    /// The film that stays after a vote, and how often it has won.
    champion: Option<String>,
    wins: std::collections::HashMap<String, u32>,
    pub shortlist: Films,
    pub votes: u32,
    /// Active filters inside the Filters popover.
    pub kind: Option<String>,
    pub style: Style,
    pub genres: Vec<String>,
    pub from_year: String,
    pub to_year: String,
    /// Active tonight moods: `(label, phrase)`.
    pub moods: Vec<(String, String)>,
    pub mood_input: String,
    slot: Option<PicksSlot>,
    pub arm_night: bool,
    /// Phone `< 700 px` active duel card index (`0` or `1`).
    pub phone_side: usize,
    /// Increments on each vote/skip to rotate the VS medallion.
    pub vote_spin: u32,
}
impl Default for Duel {
    fn default() -> Self {
        Self::new()
    }
}
impl Duel {
    /// Back on an open Mood or Filters sheet: it closes. `false` when none is open.
    pub(super) fn close_sheet(&mut self) -> bool {
        self.slot.take().is_some()
    }
    fn new() -> Self {
        Self {
            shown: None,
            dealt: None,
            played: Default::default(),
            browse: false,
            seen: Default::default(),
            later: vec![],
            champion: None,
            wins: Default::default(),
            shortlist: vec![],
            votes: 0,
            kind: None,
            style: Style::Both,
            genres: vec![],
            from_year: String::new(),
            to_year: String::new(),
            moods: vec![],
            mood_input: String::new(),
            slot: None,
            arm_night: false,
            phone_side: 0,
            vote_spin: 0,
        }
    }
    pub fn parsed_years(&self) -> (Option<i32>, Option<i32>) {
        if year_validation_error(&self.from_year, &self.to_year).is_some() {
            return (None, None);
        }
        let f = self.from_year.trim().parse::<i32>().ok();
        let t = self.to_year.trim().parse::<i32>().ok();
        (f, t)
    }
    pub fn has_active_filters(&self) -> bool {
        self.kind.is_some()
            || self.style != Style::Both
            || !self.genres.is_empty()
            || !self.from_year.trim().is_empty()
            || !self.to_year.trim().is_empty()
    }
    pub fn filter_label(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        match self.kind.as_deref() {
            Some("movie") => parts.push(tr!("Films").into()),
            Some("series") => parts.push(tr!("Series").into()),
            _ => {}
        }
        match self.style {
            Style::Live => parts.push(tr!("Live").into()),
            Style::Animation => parts.push(tr!("Animation").into()),
            Style::Both => {}
        }
        for g in self.genres.iter().take(2) {
            parts.push(say(g).to_owned());
        }
        let f = self.from_year.trim();
        let t = self.to_year.trim();
        if (!f.is_empty() || !t.is_empty()) && year_validation_error(f, t).is_none() {
            parts.push(format!(
                "{}–{}",
                if f.is_empty() { "…" } else { f },
                if t.is_empty() { tr!("now") } else { t }
            ));
        }
        if parts.is_empty() {
            tr!("Filters").into()
        } else {
            parts.join(" · ")
        }
    }
    pub fn clear_filters(&mut self) {
        self.kind = None;
        self.style = Style::Both;
        self.genres.clear();
        self.from_year.clear();
        self.to_year.clear();
    }
    pub fn remove_from_shortlist(&mut self, m: &Film) {
        let id = brain::id(m);
        self.shortlist.retain(|x| brain::id(x) != id);
    }
    /// Drop a disliked title from tonight's duel and shortlist.
    pub fn drop_title(&mut self, m: &Film) {
        let k = brain::id(m);
        self.later.retain(|x| *x != k);
        self.remove_from_shortlist(m);
        if self.champion.as_ref() == Some(&k) {
            self.champion = None;
        }
        self.seen.insert(k);
        self.dealt = None;
    }
    /// Whether playing `m` from Picks says something new tonight.
    pub fn plays(&mut self, m: &Film) -> bool {
        self.played.insert(brain::id(m))
    }
    /// Another pair, as the viewer asked for: by the pool as it is ranked and filtered now.
    pub fn deal(&mut self) {
        (self.shown, self.dealt) = (None, None);
    }
    /// [`Duel::pair`], worked out once for each programme and not on every frame.
    pub fn on_show(&mut self, build: u64, pool: &[Film]) -> Option<(Film, Film)> {
        if let Some((_, pair)) = self.dealt.as_ref().filter(|(of, _)| *of == build) {
            return Some(pair.clone());
        }
        self.dealt = self.pair(pool).map(|pair| (build, pair));
        self.dealt.as_ref().map(|(_, pair)| pair.clone())
    }
    /// The two films on show, or the next two (see [`Duel::next`]); where only one of them is
    /// still there, another stands at its side.
    pub fn pair(&mut self, pool: &[Film]) -> Option<(Film, Film)> {
        let pair = self.next(pool);
        self.shown = pair.as_ref().map(|(a, b)| [a, b].map(|m| brain::id(m)));
        pair
    }
    /// The champion first, then fresh films, then skipped ones; `None` when fewer than two are
    /// left.
    fn next(&self, pool: &[Film]) -> Option<(Film, Film)> {
        let of: Vec<(String, &Film)> = pool.iter().map(|m| (brain::id(m), m)).collect();
        let find = |id: &String| of.iter().find(|(k, _)| k == id && !self.seen.contains(id));
        if let Some([a, b]) = &self.shown {
            match (find(a), find(b)) {
                (Some(a), Some(b)) => return Some((a.1.clone(), b.1.clone())),
                (None, None) => {}
                (left, right) => {
                    let there = left.or(right).map(|(k, _)| k);
                    let other = self.order(&of).find(|(k, _)| Some(k) != there);
                    let side = |m: Option<&(String, &Film)>| Some(m.or(other)?.1.clone());
                    return Some((side(left)?, side(right)?));
                }
            }
        }
        let mut order = self.order(&of);
        Some((order.next()?.1.clone(), order.next()?.1.clone()))
    }
    /// The films still in tonight's duel, by their ids, in the order they come up.
    fn order<'a, 'b>(
        &'a self,
        of: &'a [(String, &'b Film)],
    ) -> impl Iterator<Item = &'a (String, &'b Film)> {
        let champion = move |k: &String| self.champion.as_ref() == Some(k);
        let first = of.iter().filter(move |(k, _)| champion(k));
        let fresh = of
            .iter()
            .filter(move |(k, _)| !self.later.contains(k) && !champion(k));
        let again = self.later.iter().filter(move |k| !champion(k));
        let again = again.filter_map(move |k| of.iter().find(|(id, _)| id == k));
        first
            .chain(fresh)
            .chain(again)
            .filter(|(k, _)| !self.seen.contains(k))
    }
    /// Whether a night with no pair left is one that played out, rather than filters that leave
    /// too little to choose from: the pool has a pair, but every title in it had its turn (or
    /// titles left it since the votes).
    pub fn is_over(&self, pool: &[Film]) -> bool {
        self.next(pool).is_none()
            && (pool.len() >= 2 || (self.votes > 0 && !self.has_active_filters()))
    }
    /// The winner stays and joins the shortlist; the loser is out for tonight.
    pub fn keep(&mut self, winner: &Film, loser: &Film) {
        let (won, lost) = (brain::id(winner), brain::id(loser));
        self.votes += 1;
        self.vote_spin = self.vote_spin.wrapping_add(1);
        self.later.retain(|k| *k != lost);
        self.seen.insert(lost);
        *self.wins.entry(won.clone()).or_default() += 1;
        if !self.shortlist.iter().any(|m| brain::id(m) == won) {
            self.shortlist.push(winner.clone());
        }
        self.champion = Some(won);
        self.phone_side = 0;
        self.deal();
    }
    /// Skip sends both to the back of the line; Neither drops both for the night.
    pub fn pass(&mut self, a: &Film, b: &Film, neither: bool) {
        self.vote_spin = self.vote_spin.wrapping_add(1);
        self.champion = None;
        self.deal();
        for k in [a, b].map(|m| brain::id(m)) {
            self.later.retain(|x| *x != k);
            if neither {
                self.seen.insert(k);
            } else {
                self.later.push(k);
            }
        }
        self.phone_side = 0;
    }
    pub fn wins(&self, m: &Film) -> u32 {
        self.wins.get(&brain::id(m)).copied().unwrap_or(0)
    }
    /// Where the mood `label` stands among tonight's, if it is on (case aside, as the chips).
    pub fn mood_at(&self, label: &str) -> Option<usize> {
        self.moods
            .iter()
            .position(|(l, _)| l.eq_ignore_ascii_case(label))
    }
    /// Tonight's moods that `taste` cannot rank by.
    fn moods_unread(&self, taste: Option<&brain::Brain>) -> Vec<&(String, String)> {
        self.moods
            .iter()
            .filter(|(l, _)| taste.is_none_or(|b| !b.has_mood(l)))
            .collect()
    }
    /// A new night: forget every vote, shortlist and active moods, keeping filters & view choice.
    pub fn reset(&mut self) {
        let browse = self.browse;
        let kind = self.kind.clone();
        let style = self.style;
        let genres = self.genres.clone();
        let from_year = self.from_year.clone();
        let to_year = self.to_year.clone();
        *self = Self {
            browse,
            kind,
            style,
            genres,
            from_year,
            to_year,
            ..Default::default()
        };
    }
}
#[derive(Clone, Copy)]
enum KeyHint {
    Text(&'static str),
    /// A bare trailing icon (e.g. close on an active removable mood chip), not inside a keycap box.
    PlainIcon(&'static icons::Icon),
}
/// Reject greyscale or near-pearl artwork colours so an Accent Keep pill never mimics
/// the solid pearl selected state.
fn vivid_lamp(c: C) -> Option<C> {
    let hi = c.r().max(c.g()).max(c.b()) as f32;
    let lo = c.r().min(c.g()).min(c.b()) as f32;
    let diff = hi - lo;
    let sat = if hi > 0. { diff / hi } else { 0. };
    let chroma = diff / 255.;
    (sat >= 0.20 && chroma >= 0.14).then_some(c)
}
/// Resolve `(room_accent, left_card_lamp, right_card_lamp)` from each card's sampled lamp.
/// Keeps per-film vivid colours (matching Flutter's duel cards), falling back to the
/// partner's vivid lamp and then `crate::light::LAMP` whenever a card is greyscale or nearly grey.
fn resolve_duel_lamps(left: Option<C>, right: Option<C>) -> (C, C, C) {
    let l = left.and_then(vivid_lamp);
    let r = right.and_then(vivid_lamp);
    let room = l.or(r).unwrap_or(crate::light::LAMP);
    (room, l.unwrap_or(room), r.unwrap_or(room))
}
/// Whether keyboard shortcut hints should be shown beside Picks actions:
/// desktop with a keyboard only, never on phone, Android or TV.
fn shows_keyboard_hints(ui: &Ui, wide: bool) -> bool {
    wide && !crate::is_tv() && !cfg!(target_os = "android") && hand(ui.ctx()) != Hand::Touch
}
fn taste_meter_caption(lamps: usize, votes: u32, compact: bool) -> String {
    let n = lamps.min(5);
    if votes == 0 {
        tr!("Taste {n}/5")
    } else {
        let votes = vote_count(votes);
        if compact {
            format!("{n}/5 · {votes}")
        } else {
            tr!("Taste {n}/5 · {votes}")
        }
    }
}
fn vote_count(votes: u32) -> String {
    if votes == 1 {
        tr!("{votes} vote")
    } else {
        tr!("{votes} votes")
    }
}
fn taste_meter_tip(lamps: usize, votes: u32) -> String {
    let n = lamps.min(5);
    if votes == 0 {
        tr!("Tonight\u{2019}s taste meter ({n} of 5): fills as you keep titles so Picks learns your mood.")
    } else {
        let votes = vote_count(votes);
        tr!("Tonight\u{2019}s taste meter ({n} of 5, {votes}): how well Picks knows your mood tonight.")
    }
}
fn pill_metrics(size: Size) -> (f32, f32, f32, f32, f32) {
    match size {
        Size::Small => (38., 14., 14., 13.5, 16.),
        Size::Normal => (48., 20., 20., 16., 18.),
        Size::Big => (56., 24., 30., 18., 22.),
    }
}
fn keycap_width(ui: &Ui, hint: KeyHint) -> f32 {
    match hint {
        KeyHint::Text(s) => (text_width(ui, s, strong(12.)) + 12.).max(22.),
        KeyHint::PlainIcon(_) => 14.,
    }
}
fn pill_with_keycap_width(
    ui: &Ui,
    label: &str,
    has_icon: bool,
    size: Size,
    hint: Option<KeyHint>,
) -> f32 {
    let (_, left, right, type_size, icon_size) = pill_metrics(size);
    let label_w = if label.is_empty() {
        0.
    } else {
        text_width(ui, label, strong(type_size))
    };
    let icon_gap = if has_icon && !label.is_empty() {
        8.
    } else {
        0.
    };
    let icon_w = if has_icon { icon_size } else { 0. };
    let (cap_gap, cap_w, right_pad) = match hint {
        Some(h) => (8., keycap_width(ui, h), (right - 4.).max(10.)),
        None => (0., 0., right),
    };
    left + icon_w + icon_gap + label_w + cap_gap + cap_w + right_pad
}
/// A shared `Pill` with an optional trailing small keycap (icon or key label) matching
/// Flutter's `VeyloPill(..., trailing: Keycap(..., small: true))`.
fn pill_with_keycap(ui: &mut Ui, lamp: C, it: Pill, hint: Option<KeyHint>) -> Response {
    let Some(hint) = hint else {
        return pill(ui, lamp, it);
    };
    let (h, left, base_right, type_size, icon_size) = pill_metrics(it.size);
    let right = (base_right - 4.).max(10.);
    let ink = match it.look {
        Look::Accent => on_lamp(lamp),
        Look::Solid => C::BLACK,
        Look::Danger => C::from_rgb(0xFF, 0xB4, 0xAB),
        Look::Glass => WHITE,
    };
    let text = (!it.label.is_empty()).then(|| {
        ui.painter()
            .layout_no_wrap(it.label.to_owned(), strong(type_size), ink)
    });
    let gap = if it.icon.is_some() && text.is_some() {
        8.
    } else {
        0.
    };
    let cap_w = keycap_width(ui, hint);
    let cap_gap = 8.;
    let inner = it.icon.map_or(0., |_| icon_size)
        + gap
        + text.as_ref().map_or(0., |t| t.size().x)
        + cap_gap
        + cap_w;
    let (r, resp) = ui.allocate_exact_size(
        vec2((left + inner + right).max(it.min_width), h),
        Sense::click(),
    );
    resp.widget_info(|| WidgetInfo::selected(Role::Button, ui.is_enabled(), it.on, it.label));
    if !ui.is_rect_visible(r.expand(40.)) {
        return resp;
    }
    let (hot, scale) = touch(ui, &resp);
    let r = Rect::from_center_size(r.center(), r.size() * scale);
    let radius = r.height() / 2.;
    let dim = if ui.is_enabled() { 1. } else { 0.45 };
    let p = ui.painter();
    match it.look {
        Look::Accent => {
            if ui.is_enabled() {
                shadow(p, r, radius, lamp.gamma_multiply(0.30 + 0.14 * hot), 26, 10);
            }
            p.rect_filled(r, radius, lamp.gamma_multiply(dim));
            rim(p, r, radius, C::TRANSPARENT, white(0.45), 1.);
        }
        Look::Solid => {
            p.rect_filled(r, radius, WHITE.gamma_multiply(dim));
        }
        Look::Glass | Look::Danger => {
            shadow(p, r, radius, C::from_black_alpha(61), 20, 8);
            let fill = if it.look == Look::Danger {
                glass(lamp, 0.).lerp_to_gamma(C::from_rgba_unmultiplied(210, 58, 58, 56), hot)
            } else {
                glass(lamp, hot)
            };
            p.rect_filled(r, radius, fill.gamma_multiply(dim));
            let (line, width) = if it.on {
                (WHITE, 1.5)
            } else {
                (edge().lerp_to_gamma(sheen(), hot), 1.)
            };
            rim(p, r, radius, line, sheen(), width);
        }
    }
    let ink_dim = ink.gamma_multiply(dim);
    let mut x = r.center().x - inner / 2. + (left - right) / 2.;
    if let Some(icon) = it.icon {
        let square = Rect::from_center_size(
            pos2(x + icon_size / 2., r.center().y),
            Vec2::splat(icon_size),
        );
        icons::paint(
            p,
            square,
            icon,
            ink_dim,
            matches!(it.look, Look::Accent | Look::Solid) || it.on,
        );
        x += icon_size + gap;
    }
    if let Some(text) = text {
        let tw = text.size().x;
        p.galley_with_override_text_color(
            pos2(x, r.center().y - text.size().y / 2.),
            text,
            ink_dim,
        );
        x += tw;
    }
    x += cap_gap;
    match hint {
        KeyHint::PlainIcon(ic) => {
            icons::paint(
                p,
                Rect::from_center_size(pos2(x + cap_w / 2., r.center().y), Vec2::splat(14.)),
                ic,
                ink_dim,
                false,
            );
        }
        KeyHint::Text(s) => {
            let cap_r =
                Rect::from_center_size(pos2(x + cap_w / 2., r.center().y), vec2(cap_w, 22.));
            let (cap_fill, cap_stroke) = if ink == C::BLACK {
                (
                    C::from_black_alpha(36),
                    Stroke::new(1.0_f32, C::from_black_alpha(64)),
                )
            } else {
                (white(0.12), Stroke::new(1.0_f32, white(0.22)))
            };
            p.rect_filled(cap_r, 6., cap_fill);
            p.rect_stroke(cap_r, 6., cap_stroke, StrokeKind::Inside);
            let g = p.layout_no_wrap(s.to_owned(), strong(12.), ink_dim);
            p.galley_with_override_text_color(cap_r.center() - g.size() * 0.5, g, ink_dim);
        }
    }
    if resp.has_focus() {
        ring(p, r, radius);
    }
    resp
}
/// A quiet, non-interactive mood tag shared by the header's "Leaning" row and each card's
/// "Feels" row: flat dark translucent rounded-rect with no button border or hover state.
fn mood_tag_width(ui: &Ui, word: &str) -> f32 {
    text_width(ui, say(word), strong(12.5)) + 18.
}
fn mood_tag(ui: &mut Ui, word: &str) {
    let word = say(word);
    let galley =
        ui.painter()
            .layout_no_wrap(word.to_owned(), strong(12.5), WHITE.gamma_multiply(0.88));
    let (r, resp) = ui.allocate_exact_size(vec2(galley.size().x + 18., 24.), Sense::hover());
    resp.widget_info(|| WidgetInfo::labeled(Role::Label, true, word));
    if ui.is_rect_visible(r) {
        let p = ui.painter();
        p.rect_filled(r, 7., white(0.09));
        p.galley(
            pos2(r.left() + 9., r.center().y - galley.size().y * 0.5),
            galley,
            WHITE.gamma_multiply(0.88),
        );
    }
}
fn chip_width(ui: &Ui, has_icon: bool, text: &str) -> f32 {
    let mark = if has_icon { 16. + 6. } else { 0. };
    12. + mark + text_width(ui, text, strong(14.)) + 12.
}
fn scores_pill_width(
    ui: &Ui,
    imdb: Option<&str>,
    tomato: Option<u8>,
    meta: Option<u8>,
) -> Option<f32> {
    let mut parts: Vec<f32> = Vec::new();
    if let Some(v) = imdb.map(str::trim).filter(|v| v.parse::<f32>().is_ok()) {
        // imdb.png is 120x60 -> aspect 2.0 -> 15 * 2.0 + 6 = 36
        parts.push(36. + text_width(ui, v, strong(14.)));
    }
    if let Some(v) = tomato {
        // rotten-tomatoes-fresh.png is 59x60, rotten is 63x60
        let mark = if v >= 60 {
            15. * 59. / 60.
        } else {
            15. * 63. / 60.
        };
        parts.push(mark + 6. + text_width(ui, &format!("{v}%"), strong(14.)));
    }
    if let Some(v) = meta {
        // metacritic.png is 60x60 -> aspect 1.0 -> 15 + 6 = 21
        parts.push(21. + text_width(ui, &v.to_string(), strong(14.)));
    }
    if parts.is_empty() {
        return None;
    }
    Some(26. + parts.iter().sum::<f32>() + 23. * (parts.len() - 1) as f32)
}
/// Choose up to two genres that fit inside `max_w`; fall back to the first genre if two
/// would overflow a narrow card.
fn fit_genres_label(ui: &Ui, genres: &[String], max_w: f32) -> Option<String> {
    if genres.is_empty() {
        return None;
    }
    let two = genres
        .iter()
        .take(2)
        .map(|g| say(g))
        .collect::<Vec<_>>()
        .join(", ");
    if chip_width(ui, true, &two) <= max_w || genres.len() == 1 {
        Some(two)
    } else {
        Some(say(&genres[0]).to_owned())
    }
}
/// The buttons at the foot of a popover, from the right: one row, not the height that is left.
fn popover_foot(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let row = vec2(ui.available_width(), 38.);
    ui.allocate_ui_with_layout(row, Layout::right_to_left(Align::Center), add);
}
/// Empty Shortlist card sized identically in height (`60 px`) to filled `shortlist_card`
/// entries so the page never jumps when the first title is kept.
fn shortlist_empty_card(ui: &mut Ui, lamp: C) {
    let avail = ui.available_width();
    let title = tr!("No picks kept yet");
    let sub = tr!("Titles you keep land here, best first.");
    let text_w =
        text_width(ui, title, strong(14.)).max(text_width(ui, sub, FontId::proportional(12.5)));
    let card_w = (6. + 48. + 12. + text_w + 18.)
        .min(avail)
        .max(220.0_f32.min(avail));
    let (r, resp) = ui.allocate_exact_size(vec2(card_w, 60.), Sense::hover());
    resp.widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("{title}. {sub}")));
    if !ui.is_rect_visible(r) {
        return;
    }
    let p = ui.painter();
    p.rect_filled(r, 16., mix(lamp, (24, 25, 30, 0.72), 0.06));
    rim(p, r, 16., edge(), white(0.14), 1.);
    // Left 48x48 rounded trophy slot mirroring the filled card's thumbnail height.
    let badge = Rect::from_min_size(pos2(r.left() + 6., r.top() + 6.), vec2(48., 48.));
    p.rect_filled(badge, 10., white(0.06));
    p.rect_stroke(
        badge,
        10.,
        Stroke::new(1.0_f32, white(0.10)),
        StrokeKind::Inside,
    );
    icons::paint(
        p,
        Rect::from_center_size(badge.center(), Vec2::splat(20.)),
        &icons::TROPHY,
        AMBER,
        false,
    );
    let tx = badge.right() + 12.;
    let max_tw = (r.right() - 14. - tx).max(60.);
    let g_title = one(p, title, strong(14.), WHITE, max_tw);
    let g_sub = one(p, sub, FontId::proportional(12.5), GREY, max_tw);
    let block_h = g_title.size().y + 2. + g_sub.size().y;
    let ty = r.center().y - block_h * 0.5;
    let title_h = g_title.size().y;
    p.galley(pos2(tx, ty), g_title, WHITE);
    p.galley(pos2(tx, ty + title_h + 2.), g_sub, GREY);
}
#[derive(Clone, Copy, PartialEq, Debug)]
enum Verdict {
    Keep,
    Play,
    Details,
    Trailer,
    Save,
    Like,
    Dislike,
}
fn card_director(art: Option<&backend::Artwork>) -> Option<String> {
    let crew = &art?.crew;
    for (role, people) in crew {
        if role.starts_with("Directed") || role.starts_with("Created") {
            if let Some(p) = people.first().filter(|p| !p.name.trim().is_empty()) {
                return Some(p.name.clone());
            }
        }
    }
    None
}
fn card_trailers(art: Option<&backend::Artwork>) -> Vec<TrailerClip> {
    let Some(a) = art else { return vec![] };
    let mut clips = Vec::new();
    let mut seen = HashSet::new();
    for v in &a.videos {
        if let Some(id) = crate::youtube::extract_id(&v.youtube) {
            if seen.insert(id.clone()) {
                let kind = if v.kind.is_empty() {
                    "Trailer"
                } else {
                    v.kind.as_str()
                };
                let name = if v.name.is_empty() {
                    kind
                } else {
                    v.name.as_str()
                };
                clips.push(TrailerClip {
                    id,
                    name: name.to_owned(),
                    kind: kind.to_owned(),
                });
            }
        }
    }
    for t in &a.trailers {
        if let Some(id) = crate::youtube::extract_id(t) {
            if seen.insert(id.clone()) {
                clips.push(TrailerClip {
                    id,
                    name: "Trailer".into(),
                    kind: "Trailer".into(),
                });
            }
        }
    }
    clips
}
fn why_text(why: brain::Why) -> String {
    match why {
        brain::Why::Kept(name) => tr!("Like {name}, which you kept"),
        brain::Why::Liked(name) => tr!("Close to {name}, which you liked"),
        brain::Why::Mood(mood) => {
            let mood = say(&mood);
            tr!("Fits tonight\u{2019}s {mood} mood")
        }
        brain::Why::Explore => tr!("Something different to test the water").into(),
        brain::Why::Fits => tr!("Fits your taste tonight").into(),
    }
}
/// What the duel shows of the taste, worked out when something changes it and not on every
/// frame: a card's words alone compare the title with everything liked.
#[derive(Default)]
pub(in crate::app) struct Reading {
    /// What it was made from: the programme (built anew whenever the taste or the pool changes),
    /// the votes and skips, and the size of the shortlist.
    of: Option<(u64, u32, usize)>,
    /// How many of the five taste lamps are lit.
    lamps: usize,
    leaning: Vec<String>,
    /// The typical title of the pool, which a match is measured against.
    reference: Vec<f64>,
    /// Each title's match in percent, and what a card says it feels like and why it is there.
    matches: std::collections::HashMap<String, u32>,
    words: std::collections::HashMap<String, (Vec<String>, String)>,
    #[cfg(test)]
    made: usize,
}
impl Reading {
    fn refresh(&mut self, build: u64, taste: Option<&brain::Brain>, duel: &Duel, pool: &[Film]) {
        let of = Some((build, duel.vote_spin, duel.shortlist.len()));
        if self.of == of {
            return;
        }
        self.of = of;
        self.matches.clear();
        self.words.clear();
        #[cfg(test)]
        {
            self.made += 1;
        }
        let typical = &pool[..pool.len().min(80)];
        self.reference = taste.map(|b| b.reference(typical)).unwrap_or_default();
        self.lamps = if let Some(b) = taste {
            let learned = (b.learning(typical, &self.reference) * 5.0).round() as usize;
            learned.max(duel.votes as usize).min(5)
        } else {
            (duel.votes as usize).min(5)
        };
        self.leaning = taste
            .map(|b| b.leaning().into_iter().map(|(l, _)| l).collect())
            .unwrap_or_default();
        if self.leaning.is_empty() && !duel.shortlist.is_empty() {
            let mut gcounts: std::collections::HashMap<String, usize> = Default::default();
            for m in &duel.shortlist {
                for g in crate::picks_rules::genre_choices(m) {
                    *gcounts.entry(g).or_default() += 1;
                }
            }
            let mut gvec: Vec<(String, usize)> = gcounts.into_iter().collect();
            gvec.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            self.leaning = gvec.into_iter().take(2).map(|(g, _)| g).collect();
        }
    }
    fn match_pct(&mut self, taste: Option<&brain::Brain>, duel: &Duel, m: &Film) -> u32 {
        if let Some(pct) = self.matches.get(&m.key()) {
            return *pct;
        }
        #[cfg(test)]
        {
            self.made += 1;
        }
        let pct = match taste.filter(|_| !self.reference.is_empty()) {
            Some(b) => {
                let p = b.match_of(m, &self.reference);
                (p * 100.0).round().clamp(52.0, 99.0) as u32
            }
            None => (72 + (duel.wins(m) * 5).min(24)).min(98),
        };
        self.matches.insert(m.key(), pct);
        pct
    }
    /// What the title feels like, and why it is on a card.
    fn words(
        &mut self,
        taste: Option<&brain::Brain>,
        duel: &Duel,
        m: &Film,
    ) -> (Vec<String>, String) {
        if let Some(words) = self.words.get(&m.key()) {
            return words.clone();
        }
        #[cfg(test)]
        {
            self.made += 1;
        }
        let mut feels = taste.map(|b| b.feels(m)).unwrap_or_default();
        if feels.is_empty() {
            feels = crate::picks_rules::genre_choices(m)
                .into_iter()
                .take(2)
                .collect();
        }
        let why = if let Some(w) = taste.and_then(|b| b.why(m, &duel.shortlist)) {
            why_text(w)
        } else if !m.reason.is_empty() && !m.reason.contains("cached catalogs") {
            crate::lang::reason(&m.reason)
        } else {
            tr!("Selected for you").into()
        };
        self.words.insert(m.key(), (feels.clone(), why.clone()));
        (feels, why)
    }
}
impl App {
    fn toggle_picks_mood(&mut self, label: String, phrase: String) {
        let at = self.duel.mood_at(&label);
        match at {
            Some(i) => drop(self.duel.moods.remove(i)),
            None => self.duel.moods.push((label.clone(), phrase)),
        }
        // The films for that mood, not the pair it found.
        self.duel.deal();
        self.teach(brain::Lesson::Mood(label, at.is_none()));
    }
    fn clear_picks_moods(&mut self) {
        let moods = std::mem::take(&mut self.duel.moods);
        self.duel.deal();
        if let Some(b) = self.brain.as_mut() {
            for ev in b.clear_moods() {
                brain::persist(b, &ev);
            }
        } else {
            for (label, _) in moods {
                self.teach(brain::Lesson::Mood(label, false));
            }
        }
        self.programme = None;
    }
    pub(super) fn start_new_night(&mut self) {
        self.picks_session = brain::new_night();
        if let Some(b) = self.brain.as_mut() {
            b.set_session(self.picks_session);
        }
        self.duel.reset();
        self.programme = None;
    }
    fn picks_header(
        &mut self,
        ui: &mut Ui,
        lamps: usize,
        leaning: &[String],
        compact: bool,
    ) -> Rect {
        let lamp = self.accent;
        let votes = self.duel.votes;
        let saved_only = self.picks_saved_only;
        let moods = self.duel.moods.clone();
        let night_has_state = votes > 0 || !moods.is_empty() || !self.duel.shortlist.is_empty();
        let filter_label = self.duel.filter_label();
        let has_filters = self.duel.has_active_filters();
        let slot = self.duel.slot;
        let mut toggle_mood_off: Option<String> = None;
        let mut clear_saved = false;
        let mut next_slot = slot;
        let mut do_new_night = false;

        let wide_hdr = ui.available_width() >= 920.;
        let draw_heading = |ui: &mut Ui, toggle_mood_off: &mut Option<String>| {
            let very_narrow = ui.available_width() < 350.;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(if very_narrow { 8. } else { 12. }, 4.);
                ui.label(heading(tr!("Tonight"), display(32.), WHITE));
                // 5-bar lamp taste-learning meter with caption, tooltip and accessibility label.
                let bar_w = if very_narrow { 14. } else { 18. };
                let bar_gap = if very_narrow { 3. } else { 4. };
                let (meter, meter_resp) =
                    ui.allocate_exact_size(vec2(5. * bar_w + 4. * bar_gap, 18.), Sense::hover());
                let meter_tip = taste_meter_tip(lamps, votes);
                meter_resp.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::ProgressIndicator,
                        true,
                        tr!("Tonight\u{2019}s taste meter: {} of 5", lamps.min(5)),
                    )
                });
                let p = ui.painter();
                for i in 0..5 {
                    let bar = Rect::from_min_size(
                        pos2(
                            meter.left() + i as f32 * (bar_w + bar_gap),
                            meter.center().y - 3.,
                        ),
                        vec2(bar_w, 6.),
                    );
                    p.rect_filled(bar, 3., if i < lamps { lamp } else { white(0.14) });
                }
                orb_tip(ui, &meter_resp, meter, &meter_tip);
                let caption = taste_meter_caption(lamps, votes, compact);
                let cap_resp = ui.add(
                    Label::new(RichText::new(caption).font(strong(13.5)).color(GREY))
                        .wrap_mode(TextWrapMode::Extend),
                );
                orb_tip(ui, &cap_resp, cap_resp.rect, &meter_tip);
            });
            ui.add_space(6.);
            let hint = if votes == 0 {
                tr!("Keep the one you\u{2019}d rather watch. Picks learns as you go.")
            } else {
                tr!("Getting to know tonight\u{2026}")
            };
            let hint = RichText::new(hint).size(14.).color(GREY);
            // Alone, the hint wraps on a narrow phone; in the row it would run off the screen.
            if leaning.is_empty() && moods.is_empty() {
                ui.label(hint);
                return;
            }
            shelf_scroll(ui, "picks-leaning-row", |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.;
                    if !leaning.is_empty() {
                        ui.label(RichText::new(tr!("Leaning")).size(13.5).color(GREY));
                        for tag_word in leaning {
                            mood_tag(ui, tag_word);
                        }
                    } else {
                        ui.label(hint);
                    }
                    for (label, _) in &moods {
                        let p_chip = Pill::new(say(label))
                            .icon(&icons::SPARKLES)
                            .size(Size::Small)
                            .look(Look::Solid);
                        if activate(
                            pill_with_keycap(
                                ui,
                                lamp,
                                p_chip,
                                Some(KeyHint::PlainIcon(&icons::CLOSE)),
                            )
                            .tip(tr!("Tap to remove mood")),
                        ) {
                            *toggle_mood_off = Some(label.clone());
                        }
                    }
                });
            });
        };

        let size = if compact { Size::Small } else { Size::Normal };
        let arm_night = self.duel.arm_night;
        let mut next_arm = arm_night;
        let draw_pills = |ui: &mut Ui,
                          clear_saved: &mut bool,
                          next_slot: &mut Option<PicksSlot>,
                          next_arm: &mut bool,
                          do_new_night: &mut bool| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8., 6.);
                if saved_only {
                    let s = Pill::new(tr!("Saved only"))
                        .icon(&icons::BOOKMARK)
                        .size(size)
                        .on(true);
                    if activate(pill(ui, lamp, s)) {
                        *clear_saved = true;
                    }
                }
                let mood_on = slot == Some(PicksSlot::Mood) || !moods.is_empty();
                let mood_p = Pill::new(tr!("Mood"))
                    .icon(&icons::SPARKLES)
                    .size(size)
                    .on(mood_on);
                if activate(pill(ui, lamp, mood_p)) {
                    *next_arm = false;
                    *next_slot = if slot == Some(PicksSlot::Mood) {
                        None
                    } else {
                        Some(PicksSlot::Mood)
                    };
                }
                let flabel = if compact {
                    tr!("Filters")
                } else {
                    filter_label.as_str()
                };
                let flt_on = slot == Some(PicksSlot::Filters) || has_filters;
                let flt_p = Pill::new(flabel)
                    .icon(&icons::SLIDERS)
                    .size(size)
                    .on(flt_on);
                if activate(pill(ui, lamp, flt_p)) {
                    *next_arm = false;
                    *next_slot = if slot == Some(PicksSlot::Filters) {
                        None
                    } else {
                        Some(PicksSlot::Filters)
                    };
                }
                if *next_arm {
                    let reset = Pill::new(tr!("Reset tonight"))
                        .icon(&icons::MOON)
                        .size(size)
                        .look(Look::Danger);
                    if activate(pill(ui, lamp, reset)) {
                        *next_arm = false;
                        *next_slot = None;
                        *do_new_night = true;
                    }
                    let cancel = orb(
                        ui,
                        MIST,
                        &icons::CLOSE,
                        tr!("Keep tonight"),
                        Orb {
                            size: if compact { 36. } else { 42. },
                            ..Default::default()
                        },
                    );
                    if activate(cancel) {
                        *next_arm = false;
                    }
                } else {
                    let night = Pill::new(tr!("New night")).icon(&icons::MOON).size(size);
                    if activate(pill(ui, lamp, night)) {
                        if !night_has_state {
                            *do_new_night = true;
                        } else {
                            *next_slot = None;
                            *next_arm = true;
                        }
                    }
                }
            });
        };

        let hdr_resp = if wide_hdr {
            ui.horizontal(|ui| {
                let left_w = (ui.available_width() - 360.).max(260.);
                ui.allocate_ui_with_layout(vec2(left_w, 0.), Layout::top_down(Align::Min), |ui| {
                    draw_heading(ui, &mut toggle_mood_off);
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    draw_pills(
                        ui,
                        &mut clear_saved,
                        &mut next_slot,
                        &mut next_arm,
                        &mut do_new_night,
                    );
                });
            })
            .response
        } else {
            ui.vertical(|ui| {
                draw_heading(ui, &mut toggle_mood_off);
                ui.add_space(8.);
                draw_pills(
                    ui,
                    &mut clear_saved,
                    &mut next_slot,
                    &mut next_arm,
                    &mut do_new_night,
                );
            })
            .response
        };

        self.duel.slot = next_slot;
        self.duel.arm_night = next_arm;
        if let Some(lbl) = toggle_mood_off {
            self.toggle_picks_mood(lbl, String::new());
        }
        if clear_saved {
            self.picks_saved_only = false;
            self.duel.deal();
            self.programme = None;
        }
        if do_new_night {
            self.start_new_night();
        }
        hdr_resp.rect
    }
    fn picks_popovers(&mut self, ctx: &Context, anchor_bottom: f32, available_genres: &[String]) {
        let Some(slot) = self.duel.slot else { return };
        let mut screen = ctx.content_rect();
        // (Above the keyboard: a mood can be typed in it.)
        screen.max.y -= system_insets(ctx).keyboard;
        let lamp = self.accent;
        let mut close = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        let mut toggle_mood: Option<(String, String)> = None;
        let mut clear_moods = false;
        let mut filters_changed = false;
        let mut toggle_hide_watched = false;
        let mut toggle_saved_only = false;

        egui::Area::new(Id::unique("picks-popover"))
            .order(Order::Foreground)
            .fixed_pos(screen.min)
            .constrain(false)
            .show(ctx, |ui| {
                ui.set_clip_rect(screen);
                let scrim = ui.interact(screen, Id::unique("picks-pop-scrim"), Sense::click());
                let w = (screen.width() - 32.).min(580.);
                let top = (anchor_bottom + 8.).min(screen.bottom() - 260.).max(72.);
                // As tall as what it held on the frame before, up to the room there is.
                let max_h = (screen.bottom() - top - 18.).clamp(220., 520.);
                let tall_id = Id::unique(("picks-popover-tall", slot == PicksSlot::Mood));
                let tall = ui.data(|d| d.get_temp::<f32>(tall_id));
                let max_h = tall.map_or(max_h, |h| (h + 36.).min(max_h));
                let right_x = (screen.right() - 24.).max(screen.left() + w + 16.);
                let card = Rect::from_min_max(pos2(right_x - w, top), pos2(right_x, top + max_h));
                if scrim.clicked()
                    && ui.input(|i| {
                        i.pointer
                            .interact_pos()
                            .is_some_and(|p| !card.contains(p))
                    })
                {
                    close = true;
                }
                let _ = ui.interact(card, Id::unique("picks-pop-hit"), Sense::click());
                let p = ui.painter();
                shadow(p, card, 22., C::from_black_alpha(150), 32, 12);
                p.rect_filled(card, 22., C::from_rgba_unmultiplied(18, 19, 24, 248));
                rim(p, card, 22., edge(), sheen(), 1.);

                let mut inner = ui.new_child(UiBuilder::new().max_rect(card.shrink(18.)));
                let held = ScrollArea::vertical()
                    .id_salt("picks-popover-scroll")
                    .auto_shrink([false, false])
                    .show(&mut inner, |ui| {
                        ui.spacing_mut().item_spacing.y = 12.;
                        match slot {
                            PicksSlot::Mood => {
                                ui.add(
                                    Label::new(
                                        RichText::new(tr!("Pick a mood or describe one. Picks leans toward it all night; tap again to drop it."))
                                            .size(13.5)
                                            .color(GREY),
                                    )
                                    .wrap(),
                                );
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = vec2(6., 6.);
                                    for &(label, phrase) in &brain::MOODS {
                                        let on = self
                                            .duel
                                            .moods
                                            .iter()
                                            .any(|(l, _)| l.eq_ignore_ascii_case(label));
                                        if tab(ui, say(label), on) {
                                            toggle_mood = Some((label.to_owned(), phrase.to_owned()));
                                        }
                                    }
                                });
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 8.;
                                    let add_w = pill_width(ui, tr!("Add"), true, Size::Small);
                                    let fw = (ui.available_width() - add_w - 10.).max(140.);
                                    let (fresp, _) = field(
                                        ui,
                                        Id::unique("picks-mood-input"),
                                        &mut self.duel.mood_input,
                                        tr!("Describe a mood: \u{201c}old friends on a road trip\u{201d}"),
                                        false,
                                        fw,
                                        None,
                                        None,
                                    );
                                    let ready = !self.duel.mood_input.trim().is_empty();
                                    let add_btn = Pill::new(tr!("Add"))
                                        .icon(&icons::SPARKLES)
                                        .size(Size::Small)
                                        .look(Look::Accent);
                                    let hit = ui
                                        .add_enabled_ui(ready, |ui| activate(pill(ui, lamp, add_btn)))
                                        .inner;
                                    let enter =
                                        fresp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                                    if (hit || enter) && ready {
                                        let text = std::mem::take(&mut self.duel.mood_input)
                                            .trim()
                                            .to_owned();
                                        toggle_mood = Some((text.clone(), text));
                                    }
                                });
                                popover_foot(ui, |ui| {
                                    ui.spacing_mut().item_spacing.x = 8.;
                                    if activate(pill(
                                        ui,
                                        lamp,
                                        Pill::new(tr!("Done"))
                                            .icon(&icons::CHECK)
                                            .size(Size::Small)
                                            .look(Look::Accent),
                                    )) {
                                        close = true;
                                    }
                                    if !self.duel.moods.is_empty()
                                        && activate(pill(
                                            ui,
                                            MIST,
                                            Pill::new(tr!("Clear moods"))
                                                .icon(&icons::UNDO)
                                                .size(Size::Small),
                                        ))
                                    {
                                        clear_moods = true;
                                    }
                                });
                            }
                            PicksSlot::Filters => {
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = vec2(8., 8.);
                                    let kind_idx = match self.duel.kind.as_deref() {
                                        Some("movie") => 1,
                                        Some("series") => 2,
                                        _ => 0,
                                    };
                                    if let Some(i) = segmented(
                                        ui,
                                        "picks-kind",
                                        &[word!("All"), word!("Films"), word!("Series")],
                                        kind_idx,
                                        true,
                                    ) {
                                        self.duel.kind = match i {
                                            1 => Some("movie".into()),
                                            2 => Some("series".into()),
                                            _ => None,
                                        };
                                        filters_changed = true;
                                    }
                                    let style_idx = match self.duel.style {
                                        Style::Both => 0,
                                        Style::Live => 1,
                                        Style::Animation => 2,
                                    };
                                    if let Some(i) = segmented(
                                        ui,
                                        "picks-style",
                                        &[word!("Both"), word!("Live"), word!("Animation")],
                                        style_idx,
                                        true,
                                    ) {
                                        self.duel.style = match i {
                                            1 => Style::Live,
                                            2 => Style::Animation,
                                            _ => Style::Both,
                                        };
                                        filters_changed = true;
                                    }
                                    let hw = Pill::new(tr!("Hide watched"))
                                        .icon(&icons::EYE_OFF)
                                        .size(Size::Small)
                                        .on(backend::shared_settings().picks_hide_watched);
                                    if activate(pill(ui, lamp, hw)) {
                                        toggle_hide_watched = true;
                                    }
                                    let so = Pill::new(tr!("Saved only"))
                                        .icon(&icons::BOOKMARK)
                                        .size(Size::Small)
                                        .on(self.picks_saved_only);
                                    if activate(pill(ui, lamp, so)) {
                                        toggle_saved_only = true;
                                    }
                                });
                                // Years From – To row with 4-digit validation.
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = vec2(8., 6.);
                                    ui.label(RichText::new(tr!("Years")).font(strong(13.5)).color(GREY));
                                    let prev_f = self.duel.from_year.clone();
                                    let prev_t = self.duel.to_year.clone();
                                    let _ = field(
                                        ui,
                                        Id::unique("picks-year-from"),
                                        &mut self.duel.from_year,
                                        tr!("From"),
                                        false,
                                        84.,
                                        None,
                                        None,
                                    );
                                    self.duel.from_year.retain(|c| c.is_ascii_digit());
                                    self.duel.from_year.truncate(4);
                                    ui.label(RichText::new("–").font(strong(15.)).color(GREY));
                                    let _ = field(
                                        ui,
                                        Id::unique("picks-year-to"),
                                        &mut self.duel.to_year,
                                        tr!("To"),
                                        false,
                                        84.,
                                        None,
                                        None,
                                    );
                                    self.duel.to_year.retain(|c| c.is_ascii_digit());
                                    self.duel.to_year.truncate(4);
                                    if self.duel.from_year != prev_f || self.duel.to_year != prev_t {
                                        filters_changed = true;
                                    }
                                    if let Some(err) =
                                        year_validation_error(&self.duel.from_year, &self.duel.to_year)
                                    {
                                        ui.label(RichText::new(err).font(strong(12.5)).color(AMBER));
                                    } else if !self.duel.from_year.is_empty()
                                        || !self.duel.to_year.is_empty()
                                    {
                                        let clr = orb(
                                            ui,
                                            MIST,
                                            &icons::CLOSE,
                                            tr!("Clear years"),
                                            Orb { size: 32., bare: true, ..Default::default() },
                                        );
                                        if activate(clr) {
                                            self.duel.from_year.clear();
                                            self.duel.to_year.clear();
                                            filters_changed = true;
                                        }
                                    }
                                });
                                // Multi-genre chips.
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = vec2(6., 6.);
                                    if tab(ui, tr!("Any genre"), self.duel.genres.is_empty()) {
                                        self.duel.genres.clear();
                                        filters_changed = true;
                                    }
                                    for g in available_genres {
                                        let on = self.duel.genres.contains(g);
                                        if tab(ui, say(g), on) {
                                            if let Some(pos) =
                                                self.duel.genres.iter().position(|x| x == g)
                                            {
                                                self.duel.genres.remove(pos);
                                            } else {
                                                self.duel.genres.push(g.clone());
                                            }
                                            filters_changed = true;
                                        }
                                    }
                                });
                                popover_foot(ui, |ui| {
                                    ui.spacing_mut().item_spacing.x = 8.;
                                    if activate(pill(
                                        ui,
                                        lamp,
                                        Pill::new(tr!("Done"))
                                            .icon(&icons::CHECK)
                                            .size(Size::Small)
                                            .look(Look::Accent),
                                    )) {
                                        close = true;
                                    }
                                    if (self.duel.has_active_filters() || self.picks_saved_only)
                                        && activate(pill(
                                            ui,
                                            MIST,
                                            Pill::new(tr!("Clear filters"))
                                                .icon(&icons::UNDO)
                                                .size(Size::Small),
                                        ))
                                    {
                                        self.duel.clear_filters();
                                        self.picks_saved_only = false;
                                        filters_changed = true;
                                    }
                                });
                            }
                        }
                    });
                let h = held.content_size.y.ceil();
                if tall != Some(h) {
                    ui.data_mut(|d| d.insert_temp(tall_id, h));
                    ui.ctx().request_discard("the Picks popover was measured");
                }
            });

        if close {
            self.duel.slot = None;
        }
        if let Some((l, p)) = toggle_mood {
            self.toggle_picks_mood(l, p);
        }
        if clear_moods {
            self.clear_picks_moods();
        }
        if toggle_hide_watched {
            backend::update_settings(|s| s.picks_hide_watched = !s.picks_hide_watched);
            filters_changed = true;
        }
        if toggle_saved_only {
            self.picks_saved_only = !self.picks_saved_only;
            filters_changed = true;
        }
        if filters_changed {
            self.duel.deal();
            self.programme = None;
        }
    }
    fn duel_empty_view(&mut self, ui: &mut Ui, pool: &[Film], available_genres: &[String]) {
        self.accent = MIST;
        let (lamps, leaning) = (self.reading.lamps, self.reading.leaning.clone());
        let over = self.duel.is_over(pool);
        let mut hdr_bottom = 140.;
        inset(ui, |ui| {
            let compact = ui.available_width() < 700.;
            ui.add_space(if compact { 72. } else { 96. });
            hdr_bottom = self.picks_header(ui, lamps, &leaning, compact).bottom();
            ui.add_space(48.);
            ui.vertical_centered(|ui| {
                let (says, more, act) = if over {
                    (
                        tr!("That is tonight\u{2019}s duel"),
                        tr!("Every title here had its turn. Start a new night for fresh pairs."),
                        Pill::new(tr!("New night")).icon(&icons::MOON),
                    )
                } else {
                    (
                        tr!("Nothing matches these filters"),
                        tr!("Loosen a filter or clear tonight\u{2019}s moods to see fresh pairs."),
                        Pill::new(tr!("Clear filters")).icon(&icons::UNDO),
                    )
                };
                ui.label(heading(says, head(22.), WHITE));
                ui.add_space(8.);
                line(ui, more);
                ui.add_space(16.);
                let clear_resp = pill(ui, MIST, act.look(Look::Accent));
                if ui
                    .ctx()
                    .data_mut(|d| d.remove_temp::<bool>(Id::unique(SEED)))
                    .unwrap_or(false)
                {
                    clear_resp.request_focus();
                }
                if activate(clear_resp) {
                    if over {
                        self.start_new_night();
                    } else {
                        self.duel.clear_filters();
                        self.picks_saved_only = false;
                        self.clear_picks_moods();
                    }
                }
            });
            if !self.duel.shortlist.is_empty() {
                ui.add_space(28.);
                self.duel_shortlist(ui);
                ui.add_space(20.);
            }
        });
        self.picks_popovers(ui.ctx(), hdr_bottom, available_genres);
    }
    fn duel_view(&mut self, ui: &mut Ui, pair: (Film, Film), available_genres: &[String]) {
        let (a, b) = pair;
        self.selection = None;
        // Tint the room and each card from the backdrops (left, else right, else default lamp),
        // rejecting grey/near-pearl artwork lamps so Keep never looks like the pearl selected state.
        let sample_scene = |this: &mut Self, m: &Film| {
            let bg = this
                .extra(m)
                .and_then(|ex| ex.backdrop.clone())
                .unwrap_or_else(|| m.backdrop().to_owned());
            this.art
                .get(ui.ctx(), &bg, 900)
                .or_else(|| this.art.get(ui.ctx(), &m.poster, 440))
                .map(|(tex, _)| this.art.scene(&tex))
        };
        let a_scene = sample_scene(self, &a);
        let b_scene = sample_scene(self, &b);
        let (room_lamp, left_lamp, right_lamp) =
            resolve_duel_lamps(a_scene.and_then(|s| s.lamp), b_scene.and_then(|s| s.lamp));
        self.accent = room_lamp;
        if let Some(scene) = a_scene.or(b_scene) {
            self.wash = Some((scene.wash, 0.72));
        }

        let (lamps, leaning) = (self.reading.lamps, self.reading.leaning.clone());
        let mut verdict: Option<(usize, Verdict)> = None;
        let mut pass: Option<bool> = None;
        let mut hdr_bottom = 140.;

        inset(ui, |ui| {
            let w = ui.available_width();
            let wide = w >= 700.;
            ui.add_space(if wide { 96. } else { 72. });
            hdr_bottom = self.picks_header(ui, lamps, &leaning, !wide).bottom();
            ui.add_space(14.);

            if wide {
                let vs_w = 52.;
                let gap = 14.;
                let cw = ((w - vs_w - gap * 2.) / 2.).max(240.);
                // Reserve room for the action row, Shortlist heading + 60px card, item spacing, and bottom margin.
                let footer = DUEL_FOOTER + 130.;
                let left = ui.clip_rect().bottom() - ui.cursor().top() - footer;
                let ch = if left < 460. {
                    left.max(380.)
                } else {
                    duel_card_height(cw, left)
                };
                ui.push_id("duel-cards", |ui| {
                    let (row, _) = ui.allocate_exact_size(vec2(w, ch), Sense::hover());
                    let first = Rect::from_min_size(row.min, vec2(cw, ch));
                    let vs_rect = Rect::from_center_size(row.center(), Vec2::splat(vs_w));
                    let second =
                        Rect::from_min_size(pos2(row.right() - cw, row.top()), vec2(cw, ch));

                    if let Some(v) = self.duel_card(ui, 0, first, &a, left_lamp, false) {
                        verdict = Some((0, v));
                    }
                    // VS glass medallion with 180° flip pulse on vote.
                    {
                        let spin = ui.ctx().animate_value_with_time(
                            Id::unique("picks-vs-spin"),
                            self.duel.vote_spin as f32,
                            if self.reduce_motion { 0. } else { 0.36 },
                        );
                        let pulse = 1.0 + 0.08 * (spin * std::f32::consts::PI).sin().abs();
                        let r = Rect::from_center_size(vs_rect.center(), Vec2::splat(vs_w * pulse));
                        let p = ui.painter();
                        shadow(p, r, r.width() * 0.5, C::from_black_alpha(120), 24, 8);
                        p.circle_filled(
                            r.center(),
                            r.width() * 0.5,
                            C::from_rgba_unmultiplied(20, 21, 26, 242),
                        );
                        p.circle_stroke(
                            r.center(),
                            r.width() * 0.5 - 0.5,
                            Stroke::new(1.0_f32, edge().lerp_to_gamma(self.accent, 0.35)),
                        );
                        p.text(r.center(), Align2::CENTER_CENTER, "VS", display(15.), WHITE);
                    }
                    if let Some(v) = self.duel_card(ui, 1, second, &b, right_lamp, false) {
                        verdict = Some((1, v));
                    }
                });
            } else {
                // Phone compact single-card view with 1/2 switcher.
                ui.push_id("duel-cards", |ui| {
                    let side = self.duel.phone_side.min(1);
                    let ch = (w * 1.25).clamp(420., 480.);
                    let (card_rect, _) = ui.allocate_exact_size(vec2(w, ch), Sense::hover());
                    let (film, lamp) = if side == 0 {
                        (&a, left_lamp)
                    } else {
                        (&b, right_lamp)
                    };
                    if let Some(v) = self.duel_card(ui, side, card_rect, film, lamp, true) {
                        verdict = Some((side, v));
                    }
                });
            }

            ui.add_space(6.);
            ui.push_id("duel-footer-actions", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(10., 8.);
                    let keys = shows_keyboard_hints(ui, wide);
                    let sz = if wide { Size::Normal } else { Size::Small };
                    let skip = Pill::new(tr!("Skip")).size(sz);
                    if activate(pill_with_keycap(
                        ui,
                        MIST,
                        skip,
                        keys.then_some(KeyHint::Text("S")),
                    )) {
                        pass = Some(false);
                    }
                    let neither = Pill::new(tr!("Neither")).size(sz);
                    if activate(pill_with_keycap(
                        ui,
                        MIST,
                        neither,
                        keys.then_some(KeyHint::Text("N")),
                    )) {
                        pass = Some(true);
                    }
                    if !wide {
                        let sw_lbl = format!("{} / 2", self.duel.phone_side + 1);
                        let sw = Pill::new(&sw_lbl).size(Size::Small).look(Look::Solid);
                        if activate(pill(ui, self.accent, sw).tip(tr!("Compare the other title"))) {
                            self.duel.phone_side = 1 - self.duel.phone_side.min(1);
                        }
                    }
                    let browse = Pill::new(tr!("Browse all")).icon(&icons::GRID).size(sz);
                    if activate(pill(ui, MIST, browse)) {
                        self.duel.browse = true;
                        self.programme = None;
                    }
                });
            });

            self.duel_shortlist(ui);
            ui.add_space(20.);
        });

        self.picks_popovers(ui.ctx(), hdr_bottom, available_genres);

        // Left and Right keep that card, S skips, N drops both (disabled while a popover is open).
        if !crate::is_tv()
            && self.duel.slot.is_none()
            && self.sources.is_none()
            && !self.shortcuts_open
            && ui.memory(|m| m.focused().is_none())
        {
            // One press, one vote: a key held down does not go on voting.
            ui.input_mut(|i| {
                if pressed_once(i, Key::ArrowLeft) {
                    verdict = Some((0, Verdict::Keep));
                } else if pressed_once(i, Key::ArrowRight) {
                    verdict = Some((1, Verdict::Keep));
                } else if pressed_once(i, Key::S) {
                    pass = Some(false);
                } else if pressed_once(i, Key::N) {
                    pass = Some(true);
                }
            });
        }

        match (verdict, pass) {
            (Some((side, Verdict::Keep)), _) => {
                let (win, lose) = if side == 0 { (&a, &b) } else { (&b, &a) };
                self.duel.keep(win, lose);
                self.teach(brain::Lesson::Keep(win.clone(), lose.clone()));
            }
            (Some((side, Verdict::Play)), _) => {
                let m = if side == 0 { a } else { b };
                self.play_here(&m, None);
            }
            (Some((side, Verdict::Details)), _) => self.open(if side == 0 { a } else { b }),
            (Some((side, Verdict::Trailer)), _) => {
                let m = if side == 0 { &a } else { &b };
                let clips = card_trailers(self.extra(m));
                if !clips.is_empty() {
                    self.play_any_trailer(m.title().into(), clips, 0);
                }
            }
            (Some((side, Verdict::Save)), _) => {
                let m = if side == 0 { a } else { b };
                self.change(&m, Change::Saved);
            }
            (Some((side, Verdict::Like)), _) => {
                let m = if side == 0 { a } else { b };
                self.change(&m, Change::Like);
            }
            (Some((side, Verdict::Dislike)), _) => {
                let m = if side == 0 { a } else { b };
                self.duel.drop_title(&m);
                self.change(&m, Change::Dislike);
            }
            (None, Some(neither)) => {
                self.duel.pass(&a, &b, neither);
                if neither {
                    self.teach(brain::Lesson::Neither(a, b));
                }
            }
            (None, None) => {}
        }
    }
    /// Tonight's Shortlist, best first (an empty glass card, as tall as a filled one, before
    /// the first vote).
    fn duel_shortlist(&mut self, ui: &mut Ui) {
        ui.add_space(6.);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 7.;
            let (ir, _) = ui.allocate_exact_size(Vec2::splat(18.), Sense::hover());
            icons::paint(ui.painter(), ir, &icons::TROPHY, AMBER, false);
            ui.label(
                RichText::new(tr!("Shortlist"))
                    .font(strong(15.))
                    .color(GREY),
            );
        });
        if self.duel.shortlist.is_empty() {
            shortlist_empty_card(ui, self.accent);
            return;
        }
        let mut list = self.duel.shortlist.clone();
        list.sort_by_key(|x| std::cmp::Reverse(self.duel.wins(x)));
        let best_wins = list.first().map(|m| self.duel.wins(m)).unwrap_or(0);
        let lamp = self.accent;
        let mut open: Option<Film> = None;
        let mut play: Option<Film> = None;
        let mut remove: Option<Film> = None;
        shelf_scroll(ui, "duel-shortlist-rich", |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.;
                for m in &list {
                    let pct = self.reading.match_pct(self.brain.as_ref(), &self.duel, m);
                    let star = best_wins >= 2 && self.duel.wins(m) == best_wins;
                    let (open_m, play_m, rm_m) = self.shortlist_card(ui, m, pct, star, lamp);
                    if open_m {
                        open = Some(m.clone());
                    }
                    if play_m {
                        play = Some(m.clone());
                    }
                    if rm_m {
                        remove = Some(m.clone());
                    }
                }
            });
        });
        if let Some(m) = open {
            self.open(m);
        } else if let Some(m) = play {
            self.play_here(&m, None);
        } else if let Some(m) = remove {
            self.duel.remove_from_shortlist(&m);
        }
    }
    /// One rich Shortlist card: 84×48 landscape thumbnail + 3px lamp match bar, title, Play & Remove orbs.
    fn shortlist_card(
        &mut self,
        ui: &mut Ui,
        m: &Film,
        pct: u32,
        star: bool,
        lamp: C,
    ) -> (bool, bool, bool) {
        let mut open = false;
        let mut play = false;
        let mut remove = false;
        Frame::NONE
            .fill(surface())
            .stroke(Stroke::new(1.0_f32, edge()))
            .corner_radius(16)
            .inner_margin(Margin {
                left: 6,
                right: 8,
                top: 6,
                bottom: 6,
            })
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.;
                    let (thumb, resp) = ui.allocate_exact_size(vec2(84., 48.), Sense::click());
                    resp.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, tr!("Open {}", m.title()))
                    });
                    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                    let p = ui.painter();
                    p.rect_filled(thumb, 10., SEAT);
                    let pic = if m.backdrop().is_empty() {
                        &m.poster
                    } else {
                        m.backdrop()
                    };
                    if let Some((tex, _)) = self.art.get(ui.ctx(), pic, 240) {
                        art::cover(p, thumb, &tex, 10);
                    }
                    // Bottom 3px match bar.
                    let track = Rect::from_min_max(
                        pos2(thumb.left() + 6., thumb.bottom() - 6.),
                        pos2(thumb.right() - 6., thumb.bottom() - 3.),
                    );
                    p.rect_filled(track, 1.5, C::from_black_alpha(150));
                    let mut fill = track;
                    fill.set_width(track.width() * (pct as f32 / 100.).clamp(0.1, 1.));
                    p.rect_filled(fill, 1.5, lamp);
                    if resp.has_focus() {
                        ring(p, thumb, 10.);
                    }
                    if activate(resp.tip(&*m.title())) {
                        open = true;
                    }
                    if star {
                        let (sr, _) = ui.allocate_exact_size(Vec2::splat(14.), Sense::hover());
                        icons::paint(ui.painter(), sr, &icons::STAR, AMBER, true);
                    }
                    let title_sense = if crate::is_tv() {
                        Sense::hover()
                    } else {
                        Sense::click()
                    };
                    let title_resp = ui.add(
                        Label::new(
                            RichText::new(clip(&m.title(), 20))
                                .font(strong(13.5))
                                .color(WHITE),
                        )
                        .sense(title_sense),
                    );
                    if !crate::is_tv()
                        && title_resp
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .clicked()
                    {
                        open = true;
                    }
                    if activate(pill(ui, lamp, Pill::new(tr!("Play")).size(Size::Small))) {
                        play = true;
                    }
                    let rm_orb = Orb {
                        size: 34.,
                        ..Default::default()
                    };
                    if activate(orb(
                        ui,
                        MIST,
                        &icons::CLOSE,
                        tr!("Remove from shortlist"),
                        rm_orb,
                    )) {
                        remove = true;
                    }
                });
            });
        (open, play, remove)
    }
    /// One duel card: backdrop, top match badge + wins + Save/Like/Dislike orbs,
    /// bottom why, logo/title, ScoresPill + facts, Feels chips, director, Keep/Play/Trailer/Details,
    /// plus drag-to-keep gesture on wide screens.
    #[allow(clippy::too_many_arguments)]
    fn duel_card(
        &mut self,
        ui: &mut Ui,
        side: usize,
        r: Rect,
        m: &Film,
        card_lamp: C,
        compact: bool,
    ) -> Option<Verdict> {
        let f = self.known(m);
        let id = Id::unique(("duel-card", side, m.id.as_str()));
        // On TV the card's own controls (Keep, Play, Trailer, Details, Save/Like/Dislike)
        // are the focus stops so arrows never snag on the card backdrop.
        let sense = if crate::is_tv() {
            Sense::hover()
        } else if compact {
            Sense::click()
        } else {
            Sense::click_and_drag()
        };
        let resp = ui.interact(r, id, sense);
        if !crate::is_tv() {
            resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, tr!("Keep {}", m.title())));
        }

        // Drag-to-keep gesture on wide cards (release after |dx| >= 72px keeps the card).
        let drag_id = id.with("drag-x");
        let mut drag_x = ui.data(|d| d.get_temp::<f32>(drag_id)).unwrap_or(0.);
        let mut drag_kept = false;
        if !compact && !crate::is_tv() {
            if resp.dragged() {
                drag_x = (drag_x + resp.drag_delta().x).clamp(-130., 130.);
                ui.data_mut(|d| d.insert_temp(drag_id, drag_x));
            } else if resp.drag_stopped() {
                if drag_x.abs() >= 72. {
                    drag_kept = true;
                }
                drag_x = 0.;
                ui.data_mut(|d| d.remove::<f32>(drag_id));
            } else if drag_x != 0. {
                drag_x = 0.;
                ui.data_mut(|d| d.remove::<f32>(drag_id));
            }
        }
        let r = r.translate(vec2(drag_x * 0.32, 0.));

        let hot = ui.ctx().animate_bool_with_time(
            id.with("hot"),
            resp.hovered() || resp.has_focus(),
            ui.style().animation_time,
        );
        let extra = self.extra_shared(m);
        let scores = self.scores(m).unwrap_or_default();
        let known = self.extra_shared(m).and_then(|a| a.rating.clone());
        let backdrop = extra
            .as_ref()
            .and_then(|a| a.backdrop.clone())
            .unwrap_or_else(|| m.backdrop().to_owned());
        let picture = self
            .art
            .get(ui.ctx(), &backdrop, 900)
            .or_else(|| self.art.get(ui.ctx(), &m.poster, 440));
        let logo_tex = extra
            .as_ref()
            .and_then(|a| a.logo.as_deref())
            .and_then(|u| self.art.get(ui.ctx(), u, art::LOGO_SIZE))
            .filter(|(tex, _)| self.art.scene(tex).logo_ok)
            .map(|(tex, _)| tex);
        let clips = card_trailers(extra.as_deref());
        let director = card_director(extra.as_deref());
        let taste = self.brain.as_ref();
        let match_pct = self.reading.match_pct(taste, &self.duel, m);
        let (feels, why) = self.reading.words(taste, &self.duel, m);
        let wins = self.duel.wins(m);

        let p = ui.painter();
        shadow(p, r, 24., C::from_black_alpha(140), 40, 18);
        p.rect_filled(r, 24., SEAT);
        if let Some((tex, _)) = picture {
            art::cover(p, r, &tex, 24);
        }
        let scrim = veil(
            ui.ctx(),
            "duel-scrim-v2",
            &[
                (0., C::from_black_alpha(96)),
                (0.22, C::from_black_alpha(12)),
                (0.54, C::from_black_alpha(140)),
                (1., C::from_black_alpha(242)),
            ],
        );
        veiled(ui.painter(), r, 24, &scrim);
        let p = ui.painter();
        p.rect_stroke(
            r,
            24.,
            Stroke::new(
                1.0_f32 + 0.6 * hot,
                edge().lerp_to_gamma(card_lamp, 0.5 * hot),
            ),
            StrokeKind::Inside,
        );
        if resp.has_focus() {
            ring(p, r, 24.);
        }

        // Top-right bounds reserved first so the top-left wins trophy wraps below the match
        // badge on narrow cards instead of colliding with the Save orb.
        let top_y = r.top() + 16.;
        let top_right = Rect::from_min_max(
            pos2(r.right() - 16. - 148., top_y),
            pos2(r.right() - 16., top_y + 44.),
        );
        // Top-left: % match glass pill with 3px lamp progress bar + wins trophy badge.
        let mut top_x = r.left() + 16.;
        {
            let pct_str = format!("{match_pct}%");
            let g_pct = p.layout_no_wrap(pct_str, strong(15.5), WHITE);
            let g_lbl = p.layout_no_wrap(tr!("match").into(), strong(12.), GREY);
            let pill_w = 13. + g_pct.size().x + 5. + g_lbl.size().x + 13.;
            let pill_r = Rect::from_min_size(pos2(top_x, top_y), vec2(pill_w, 34.));
            p.rect_filled(pill_r, 17., glass(card_lamp, 0.));
            p.rect_stroke(
                pill_r,
                17.,
                Stroke::new(1.0_f32, edge()),
                StrokeKind::Inside,
            );
            p.galley(
                pos2(
                    pill_r.left() + 13.,
                    pill_r.center().y - g_pct.size().y * 0.5 - 1.,
                ),
                g_pct,
                WHITE,
            );
            let lbl_x = pill_r.right() - 13. - g_lbl.size().x;
            p.galley(
                pos2(lbl_x, pill_r.center().y - g_lbl.size().y * 0.5),
                g_lbl,
                GREY,
            );
            // Bottom 3px lamp match bar inside the badge.
            let bar = Rect::from_min_max(
                pos2(pill_r.left() + 10., pill_r.bottom() - 4.),
                pos2(pill_r.right() - 10., pill_r.bottom() - 1.5),
            );
            let mut fill = bar;
            fill.set_width(bar.width() * (match_pct as f32 / 100.).clamp(0.1, 1.));
            p.rect_filled(fill, 1.5, card_lamp);
            top_x = pill_r.right() + 8.;
        }
        if wins > 0 {
            let win_str = wins.to_string();
            let g_win = p.layout_no_wrap(win_str, strong(14.), C::BLACK);
            let wins_w = 34. + g_win.size().x + 10.;
            let wins_pos = if top_x + wins_w <= top_right.left() - 6. {
                pos2(top_x, top_y)
            } else {
                pos2(r.left() + 16., top_y + 40.)
            };
            let w_r = Rect::from_min_size(wins_pos, vec2(wins_w, 34.));
            p.rect_filled(w_r, 17., AMBER);
            icons::paint(
                p,
                Rect::from_center_size(pos2(w_r.left() + 18., w_r.center().y), Vec2::splat(15.)),
                &icons::TROPHY,
                C::BLACK,
                false,
            );
            p.galley(
                pos2(w_r.left() + 31., w_r.center().y - g_win.size().y * 0.5),
                g_win,
                C::BLACK,
            );
        }

        // Top-right: Save, Like, Dislike orbs.
        let mut verdict = if !crate::is_tv()
            && (drag_kept
                || resp
                    .clone()
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .clicked())
        {
            Some(Verdict::Keep)
        } else {
            None
        };
        let mut rate_row = ui.new_child(
            UiBuilder::new()
                .id_salt(("duel-rate", side))
                .max_rect(top_right)
                .layout(Layout::right_to_left(Align::Center)),
        );
        rate_row.spacing_mut().item_spacing.x = 6.;
        let orb_sz = Orb {
            size: 38.,
            ..Default::default()
        };
        if activate(orb(
            &mut rate_row,
            card_lamp,
            &icons::THUMB_DOWN,
            tr!("Not for me"),
            orb_sz,
        )) {
            verdict = Some(Verdict::Dislike);
        }
        let like_orb = Orb {
            size: 38.,
            look: if f.liked > 0 {
                Look::Solid
            } else {
                Look::Glass
            },
            ..Default::default()
        };
        if activate(orb(
            &mut rate_row,
            card_lamp,
            &icons::THUMB_UP,
            tr!("Like"),
            like_orb,
        )) {
            verdict = Some(Verdict::Like);
        }
        let save_orb = Orb {
            size: 38.,
            look: if f.saved { Look::Solid } else { Look::Glass },
            ..Default::default()
        };
        if activate(orb(
            &mut rate_row,
            card_lamp,
            &icons::BOOKMARK,
            tr!("Save to Library"),
            save_orb,
        )) {
            verdict = Some(Verdict::Save);
        }

        // Bottom copy stack (laid out from the bottom up so nothing collides or clips).
        let small = compact || r.width() < 430.;
        let pad = if small { 18. } else { 22. };
        let inner = Rect::from_min_max(r.min + vec2(pad, top_y + 48.), r.max - vec2(pad, 18.));
        let size = if small { Size::Small } else { Size::Normal };
        let orb_d: f32 = if small { 38. } else { 48. };
        let orb_alloc = orb_d.max(44.);
        let action_row_h = if small { 44. } else { 48. };
        let action_gap = if small { 6. } else { 8. };
        let show_keys = shows_keyboard_hints(ui, !compact);
        let keep_hint = show_keys.then_some(KeyHint::Text(if side == 0 {
            tr!("Left")
        } else {
            tr!("Right")
        }));
        let play_label = if backend::in_progress(&f) {
            tr!("Resume")
        } else {
            tr!("Play")
        };
        let keep_w = pill_with_keycap_width(ui, tr!("Keep"), true, size, keep_hint);
        let play_w = pill_with_keycap_width(ui, play_label, false, size, None);
        let mut action_widths = vec![keep_w, play_w];
        if !clips.is_empty() {
            action_widths.push(orb_alloc);
        }
        action_widths.push(orb_alloc);
        let (action_offsets, bar_h) =
            flow(&action_widths, inner.width(), action_gap, action_row_h, 6.);
        let mut y = inner.bottom() - bar_h - 10.;

        // Optional Director line (wide cards).
        if !compact {
            if let Some(dir) = director.as_deref() {
                let g = one(
                    ui.painter(),
                    dir,
                    strong(13.),
                    WHITE.gamma_multiply(0.78),
                    inner.width() - 22.,
                );
                y -= g.size().y.max(16.);
                icons::paint(
                    ui.painter(),
                    Rect::from_center_size(
                        pos2(inner.left() + 7., y + g.size().y * 0.5),
                        Vec2::splat(14.),
                    ),
                    &icons::CLAPPER,
                    GREY,
                    false,
                );
                ui.painter().galley(pos2(inner.left() + 20., y), g, WHITE);
                y -= 6.;
            }
            // Feels tags (wide cards, wrapped so narrow tablets never clip).
            if !feels.is_empty() {
                let feels_words: Vec<&String> = feels.iter().take(3).collect();
                let lbl_w = text_width(ui, tr!("Feels"), FontId::proportional(12.5));
                let mut f_widths = Vec::with_capacity(1 + feels_words.len());
                f_widths.push(lbl_w);
                for word in &feels_words {
                    f_widths.push(mood_tag_width(ui, word));
                }
                let (f_offs, f_h) = flow(&f_widths, inner.width(), 6., 24., 6.);
                let f_top = y - f_h;
                let lbl_rect = Rect::from_min_size(
                    pos2(inner.left() + f_offs[0].x, f_top + f_offs[0].y),
                    vec2(lbl_w + 2., 24.),
                );
                ui.painter().text(
                    lbl_rect.left_center(),
                    Align2::LEFT_CENTER,
                    tr!("Feels"),
                    FontId::proportional(12.5),
                    GREY,
                );
                for (i, word) in feels_words.iter().enumerate() {
                    let off = f_offs[i + 1];
                    let slot = Rect::from_min_size(
                        pos2(inner.left() + off.x, f_top + off.y),
                        vec2(f_widths[i + 1] + 2., 24.),
                    );
                    let mut child = ui.new_child(
                        UiBuilder::new()
                            .id_salt(("duel-feels", side, m.id.as_str(), i))
                            .max_rect(slot)
                            .layout(Layout::left_to_right(Align::Center)),
                    );
                    mood_tag(&mut child, word);
                }
                y = f_top - 8.;
            }
        }

        // Wrapped facts chips: ScoresPill + Runtime + Year + Genres (never clipped at 360/390/800).
        let rating = known
            .as_deref()
            .or_else(|| m.raw.get("imdbRating").and_then(|v| v.as_str()))
            .filter(|s| !s.is_empty());
        let runtime = m.raw["runtime"].as_str().filter(|s| !s.is_empty());
        let (rt_score, mc_score) = (scores.tomatometer, scores.metascore);
        let year_str = m.first_year().map(|yr| yr.to_string());
        let genres_str = fit_genres_label(ui, &m.genres, inner.width());

        enum FactItem<'a> {
            Scores,
            Runtime(&'a str),
            Year(&'a str),
            Genres(&'a str),
        }
        let mut fact_items: Vec<(FactItem<'_>, f32)> = Vec::new();
        if let Some(sw) = scores_pill_width(ui, rating, rt_score, mc_score) {
            fact_items.push((FactItem::Scores, sw));
        }
        if let Some(rt) = runtime {
            fact_items.push((FactItem::Runtime(rt), chip_width(ui, true, rt)));
        }
        if let Some(yr) = year_str.as_deref() {
            fact_items.push((FactItem::Year(yr), chip_width(ui, true, yr)));
        }
        if let Some(gs) = genres_str.as_deref() {
            fact_items.push((FactItem::Genres(gs), chip_width(ui, true, gs)));
        }
        if !fact_items.is_empty() {
            let widths: Vec<f32> = fact_items.iter().map(|(_, w)| *w).collect();
            let (offsets, facts_h) = flow(&widths, inner.width(), 6., 34., 6.);
            let facts_top = y - facts_h;
            for (i, ((item, fw), off)) in fact_items.into_iter().zip(offsets).enumerate() {
                let slot = Rect::from_min_size(
                    pos2(inner.left() + off.x, facts_top + off.y),
                    vec2((fw + 2.).min(inner.width() - off.x), 34.),
                );
                let mut child = ui.new_child(
                    UiBuilder::new()
                        .id_salt(("duel-fact", side, m.id.as_str(), i))
                        .max_rect(slot)
                        .layout(Layout::left_to_right(Align::Center)),
                );
                match item {
                    FactItem::Scores => scores_pill(&mut child, rating, rt_score, mc_score),
                    FactItem::Runtime(rt) => {
                        chip(&mut child, Some(&icons::CLOCK), rt);
                    }
                    FactItem::Year(yr) => {
                        chip(&mut child, Some(&icons::CALENDAR), yr);
                    }
                    FactItem::Genres(gs) => {
                        chip(&mut child, Some(&icons::TAG), gs);
                    }
                }
            }
            y = facts_top - 10.;
        }

        // Title logo (or bold display title fallback).
        let p = ui.painter();
        if let Some(tex) = logo_tex {
            let slot = vec2(inner.width().min(280.), if small { 48. } else { 58. });
            let sz = tex.resolution_vec2() * (slot / tex.resolution_vec2()).min_elem().min(1.4);
            y -= sz.y;
            p.image(
                tex.id(),
                Rect::from_min_size(pos2(inner.left(), y), sz),
                art::full(),
                C::WHITE,
            );
        } else {
            let name = limited(
                p,
                &m.title(),
                display(if compact { 25. } else { 30. }),
                WHITE,
                inner.width(),
                2,
            );
            y -= name.size().y;
            p.galley(pos2(inner.left(), y), name, WHITE);
        }

        // Why line with Sparkles icon.
        if !why.is_empty() {
            let why_g = one(
                p,
                &why,
                strong(13.5),
                WHITE.gamma_multiply(0.86),
                inner.width() - 22.,
            );
            let wy = y - 8. - why_g.size().y;
            icons::paint(
                p,
                Rect::from_center_size(
                    pos2(inner.left() + 7., wy + why_g.size().y * 0.5),
                    Vec2::splat(14.),
                ),
                &icons::SPARKLES,
                WHITE,
                true,
            );
            p.galley(pos2(inner.left() + 20., wy), why_g, WHITE);
        }

        // Action bar: Keep, Play/Resume, Trailer (if available), Details (wrapped via `flow`).
        let bar_top = inner.bottom() - bar_h;
        let mut idx = 0usize;
        let place = |ui: &mut Ui, i: usize, w: f32, tag: &str| {
            let off = action_offsets[i];
            let slot = Rect::from_min_size(
                pos2(inner.left() + off.x, bar_top + off.y),
                vec2(w + 2., action_row_h),
            );
            ui.new_child(
                UiBuilder::new()
                    .id_salt(("duel-action", side, tag))
                    .max_rect(slot)
                    .layout(Layout::left_to_right(Align::Center)),
            )
        };
        {
            let mut slot = place(ui, idx, keep_w, "keep");
            idx += 1;
            let keep = Pill::new(tr!("Keep"))
                .icon(&icons::CHECK)
                .look(Look::Accent)
                .size(size);
            let keep_resp = pill_with_keycap(&mut slot, card_lamp, keep, keep_hint);
            if side == 0
                && slot
                    .ctx()
                    .data_mut(|d| d.remove_temp::<bool>(Id::unique(SEED)))
                    .unwrap_or(false)
            {
                keep_resp.request_focus();
            }
            if activate(keep_resp) {
                verdict = Some(Verdict::Keep);
            }
        }
        {
            let mut slot = place(ui, idx, play_w, "play");
            idx += 1;
            if activate(pill(&mut slot, card_lamp, Pill::new(play_label).size(size))) {
                verdict = Some(Verdict::Play);
            }
        }
        let card_orb_style = Orb {
            size: orb_d,
            ..Default::default()
        };
        if !clips.is_empty() {
            let mut slot = place(ui, idx, orb_alloc, "trailer");
            idx += 1;
            if activate(orb(
                &mut slot,
                card_lamp,
                &icons::CLAPPER,
                tr!("Trailer"),
                card_orb_style,
            )) {
                verdict = Some(Verdict::Trailer);
            }
        }
        {
            let mut slot = place(ui, idx, orb_alloc, "details");
            if activate(orb(
                &mut slot,
                card_lamp,
                &icons::INFO,
                tr!("Details"),
                card_orb_style,
            )) {
                verdict = Some(Verdict::Details);
            }
        }
        verdict
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn film(n: u32) -> Film {
        Arc::new(
            Media::from_json(
                &veylo_base::json!({"id": format!("tt{n}"), "type": "movie", "name": format!("Film {n}"), "addon_url": "https://catalog.invalid"}),
                "",
            )
            .unwrap(),
        )
    }
    fn names(p: Option<(Film, Film)>) -> Option<(String, String)> {
        p.map(|(a, b)| (a.name.clone(), b.name.clone()))
    }
    fn pair(a: &str, b: &str) -> Option<(String, String)> {
        Some((a.into(), b.into()))
    }
    #[test]
    fn duel_cards_fill_a_tall_window_but_keep_the_wide_ratio() {
        use super::duel_card_height as h;
        // Landscape tablet: room is short, the usual 0.9 ratio holds.
        assert_eq!(h(584., 445.), 460.);
        // Portrait tablet: cards grow into the free height, capped at 1.5x width.
        assert_eq!(h(352., 925.), 352. * 1.5);
        assert_eq!(h(352., 420.), 420.);
        // A short window never shrinks them below the minimum.
        assert_eq!(h(352., 100.), 316.8);
        assert_eq!(h(200., 50.), 300.);
    }
    #[test]
    fn a_new_night_drops_the_moods() {
        let mut duel = Duel::default();
        duel.moods.push(("Cozy".into(), "warm and gentle".into()));
        assert_eq!(duel.mood_at("cozy"), Some(0));
        duel.reset();
        assert_eq!(duel.mood_at("Cozy"), None);
    }
    /// Regression: each new ranking changed the two films on show, and a vote pressed just then
    /// was for one that had only appeared.
    #[test]
    fn the_pair_on_show_stays_however_the_pool_is_ranked() {
        let [a, b, c, d] = [1, 2, 3, 4].map(film);
        let of = |v: &[&Film]| v.iter().map(|m| (*m).clone()).collect::<Films>();
        let mut duel = Duel::default();
        assert_eq!(
            names(duel.pair(&of(&[&a, &b, &c]))),
            pair("Film 1", "Film 2")
        );
        assert_eq!(
            names(duel.pair(&of(&[&c, &b, &a]))),
            pair("Film 1", "Film 2")
        );
        // One of them is gone: another stands at its side, the other stays where it is.
        assert_eq!(
            names(duel.pair(&of(&[&d, &c, &b]))),
            pair("Film 4", "Film 2")
        );
        // A filter or a mood was chosen: the films it asks for.
        duel.deal();
        assert_eq!(
            names(duel.pair(&of(&[&c, &d, &b]))),
            pair("Film 3", "Film 4")
        );
        duel.keep(&d, &c);
        assert_eq!(
            names(duel.pair(&of(&[&c, &a, &d]))),
            pair("Film 4", "Film 1")
        );
        // Asked for on every frame, and worked out once.
        assert_eq!(
            names(duel.on_show(1, &of(&[&a, &b]))),
            pair("Film 2", "Film 1")
        );
        assert_eq!(names(duel.on_show(1, &[])), pair("Film 2", "Film 1"));
        duel.drop_title(&a);
        assert_eq!(
            names(duel.on_show(1, &of(&[&a, &b, &d]))),
            pair("Film 2", "Film 4")
        );
    }
    /// Regression: the entry of another add-on brought a film back that had been voted out, and
    /// one listed under two ids stood on both sides.
    #[test]
    fn a_film_is_the_same_whichever_add_on_lists_it() {
        let [a, b, c] = [1, 2, 3].map(film);
        let mut other = (*b).clone();
        other.addon_url = "https://other.invalid".into();
        let mut duel = Duel::default();
        duel.keep(&a, &b);
        let pool = [a.clone(), Arc::new(other), c];
        assert_eq!(names(duel.pair(&pool)), pair("Film 1", "Film 3"));
        let listed = |id: &str| {
            let v = veylo_base::json!({"id": id, "type": "movie", "name": "Dune", "releaseInfo": "2021"});
            Arc::new(Media::from_json(&v, "x").unwrap())
        };
        let mut pool = vec![];
        crate::picks_rules::merge(&mut pool, [listed("tt1160419"), listed("tmdb:438631")]);
        assert_eq!(pool.len(), 1);
        assert!(duel.plays(&pool[0]) && !duel.plays(&listed("tt1160419")));
    }
    /// Regression: the ranking arrived and the film being looked at on Home was another.
    #[test]
    fn the_film_on_the_stage_stays_when_the_ranking_arrives() {
        let stage = |on: Option<(usize, Film)>| {
            let mut pool: Films = (11..=16).map(film).collect();
            tonight(&mut pool, on);
            pool.iter().map(|m| m.name.clone()).collect::<Vec<_>>()
        };
        assert_eq!(stage(None), ["Film 11", "Film 12", "Film 13", "Film 14"]);
        assert_eq!(
            stage(Some((1, film(2)))),
            ["Film 11", "Film 2", "Film 12", "Film 13"]
        );
        assert_eq!(
            stage(Some((0, film(12)))),
            ["Film 12", "Film 11", "Film 13", "Film 14"]
        );
    }
    /// Regression: a mood whose words the model could not read did nothing at all, while its chip
    /// stayed lit.
    #[test]
    fn a_mood_the_taste_does_not_have_falls_back_to_its_words() {
        let mut duel = Duel::default();
        for mood in ["Dark", "una rapina in banca", "Xyzzyq"] {
            duel.moods.push((mood.into(), mood.into()));
        }
        let unread = |b: Option<&brain::Brain>| {
            let of = duel.moods_unread(b);
            of.iter().map(|(l, _)| l.clone()).collect::<Vec<_>>()
        };
        assert_eq!(unread(None).len(), 3);
        let mut taste = brain::Brain::default();
        assert_eq!(unread(Some(&taste)).len(), 3);
        for (mood, _) in &duel.moods {
            taste.set_mood(&mood.to_lowercase(), true);
        }
        assert_eq!(unread(Some(&taste)), ["Xyzzyq"]);
    }
    /// Regression: the whole reading (140 feature vectors, and every liked title for each card)
    /// was made again on every frame.
    #[test]
    fn the_taste_is_read_once_until_something_changes() {
        let pool: Films = (1..=4).map(film).collect();
        let taste = brain::Brain::default();
        let mut duel = Duel::default();
        let mut reading = Reading::default();
        let mut frame = |build: u64, duel: &Duel| {
            reading.refresh(build, Some(&taste), duel, &pool);
            for m in &pool[..2] {
                assert!((52..=99).contains(&reading.match_pct(Some(&taste), duel, m)));
                assert!(!reading.words(Some(&taste), duel, m).1.is_empty());
            }
            reading.made
        };
        let once = frame(1, &duel);
        assert_eq!(frame(1, &duel), once);
        // A vote, a new programme and a changed shortlist are each read again.
        duel.keep(&pool[0], &pool[1]);
        assert_eq!(frame(1, &duel), 2 * once);
        assert_eq!(frame(2, &duel), 3 * once);
        duel.remove_from_shortlist(&pool[0]);
        assert_eq!(frame(2, &duel), 4 * once);
        assert_eq!(frame(2, &duel), 4 * once);
    }
    #[test]
    fn duel_pairs_the_first_two_and_needs_two() {
        let pool: Films = (1..=3).map(film).collect();
        let mut duel = Duel::default();
        assert_eq!(names(duel.pair(&pool)), pair("Film 1", "Film 2"));
        assert!(duel.pair(&pool[..1]).is_none());
        assert!(duel.pair(&[]).is_none());
    }
    #[test]
    fn keeping_one_advances_with_it_and_shortlists_it() {
        let pool: Films = (1..=4).map(film).collect();
        let mut duel = Duel::default();
        duel.keep(&pool[1], &pool[0]);
        // The winner stays (first), a fresh challenger comes in.
        assert_eq!(names(duel.pair(&pool)), pair("Film 2", "Film 3"));
        assert_eq!((duel.votes, duel.wins(&pool[1])), (1, 1));
        duel.keep(&pool[1], &pool[2]);
        assert_eq!(names(duel.pair(&pool)), pair("Film 2", "Film 4"));
        assert_eq!(duel.wins(&pool[1]), 2);
        assert_eq!(duel.shortlist.len(), 1);
        // The challenger wins this time: it takes over and the old champion is shortlisted too.
        duel.keep(&pool[3], &pool[1]);
        assert_eq!(duel.shortlist.len(), 2);
        assert!(duel.pair(&pool).is_none());
    }
    #[test]
    fn skip_sends_both_to_the_back_and_neither_drops_them() {
        let pool: Films = (1..=4).map(film).collect();
        let mut duel = Duel::default();
        duel.pass(&pool[0], &pool[1], false);
        assert_eq!(names(duel.pair(&pool)), pair("Film 3", "Film 4"));
        duel.pass(&pool[2], &pool[3], false);
        // Everything was skipped: they come round again, in the order they were skipped.
        assert_eq!(names(duel.pair(&pool)), pair("Film 1", "Film 2"));
        duel.pass(&pool[0], &pool[1], true);
        assert_eq!(names(duel.pair(&pool)), pair("Film 3", "Film 4"));
        duel.pass(&pool[2], &pool[3], true);
        assert!(duel.pair(&pool).is_none());
        assert_eq!(duel.votes, 0);
    }
    #[test]
    fn a_skip_clears_the_champion_and_a_new_night_forgets_everything() {
        let pool: Films = (1..=4).map(film).collect();
        let mut duel = Duel {
            browse: true,
            ..Default::default()
        };
        duel.keep(&pool[1], &pool[0]);
        duel.pass(&pool[1], &pool[2], false);
        assert_eq!(names(duel.pair(&pool)), pair("Film 4", "Film 2"));
        duel.reset();
        assert!(duel.browse, "the viewer's choice of view stays");
        assert_eq!((duel.votes, duel.shortlist.len()), (0, 0));
        assert_eq!(names(duel.pair(&pool)), pair("Film 1", "Film 2"));
    }
    /// Regression: with "Saved only", a filter or a mood on, the last vote ended on "Nothing
    /// matches these filters" and the winner was nowhere.
    #[test]
    fn a_duel_voted_to_its_end_is_over_not_filtered_away() {
        let pool: Films = [1, 2, 3].map(film).to_vec();
        let mut duel = Duel::default();
        assert!(!duel.is_over(&pool), "a pair is left");
        duel.keep(&pool[0], &pool[1]);
        assert!(!duel.is_over(&pool));
        duel.keep(&pool[0], &pool[2]);
        assert!(duel.pair(&pool).is_none() && duel.is_over(&pool));
        // The loser was unsaved since: still over. A filter that hides the rest is a filter.
        assert!(duel.is_over(&pool[..1]));
        duel.kind = Some("series".into());
        assert!(!duel.is_over(&[]));
        // No vote and fewer than two titles: the filters left too little.
        assert!(!Duel::default().is_over(&pool[..1]));
    }
    #[test]
    fn a_film_that_leaves_the_pool_is_not_paired() {
        let pool: Films = (1..=3).map(film).collect();
        let mut duel = Duel::default();
        duel.pass(&pool[0], &pool[1], false);
        // A filter took Film 1 and 2 out of the pool; only Film 3 is left.
        assert!(duel.pair(&pool[2..]).is_none());
    }
    #[test]
    fn runtime_formats() {
        for (s, t) in [
            ("119 min", Some(119)),
            ("2h 3m", Some(123)),
            ("2h", Some(120)),
            ("unknown", None),
        ] {
            assert_eq!(minutes(&veylo_base::json!(s)), t);
        }
    }
    #[test]
    fn picks_year_validation_and_filter_summary() {
        assert_eq!(year_validation_error("", ""), None);
        assert_eq!(year_validation_error("1995", "2020"), None);
        assert_eq!(year_validation_error("99", ""), Some("Enter 4 digits"));
        assert_eq!(
            year_validation_error("2020", "1995"),
            Some("From must be ≤ To")
        );

        let mut d = Duel::default();
        assert_eq!(d.filter_label(), "Filters");
        assert!(!d.has_active_filters());
        d.kind = Some("movie".into());
        d.style = Style::Animation;
        d.genres.push("Sci-Fi".into());
        d.from_year = "1990".into();
        assert!(d.has_active_filters());
        assert_eq!(d.filter_label(), "Films · Animation · Sci-Fi · 1990–now");
        d.clear_filters();
        assert_eq!(d.filter_label(), "Filters");
    }
    #[test]
    fn shortlist_remove_and_drop_title() {
        let pool: Films = (1..=3).map(film).collect();
        let mut d = Duel::default();
        d.keep(&pool[0], &pool[1]);
        assert_eq!(d.shortlist.len(), 1);
        d.remove_from_shortlist(&pool[0]);
        assert!(d.shortlist.is_empty());
        d.keep(&pool[0], &pool[2]);
        d.drop_title(&pool[0]);
        assert!(d.shortlist.is_empty());
        assert!(d.champion.is_none());
    }
    #[test]
    fn vivid_lamp_rejects_grey_and_keeps_colours() {
        assert_eq!(vivid_lamp(WHITE), None);
        assert_eq!(vivid_lamp(crate::light::LAMP), None);
        assert_eq!(vivid_lamp(C::from_rgb(200, 205, 210)), None);
        let amber = C::from_rgb(165, 124, 66);
        let violet = C::from_rgb(180, 120, 230);
        assert_eq!(vivid_lamp(amber), Some(amber));
        assert_eq!(vivid_lamp(violet), Some(violet));
    }
    #[test]
    fn resolve_duel_lamps_falls_back_from_grey_to_peer_or_default() {
        let amber = C::from_rgb(165, 124, 66);
        let teal = C::from_rgb(80, 175, 180);
        let grey = C::from_rgb(220, 218, 214);
        // Grey left + amber right -> both borrow amber, neither looks pearl.
        assert_eq!(
            resolve_duel_lamps(Some(grey), Some(amber)),
            (amber, amber, amber)
        );
        assert_eq!(resolve_duel_lamps(None, Some(amber)), (amber, amber, amber));
        // Vivid left + grey right -> right borrows left's lamp.
        assert_eq!(
            resolve_duel_lamps(Some(teal), Some(grey)),
            (teal, teal, teal)
        );
        // Two vivid cards -> each keeps its own colour, room takes left.
        assert_eq!(
            resolve_duel_lamps(Some(teal), Some(amber)),
            (teal, teal, amber)
        );
        // Both grey -> default LAMP everywhere.
        assert_eq!(
            resolve_duel_lamps(Some(grey), None),
            (crate::light::LAMP, crate::light::LAMP, crate::light::LAMP)
        );
    }
    #[test]
    fn taste_meter_captions_and_tooltips_describe_learning() {
        assert_eq!(taste_meter_caption(0, 0, false), "Taste 0/5");
        assert_eq!(taste_meter_caption(2, 1, false), "Taste 2/5 · 1 vote");
        assert_eq!(taste_meter_caption(4, 3, false), "Taste 4/5 · 3 votes");
        assert_eq!(taste_meter_caption(4, 3, true), "4/5 · 3 votes");
        assert_eq!(taste_meter_caption(9, 0, false), "Taste 5/5");
        assert!(taste_meter_tip(0, 0).contains("0 of 5"));
        assert!(taste_meter_tip(3, 2).contains("3 of 5, 2 votes"));
    }
    #[test]
    fn fact_chips_wrap_inside_narrow_cards_without_overflow() {
        // Typical chips: scores (~218), runtime (~94), year (~76), genres (~142).
        let widths = [218., 94., 76., 142.];
        for inner_w in [276., 284., 314.] {
            let (offs, h) = flow(&widths, inner_w, 6., 34., 6.);
            assert_eq!(offs.len(), widths.len());
            assert!(
                h > 34.,
                "expected wrapping at inner width {inner_w}, got h={h}"
            );
            for (o, w) in offs.iter().zip(widths) {
                assert!(
                    o.x + w <= inner_w,
                    "chip width {w} at x={} overflowed inner width {inner_w}",
                    o.x
                );
            }
        }
        // Wide desktop card (~588) keeps all four chips on a single row.
        let (offs, h) = flow(&widths, 588., 6., 34., 6.);
        assert_eq!(h, 34.);
        assert!(offs.iter().all(|o| o.y == 0.));
    }
}
