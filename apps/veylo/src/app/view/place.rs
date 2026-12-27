//! A genre's or a person's page where pages scroll (see `app/places.rs`): its name, or who the
//! person is, over shelves of what belongs to it. Also the tiles and the faces Search shows.
use super::tv_place::portrait;
use super::*;
use crate::app::places::{Place, Who};
use crate::atlas::{self, Theme};

/// A tile's narrowest width, its shape and the space between two.
const TILE: f32 = 176.;
const TILE_SHAPE: f32 = 0.52;
const TILE_GAP: f32 = 14.;
/// How many tiles stand beside each other in `width`.
pub(super) fn tiles_across(width: f32) -> usize {
    (((width + TILE_GAP) / (TILE + TILE_GAP)).floor() as usize).max(2)
}

impl App {
    pub(super) fn place_view(&mut self, ui: &mut Ui, place: &Place) {
        inset(ui, |ui| {
            ui.add_space(if ui.available_width() < 520. { 8. } else { 18. });
            match place.person() {
                Some(who) => self.who(ui, who),
                None => {
                    ui.label(heading(place.name(), display(38.), WHITE));
                }
            }
            for s in place.drawn().iter() {
                // (By its name: a shelf that joins them later sends none back to its start.)
                ui.push_id((place.id, &s.name), |ui| {
                    if s.films.is_empty() {
                        self.shelf_to_come(ui, say(&s.name));
                    } else {
                        self.shelf(ui, say(&s.name), &s.films);
                    }
                });
            }
            if place.shelves.is_empty() {
                ui.add_space(26.);
                line(
                    ui,
                    if place.waiting {
                        tr!("Looking for their films…")
                    } else {
                        tr!("No titles found for this name.")
                    },
                );
            }
        });
    }
    /// Who the person is: portrait, name, what they do and a few lines about them.
    fn who(&mut self, ui: &mut Ui, who: &Who) {
        let w = ui.available_width();
        let narrow = w < 620.;
        let pic = if narrow {
            vec2(104., 146.)
        } else {
            vec2(168., 236.)
        };
        let gap = if narrow { 16. } else { 28. };
        let room = (w - pic.x - gap).min(760.);
        let photo = who
            .photo
            .as_deref()
            .and_then(|url| self.art.get(ui.ctx(), url, 342))
            .map(|(t, _)| t);
        let p = ui.painter().clone();
        let mut job = heading(&who.name, display(if narrow { 26. } else { 40. }), WHITE);
        job.wrap.max_width = room;
        job.wrap.max_rows = 2;
        let name = p.layout_job(job);
        let does = limited(&p, &who.line(), strong(15.), white(0.82), room, 2);
        // On a phone the lines about them run under the portrait, the whole width.
        let (bio_w, bio_lines) = if narrow { (w, 6) } else { (room, 6) };
        let bio = copy(
            &p,
            &who.bio,
            FontId::proportional(15.),
            SYNOPSIS,
            bio_w,
            bio_lines,
            1.5,
        );
        let beside = name.size().y + 8. + does.size().y;
        let tall = if narrow {
            pic.y
                + if who.bio.is_empty() {
                    0.
                } else {
                    14. + bio.size().y
                }
        } else {
            pic.y.max(beside + 14. + bio.size().y)
        };
        // Cut short, the lines about them open in full under a press.
        let sense = if bio.elided {
            Sense::click()
        } else {
            Sense::hover()
        };
        let (r, resp) = ui.allocate_exact_size(vec2(w, tall + 6.), sense);
        resp.widget_info(|| {
            let said = [who.name.clone(), who.line(), who.bio.clone()];
            WidgetInfo::labeled(Role::Label, true, said.join(". "))
        });
        let face = Rect::from_min_size(r.min, pic);
        portrait(&p, face, photo.as_ref(), &who.name, 16., 1.);
        let mut at = face.right_top() + vec2(gap, 2.);
        let (name_h, does_h) = (name.size().y, does.size().y);
        p.galley(at, name, WHITE);
        at.y += name_h + 8.;
        p.galley(at, does, white(0.82));
        at.y += does_h + 14.;
        if narrow {
            at = face.left_bottom() + vec2(0., 14.);
        }
        let cut = bio.elided;
        p.galley(at, bio, SYNOPSIS);
        if cut && resp.has_focus() {
            ring(&p, r.expand(6.), 16.);
        }
        if cut && activate(resp) {
            self.in_full = Some(InFull {
                title: who.name.clone(),
                words: who.bio.clone(),
                code: None,
            });
        }
    }
    /// The genres as tiles, as many across as fit. The one pressed opens its page.
    pub(super) fn genre_tiles(&mut self, ui: &mut Ui, themes: &[&'static Theme]) {
        let w = ui.available_width();
        let gap = TILE_GAP;
        let across = tiles_across(w);
        let tile = ((w - gap * (across - 1) as f32) / across as f32).floor();
        let size = vec2(tile, (tile * TILE_SHAPE).round());
        let mut open = None;
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing = Vec2::splat(gap);
            for row in themes.chunks(across) {
                ui.horizontal(|ui| {
                    for theme in row {
                        if self.genre_tile(ui, theme, size) {
                            open = Some(theme.browse());
                        }
                    }
                });
            }
        });
        if let Some(page) = open {
            self.open_genre(page);
        }
    }
    fn genre_tile(&mut self, ui: &mut Ui, theme: &Theme, size: Vec2) -> bool {
        let (r, resp) = ui.allocate_exact_size(size, Sense::click());
        let name = say(theme.name);
        resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
        if !ui.is_rect_visible(r) {
            reveal(&resp);
            return false;
        }
        let hot = warm(ui, resp.id.with("hot"), resp.hovered() || resp.has_focus());
        let tex = self
            .art
            .get(ui.ctx(), &theme.backdrop(), 480)
            .map(|(t, _)| t);
        // The television's tile at this width's scale.
        let u = (size.x / 340.).clamp(0.52, 0.8);
        let from = motion::painted(ui.ctx(), ui.layer_id());
        let pane = tv_search::genre_tile(ui.painter(), r, tex, name, 0., u);
        let p = ui.painter();
        p.rect_filled(r, 16. * u, white(0.07 * hot));
        if resp.has_focus() {
            ring(p, r, 16. * u);
        }
        let pressed = activate(resp);
        if pressed || self.motion.awaits(|| name.to_owned()) {
            self.motion.card(ui.painter(), name, pane, from);
        }
        pressed
    }
    /// A row of people with what each does; the one pressed opens their page.
    pub(super) fn faces_strip(&mut self, ui: &mut Ui, salt: &str, people: &[atlas::Person]) {
        let mut open = None;
        shelf_scroll(ui, ("faces", salt), |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 16.;
                for who in people {
                    let photo = who.portrait(330);
                    let does = who.role().label();
                    if self.person(ui, who.name(), does, photo.as_deref()) {
                        open = Some(*who);
                    }
                }
            });
        });
        if let Some(who) = open {
            if !self.query.trim().is_empty() {
                backend::remember_query(&mut self.history, who.name(), false);
            }
            self.open_known(who);
        }
    }
}
