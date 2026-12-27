use super::*;

/// Prompts that show what "Vibe" is for. Each one really runs the search.
const PROMPTS: [&str; 4] = [
    word!("A slow atmospheric science-fiction film"),
    word!("Something like Arrival"),
    word!("A comforting film under two hours"),
    word!("A tense thriller that happens in one night"),
];
/// The search field: a glass capsule this tall.
const FIELD: f32 = 56.;

/// "12 results for “x”", "4 of 12 results for “x”", "5 closest to “x”".
fn tally(shown: usize, total: usize, vibe: bool, query: &str) -> String {
    let query = clip(query, 40);
    let count = if shown == total {
        shown.to_string()
    } else {
        tr!("{shown} of {total}")
    };
    if vibe {
        tr!("{count} closest to “{query}”")
    } else if total == 1 {
        tr!("{count} result for “{query}”")
    } else {
        tr!("{count} results for “{query}”")
    }
}
/// Results in the order the page shows them: films, series, anime, everything else.
fn by_kind(list: &[Film]) -> [Films; 4] {
    let mut out: [Films; 4] = Default::default();
    for m in list {
        let slot = match m.kind.as_str() {
            "movie" => 0,
            "series" => 1,
            "anime" => 2,
            _ => 3,
        };
        out[slot].push(m.clone());
    }
    out
}
/// What identifies one set of results under one set of refinements: the search's number,
/// the answer (its address and length), Films only, Under 2 hours, Vibe, and the language.
type Stamp = (u64, usize, usize, bool, bool, bool, crate::lang::Lang);
/// The results as the page lays them out, worked out once per answer and refinement
/// instead of filtered, grouped and ranked again on every frame.
#[derive(Default)]
pub(super) struct Shelves {
    stamp: Stamp,
    /// After the refinements, best match included.
    pub(super) shown: Films,
    /// Hidden by Under 2 hours for lacking a runtime.
    unknown: usize,
    /// "12 results for “x”".
    count: String,
    pub(super) best: Option<Film>,
    /// Films, series, anime and the rest, the best match taken out.
    pub(super) groups: [Films; 4],
    /// The heading of the last group.
    pub(super) other: String,
}
impl Shelves {
    fn new(
        stamp: Stamp,
        shown: Films,
        unknown: usize,
        total: usize,
        vibe: bool,
        query: &str,
    ) -> Self {
        let count = tally(shown.len(), total, vibe, query);
        let mut rest = shown.as_slice();
        let mut best = None;
        // 0 exact, 1 starts with the words, 2 every word starts a word, 3 contains them.
        // Vibe matches are ranked by closeness, so none is singled out.
        if !vibe {
            if let Some((first, tail)) = shown.split_first().filter(|(f, _)| {
                let near = |name: &str| backend::search_rank(query, name) <= 3;
                near(&f.name) || near(&f.title())
            }) {
                best = Some(first.clone());
                rest = tail;
            }
        }
        let groups = if vibe {
            Default::default()
        } else {
            by_kind(rest)
        };
        let other = match groups[3].first() {
            Some(first) if groups[3].iter().all(|m| m.kind == first.kind) => {
                say(&backend::type_label(&first.kind)).to_owned()
            }
            _ => tr!("Other").to_owned(),
        };
        Self {
            stamp,
            unknown,
            count,
            best,
            groups,
            other,
            shown,
        }
    }
}
/// The score a catalog lists for a title, when it lists one.
pub(super) fn score_of(m: &Media) -> Option<&str> {
    m.raw
        .get("imdbRating")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}
