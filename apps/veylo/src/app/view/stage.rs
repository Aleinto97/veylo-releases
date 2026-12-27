//! The picture at the head of a page: full-bleed artwork that dissolves into the room,
//! with the film's name, its facts and the viewing actions anchored to the bottom-left.
//! Every row keeps its place whatever arrives late (artwork, logo, scores).
use super::*;

/// A well-formed IMDb id, the only kind that may be placed in a picture URL.
fn imdb(m: &Film) -> Option<&str> {
    let id = m.id.split(':').next().unwrap_or(&m.id);
    (id.len() > 2
        && id.len() <= 12
        && id.starts_with("tt")
        && id[2..].bytes().all(|b| b.is_ascii_digit()))
    .then_some(id)
}
/// Ease the film light toward `target` so switching titles re-lights the room
/// instead of snapping. Honours the reduced-motion animation time.
pub(super) fn ease(ctx: &Context, target: C) -> C {
    let time = ctx.global_style().animation_time * 2.4;
    let ch = |i: usize, v: u8| {
        ctx.animate_value_with_time(Id::unique(("film-light", i)), v as f32, time)
            .round() as u8
    };
    C::from_rgb(ch(0, target.r()), ch(1, target.g()), ch(2, target.b()))
}
/// How long a new film's picture takes to cross-fade over the last one.
const CROSS_FADE: f32 = 0.42;
/// How long the first picture takes to rise out of the dark.
const REVEAL: f32 = 0.24;
/// How long each hero still stays on screen before rotating on Title Details.
const STILL_ROTATE_SECS: f64 = 9.0;

/// Primary Play / Resume CTA label and target episode id for a film or series. `seen`: its
/// episodes watched, where they are known. Without a target Play itself finds out which it is.
pub(in crate::app) fn series_primary_cta(
    m: &Film,
    f: &Film,
    meta: Option<&TitleMeta>,
    seen: Option<&HashSet<String>>,
) -> (String, Option<String>) {
    use crate::picks_rules::GoesOn;
    if !is_episodic(&m.kind) {
        return (
            if backend::in_progress(f) {
                tr!("Resume")
            } else {
                tr!("Play")
            }
            .to_owned(),
            None,
        );
    }
    let list = meta.map_or(&[][..], |t| &t.episodes);
    let nothing = HashSet::new();
    let now = backend::now_secs();
    match crate::picks_rules::goes_on(f, list, seen.unwrap_or(&nothing), now) {
        GoesOn::Resume(video) => {
            let label = backend::episode_label(&video)
                .map_or_else(|| tr!("Resume").to_owned(), |tag| tr!("Resume {tag}"));
            (label, Some(video))
        }
        GoesOn::Play { episode, .. } => (tr!("Play {}", episode.label()), Some(episode.id.clone())),
        GoesOn::Done => {
            let first = list.iter().find(|e| e.season > 0).or(list.first());
            (tr!("Watch again").to_owned(), first.map(|e| e.id.clone()))
        }
        // Whichever it is: Play finds out.
        GoesOn::Unknown => (tr!("Play").to_owned(), None),
    }
}

/// Where a series' page stands: the season it opens on, and the episode that is up next, if one is
/// (what [`series_primary_cta`] plays, but for "Watch again").
pub(super) fn up_next<'a>(
    f: &Media,
    episodes: &'a [backend::Episode],
    seen: Option<&HashSet<String>>,
) -> (Option<i64>, Option<&'a backend::Episode>) {
    use crate::picks_rules::GoesOn;
    let nothing = HashSet::new();
    let now = backend::now_secs();
    let find = |id: &str| episodes.iter().find(|e| e.id == id);
    let next = match crate::picks_rules::goes_on(f, episodes, seen.unwrap_or(&nothing), now) {
        GoesOn::Resume(video) => find(&video),
        GoesOn::Play { episode, .. } => Some(episode),
        GoesOn::Done | GoesOn::Unknown => None,
    };
    // Everything seen: where the viewer was last, which is no special.
    let regular = || episodes.iter().filter(|e| e.season > 0);
    let last = || {
        let was = f.last_video_id.as_deref().and_then(find);
        let was = was.filter(|e| e.season > 0);
        was.or_else(|| regular().rfind(|e| crate::picks_rules::aired(e, now)))
    };
    (next.or_else(last).map(|e| e.season), next)
}
impl App {
    /// What Play says and plays for `m` (`f`: the library's copy of it), by all that is known of
    /// it here: its page's episodes and marks, else what the library goes on with.
    pub(super) fn play_of(&self, m: &Film, f: &Film) -> (String, Option<String>) {
        let on_page = self.detail.as_ref().is_some_and(|d| same(d, m));
        match self.meta.as_deref().filter(|_| on_page) {
            Some(t) => series_primary_cta(m, f, Some(t), self.seen.of(&m.key())),
            None => match self.next_up(f) {
                Some(next) => (tr!("Play {}", next.tag), None),
                None => series_primary_cta(m, f, None, None),
            },
        }
    }
}

/// A window with no height to give away: a phone on its side.
pub(super) fn is_low(ctx: &Context) -> bool {
    ctx.content_rect().height() < 500. && !crate::is_tv()
}

