//! The television's Settings: two panes. The categories stand at the left; Up and Down move
//! between them and the one with the remote shows at the right without OK. Right (or OK)
//! goes into the category's rows, where switches toggle on OK, a choice opens a panel at the
//! right edge (see `tv_kit::ask_choice`) and a text field opens the system keyboard. Left
//! from the rows' left edge comes back to the categories (see `tv_spine`).
use super::tv_home::{unit, LEFT};
use super::tv_kit::TvKey;
use super::*;

/// The categories, in the list's order.
pub(in crate::app) const CATS: [(&str, &icons::Icon); 5] = [
    ("Account", &icons::USERS),
    ("Playback", &icons::PLAY),
    ("Providers", &icons::STACK),
    ("Display", &icons::TV),
    ("Privacy & About", &icons::LOCK),
];
/// Where the right pane begins, 1080p pixels.
pub(in crate::app) const PANE: f32 = 504.;
/// The remote's place on Settings.
#[derive(Default)]
pub(in crate::app) struct SettingsNav {
    pub cat: usize,
    /// The remote is in the category's rows.
    pub inside: bool,
    /// Give the rows' first control the focus once they are laid out.
    enter: bool,
    /// Where the focused row was, to find it again when a changed value redraws it anew.
    at: Option<Pos2>,
}
#[derive(Debug, PartialEq)]
enum Ask {
    None,
    Spine,
}
/// One press on the category list. Pure.
fn step(nav: &mut SettingsNav, key: TvKey) -> Ask {
    match key {
        TvKey::Up | TvKey::PrevPage => nav.cat = nav.cat.saturating_sub(1),
        TvKey::Down | TvKey::NextPage => nav.cat = (nav.cat + 1).min(CATS.len() - 1),
        TvKey::Right | TvKey::Ok => {
            nav.inside = true;
            nav.enter = true;
        }
        TvKey::Left => return Ask::Spine,
        _ => {}
    }
    Ask::None
}
impl App {
    /// The category list at the left of Settings. The rows at the right are the page body.
    pub(super) fn tv_settings_list(&mut self, ui: &mut Ui, screen: Rect, keys: bool) {
        let ctx = ui.ctx().clone();
        let u = unit(&ctx);
        let lamp = self.accent;
        let at = |x: f32, y: f32| pos2(screen.left() + x * u, screen.top() + y * u);
        // Into the rows: the first control the page laid out takes the remote.
        if std::mem::take(&mut self.tv.settings.enter) {
            match tvnav::first(&tvnav::stops(&ctx)) {
                Some(id) => ctx.memory_mut(|m| m.request_focus(id)),
                None => self.tv.settings.inside = false,
            }
        }
        // A row whose value changed can come back as a new control: the remote stays on
        // whatever now stands where it was. With nothing there, the list has it again.
        if self.tv.settings.inside {
            let stops = tvnav::stops(&ctx);
            match ctx.memory(|m| m.focused()) {
                Some(f) => {
                    if let Some(s) = stops.iter().find(|s| s.id == f) {
                        self.tv.settings.at = Some(s.rect.center());
                    }
                }
                None => match self.tv.settings.at.and_then(|p| tvnav::at(&stops, p)) {
                    Some(id) => ctx.memory_mut(|m| m.request_focus(id)),
                    None => self.tv.settings.inside = false,
                },
            }
        } else {
            self.tv.settings.at = None;
            // While the list has the remote no row wears a focus ring (one the spine handed
            // back would also take OK).
            if keys {
                if let Some(f) = ctx.memory(|m| m.focused()) {
                    ctx.memory_mut(|m| m.surrender_focus(f));
                }
            }
        }
        let inside = self.tv.settings.inside;
        if keys && !inside && !self.tv.pointer.on {
            let was = self.tv.settings.cat;
            for k in self.tv.keys.take(&ctx) {
                if step(&mut self.tv.settings, k) == Ask::Spine {
                    self.tv.channels.open_spine = true;
                }
            }
            self.tv.keys.claim();
            if self.tv.settings.cat != was {
                ctx.request_repaint();
            }
        }
        let p = ui.painter_at(screen);
        p.text(
            at(LEFT, 96.),
            Align2::LEFT_TOP,
            "Settings",
            head(44. * u),
            WHITE,
        );
        p.text(
            at(LEFT, 154.),
            Align2::LEFT_TOP,
            format!("Version {}", env!("CARGO_PKG_VERSION")),
            strong(22. * u),
            white(0.55),
        );
        let dots = [
            self.has_account_attention(),
            false,
            self.has_addon_updates(),
            false,
            self.has_app_update(),
        ];
        let width = PANE - 40. - LEFT;
        for (i, (name, icon)) in CATS.iter().enumerate() {
            let r = Rect::from_min_size(at(LEFT, 210. + i as f32 * 86.), vec2(width, 74.) * u);
            let resp = ui.interact(r, Id::new(("tv-settings-cat", i)), Sense::click());
            let chosen = self.tv.settings.cat == i;
            let on = chosen && keys && !inside && !self.tv.pointer.on;
            let lit = f32::from(u8::from(on || (self.tv.pointer.on && resp.hovered())));
            let fill = if chosen {
                white(0.12).lerp_to_gamma(WHITE, lit)
            } else {
                white(0.0).lerp_to_gamma(WHITE, lit)
            };
            p.rect_filled(r, 16. * u, fill);
            if chosen && lit < 0.5 {
                // The category on show while the rows have the remote.
                let bar = Rect::from_min_size(
                    r.left_top() + vec2(0., 18. * u),
                    vec2(5. * u, r.height() - 36. * u),
                );
                p.rect_filled(bar, 3. * u, lamp);
            }
            let ink = if chosen { WHITE } else { white(0.7) }.lerp_to_gamma(C::BLACK, lit);
            icons::paint(
                &p,
                Rect::from_center_size(
                    pos2(r.left() + 40. * u, r.center().y),
                    Vec2::splat(28. * u),
                ),
                icon,
                ink,
                false,
            );
            p.text(
                pos2(r.left() + 72. * u, r.center().y),
                Align2::LEFT_CENTER,
                *name,
                strong(26. * u),
                ink,
            );
            if dots[i] {
                p.circle_filled(pos2(r.right() - 26. * u, r.center().y), 7. * u, AMBER);
            }
            resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, *name));
            if resp.clicked_by(PointerButton::Primary) {
                self.tv.settings.cat = i;
            }
        }
    }
    /// A setting's choices, in a panel at the right edge; OK picks one, Back keeps it.
    pub(super) fn tv_choice(&mut self, ctx: &Context) {
        if let Some(ask) = super::tv_kit::take_ask(ctx) {
            let rows = ask
                .options
                .iter()
                .map(|(k, name)| {
                    super::tv_kit::Row::new(name.clone())
                        .end(super::tv_kit::RowEnd::Check(*k == ask.current))
                })
                .collect();
            let panel = super::tv_kit::TvPanel::new(&ask.title, rows).at_current();
            self.tv.choice = Some((ask, panel));
        }
        let Some((ask, panel)) = self.tv.choice.as_mut() else {
            return;
        };
        let keys = if self.tv.pointer.on {
            vec![]
        } else {
            self.tv.keys.take(ctx)
        };
        self.tv.keys.claim();
        if let Some(super::tv_kit::PanelOut::Chosen(i)) =
            panel.show(ctx, Id::new("tv-choice"), &keys, self.accent)
        {
            if let Some((k, _)) = ask.options.get(i) {
                super::tv_kit::choose(ctx, &ask.key, k.clone());
            }
            self.tv.choice = None;
            ctx.request_repaint();
        }
    }
    /// Left from the rows' left edge: back to the categories (in place of the spine).
    pub(super) fn tv_settings_left(&mut self, ctx: &Context, from: Id) -> bool {
        if self.page != Page::Settings || !self.tv.settings.inside {
            return false;
        }
        self.tv.settings.inside = false;
        ctx.memory_mut(|m| m.surrender_focus(from));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_list_moves_within_its_categories_and_goes_in_on_right_or_ok() {
        let mut nav = SettingsNav::default();
        step(&mut nav, TvKey::Up);
        assert_eq!(nav.cat, 0);
        for _ in 0..9 {
            step(&mut nav, TvKey::Down);
        }
        assert_eq!(nav.cat, CATS.len() - 1);
        assert_eq!(step(&mut nav, TvKey::Left), Ask::Spine);
        step(&mut nav, TvKey::Right);
        assert!(nav.inside && nav.enter);
    }
}
