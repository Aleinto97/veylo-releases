//! What stands over the shelves of a place opened from Search (see `app/places.rs`): a genre's
//! name above the headline of the title under the remote, or who a person is.
use super::tv_home::{unit, LEFT};
use super::tv_kit::TvKey;
use super::*;
use crate::app::places::{Place, Who};

/// The portrait, 1080p pixels, and what is written beside it.
const PORTRAIT: Rect = Rect {
    min: pos2(LEFT, 96.),
    max: pos2(LEFT + 300., 96. + 420.),
};
const COPY: f32 = LEFT + 300. + 56.;
const COPY_W: f32 = 940.;

impl App {
    /// A genre's name, above the headline.
    pub(super) fn tv_kicker(&self, p: &Painter, screen: Rect, name: &str) {
        let u = unit(p.ctx());
        let at = screen.min + vec2(LEFT, 78.) * u;
        let mark = Rect::from_min_size(at + vec2(0., -13.) * u, vec2(6., 26.) * u);
        p.rect_filled(mark, 3. * u, self.accent);
        p.text(
            at + vec2(22., 0.) * u,
            Align2::LEFT_CENTER,
            name,
            head(32. * u),
            WHITE,
        );
    }
    /// A person: the portrait, the name, what they do and a few lines about them. Where those are
    /// cut short, `more` is the button that opens them in full, by its id and whether the remote is
    /// on it; whether they were, and whether a pointer pressed it.
    pub(super) fn tv_person(
        &mut self,
        ctx: &Context,
        ui: &Ui,
        screen: Rect,
        who: &Who,
        more: Option<(Id, bool)>,
    ) -> (bool, bool) {
        let p = &ui.painter_at(screen);
        let u = unit(ctx);
        let at = |x: f32, y: f32| pos2(screen.left() + x * u, screen.top() + y * u);
        let r = Rect::from_min_max(
            at(PORTRAIT.left(), PORTRAIT.top()),
            at(PORTRAIT.right(), PORTRAIT.bottom()),
        );
        let photo = who
            .photo
            .as_deref()
            .and_then(|url| self.art.get(ctx, url, 342))
            .map(|(t, _)| t);
        // The portrait comes out of the card that was pressed.
        self.motion.mark(p, Part::Hero);
        let radius = 20. * u;
        let on_way = self.motion.flight(r, radius);
        let (frame, corner) = on_way.map_or((r, radius), |f| (f.rect, f.radius));
        portrait(p, frame, photo.as_ref(), &who.name, corner, u);
        self.motion.hero(Pane {
            rect: r,
            radius,
            picture: photo,
            keep: tv_title::FACE,
            soft: false,
        });
        self.motion.mark(p, Part::Words(0));
        // The name, as large as its two lines allow.
        let mut size = 72.;
        let name = loop {
            let mut job = heading(&who.name, display(size * u), WHITE);
            job.wrap.max_width = COPY_W * u;
            job.wrap.max_rows = 2;
            let g = p.layout_job(job);
            if (!g.elided && g.rows.len() <= 1) || size <= 52. {
                break g;
            }
            size -= 4.;
        };
        let line = who.line();
        let line = limited(p, &line, strong(28. * u), white(0.82), COPY_W * u, 1);
        let bio = copy(
            p,
            &who.bio,
            FontId::proportional(26. * u),
            SYNOPSIS,
            COPY_W * u,
            5,
            1.4,
        );
        let mut y = at(0., PORTRAIT.top() + 8.).y;
        let x = at(COPY, 0.).x;
        let tall = name.size().y;
        p.galley(pos2(x, y), name, WHITE);
        y += tall + 14. * u;
        if !who.line().is_empty() {
            let tall = line.size().y;
            p.galley(pos2(x, y), line, white(0.82));
            y += tall + 24. * u;
        }
        if who.bio.is_empty() {
            return (false, false);
        }
        let (cut, tall) = (bio.elided, bio.size().y);
        p.galley(pos2(x, y), bio, SYNOPSIS);
        let Some((id, on)) = more.filter(|_| cut) else {
            return (cut, false);
        };
        let word = tr!("Read it all");
        let size = vec2(tv_home::tv_pill_width(p, word, u), 60. * u);
        let r = Rect::from_min_size(pos2(x, y + tall + 22. * u), size);
        let resp = ui.interact(r, id, Sense::click());
        resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, word));
        let over = resp.hovered() && self.tv_pointing(ctx);
        tv_home::tv_glass_pill(p, r, word, on, over, u);
        (cut, resp.clicked_by(PointerButton::Primary))
    }
    /// A place with nothing on its shelves: somebody the index does not know, whose titles are
    /// still being looked for, or were not found. `keys` is false while something else has the
    /// remote.
    pub(super) fn tv_place_bare(&mut self, ui: &mut Ui, screen: Rect, place: &Place, keys: bool) {
        let ctx = ui.ctx().clone();
        let u = unit(&ctx);
        let p = ui.painter_at(screen);
        let mut back = false;
        if keys {
            for key in self.tv.keys.take_fresh(&ctx) {
                match key {
                    TvKey::Left => self.tv.channels.open_spine = true,
                    TvKey::Ok => back = !place.waiting,
                    _ => {}
                }
            }
            self.tv.keys.claim();
        }
        self.motion.mark(&p, Part::Room);
        p.rect_filled(screen, 0., C::from_gray(8));
        if let Some(who) = place.person() {
            self.tv_person(&ctx, ui, screen, who, None);
        }
        self.motion.mark(&p, Part::Words(1));
        let line = if place.waiting {
            tr!("Looking for their films…")
        } else {
            tr!("No titles found for this name.")
        };
        p.text(
            screen.min + vec2(LEFT, 620.) * u,
            Align2::LEFT_CENTER,
            line,
            head(32. * u),
            white(0.8),
        );
        if place.waiting {
            ctx.request_repaint_after(Duration::from_millis(200));
        } else {
            // Nothing was found, and that is no dead end.
            let word = tr!("Back");
            let size = vec2(tv_home::tv_pill_width(&p, word, u), 72. * u);
            let r = Rect::from_min_size(screen.min + vec2(LEFT, 676.) * u, size);
            let resp = ui.interact(r, Id::unique("tv-place-back"), Sense::click());
            resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, word));
            let pointing = self.tv_pointing(&ctx);
            let over = pointing && resp.hovered();
            tv_home::tv_glass_pill(&p, r, word, keys && !pointing, over, u);
            back |= resp.clicked_by(PointerButton::Primary);
        }
        if back {
            self.motion.then = Some(motion::Then::Back);
        }
    }
}
/// A portrait with rounded corners, or the initials where there is none.
pub(super) fn portrait(
    p: &Painter,
    r: Rect,
    photo: Option<&egui::TextureHandle>,
    name: &str,
    radius: f32,
    u: f32,
) {
    shadow(p, r, radius, C::from_black_alpha(120), 24, 8);
    p.rect_filled(r, radius, SEAT);
    match photo {
        Some(tex) => art::face(p, r, tex, radius.round() as u8),
        None => {
            p.text(
                r.center(),
                Align2::CENTER_CENTER,
                initials(name),
                head((r.width() * 0.3).max(18. * u)),
                white(0.5),
            );
        }
    }
    p.rect_stroke(r, radius, Stroke::new(1.0_f32, edge()), StrokeKind::Inside);
}
pub(super) fn initials(name: &str) -> String {
    name.split_whitespace()
        .filter_map(|w| w.chars().next())
        .take(2)
        .collect()
}