/// For each mood, the first title with a picture that carries its genre and is not already
/// on another mood's card.
fn mood_pictures<'a>(
    films: impl Iterator<Item = &'a Film> + Clone,
    choices: &[(&str, &str); 4],
) -> [Option<Film>; 4] {
    let mut used: HashSet<&str> = HashSet::new();
    std::array::from_fn(|i| {
        let genre = choices[i].1;
        let found = films.clone().find(|m| {
            !m.background.is_empty()
                && m.genres
                    .iter()
                    .any(|g| g == genre || (genre == "Sci-Fi" && g == "Science Fiction"))
                && !used.contains(m.id.as_str())
        })?;
        used.insert(&found.id);
        Some(found.clone())
    })
}
/// A row of controls `width` wide, set in the middle of the page.
fn centre_row(ui: &mut Ui, width: f32, add: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.add_space(((ui.available_width() - width) / 2.).max(0.));
        add(ui);
    });
}
impl App {
    /// Forget the whole search and start fresh in `vibe` mode (also the entry from other pages).
    pub(super) fn switch_search(&mut self, vibe: bool) {
        self.vibe = vibe;
        self.clear_search();
    }
    /// Drop the query, its results and anything still on the way.
    pub(super) fn clear_search(&mut self) {
        if let Some(job) = self.search_job.take() {
            job.abort();
        }
        self.search_debounce = None;
        self.search_id += 1;
        self.searching = false;
        self.focus = true;
        self.query.clear();
        self.submitted.clear();
        self.forget_answers();
        self.search_short = false;
        self.search_films = false;
        self.tv.search.restart();
    }
    /// Switch between title and vibe, keeping the typed text, which is asked in the new mode.
    fn change_mode(&mut self, vibe: bool) {
        if let Some(job) = self.search_job.take() {
            job.abort();
        }
        // What was asked, or about to be, is asked in the other way.
        let asked = self.searching || self.search_debounce.is_some() || !self.submitted.is_empty();
        let again = asked && !self.query.trim().is_empty();
        self.search_debounce = None;
        self.search_id += 1;
        self.vibe = vibe;
        self.focus = true;
        self.searching = false;
        self.forget_answers();
        self.submitted.clear();
        if again {
            self.search();
        }
    }
    /// The words changed: typing makes whatever is still on the way obsolete. The index inside
    /// the app answers them at once; the catalogs are asked when the typing pauses.
    pub(super) fn query_edited(&mut self) {
        if let Some(job) = self.search_job.take() {
            job.abort();
        }
        self.search_id += 1;
        self.searching = false;
        self.tv.search.restart();
        let trimmed = self.query.trim().to_owned();
        if trimmed.is_empty() {
            self.clear_search();
        } else {
            self.look_up();
            self.search_debounce = Some((Instant::now(), trimmed));
        }
    }
    /// Run `text` as a search in the current mode.
    pub(super) fn run(&mut self, text: &str) {
        self.query = text.to_owned();
        self.tv.search.restart();
        self.search();
    }
    /// The results after the local refinements, and how many were hidden for lacking a runtime.
    fn refined(&self) -> (Vec<Film>, usize) {
        let mut unknown = 0;
        let list = self
            .results
            .iter()
            .filter(|m| {
                if self.search_films && m.kind != "movie" {
                    return false;
                }
                if self.search_short {
                    return match super::discovery::minutes(&m.raw["runtime"]) {
                        Some(t) => (1..120).contains(&t),
                        None => {
                            unknown += 1;
                            false
                        }
                    };
                }
                true
            })
            .cloned()
            .collect();
        (list, unknown)
    }
    /// The results laid out for the page, kept between frames until the answer or a
    /// refinement changes.
    pub(super) fn shelves(&self, ui: &Ui) -> Arc<Shelves> {
        let stamp: Stamp = (
            self.search_id,
            self.results.as_ptr() as usize,
            self.results.len(),
            self.search_films,
            self.search_short,
            self.vibe,
            self.spoken,
        );
        let id = Id::unique("veylo-search-shelves");
        if let Some(kept) = ui
            .data(|d| d.get_temp::<Arc<Shelves>>(id))
            .filter(|k| k.stamp == stamp)
        {
            return kept;
        }
        let (shown, unknown) = self.refined();
        // The words these answer, which may not be the last ones typed: what was asked, or what it
        // was read as.
        let words = if self.vibe || self.answer.query.is_empty() {
            &self.submitted
        } else {
            self.answer.read_as.as_ref().unwrap_or(&self.answer.query)
        };
        let made = Arc::new(Shelves::new(
            stamp,
            shown,
            unknown,
            self.results.len(),
            self.vibe,
            words,
        ));
        ui.data_mut(|d| d.insert_temp(id, made.clone()));
        made
    }
    /// The head of the page: the field, and beside it the switch to searching by vibe.
    fn search_head(&mut self, ui: &mut Ui) {
        let narrow = ui.available_width() < 520.;
        let size = if narrow { Size::Small } else { Size::Normal };
        let gap = if narrow { 10. } else { 12. };
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), FIELD), Sense::hover());
        let field = Rect::from_min_max(
            row.min,
            pos2(
                row.right() - gap - pill_width(ui, tr!("Vibe"), true, size),
                row.bottom(),
            ),
        );
        self.search_field(ui, field);
        let mut side = ui.new_child(
            UiBuilder::new()
                .id_salt("search-mode")
                .max_rect(Rect::from_min_max(
                    pos2(field.right() + gap, row.top()),
                    row.max,
                ))
                .layout(Layout::left_to_right(Align::Center)),
        );
        let vibe = pill(
            &mut side,
            MIST,
            Pill::new(tr!("Vibe"))
                .icon(&icons::SPARKLES)
                .size(size)
                .on(self.vibe),
        );
        if activate(vibe.tip(tr!("On-device search by mood, plot or vibe"))) {
            self.change_mode(!self.vibe);
        }
    }
    /// The field: a glass capsule with the mark of the mode, the words, a clear mark once
    /// something is typed, and the search action while the words still wait to be sent.
    fn search_field(&mut self, ui: &mut Ui, rect: Rect) {
        let narrow = rect.width() < 360.;
        let radius = rect.height() / 2.;
        let fid = ui.scope_id().with("search-field");
        let typed = !self.query.is_empty();
        let waiting = typed && !self.searching && !self.answered_whole();
        let type_size = if narrow { 16. } else { 17. };
        let mut right = rect.right() - 8.;
        let mut seat = |show: bool| {
            show.then(|| {
                let r =
                    Rect::from_center_size(pos2(right - 20., rect.center().y), Vec2::splat(40.));
                right -= 44.;
                r
            })
        };
        let go = seat(waiting);
        let cross = seat(typed);
        let mark = Rect::from_center_size(
            pos2(
                rect.left() + if narrow { 26. } else { 30. },
                rect.center().y,
            ),
            Vec2::splat(20.),
        );
        let edit = Rect::from_min_max(
            pos2(
                mark.right() + if narrow { 10. } else { 12. },
                rect.top() + 6.,
            ),
            pos2(right - 4., rect.bottom() - 6.),
        );
        {
            let p = ui.painter();
            shadow(p, rect, radius, C::from_black_alpha(71), 32, 12);
            p.rect_filled(rect, radius, glass(MIST, 0.));
            let (icon, ink) = if self.vibe {
                (&icons::SPARKLES, WHITE)
            } else {
                (&icons::SEARCH, GREY)
            };
            icons::paint(p, mark, icon, ink, self.vibe);
        }
        // The longest example that fits whole; a hint cut mid-word looks broken.
        let hints: &[&str] = if self.vibe {
            &[
                tr!("A quiet film about memory, shot in winter"),
                tr!("Quiet, about memory, in winter"),
                tr!("Something quiet, in winter"),
                tr!("Quiet and wintry"),
            ]
        } else {
            &[
                tr!("A film, a series, an actor, a director or a genre"),
                tr!("Titles, people, genres"),
            ]
        };
        let hint = hints
            .iter()
            .copied()
            .find(|h| {
                ui.painter()
                    .layout_no_wrap((*h).to_owned(), FontId::proportional(type_size), WHITE)
                    .size()
                    .x
                    <= edit.width() - 12.
            })
            .unwrap_or(hints[hints.len() - 1]);
        let mut inner = ui.new_child(UiBuilder::new().id_salt("search-words").max_rect(edit));
        let v = inner.visuals_mut();
        v.extreme_bg_color = C::TRANSPARENT;
        v.selection.bg_fill = MIST.gamma_multiply(0.3);
        v.selection.stroke = Stroke::new(1.5_f32, MIST);
        v.text_cursor.stroke = Stroke::new(2.0_f32, MIST);
        // Seat the caret before the field is shown: keys that arrive in the frame Search opens
        // (or the app starts on it) are read while it is shown, not a frame later.
        let claimed = tvnav::claim_focus(ui.ctx(), fid, &mut self.focus);
        let resp = inner.add_sized(
            edit.size(),
            TextEdit::singleline(&mut self.query)
                .id(fid)
                .frame(egui::Frame::NONE)
                .align(egui::Align2::LEFT_CENTER)
                .margin(Margin::symmetric(0, 4))
                .font(FontId::proportional(type_size))
                .text_color(WHITE)
                .desired_width(edit.width())
                .hint_text(RichText::new(hint).size(type_size).color(GREY)),
        );
        // A stop for the remote like any page control, so Down from the field goes to the
        // first control below it and Up to the bar (see `tvnav`).
        tvnav::note(&resp);
        // The click that opened Search (the bar's orb, the dock's tab) is read in this same
        // frame, because the bar is laid out before the page. egui takes the focus from any
        // widget a pointer press lands outside of, so the field lost the caret it had just
        // been given. Seat it again now that the field has been laid out.
        if claimed && !resp.has_focus() {
            resp.request_focus();
        }
        // One line of words has no use for Up and Down: they leave the field for the
        // page, so a remote is never held in it. Left and Right still move the caret.
        if resp.has_focus() {
            let caret_only = EventFilter {
                horizontal_arrows: true,
                ..Default::default()
            };
            ui.memory_mut(|m| m.set_focus_lock_filter(fid, caret_only));
        }
        // The mark belongs to the field: a press on it starts typing.
        if ui.rect_contains_pointer(rect)
            && ui.input(|i| {
                i.pointer.primary_clicked()
                    && i.pointer
                        .interact_pos()
                        .is_some_and(|at| at.x < edit.left())
            })
        {
            resp.request_focus();
        }
        if resp.changed() {
            self.query_edited();
        }
        let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        // The rim takes the lamp while the field has the keyboard.
        let lit = come_up(ui.ctx(), fid.with("lit"), resp.has_focus(), 0.18);
        rim(
            ui.painter(),
            rect,
            radius,
            edge().lerp_to_gamma(MIST, lit),
            sheen(),
            1. + 0.5 * lit,
        );
        if self.searching {
            // Loading: a soft bar of the lamp sweeps along the bottom edge of the field.
            let track = Rect::from_min_max(
                pos2(rect.left() + radius, rect.bottom() - 3.5),
                pos2(rect.right() - radius, rect.bottom() - 1.),
            );
            let seg = track.width() * 0.36;
            let t = if self.reduce_motion {
                0.5
            } else {
                ui.ctx().request_repaint();
                ui.input(|i| i.time).fract() as f32
            };
            let x = track.left() - seg + t * (track.width() + seg);
            let p = ui.painter().with_clip_rect(track.intersect(ui.clip_rect()));
            let mid = x + seg / 2.;
            let half =
                |a: f32, b: f32| Rect::from_min_max(pos2(a, track.top()), pos2(b, track.bottom()));
            art::gradient(&p, half(x, mid), C::TRANSPARENT, MIST, false);
            art::gradient(&p, half(mid, x + seg), MIST, C::TRANSPARENT, false);
        }
        if let Some(cross) = cross {
            let clear = orb_at(
                ui,
                cross,
                fid.with("clear"),
                &icons::CLOSE,
                tr!("Clear search"),
                false,
            );
            if activate(clear.tip(tr!("Clear"))) {
                self.clear_search();
                return;
            }
        }
        let sent = go.is_some_and(|go| {
            let send = orb_at(ui, go, fid.with("go"), &icons::SEARCH, tr!("Search"), true);
            activate(send.tip(tr!("Search")))
        });
        if sent && typed {
            self.search();
        } else if enter && typed {
            if !self.searching && self.answered_whole() && !self.results.is_empty() {
                let page = self.shelves(ui);
                if let Some(top) = page.best.clone().or_else(|| page.shown.first().cloned()) {
                    self.open(top);
                    return;
                }
            }
            self.search();
        }
    }
    pub(super) fn search_view(&mut self, ui: &mut Ui) {
        // A failed search leaves the query typed and nothing submitted; remember that it
        // failed (and not that the user simply typed on) until the query changes.
        let sid = Id::unique("veylo-search-state");
        let (was, mut failed): (bool, String) =
            ui.ctx().data(|d| d.get_temp(sid)).unwrap_or_default();
        if was
            && !self.searching
            && self.submitted.is_empty()
            && self.results.is_empty()
            && !self.query.trim().is_empty()
        {
            failed = self.query.trim().to_owned();
        }
        if self.searching || !self.submitted.is_empty() || failed != self.query.trim() {
            failed.clear();
        }
        inset(ui, |ui| {
            let narrow = ui.available_width() < 520.;
            ui.add_space(if narrow { 6. } else { 12. });
            self.search_head(ui);
            ui.add_space(10.);
            // People or a genre are an answer too, with no title of that name.
            let bare = self.results.is_empty() && (self.vibe || self.answer.is_empty());
            // The typing goes on, or somebody has yet to answer it.
            let words = self.query.trim();
            let waiting = self.searching
                || self.search_debounce.is_some()
                || (!words.is_empty() && !self.vibe && self.answer.query != words);
            if bare && words.chars().count() == 1 {
                // One letter names nothing yet.
                self.search_idle(ui);
            } else if waiting && bare {
                self.search_loading(ui);
            } else if !failed.is_empty() && bare {
                self.search_failed(ui);
            } else if self.submitted.is_empty() && bare {
                self.search_idle(ui);
            } else if bare {
                self.partial_offline_banner(ui);
                self.search_empty(ui);
            } else {
                // Vibe's results are dimmed while they are for the words before these.
                self.partial_offline_banner(ui);
                if self.searching && self.vibe {
                    let top = ui.next_widget_position();
                    ui.scope(|ui| {
                        ui.multiply_opacity(0.48);
                        self.search_results(ui);
                    });
                    let _ = top;
                } else {
                    self.search_results(ui);
                }
            }
        });
        ui.ctx()
            .data_mut(|d| d.insert_temp(sid, (self.searching, failed)));
    }
    /// While the answer is awaited: what is happening, and boxes where the posters will be.
    fn search_loading(&mut self, ui: &mut Ui) {
        line(
            ui,
            if self.vibe {
                tr!("Matching stories on this device…")
            } else {
                tr!("Searching catalogs…")
            },
        );
        ui.add_space(4.);
        let t = ui.input(|i| i.time) as f32;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(16., 22.);
            for i in 0..8 {
                let width = poster_width(ui);
                let (r, _) =
                    ui.allocate_exact_size(vec2(width, poster_height(width)), Sense::hover());
                // The shimmer: a slow wave of light that passes from box to box.
                let wave = if self.reduce_motion {
                    0.
                } else {
                    let phase = (t / 1.4 - i as f32 * 0.11) * std::f32::consts::TAU;
                    (0.5 + 0.5 * phase.sin()).powi(2)
                };
                ui.painter()
                    .rect_filled(r, POSTER_RADIUS, white(0.05 + 0.03 * wave));
            }
        });
    }
    /// The search could not be completed: say so and offer the retry.
    fn search_failed(&mut self, ui: &mut Ui) {
        notice(
            ui,
            &icons::ALERT,
            AMBER,
            tr!("The search did not finish"),
            if self.vibe {
                tr!("On-device matching is unavailable right now. Nothing was lost; your words are still above.")
            } else {
                tr!("The catalogs could not be reached. Nothing was lost; your words are still above.")
            },
        );
        let size = if ui.available_width() < 520. {
            Size::Small
        } else {
            Size::Normal
        };
        let other = tr!("Search by title instead");
        let mut width = pill_width(ui, tr!("Try again"), true, size);
        if self.vibe {
            width += 10. + pill_width(ui, other, false, size);
        }
        let (mut again, mut title) = (false, false);
        centre_row(ui, width, |ui| {
            let retry = Pill::new(tr!("Try again"))
                .icon(&icons::REFRESH)
                .size(size)
                .on(true);
            again = activate(pill(ui, MIST, retry));
            title = self.vibe && activate(pill(ui, MIST, Pill::new(other).size(size)));
        });
        if again {
            self.search();
        } else if title {
            self.change_mode(false);
            self.search();
        }
    }
    /// A search that came back with nothing: say what was tried and offer a way forward.
    fn search_empty(&mut self, ui: &mut Ui) {
        notice(
            ui,
            &icons::SEARCH,
            GREY,
            &tr!("Nothing matched “{}”", clip(&self.submitted, 40)),
            if self.vibe {
                tr!("No film in the installed catalogs sits close to those words. Try describing the mood or story, or search the exact name.")
            } else {
                tr!("No title in the catalogs carries that name. Check the spelling, or describe it instead.")
            },
        );
        let size = if ui.available_width() < 520. {
            Size::Small
        } else {
            Size::Normal
        };
        let other = if self.vibe {
            tr!("Try it as a title")
        } else {
            tr!("Try it as a vibe")
        };
        let width = pill_width(ui, other, false, size)
            + 10.
            + pill_width(ui, tr!("Clear search"), false, size);
        let (mut swap, mut clear) = (false, false);
        centre_row(ui, width, |ui| {
            swap = activate(pill(ui, MIST, Pill::new(other).size(size).on(true)));
            clear = activate(pill(ui, MIST, Pill::new(tr!("Clear search")).size(size)));
        });
        if swap {
            self.change_mode(!self.vibe);
            if !self.query.trim().is_empty() {
                self.search();
            }
        } else if clear {
            self.clear_search();
        }
    }
    /// Partial addon-offline banner when some catalogs answered and others timed out/errored.
    fn partial_offline_banner(&mut self, ui: &mut Ui) {
        if self.search_failed_addons.is_empty() || self.vibe {
            return;
        }
        let names = self.search_failed_addons.join(", ");
        let msg = tr!("{names} offline \u{2014} results may be incomplete.");
        let mut retry = false;
        Frame::NONE
            .fill(mix(AMBER, (18, 19, 24, 0.85), 0.14))
            .stroke(Stroke::new(1.0_f32, AMBER.gamma_multiply(0.42)))
            .corner_radius(14)
            .inner_margin(Margin::symmetric(14, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(10., 6.);
                    let (ir, _) = ui.allocate_exact_size(Vec2::splat(18.), Sense::hover());
                    icons::paint(ui.painter(), ir, &icons::ALERT, AMBER, false);
                    ui.label(RichText::new(msg).size(13.5).color(WHITE));
                    let btn = Pill::new(tr!("Try again"))
                        .icon(&icons::REFRESH)
                        .size(Size::Small);
                    if activate(pill(ui, AMBER, btn)) {
                        retry = true;
                    }
                });
            });
        ui.add_space(10.);
        if retry {
            self.search();
        }
    }
    /// Results: the local refinements and their count, the best match, then every kind
    /// of title under its own name.
    fn search_results(&mut self, ui: &mut Ui) {
        let page = self.shelves(ui);
        let answer = self.answer.clone();
        // Somebody of that name first when the words are a name before they are a title; before
        // them, what the ones asked for made together, or of the kind asked for.
        let named = answer
            .asked
            .as_ref()
            .is_some_and(|(b, _)| !b.people().is_empty());
        if !self.vibe && named {
            self.search_genres(ui, &answer);
        }
        if !self.vibe && answer.person_first {
            self.search_people(ui, &answer);
        }
        if !self.vibe && !named {
            self.search_genres(ui, &answer);
        }
        if self.results.is_empty() {
            return;
        }
        let unknown = page.unknown;
        ui.add_space(2.);
        // Refinements work only on what is already here; they never fetch anything.
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8., 8.);
            if tab(ui, tr!("Films only"), self.search_films) {
                self.search_films = !self.search_films;
            }
            if tab(ui, tr!("Under 2 hours"), self.search_short) {
                self.search_short = !self.search_short;
            }
            ui.add_space(6.);
            // Kept whole: the count moves to the next line before it is broken in two.
            ui.add(
                Label::new(RichText::new(page.count.as_str()).size(14.).color(GREY))
                    .wrap_mode(TextWrapMode::Extend),
            );
        });
        if self.search_short && unknown > 0 {
            line(
                ui,
                &if unknown == 1 {
                    tr!("{unknown} without a listed runtime is hidden.")
                } else {
                    tr!("{unknown} without a listed runtime are hidden.")
                },
            );
        }
        ui.add_space(10.);
        if page.shown.is_empty() {
            notice(
                ui,
                &icons::SLIDERS,
                GREY,
                tr!("None of these fit"),
                tr!("Loosen a refinement to see the rest."),
            );
            let mut all = false;
            centre_row(
                ui,
                pill_width(ui, tr!("Show all results"), false, Size::Normal),
                |ui| {
                    all = btn(ui, word!("Show all results"), true);
                },
            );
            if all {
                self.search_short = false;
                self.search_films = false;
            }
            return;
        }
        if self.vibe {
            // Ranked by closeness, so they stay in one run and none is singled out.
            self.kind(ui, &icons::SPARKLES, tr!("Vibe matches"), &page.shown);
            return;
        }
        if let Some(best) = &page.best {
            self.best_match(ui, best);
            ui.add_space(14.);
        }
        let [films, series, anime, other] = &page.groups;
        if ui.available_width() >= 700. && !films.is_empty() && !series.is_empty() {
            let gap = 40.;
            let column = ((ui.available_width() - gap) / 2.).floor();
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for (icon, name, list) in [
                    (&icons::FILM, tr!("Films"), films),
                    (&icons::TV, tr!("Series"), series),
                ] {
                    ui.push_id(name, |ui| {
                        ui.vertical(|ui| {
                            ui.set_width(column);
                            self.kind(ui, icon, name, list);
                        });
                    });
                }
            });
        } else {
            self.kind(ui, &icons::FILM, tr!("Films"), films);
            self.kind(ui, &icons::TV, tr!("Series"), series);
        }
        if let Some(named) = answer.named.as_ref().filter(|_| !self.vibe) {
            let title = &named.title;
            self.strip(ui, &icons::SPARKLES, &tr!("More like {title}"), &named.like);
            if answer.people.is_empty() && !named.people.is_empty() {
                ui.add_space(12.);
                crate::glass::named(ui, &icons::USERS, &tr!("Who made {title}"), None);
                self.faces_strip(ui, "made", &named.people);
            }
        }
        if !answer.person_first {
            self.search_people(ui, &answer);
        }
        self.kind(ui, &icons::BLOSSOM, tr!("Anime"), anime);
        self.kind(ui, &icons::GRID, &page.other, other);
    }
    /// The people the words name, and the films of the one they name best.
    fn search_people(&mut self, ui: &mut Ui, answer: &finder::Answer) {
        let Some(first) = answer.people.first().copied() else {
            return;
        };
        named(ui, &icons::USERS, tr!("Actors and directors"), None);
        self.faces_strip(ui, "found", &answer.people);
        if answer.person_first {
            let id = Id::unique("veylo-search-work");
            type Kept = (crate::atlas::Person, Arc<Films>);
            let kept = ui.data(|d| d.get_temp::<Kept>(id)).filter(|k| k.0 == first);
            let films = match kept {
                Some(k) => k.1,
                None => {
                    let made = Arc::new(finder::films_with(first));
                    ui.data_mut(|d| d.insert_temp::<Kept>(id, (first, made.clone())));
                    made
                }
            };
            self.strip(ui, &icons::FILM, &finder::work_name(first), &films);
        }
        ui.add_space(14.);
    }
    /// The genre the words ask for and the ones they begin, and the films of the first.
    fn search_genres(&mut self, ui: &mut Ui, answer: &finder::Answer) {
        let own = answer.asked.as_ref().and_then(|(a, _)| a.theme());
        let mut themes: Vec<&'static crate::atlas::Theme> = own.into_iter().collect();
        themes.extend(answer.themes.iter().copied().filter(|t| own != Some(*t)));
        if !themes.is_empty() {
            named(ui, &icons::GRID, tr!("Genres"), None);
            ui.add_space(4.);
            self.genre_tiles(ui, &themes);
            ui.add_space(14.);
        }
        if let Some((asked, films)) = &answer.asked {
            self.strip(ui, &icons::FILM, &asked.name, films);
            // Words with a page of their own but no tile ("thriller coreani anni 2000").
            if own.is_none() {
                let all = Pill::new(tr!("Show all")).size(Size::Small);
                if activate(pill(ui, MIST, all)) {
                    self.open_genre(asked.clone());
                }
            }
            ui.add_space(14.);
        }
    }
    /// One kind of result: its name and count over a grid of posters.
    fn kind(&mut self, ui: &mut Ui, icon: &'static icons::Icon, name: &str, items: &[Film]) {
        if items.is_empty() {
            return;
        }
        ui.push_id(name, |ui| {
            named(ui, icon, name, Some(items.len()));
            self.tiles(ui, items);
            ui.add_space(2.);
        });
    }
    /// The clear top result: its poster and name over its own picture, ready to play.
    fn best_match(&mut self, ui: &mut Ui, f: &Film) {
        let w = ui.available_width();
        let compact = w < 560.;
        let pad = if compact { 14. } else { 18. };
        let radius = 20.;
        let poster = if compact {
            vec2(84., 126.)
        } else {
            vec2(100., 150.)
        };
        let (r, resp) = ui.allocate_exact_size(vec2(w, poster.y + pad * 2.), Sense::click());
        resp.widget_info(|| {
            WidgetInfo::labeled(
                Role::Button,
                true,
                tr!("Best match: {}, {}", f.title(), f.meta_line(true)),
            )
        });
        let hot = ui.ctx().animate_bool_with_time(
            resp.id.with("hot"),
            resp.hovered() || resp.has_focus(),
            ui.style().animation_time,
        );
        let status = self.known(f);
        let p = ui.painter().clone();
        shadow(&p, r, radius, C::from_black_alpha(71), 32, 12);
        p.rect_filled(r, radius, SEAT);
        if !f.background.is_empty() {
            // The film's picture fills the far side and fades out toward the name.
            let from = if compact { w * 0.34 } else { 220. };
            let img = Rect::from_min_max(pos2(r.left() + from, r.top()), r.max);
            if let Some((tex, _)) = self.art.get(ui.ctx(), &f.background, 640) {
                art::cover(&p, img, &tex, radius as u8);
                p.rect_filled(img, radius, SEAT.gamma_multiply(0.38 - 0.14 * hot));
                let fade = Rect::from_min_max(
                    img.min,
                    pos2(img.left() + img.width() * 0.45, img.bottom()),
                );
                art::gradient(&p, fade, SEAT, C::TRANSPARENT, false);
            }
        }
        let art_rect = Rect::from_min_size(r.min + Vec2::splat(pad), poster);
        p.rect_filled(art_rect, POSTER_RADIUS, white(0.06));
        if let Some((tex, _)) =
            self.art
                .poster(ui.ctx(), f, art::poster_size(ui.ctx().pixels_per_point()))
        {
            art::cover(&p, art_rect, &tex, POSTER_RADIUS as u8);
        }
        p.rect_stroke(
            art_rect,
            POSTER_RADIUS,
            Stroke::new(1.0_f32, white(0.10)),
            StrokeKind::Inside,
        );
        let x = art_rect.right() + if compact { 14. } else { 20. };
        let room = (r.right() - pad - x).min(620.);
        // The badge: a star in the lamp and two words.
        let words = p.layout_no_wrap(tr!("Best match").to_owned(), strong(12.), WHITE);
        let tag = Rect::from_min_size(
            pos2(x, art_rect.top()),
            vec2(28. + words.size().x + 11., 26.),
        );
        p.rect_filled(tag, 13., mix(MIST, (16, 17, 22, 0.72), 0.20));
        p.rect_stroke(
            tag,
            13.,
            Stroke::new(1.0_f32, mix(MIST, (255, 255, 255, 0.16), 0.45)),
            StrokeKind::Inside,
        );
        icons::paint(
            &p,
            Rect::from_center_size(pos2(tag.left() + 15.5, tag.center().y), Vec2::splat(13.)),
            &icons::STAR,
            MIST,
            true,
        );
        p.galley(
            pos2(tag.left() + 28., tag.center().y - words.size().y / 2.),
            words,
            WHITE,
        );
        // The name on one line: large when it fits, smaller before it is cut short.
        let set = |size: f32| {
            let mut job = heading(&f.title(), head(size), WHITE);
            job.wrap.max_width = room;
            job.wrap.max_rows = 1;
            p.layout_job(job)
        };
        let mut name = set(if compact { 20. } else { 30. });
        if !compact && name.elided {
            name = set(22.);
        }
        let mut y = tag.bottom() + 6.;
        let tall = name.size().y;
        p.galley(pos2(x, y), name, WHITE);
        y += tall + 4.;
        facts(
            &p,
            pos2(x, y + 9.),
            &f.meta_line(true),
            score_of(f),
            14.,
            room,
        );
        rim(
            &p,
            r,
            radius,
            edge().lerp_to_gamma(white(0.30), hot),
            sheen(),
            1.,
        );
        if resp.has_focus() {
            ring(&p, r, radius);
        }
        // Play and Details sit on the card; the rest of the card opens the film.
        let size = if compact { Size::Small } else { Size::Normal };
        let tall = if compact { 38. } else { 48. };
        let mut row = ui.new_child(
            UiBuilder::new()
                .id_salt("best-match-actions")
                .max_rect(Rect::from_min_max(
                    pos2(x, art_rect.bottom() - tall),
                    pos2(r.right() - pad, art_rect.bottom()),
                ))
                .layout(Layout::left_to_right(Align::Center)),
        );
        row.spacing_mut().item_spacing.x = if compact { 8. } else { 10. };
        let label = if backend::in_progress(&status) {
            tr!("Resume")
        } else {
            tr!("Play")
        };
        // (A series nobody began opens on its episodes.)
        let list =
            is_episodic(&status.kind) && status.last_video_id.is_none() && status.seen_videos == 0;
        let label = if list { tr!("Episodes") } else { label };
        let play = Pill::new(label).look(Look::Accent).size(size);
        let play = activate(pill(&mut row, MIST, play));
        let details = activate(pill(
            &mut row,
            MIST,
            Pill::new(tr!("Details")).icon(&icons::INFO).size(size),
        ));
        if play && !list {
            self.play(&status, None, false);
        } else if play || details || activate(resp) {
            self.open(f.clone());
            self.jump_episodes = play;
        }
    }
    /// Posters with their facts, in as many columns as fit; only the rows on screen are built.
    fn tiles(&mut self, ui: &mut Ui, items: &[Film]) {
        let w = ui.available_width();
        let (gap, lead) = (16., GRID_LEAD);
        let width = poster_width(ui);
        let n = (((w + gap) / (width + gap)).floor() as usize).max(2);
        let row = card_height(width) + lead;
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 0.;
            for (i, films) in items.chunks(n).enumerate() {
                let outer = Rect::from_min_size(ui.next_widget_position(), vec2(w, row));
                if !ui.is_rect_visible(outer.expand(row)) {
                    ui.allocate_space(outer.size());
                    continue;
                }
                ui.push_id(i, |ui| {
                    ui.allocate_ui_with_layout(
                        vec2(w, row - lead),
                        Layout::left_to_right(Align::Min),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            for f in films {
                                self.poster(ui, f, width);
                            }
                        },
                    );
                });
                ui.add_space(lead);
            }
        });
    }
    /// A named row of posters with their facts, scrolled sideways.
    fn strip(&mut self, ui: &mut Ui, icon: &'static icons::Icon, name: &str, items: &[Film]) {
        if items.is_empty() {
            return;
        }
        ui.add_space(12.);
        named(ui, icon, name, None);
        let width = poster_width(ui);
        shelf_scroll(ui, ("search-strip", name), |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 16.;
                for f in items {
                    self.poster(ui, f, width);
                }
            });
        });
    }
    /// The titles opened from search lately, newest first. Kept between frames: the
    /// history holds whole catalog entries, too heavy to copy on every pass.
    fn recent(&self, ui: &Ui) -> Arc<Films> {
        let items = &self.history.items;
        let id = Id::unique("veylo-search-recent");
        // The history's length and newest entry tell whether it changed; the kept list's
        // first film is that entry, so no key is built to compare them.
        type Kept = (usize, Arc<Films>);
        let fresh = |k: &Kept| {
            k.0 == items.len()
                && match (k.1.first(), items.first()) {
                    (Some(a), Some(b)) => same(a, b) && a.addon_url == b.addon_url,
                    (None, None) => true,
                    _ => false,
                }
        };
        if let Some(kept) = ui.data(|d| d.get_temp::<Kept>(id)).filter(fresh) {
            return kept.1;
        }
        let list = Arc::new(films(items.iter().take(10).cloned().collect()));
        ui.data_mut(|d| d.insert_temp::<Kept>(id, (items.len(), list.clone())));
        list
    }
    /// Before a search: prompts (vibe), recent queries, recently opened titles, tonight's
    /// picks and the mood pictures.
    fn search_idle(&mut self, ui: &mut Ui) {
        let room = ui.available_width();
        let mut run = None;
        if self.vibe {
            ui.scope(|ui| {
                ui.set_max_width(room.min(760.));
                ui.add(
                    Label::new(
                        RichText::new(tr!("Say what you want in plain words. Veylo ranks the films in your installed catalogs by meaning, on this device. It is not a chatbot and cannot tell where a title streams; years and lengths in your words are hints, not filters."))
                            .size(14.)
                            .color(GREY),
                    )
                    .wrap(),
                );
            });
            ui.add_space(10.);
            named(ui, &icons::SPARKLES, tr!("Try asking"), None);
            ui.add_space(4.);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8., 8.);
                for q in PROMPTS.map(say) {
                    if query_chip(ui, &icons::SPARKLES, q, room) {
                        run = Some((q.to_owned(), true));
                    }
                }
            });
        }
        // (What was opened from here is forgotten with the words, so there may be none of those.)
        if !self.history.queries.is_empty() || !self.history.items.is_empty() {
            if self.vibe {
                ui.add_space(14.);
                named(ui, &icons::HISTORY, tr!("Recent searches"), None);
                ui.add_space(4.);
            } else {
                ui.add_space(6.);
            }
            const CLEAR: &str = "clear-searches";
            let confirming = armed(ui.ctx()).as_deref() == Some(CLEAR);
            let mut forget = false;
            let mut ask = false;
            let mut cancel = false;
            let chips = |ui: &mut Ui| {
                ui.spacing_mut().item_spacing = vec2(8., 8.);
                for q in self.history.queries.iter().take(8) {
                    let vibe = self.history.vibes.contains(q);
                    let mark = if vibe {
                        &icons::SPARKLES
                    } else {
                        &icons::HISTORY
                    };
                    if query_chip(ui, mark, q, room) {
                        run = Some((q.clone(), vibe));
                    }
                }
                if confirming {
                    let yes = pill(
                        ui,
                        MIST,
                        Pill::new(tr!("Clear"))
                            .icon(&icons::TRASH)
                            .size(Size::Small)
                            .look(Look::Danger),
                    );
                    let no = orb(
                        ui,
                        MIST,
                        &icons::CLOSE,
                        tr!("Keep history"),
                        Orb {
                            size: 36.,
                            bare: true,
                            ..Default::default()
                        },
                    );
                    if sure(yes) {
                        forget = true;
                    } else if activate(no) {
                        cancel = true;
                    }
                } else {
                    let bin = Orb {
                        size: 38.,
                        bare: true,
                        ..Default::default()
                    };
                    if activate(orb(ui, MIST, &icons::TRASH, tr!("Clear history"), bin)) {
                        ask = true;
                    }
                }
            };
            if room < 520. {
                // A phone keeps them on one line that is pushed sideways.
                scroller(ui, ScrollArea::horizontal())
                    .id_salt("search-recent-queries")
                    .show(ui, |ui| ui.horizontal(chips));
            } else {
                ui.horizontal_wrapped(chips);
            }
            if forget {
                backend::clear_history(&mut self.history);
            }
            if ask {
                arm(ui.ctx(), Some(CLEAR.into()));
            } else if forget || cancel {
                arm(ui.ctx(), None);
            }
        }
        if let Some((q, vibe)) = run {
            self.vibe = vibe;
            self.run(&q);
            return;
        }
        if self.vibe {
            self.moods(ui);
        } else {
            self.meet_people();
            self.idle_genres(ui);
            if !self.faces.1.is_empty() {
                named(ui, &icons::USERS, tr!("Actors and directors"), None);
                let people = self.faces.1.clone();
                self.faces_strip(ui, "idle", &people);
            }
        }
        let recent = self.recent(ui);
        self.strip(ui, &icons::HISTORY, tr!("Recent"), &recent);
        let picks: Films = self
            .picks
            .iter()
            .filter(|m| !recent.iter().any(|r| same(r, m)))
            .take(10)
            .cloned()
            .collect();
        self.strip(ui, &icons::SPARKLES, tr!("From your picks"), &picks);
        if !self.vibe {
            self.moods(ui);
        }
    }
    /// The genres as tiles: the most looked for, and the others on demand.
    fn idle_genres(&mut self, ui: &mut Ui) {
        ui.add_space(12.);
        named(ui, &icons::GRID, tr!("Genres"), None);
        ui.add_space(4.);
        let all = Id::unique("veylo-search-all-genres");
        let open = ui.data(|d| d.get_temp::<bool>(all)).unwrap_or(false);
        let themes: Vec<_> = crate::atlas::themes().collect();
        // Whole lines of them: two, or five where only two stand side by side.
        let across = place::tiles_across(ui.available_width());
        let lines = if across > 3 { 2 } else { 5 };
        let first = if open {
            themes.len()
        } else {
            (across * lines).min(themes.len())
        };
        self.genre_tiles(ui, &themes[..first]);
        ui.add_space(8.);
        let label = if open {
            tr!("Fewer genres")
        } else {
            tr!("More genres and themes")
        };
        if activate(pill(ui, MIST, Pill::new(label).size(Size::Small))) {
            ui.data_mut(|d| d.insert_temp(all, !open));
        }
    }
    /// The title whose picture each mood card shows: one that really carries the mood's
    /// genre, a different one per card. Chosen when the shelves change, not on every frame
    /// (it reads every shelf on Home).
    fn mood_art(&self, ui: &Ui, choices: &[(&str, &str); 4]) -> [Option<Film>; 4] {
        let stamp = (self.catalog_id, self.rows.len());
        let id = Id::unique("veylo-search-mood-art");
        type Kept = ((u64, usize), [Option<Film>; 4]);
        if let Some((_, art)) = ui.data(|d| d.get_temp::<Kept>(id)).filter(|k| k.0 == stamp) {
            return art;
        }
        let art = mood_pictures(self.rows.values().flat_map(|(_, list)| list), choices);
        ui.data_mut(|d| d.insert_temp::<Kept>(id, (stamp, art.clone())));
        art
    }
    /// Four moods to start from: a picture that carries the mood, its genre on a badge
    /// and the words that will be searched.
    fn moods(&mut self, ui: &mut Ui) {
        ui.add_space(12.);
        named(ui, &icons::SPARKLES, tr!("Search by mood"), None);
        ui.add_space(4.);
        let choices = [
            (word!("Quiet science fiction"), "Sci-Fi"),
            (word!("A neon city after midnight"), word!("Crime")),
            (word!("A slow-burning mystery"), word!("Mystery")),
            (word!("A summer in Italy"), word!("Romance")),
        ];
        let avail = ui.available_width();
        let cols = if avail < 460. {
            1
        } else if avail < 900. {
            2
        } else {
            4
        };
        let gap = 16.;
        let radius = 18.;
        let w = ((avail - gap * (cols - 1) as f32) / cols as f32).floor();
        let h = if cols == 1 {
            108.
        } else {
            (w * 0.52).clamp(132., 184.)
        };
        let art = self.mood_art(ui, &choices);
        let mut picked = None;
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing = vec2(gap, gap);
            for (row, pictures) in choices.chunks(cols).zip(art.chunks(cols)) {
                ui.horizontal(|ui| {
                    for (&(query, genre), media) in row.iter().zip(pictures) {
                        let (query, genre) = (say(query), say(genre));
                        let (r, response) = ui.allocate_exact_size(vec2(w, h), Sense::click());
                        response.widget_info(|| {
                            WidgetInfo::labeled(Role::Button, true, tr!("Search by mood: {query}"))
                        });
                        let hot = ui.ctx().animate_bool_with_time(
                            response.id.with("hot"),
                            response.hovered() || response.has_focus(),
                            ui.style().animation_time,
                        );
                        let p = ui.painter();
                        shadow(
                            p,
                            r,
                            radius,
                            C::from_black_alpha((80. + 70. * hot) as u8),
                            24,
                            10,
                        );
                        p.rect_filled(r, radius, SEAT);
                        if let Some(m) = media {
                            if let Some((tex, _)) = self.art.get(ui.ctx(), m.backdrop(), 560) {
                                art::cover(p, r, &tex, radius as u8);
                                // Resting pictures sit a little back; the hand brings them up.
                                p.rect_filled(
                                    r,
                                    radius,
                                    C::from_black_alpha((56. * (1. - hot)) as u8),
                                );
                            }
                        }
                        // The picture darkens toward the words; rounded like the card.
                        let foot = r.bottom() - radius;
                        art::gradient(
                            p,
                            Rect::from_min_max(
                                pos2(r.left(), r.top() + h * 0.22),
                                pos2(r.right(), foot),
                            ),
                            C::TRANSPARENT,
                            C::from_black_alpha(196),
                            true,
                        );
                        p.rect_filled(
                            Rect::from_min_max(pos2(r.left(), foot), r.max),
                            egui::CornerRadius {
                                nw: 0,
                                ne: 0,
                                sw: radius as u8,
                                se: radius as u8,
                            },
                            C::from_black_alpha(196),
                        );
                        badge(p, r.min + vec2(12., 12.), genre, None);
                        let name = limited(
                            p,
                            query,
                            head(if cols == 1 { 18. } else { 19. }),
                            WHITE,
                            w - 32.,
                            2,
                        );
                        p.galley(
                            pos2(r.left() + 16., r.bottom() - 14. - name.size().y),
                            name,
                            WHITE,
                        );
                        p.rect_stroke(
                            r,
                            radius,
                            Stroke::new(1.0_f32, white(0.11 + 0.17 * hot)),
                            StrokeKind::Inside,
                        );
                        if response.has_focus() {
                            ring(p, r, radius);
                        }
                        if activate(response) {
                            picked = Some(query);
                        }
                    }
                });
            }
        });
        if let Some(query) = picked {
            self.vibe = true;
            self.run(query);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn media(v: serde_json::Value) -> Media {
        Media::from_json(&v, "test").unwrap()
    }
    fn film(kind: &str, id: &str) -> Film {
        Arc::new(media(serde_json::json!({"id": id, "type": kind})))
    }
    #[test]
    fn search_tally_wording() {
        assert_eq!(tally(12, 12, false, "dune"), "12 results for “dune”");
        assert_eq!(tally(1, 1, false, "dune"), "1 result for “dune”");
        assert_eq!(tally(4, 12, false, "dune"), "4 of 12 results for “dune”");
        assert_eq!(tally(5, 5, true, "quiet"), "5 closest to “quiet”");
    }
    #[test]
    fn search_results_grouped_by_kind_in_order() {
        let list = vec![
            film("series", "a"),
            film("movie", "b"),
            film("channel", "c"),
            film("anime", "d"),
            film("movie", "e"),
        ];
        let ids = |g: &Films| g.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        let [films, series, anime, other] = by_kind(&list);
        assert_eq!(ids(&films), ["b", "e"]);
        assert_eq!(ids(&series), ["a"]);
        assert_eq!(ids(&anime), ["d"]);
        assert_eq!(ids(&other), ["c"]);
    }
    fn named(kind: &str, id: &str, name: &str) -> Film {
        Arc::new(media(
            serde_json::json!({"id": id, "type": kind, "name": name}),
        ))
    }
    #[test]
    fn shelves_single_out_the_best_match_and_group_the_rest() {
        let list = vec![
            named("series", "a", "Breaking Bad"),
            named("movie", "b", "El Camino"),
            named("channel", "c", "Bad TV"),
            named("series", "d", "Better Call Saul"),
        ];
        let page = Shelves::new(
            Default::default(),
            list.clone(),
            0,
            4,
            false,
            "breaking bad",
        );
        assert_eq!(page.best.as_ref().map(|m| m.id.as_str()), Some("a"));
        let ids = |g: &Films| g.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&page.groups[0]), ["b"]);
        assert_eq!(
            ids(&page.groups[1]),
            ["d"],
            "the best match is not listed again"
        );
        assert!(page.groups[2].is_empty());
        assert_eq!(ids(&page.groups[3]), ["c"]);
        assert_eq!(page.other, backend::type_label("channel"));
        assert_eq!(page.count, "4 results for “breaking bad”");
        assert_eq!(page.shown.len(), 4);
        // A query no title answers closely: no best match, everything grouped.
        let page = Shelves::new(Default::default(), list.clone(), 0, 9, false, "zzz");
        assert!(page.best.is_none());
        assert_eq!(page.groups.iter().map(Vec::len).sum::<usize>(), 4);
        assert_eq!(page.count, "4 of 9 results for “zzz”");
        // Vibe matches stay in one run, none singled out.
        let page = Shelves::new(Default::default(), list, 0, 4, true, "breaking bad");
        assert!(page.best.is_none() && page.groups.iter().all(Vec::is_empty));
        assert_eq!(page.shown.len(), 4);
    }
    #[test]
    fn mood_pictures_carry_their_genre_and_differ() {
        let film = |id: &str, genres: &[&str], background: &str| -> Film {
            Arc::new(media(
                serde_json::json!({"id": id, "type": "movie", "genres": genres, "background": background}),
            ))
        };
        let shelf = [
            film("a", &["Science Fiction"], "https://example.invalid/a.jpg"),
            film("b", &["Crime"], ""),
            film("c", &["Crime", "Mystery"], "https://example.invalid/c.jpg"),
            film("d", &["Mystery"], "https://example.invalid/d.jpg"),
        ];
        let choices = [
            ("q1", "Sci-Fi"),
            ("q2", "Crime"),
            ("q3", "Mystery"),
            ("q4", "Romance"),
        ];
        let ids = mood_pictures(shelf.iter(), &choices).map(|m| m.map(|m| m.id.clone()));
        // "Science Fiction" counts as Sci-Fi; no picture, no card art; a title is used once.
        assert_eq!(
            ids,
            [Some("a".into()), Some("c".into()), Some("d".into()), None]
        );
    }
    #[test]
    fn search_score_only_when_listed() {
        assert_eq!(score_of(&media(serde_json::json!({"id": "a"}))), None);
        assert_eq!(
            score_of(&media(
                serde_json::json!({"id": "a", "imdbRating": " 8.1 "})
            )),
            Some("8.1")
        );
        assert_eq!(
            score_of(&media(serde_json::json!({"id": "a", "imdbRating": ""}))),
            None
        );
    }
}