/// What the viewer asked of the stage beyond its own buttons.
pub(super) enum Turn {
    /// A poster in the tray, by its place.
    Choose(usize),
    Next,
}
fn shade(alpha: f32) -> C {
    C::from_black_alpha((alpha.clamp(0., 1.) * 255.).round() as u8)
}
/// How long a title's logo and its words may be waited for before what there is stands in.
const HOLD: Duration = Duration::from_millis(850);
impl App {
    /// The film's own title treatment, best source first, and whether its slot is held
    /// empty for now. A pending picture holds the slot briefly so the name does not flash
    /// as text and then as a logo. Metahub's address is only written out when the sources
    /// before it give nothing.
    pub(super) fn title_mark(
        &mut self,
        ctx: &Context,
        m: &Film,
        meta: Option<&TitleMeta>,
    ) -> (Option<egui::TextureHandle>, bool) {
        let extra = self.extra_shared(m);
        let found_logo = extra.as_deref().and_then(|a| a.logo.as_deref());
        let settled = self.extra_settled(m);
        let firsts = [
            found_logo.unwrap_or_default(),
            meta.map_or("", |t| t.logo.as_str()),
            m.raw["logo"].as_str().unwrap_or_default(),
        ];
        let mut metahub = String::new();
        let mut waiting = !settled;
        let mut mark = None;
        for i in 0..4 {
            let url: &str = if i < 3 {
                firsts[i]
            } else {
                if let Some(id) = imdb(m) {
                    metahub = format!("https://images.metahub.space/logo/medium/{id}/img");
                }
                &metahub
            };
            if !url.starts_with("https://") || firsts[..i.min(3)].contains(&url) {
                continue;
            }
            // Cinemeta's logos are close to a megabyte each: one is asked for only when the
            // title's details, which name a light one, have come without.
            if waiting && url.starts_with("https://images.metahub.space/logo/") {
                break;
            }
            match self.art.get(ctx, url, art::LOGO_SIZE) {
                Some((tex, _)) => {
                    if self.art.scene(&tex).logo_ok && (0.65..9.).contains(&tex.aspect_ratio()) {
                        mark = Some(tex);
                        break;
                    }
                }
                None if !self.art.unavailable(url, art::LOGO_SIZE) => {
                    waiting = true;
                    break;
                }
                None => {}
            }
        }
        if self
            .titled
            .as_ref()
            .is_none_or(|(k, _)| k != film_key(&mut self.key_buf, m))
        {
            self.titled = Some((m.key(), Instant::now()));
        }
        let held = self
            .titled
            .as_ref()
            .map_or(Duration::ZERO, |(_, at)| at.elapsed());
        // In Italian a logo that may be the English one waits for the Italian to say it is there.
        if crate::lang::italian() && !settled && held < HOLD {
            mark = None;
        }
        let hold = mark.is_none() && waiting && held < HOLD;
        if hold {
            ctx.request_repaint_after(HOLD - held);
        }
        (mark, hold)
    }
    /// The synopsis to show for a title. In Italian it is TMDB's Italian one, which comes with the
    /// artwork: while that is on its way nothing is shown for a moment, as with the logo, so the
    /// catalog's English does not turn into Italian under the eye. `meta` is the title's details,
    /// where its page has them.
    pub(super) fn synopsis(&mut self, ctx: &Context, m: &Film, meta: Option<&TitleMeta>) -> String {
        let own = m.description.trim();
        let told = meta.map_or("", |t| t.description.trim());
        if crate::lang::italian() {
            let extra = self.extra_shared(m);
            if let Some(it) = extra.as_deref().and_then(|a| a.overview.as_deref()) {
                return it.trim().to_owned();
            }
            // What the page's details say is Italian already, where there is Italian to have.
            if !told.is_empty() {
                return told.to_owned();
            }
            let since = self
                .titled
                .as_ref()
                .filter(|(k, _)| k == film_key(&mut self.key_buf, m))
                .map_or(Duration::ZERO, |(_, at)| at.elapsed());
            if !self.extra_settled(m) && since < HOLD {
                ctx.request_repaint_after(HOLD - since);
                return String::new();
            }
        }
        if own.is_empty() { told } else { own }.to_owned()
    }
    /// The picture is skipped once it scrolls out of view. It is laid out in its own id
    /// scope so that everything beneath it keeps the same widget ids either way, and
    /// keyboard focus further down the page survives the picture leaving the screen.
    pub(super) fn hero(
        &mut self,
        ui: &mut Ui,
        m: &Film,
        reason: &str,
        detail: bool,
        tray: &[Film],
    ) -> Option<Turn> {
        ui.push_id("stage", |ui| self.picture(ui, m, reason, detail, tray))
            .inner
    }
    fn picture(
        &mut self,
        ui: &mut Ui,
        m: &Film,
        reason: &str,
        detail: bool,
        tray: &[Film],
    ) -> Option<Turn> {
        let w = ui.available_width();
        let narrow = w <= 960.;
        let g = gutter(ui);
        let viewport = ui.ctx().content_rect();
        // Edge to edge the picture also runs up under the status bar; it grows by as much,
        // so its copy keeps its place below the header.
        let bars = system_insets(ui.ctx());
        // Home's 16:9 filmstrip switcher: beside the copy, or under it on a narrow screen.
        let low = is_low(ui.ctx());
        let strip_count = if !detail && tray.len() > 1 && !low {
            tray.len().min(4)
        } else {
            0
        };
        let strip_gap = 6.;
        let frame_w = if strip_count > 0 {
            let max_w = if narrow { 108. } else { 112. };
            ((w - 2. * g - strip_gap * (strip_count - 1) as f32) / strip_count as f32)
                .clamp(64., max_w)
        } else {
            0.
        };
        let frame_h = (frame_w * 9. / 16.).round();
        let tray_size = if strip_count > 0 {
            vec2(
                strip_count as f32 * frame_w + (strip_count - 1) as f32 * strip_gap,
                frame_h + 10., // 7px gap + 3px lamp playhead
            )
        } else {
            Vec2::ZERO
        };
        let below = narrow && tray_size.x > 0.;
        let h = bars.top
            + if low {
                // Its button is on the first screen all the same.
                (viewport.height() - bars.top - bars.bottom - 8.).max(300.)
            } else if detail {
                (viewport.height() * 0.68).clamp(440., 680.)
            } else {
                let least = if w < 400. {
                    600.
                } else if below {
                    560.
                } else if narrow {
                    540.
                } else {
                    440.
                };
                (viewport.height() * 0.64).clamp(least, 660.)
            };
        let (r, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
        // Mesh and texture edges must share a physical pixel boundary.
        let r = r.round_to_pixels(ui.ctx().pixels_per_point());
        if !ui.is_rect_visible(r) {
            return None;
        }
        self.wash = None;
        let p = ui.painter_at(r);
        let resolution = if w * ui.ctx().pixels_per_point() >= 1900. {
            2400
        } else if w < 700. {
            1080
        } else {
            1660
        };
        // Shared handles to the film's sources: borrowed below, never copied per frame.
        let extra = self.extra_shared(m);
        let base_backdrop =
            if self.art.unavailable(m.backdrop(), resolution) && !m.poster.is_empty() {
                m.poster.as_str()
            } else {
                m.backdrop()
            };
        // Optional 9s hero still rotation on Title Details when stills exist and motion is enabled.
        let mut active_backdrop: &str = base_backdrop;
        if detail && !self.reduce_motion && !self.software_ui {
            if let Some(stills) = extra
                .as_deref()
                .map(|a| a.stills.as_slice())
                .filter(|s| !s.is_empty())
            {
                let mut pool: Vec<&str> = Vec::with_capacity(1 + stills.len().min(6));
                if !base_backdrop.is_empty() {
                    pool.push(base_backdrop);
                }
                for s in stills.iter().take(6) {
                    if s.starts_with("https://") && !pool.contains(&s.as_str()) {
                        pool.push(s.as_str());
                    }
                }
                if pool.len() > 1 {
                    let rot_id = Id::unique("hero-still-rotate");
                    let cur_key = m.key();
                    let started = ui.ctx().data_mut(|d| {
                        let entry = d.get_temp::<(String, Instant)>(rot_id);
                        match entry {
                            Some((k, at)) if k == cur_key => at,
                            _ => {
                                let now = Instant::now();
                                d.insert_temp(rot_id, (cur_key, now));
                                now
                            }
                        }
                    });
                    let elapsed = started.elapsed().as_secs_f64();
                    let slot_idx = ((elapsed / STILL_ROTATE_SECS) as usize) % pool.len();
                    let next_wait = STILL_ROTATE_SECS - (elapsed % STILL_ROTATE_SECS);
                    ui.ctx()
                        .request_repaint_after(Duration::from_secs_f64(next_wait.max(0.1)));
                    // Warm up the next still slightly ahead of time so cross-fade is seamless.
                    let next_url = pool[(slot_idx + 1) % pool.len()];
                    if next_wait < 2.5 {
                        let _ = self.art.get(ui.ctx(), next_url, resolution);
                    }
                    let candidate = pool[slot_idx];
                    if !self.art.unavailable(candidate, resolution) {
                        active_backdrop = candidate;
                    }
                }
            }
        }
        let art = self.art.get(ui.ctx(), active_backdrop, resolution);
        let scene = art
            .as_ref()
            .map(|(tex, _)| self.art.scene(tex))
            .unwrap_or_default();
        let (tagline, certificate) = extra
            .as_deref()
            .map(|a| (a.tagline.as_deref(), a.certificate.as_deref()))
            .unwrap_or_default();
        let meta = self.meta.clone().filter(|_| detail);
        // Start the slower lookups (scores, chart rank, collection, series status) with the film's page.
        let depth = if detail {
            self.depth(m).map(|d| {
                (
                    d.scores.tomatometer,
                    d.scores.metascore,
                    d.rank,
                    d.series_status.clone(),
                )
            })
        } else {
            None
        };
        let (mark, hold) = self.title_mark(ui.ctx(), m, meta.as_deref());
        // The film lends the interface its lamp: one colour, eased between titles.
        let accent = ease(ui.ctx(), scene.lamp.unwrap_or(MIST));
        self.accent = accent;

        // The picture covers the stage and dissolves downward into the room.
        let mask: &[(f32, f32)] = if detail {
            &[(0., 1.), (0.45, 1.), (0.72, 0.6), (0.9, 0.149), (1., 0.)]
        } else {
            &[(0., 1.), (0.54, 1.), (1., 0.)]
        };
        let rows: &[f32] = if detail {
            &[0., 0.45, 0.72, 0.9, 1.]
        } else {
            &[0., 0.54, 1.]
        };
        debug_assert!(rows.iter().zip(mask).all(|(r, s)| *r == s.0));
        // The picture on stage, kept so the next film can cross-fade over it.
        let current = Id::unique("hero-current");
        let previous = Id::unique("hero-previous");
        let still = self.reduce_motion || self.software_ui;
        let mut art = art;
        // A title's page opens with this picture: it grows out of the poster that was pressed.
        let flight = if detail {
            self.motion.mark(&p, Part::Room);
            self.motion.flight(r, 0.)
        } else {
            None
        };
        let (frame, p) = match &flight {
            Some(f) => (f.rect, p.with_clip_rect(viewport)),
            None => (r, p),
        };
        let lent = Id::unique("hero-lent");
        if let Some(card) = flight.as_ref().and_then(|f| f.card.clone()) {
            // The poster first, lent until the page's own picture comes up over it.
            self.revealed = None;
            ui.ctx().data_mut(|d| {
                d.remove::<(egui::TextureHandle, Vec2)>(previous);
                d.remove::<(egui::TextureHandle, Vec2)>(current);
                if let Some(t) = &card.picture {
                    d.insert_temp(current, (t.clone(), card.keep));
                    d.insert_temp(lent, t.id());
                    // It is there already: it does not rise as a first picture does.
                    let then = Instant::now().checked_sub(Duration::from_secs(1));
                    self.revealed = Some((t.id(), then.unwrap_or_else(Instant::now)));
                }
            });
        }
        let alone = flight.as_ref().is_some_and(|f| f.alone);
        if detail && (alone || art.is_none()) {
            let ctx = ui.ctx();
            let kept = ctx.data(|d| d.get_temp::<(egui::TextureHandle, Vec2)>(current));
            let ours = ctx.data(|d| d.get_temp::<egui::TextureId>(lent));
            if let Some((t, _)) = kept.filter(|(t, _)| ours == Some(t.id())) {
                art = Some((t, MIST));
            }
        }
        if let Some(f) = &flight {
            f.ground(&p);
        }
        if let Some((tex, _)) = &art {
            let ctx = ui.ctx();
            if self.revealed.is_some_and(|(id, _)| id != tex.id()) {
                let was = ctx.data(|d| d.get_temp::<(egui::TextureHandle, Vec2)>(current));
                match was.filter(|(old, _)| !still && old.id() != tex.id()) {
                    Some(old) => ctx.data_mut(|d| {
                        d.insert_temp(previous, old);
                    }),
                    None => ctx.data_mut(|d| d.remove::<(egui::TextureHandle, Vec2)>(previous)),
                }
                self.revealed = Some((tex.id(), Instant::now()));
            }
            if ctx
                .data(|d| d.get_temp::<(egui::TextureHandle, Vec2)>(current))
                .is_none_or(|(t, _)| t.id() != tex.id())
            {
                let keep = vec2(scene.focus.x, 0.3);
                ctx.data_mut(|d| d.insert_temp(current, (tex.clone(), keep)));
            }
            let (_, at) = *self
                .revealed
                .get_or_insert_with(|| (tex.id(), Instant::now()));
            let elapsed = at.elapsed().as_secs_f32();
            let mut shown = 1.;
            let mut wash = 1.;
            let mut under = None;
            if !still {
                match ctx.data(|d| d.get_temp::<(egui::TextureHandle, Vec2)>(previous)) {
                    // Between films: the new picture comes up over the old one.
                    Some(old) if elapsed < CROSS_FADE => {
                        shown = ease_out(elapsed / CROSS_FADE);
                        wash = 0.5 + 0.5 * shown;
                        under = Some(old);
                        ctx.request_repaint();
                    }
                    Some(_) => {
                        ctx.data_mut(|d| d.remove::<(egui::TextureHandle, Vec2)>(previous));
                    }
                    // The first picture rises out of the room.
                    None if elapsed < REVEAL => {
                        let t = elapsed / REVEAL;
                        shown = 1. - 0.62 * (1. - t).powi(2);
                        wash = shown;
                        ctx.request_repaint();
                    }
                    None => {}
                }
            }
            self.wash = Some((scene.wash, wash));
            // In the poster's place it has edges; at home it dissolves into the page.
            let (soft, up) = flight.as_ref().map_or((1., 1.), |f| (f.way, f.up));
            let mask = |y: f32| egui::lerp(1.0..=art::ramp(mask, y), soft) * up;
            let shape = frame.aspect_ratio();
            if let Some((old, keep)) = &under {
                let uv = art::cover_uv(old.aspect_ratio(), shape, keep.x, keep.y);
                art::sheet(&p, frame, &[0., 1.], rows, Some((old.id(), uv)), |_, y| {
                    white(mask(y))
                });
            }
            let keep = ui
                .ctx()
                .data(|d| d.get_temp::<(egui::TextureHandle, Vec2)>(current));
            let keep = keep.map_or(vec2(scene.focus.x, 0.3), |(_, k)| k);
            let uv = art::cover_uv(tex.aspect_ratio(), shape, keep.x, keep.y);
            art::sheet(&p, frame, &[0., 1.], rows, Some((tex.id(), uv)), |_, y| {
                white(mask(y) * shown)
            });
        }
        if detail {
            self.motion.hero(Pane {
                rect: r,
                radius: 0.,
                picture: art.as_ref().map(|(t, _)| t.clone()),
                keep: vec2(scene.focus.x, 0.3),
                soft: true,
            });
            self.motion.mark(&p, Part::Shade);
        }
        let p = ui.painter_at(r);
        if art.is_some() {
            // Shade for the copy: from the left, and (on the stage) from above and below.
            if detail {
                let across = [(0., 0.91), (0.5, 0.48), (0.85, 0.)];
                art::sheet(&p, r, &[0., 0.5, 0.85], rows, None, |x, y| {
                    shade(art::ramp(&across, x) * art::ramp(mask, y))
                });
            } else {
                let across = [(0., 0.84), (0.44, 0.46), (0.78, 0.10), (1., 0.10)];
                art::sheet(&p, r, &[0., 0.44, 0.78, 1.], rows, None, |x, y| {
                    shade(art::ramp(&across, x) * art::ramp(mask, y))
                });
                let down = [(0., 0.52), (0.28, 0.), (0.72, 0.28), (1., 0.72)];
                art::sheet(
                    &p,
                    r,
                    &[0., 1.],
                    &[0., 0.28, 0.54, 0.72, 1.],
                    None,
                    |_, y| shade(art::ramp(&down, y) * art::ramp(mask, y)),
                );
            }
        } else {
            // Nothing on stage yet: the next picture rises out of the dark instead of
            // crossing over a film the viewer has already left.
            ui.ctx().data_mut(|d| {
                d.remove::<(egui::TextureHandle, Vec2)>(current);
                d.remove::<(egui::TextureHandle, Vec2)>(previous);
            });
        }

        if detail {
            self.motion.mark(&p, Part::Words(0));
        }
        let left = r.left() + g;
        let beside = if below || tray_size.x == 0. {
            0.
        } else {
            tray_size.x + 32.
        };
        let reach = w - 2. * g - beside;
        let column = reach.min(if detail { 780. } else { 640. });
        let data = meta.as_deref();
        let rating = extra
            .as_deref()
            .and_then(|a| a.rating.as_deref())
            .or_else(|| m.raw.get("imdbRating").and_then(|v| v.as_str()))
            .filter(|s| !s.is_empty())
            .or_else(|| data.map(|t| t.rating.as_str()).filter(|s| !s.is_empty()));
        let runtime = m.raw["runtime"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| data.map(|t| t.runtime.as_str()).filter(|s| !s.is_empty()));
        let genres = data
            .filter(|t| !t.genres.is_empty())
            .map_or(&m.genres, |t| &t.genres);
        let f = self.known(m);

        // Laid out from the bottom up, so nothing moves as artwork and facts arrive.
        let mut y = r.bottom()
            - if detail {
                12.
            } else if below {
                tray_size.y + 48.
            } else {
                34.
            };
        let bar;
        let mut facts = 0.;
        if detail {
            bar = Rect::from_min_size(pos2(left, y - 56.), vec2(reach, 56.));
            facts = bar.top() - 22. - 34.;
            y = facts - 18.;
            let fits = |t: &&str| !low && !t.is_empty() && t.chars().count() < 140;
            if let Some(words) = tagline.filter(fits) {
                let line = copy(
                    &p,
                    words,
                    FontId::proportional(18.),
                    WHITE.gamma_multiply(0.86),
                    column.min(620.),
                    2,
                    1.3,
                );
                y -= line.size().y;
                p.galley(pos2(left, y), line, WHITE);
                y -= 12.;
            }
        } else {
            // Why this film is here, said quietly under the actions.
            y -= if low { 0. } else { 38. };
            if !reason.is_empty() && !low {
                icons::paint(
                    &p,
                    Rect::from_min_size(pos2(left, y + 2.5), Vec2::splat(13.)),
                    &icons::SPARKLES,
                    mix(accent, (242, 239, 234, 0.55), 0.65),
                    true,
                );
                let why = copy(
                    &p,
                    reason,
                    FontId::proportional(13.),
                    WHITE.gamma_multiply(0.54),
                    column - 19.,
                    2,
                    1.38,
                );
                p.galley(pos2(left + 19., y), why, WHITE);
            }
            bar = Rect::from_min_size(pos2(left, y - 8. - 56.), vec2(reach, 56.));
            y = bar.top() - 12. - if low { 0. } else { 50. };
            let synopsis = self.synopsis(ui.ctx(), m, None);
            if !synopsis.is_empty() && !low {
                let body = copy(
                    &p,
                    &synopsis,
                    FontId::proportional(16.),
                    WHITE.gamma_multiply(0.84),
                    column.min(560.),
                    2,
                    1.48,
                );
                p.galley(pos2(left, y), body, WHITE);
            }
            // One line of facts: the rating in amber and pearl, the rest a shade quieter.
            y -= 8. + 24.;
            let size = 14.5;
            let mut job = egui::text::LayoutJob::default();
            job.wrap.max_width = column;
            job.wrap.max_rows = 1;
            let mut first = true;
            if let Some(rate) = rating {
                job.append(rate, 19., egui::TextFormat::simple(strong(size), WHITE));
                first = false;
            }
            let year = m.first_year().map(|y| y.to_string());
            let words = [year.as_deref(), genres.first().map(|g| say(g)), runtime];
            for word in words.into_iter().flatten() {
                if !first {
                    job.append(
                        "·",
                        9.,
                        egui::TextFormat::simple(strong(size), WHITE.gamma_multiply(0.38)),
                    );
                }
                job.append(
                    word,
                    if first { 0. } else { 9. },
                    egui::TextFormat::simple(strong(size), WHITE.gamma_multiply(0.82)),
                );
                first = false;
            }
            let line = p.layout_job(job);
            if rating.is_some() {
                icons::paint(
                    &p,
                    Rect::from_center_size(pos2(left + 7., y + 12.), Vec2::splat(14.)),
                    &icons::STAR,
                    AMBER,
                    true,
                );
            }
            p.galley(pos2(left, y + 12. - line.size().y * 0.5), line, WHITE);
            y -= 8.;
        }
        // The film's own title treatment, held to the bottom-left of a fixed slot.
        let slot = vec2(
            if detail { 460_f32 } else { 400. }.min(column),
            if detail {
                144_f32
            } else if narrow {
                108.
            } else {
                120.
            }
            .min((y - r.top() - 92. - bars.top).max(56.)),
        );
        if hold {
            // The logo is on its way: keep its place rather than flash the name as text.
        } else if let Some(tex) = mark {
            let size = tex.resolution_vec2() * (slot / tex.resolution_vec2()).min_elem().min(1.6);
            let from = motion::painted(ui.ctx(), ui.layer_id());
            let at = Rect::from_min_size(pos2(left, y - size.y), size);
            p.image(tex.id(), at, art::full(), C::WHITE);
            self.motion.name(&p, m.key(), at, from);
        } else {
            let wide = viewport.width();
            let mut size = if detail {
                (wide * 0.056).clamp(42., 74.)
            } else {
                (wide * 0.054).clamp(40., 62.)
            };
            let name = loop {
                let mut job = heading(&m.title(), display(size), WHITE);
                job.wrap.max_width = column;
                job.wrap.max_rows = 2;
                job.sections[0].format.line_height = Some(size.round());
                let galley = p.layout_job(job);
                if (!galley.elided && galley.size().y <= slot.y + 8.) || size <= 26. {
                    break galley;
                }
                size -= 2.;
            };
            p.galley(pos2(left, y - name.size().y), name, WHITE);
        }
        if detail {
            // The row runs on to the screen's edge: on a phone, where the facts do not fit, they
            // carry on past it and read as a row to swipe, not one cut off short of the edge.
            let row = Rect::from_min_max(pos2(left, facts), pos2(r.right(), facts + 34.));
            let mut line = ui.new_child(
                UiBuilder::new()
                    .id_salt("facts")
                    .max_rect(row)
                    .layout(Layout::left_to_right(Align::Center)),
            );
            scroller(&line, ScrollArea::horizontal())
                .id_salt("facts")
                .show(&mut line, |ui| {
                    ui.spacing_mut().item_spacing.x = 8.;
                    if let Some(rt) = runtime {
                        chip(ui, Some(&icons::CLOCK), rt);
                    }
                    if let Some(year) = m.first_year() {
                        chip(ui, Some(&icons::CALENDAR), &year.to_string());
                    }
                    if m.kind == "series" {
                        chip(ui, Some(&icons::TV), tr!("Series"));
                    } else {
                        chip(ui, Some(&icons::FILM), tr!("Film"));
                    }
                    if !genres.is_empty() {
                        chip(
                            ui,
                            Some(&icons::TAG),
                            &genres
                                .iter()
                                .take(3)
                                .map(|g| say(g))
                                .collect::<Vec<_>>()
                                .join(", "),
                        );
                    }
                    if let Some(n) = depth.as_ref().and_then(|d| d.2) {
                        chip(ui, Some(&icons::TROPHY), &tr!("#{n} today"));
                    }
                    if let Some(rated) = certificate.filter(|c| !c.is_empty()) {
                        chip(ui, None, rated);
                    }
                    if let Some(status) = depth
                        .as_ref()
                        .and_then(|d| d.3.as_deref())
                        .filter(|s| !s.is_empty())
                    {
                        chip(ui, None, status);
                    }
                    scores_pill(
                        ui,
                        rating,
                        depth.as_ref().and_then(|d| d.0),
                        depth.as_ref().and_then(|d| d.1),
                    );
                });
        }
        let mut turn = None;
        let mut actions = ui.new_child(
            UiBuilder::new()
                .id_salt("actions")
                .max_rect(bar)
                .layout(Layout::left_to_right(Align::Center)),
        );
        let ui = &mut actions;
        ui.spacing_mut().item_spacing.x = if w <= 430. { 8. } else { 10. };
        let (mut label, target_ep) = self.play_of(m, &f);
        // A narrow phone has no room for every word here, and what ran over left the screen: an
        // episode goes without "Resume" (the button's light says it), Details becomes its icon.
        let after = Orb::default().size + ui.spacing().item_spacing.x;
        let play = |label: &str| Pill::new(label).width(ui);
        if detail && target_ep.is_some() && play(&label) + 3. * after > bar.width() {
            if let Some((_, episode)) = label.split_once(' ') {
                label = episode.to_owned();
            }
        }
        let details = Pill::new(tr!("Details")).icon(&icons::INFO).width(ui);
        let gap = ui.spacing().item_spacing.x;
        let spelled = play(&label) + gap + details + 2. * after <= bar.width();
        if action(ui, &label, false, accent, true) {
            self.play_here(&f, target_ep);
        }
        if detail {
            if feedback(ui, &f, Change::Saved, f.saved, accent) {
                self.change(&f, Change::Saved);
            }
            if feedback(ui, &f, Change::Like, f.liked > 0, accent) {
                self.change(&f, Change::Like);
            }
            if feedback(ui, &f, Change::Dislike, f.liked < 0, accent) {
                self.change(&f, Change::Dislike);
            }
            if w >= 980. {
                self.detail_actions(ui, &f);
            }
        } else {
            let pressed = if spelled {
                action(ui, word!("Details"), false, accent, false)
            } else {
                activate(orb(
                    ui,
                    accent,
                    &icons::INFO,
                    tr!("Details"),
                    Orb::default(),
                ))
            };
            if pressed {
                self.open(m.clone());
            }
            let picks = self.page == Page::Picks;
            if picks && w > 520. {
                if feedback(ui, &f, Change::Saved, f.saved, accent) {
                    self.change(&f, Change::Saved);
                }
                if feedback(ui, &f, Change::Like, f.liked > 0, accent) {
                    self.change(&f, Change::Like);
                }
            }
            if feedback(ui, &f, Change::Dislike, f.liked < 0, accent) {
                self.change(&f, Change::Dislike);
            }
            // Past the four of the tray: a finger or a key turns to them, a mouse has this.
            if picks && w > 520. && action(ui, word!("Next pick"), false, accent, false) {
                turn = Some(Turn::Next);
            }
        }
        if strip_count > 0 {
            let at = pos2(
                if below {
                    left
                } else {
                    r.right() - g - tray_size.x
                },
                r.bottom() - 34. - tray_size.y,
            );
            let selected_idx = tray
                .iter()
                .take(strip_count)
                .position(|film| same(film, m))
                .unwrap_or(0);
            let step = frame_w + strip_gap;
            let decode_w = ((frame_w * ui.ctx().pixels_per_point()).round() as u32).clamp(240, 480);
            let mut scrubbed_idx: Option<usize> = None;
            // The thumbnail under the pointer or the remote's focus, named under the tray.
            let mut hot_idx: Option<usize> = None;

            for (i, film) in tray.iter().take(strip_count).enumerate() {
                let card =
                    Rect::from_min_size(at + vec2(i as f32 * step, 0.), vec2(frame_w, frame_h));
                let resp = ui
                    .interact(
                        card,
                        ui.scope_id().with(("filmstrip", i)),
                        Sense::click_and_drag(),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                let on = i == selected_idx;
                resp.widget_info(|| WidgetInfo::selected(Role::Button, true, on, film.title()));
                let hot = ui.ctx().animate_bool_with_time(
                    resp.id.with("hot"),
                    resp.hovered() || resp.has_focus(),
                    ui.style().animation_time,
                );
                if hot_idx.is_none() && (resp.has_focus() || resp.hovered()) {
                    hot_idx = Some(i);
                }
                p.rect_filled(card, 6., SEAT);
                let still_url = if !film.backdrop().is_empty() {
                    film.backdrop()
                } else {
                    &film.poster
                };
                if let Some((tex, _)) = self.art.get(ui.ctx(), still_url, decode_w) {
                    let uv = art::cover_uv(tex.aspect_ratio(), card.aspect_ratio(), 0.5, 0.35);
                    p.add(
                        egui::epaint::RectShape::filled(card, 6, C::WHITE)
                            .with_texture(tex.id(), uv),
                    );
                } else {
                    let name = limited(&p, &film.title(), head(11.5), WHITE, frame_w - 10., 2);
                    p.galley(card.center() - name.size() * 0.5, name, WHITE);
                }
                // Match Flutter's dimming: 0 selected, 0.18 hovered, 0.42 idle.
                let dim = if on { 0. } else { 0.42 - 0.24 * hot };
                if dim > 0.005 {
                    p.rect_filled(card, 6., C::from_black_alpha((dim * 255.).round() as u8));
                }
                p.rect_stroke(
                    card,
                    6.,
                    Stroke::new(
                        1.0_f32,
                        if on {
                            white(0.32)
                        } else {
                            white(0.12 + 0.12 * hot)
                        },
                    ),
                    StrokeKind::Inside,
                );
                if resp.has_focus() {
                    ring(&p, card, 6.);
                }
                if resp.dragged() {
                    if let Some(pos) = ui.input(|inp| inp.pointer.interact_pos()) {
                        let idx = ((pos.x - at.x) / step)
                            .floor()
                            .clamp(0., (strip_count - 1) as f32)
                            as usize;
                        scrubbed_idx = Some(idx);
                    }
                } else if activate(resp) {
                    if on {
                        self.open(film.clone());
                    } else {
                        turn = Some(Turn::Choose(i));
                    }
                }
            }
            if let Some(idx) = scrubbed_idx.filter(|&idx| idx != selected_idx) {
                turn = Some(Turn::Choose(idx));
            }
            // Sliding lamp playhead beneath the stills (3px tall, bright edge caps).
            let target_x = selected_idx as f32 * step;
            let playhead_x = ui.ctx().animate_value_with_time(
                Id::unique("filmstrip-playhead"),
                target_x,
                if still { 0. } else { 0.22 },
            );
            let line_r = Rect::from_min_size(
                pos2(at.x + playhead_x, at.y + frame_h + 7.),
                vec2(frame_w, 3.),
            );
            p.rect_filled(line_r, 1.5, accent);
            // Subtle bright cap shimmer at the leading & trailing ends of the playhead.
            let cap_w = (frame_w * 0.14).min(12.);
            p.rect_filled(
                Rect::from_min_size(line_r.min, vec2(cap_w, 3.)),
                1.5,
                WHITE.gamma_multiply(0.35),
            );
            p.rect_filled(
                Rect::from_min_size(pos2(line_r.right() - cap_w, line_r.top()), vec2(cap_w, 3.)),
                1.5,
                WHITE.gamma_multiply(0.35),
            );
            // The name of another thumbnail in hand, on one line in the stage's own margin
            // under the playhead, so a pointer or a remote knows a film before choosing it and
            // no row above or below moves. The chosen film is not named here: the stage
            // already carries its title.
            if let Some(film) = hot_idx
                .filter(|&i| i != selected_idx)
                .and_then(|i| tray.get(i))
            {
                let words = limited(&p, &film.title(), strong(13.), WHITE, tray_size.x, 1);
                let top = line_r.bottom() + 7.;
                p.galley(pos2(at.x, top), words, WHITE);
            }
        }
        turn
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn test_media(kind: &str, id: &str) -> Media {
        Media::from_json(
            &json!({"id": id, "type": kind, "name": "Test", "addon_url": "https://a.invalid"}),
            "",
        )
        .unwrap()
    }

    fn ep(id: &str, season: i64, number: i64) -> backend::Episode {
        backend::Episode {
            id: id.into(),
            season,
            number,
            title: format!("Ep {number}"),
            original_title: String::new(),
            thumbnail: String::new(),
            overview: String::new(),
            released: "2024-01-01".into(),
        }
    }

    #[test]
    fn series_cta_starts_at_s1_e1_and_advances_after_watched() {
        let m = Arc::new(test_media("series", "tt1"));
        let meta = TitleMeta {
            episodes: vec![ep("tt1:1:1", 1, 1), ep("tt1:1:2", 1, 2)],
            ..Default::default()
        };
        assert_eq!(
            series_primary_cta(&m, &m, Some(&meta), None),
            ("Play S1 E1".into(), Some("tt1:1:1".into()))
        );

        let mut in_prog = (*m).clone();
        in_prog.last_video_id = Some("tt1:1:1".into());
        in_prog.position_ms = 600_000;
        in_prog.duration_ms = 2_400_000;
        let in_prog = Arc::new(in_prog);
        assert_eq!(
            series_primary_cta(&m, &in_prog, Some(&meta), None),
            ("Resume S1 E1".into(), Some("tt1:1:1".into()))
        );

        let mut finished = (*m).clone();
        finished.last_video_id = Some("tt1:1:1".into());
        finished.video_watched = true;
        let finished = Arc::new(finished);
        assert_eq!(
            series_primary_cta(&m, &finished, Some(&meta), None),
            ("Play S1 E2".into(), Some("tt1:1:2".into()))
        );
        // The next one comes out one day: it is not offered.
        let mut ahead = meta.clone();
        ahead.episodes[1].released = "2999-01-01".into();
        assert_eq!(
            series_primary_cta(&m, &finished, Some(&ahead), None),
            ("Watch again".into(), Some("tt1:1:1".into()))
        );
        // Marked by hand, never played here.
        let seen = HashSet::from(["tt1:1:1".to_owned()]);
        assert_eq!(
            series_primary_cta(&m, &m, Some(&meta), Some(&seen))
                .1
                .as_deref(),
            Some("tt1:1:2")
        );
    }
}
