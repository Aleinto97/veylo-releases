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
    (word!("Account"), &icons::USERS),
    (word!("Playback"), &icons::CLAPPER),
    (word!("Providers"), &icons::STACK),
    (word!("Display"), &icons::TV),
    (word!("Privacy & About"), &icons::LOCK),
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
fn cat_id(i: usize) -> Id {
    Id::unique(("tv-settings-cat", i))
}
impl SettingsNav {
    /// Keep the remote on a control of the rows, or give it back to the categories.
    fn follow(&mut self, ctx: &Context, keys: bool) {
        let stops = tvnav::stops(ctx);
        match ctx.memory(|m| m.focused()) {
            // Left from a row: egui's own travel went on to a category's name.
            Some(f) if (0..CATS.len()).any(|i| cat_id(i) == f) => {
                self.inside = false;
                ctx.memory_mut(|m| m.surrender_focus(f));
                ctx.request_repaint();
            }
            Some(f) => {
                let Some(s) = stops.iter().find(|s| s.id == f) else {
                    return;
                };
                self.at = Some(s.rect.center());
                // From the left end of its row Left goes back. egui would look in the rows above
                // and below as well, and light a control there.
                let left = keys
                    && !ctx.text_edit_focused()
                    && ctx.input(|i| i.key_pressed(Key::ArrowLeft));
                let beside = |r: &Rect| {
                    r.center().x < s.rect.left() && r.y_range().contains(s.rect.center().y)
                };
                if left && !stops.iter().any(|o| beside(&o.rect)) {
                    self.inside = false;
                    ctx.memory_mut(|m| {
                        m.surrender_focus(f);
                        m.move_focus(egui::FocusDirection::None);
                    });
                    ctx.request_repaint();
                }
            }
            // A row whose value changed can come back as a new control: the remote stays on
            // whatever now stands where it was. With nothing there, the list has it again.
            None => match self.at.and_then(|p| tvnav::at(&stops, p)) {
                Some(id) => ctx.memory_mut(|m| m.request_focus(id)),
                None => self.inside = false,
            },
        }
    }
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
        if self.tv.settings.inside {
            self.tv.settings.follow(&ctx, keys);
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
            tr!("Settings"),
            head(44. * u),
            WHITE,
        );
        p.text(
            at(LEFT, 154.),
            Align2::LEFT_TOP,
            tr!("Version {}", env!("CARGO_PKG_VERSION")),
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
            let resp = ui.interact(r, cat_id(i), Sense::click());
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
                say(name),
                strong(26. * u),
                ink,
            );
            if dots[i] {
                p.circle_filled(pos2(r.right() - 26. * u, r.center().y), 7. * u, AMBER);
            }
            resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, say(name)));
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
            panel.show(ctx, Id::unique("tv-choice"), &keys, self.accent)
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
    /// Regression: egui's own Left landed on a category's name, which the page did not know:
    /// nothing was lit and Up, Down and OK did nothing.
    #[test]
    fn left_from_a_row_goes_back_to_the_categories() {
        let ctx = Context::default();
        let mut nav = SettingsNav {
            inside: true,
            ..Default::default()
        };
        // A field that has just opened is no stop yet: it keeps the remote.
        let field = Id::unique("field");
        ctx.memory_mut(|m| m.request_focus(field));
        nav.follow(&ctx, true);
        assert!(nav.inside);
        ctx.memory_mut(|m| m.request_focus(cat_id(3)));
        nav.follow(&ctx, true);
        assert!(!nav.inside && ctx.memory(|m| m.focused()).is_none());
        step(&mut nav, TvKey::Down);
        assert_eq!(nav.cat, 1);
    }
    /// Regression: Left from a row with nothing beside it lit a control two rows down.
    #[test]
    fn left_goes_back_from_the_left_end_of_any_row() {
        crate::TEST_TV.set(true);
        let ctx = Context::default();
        let mut nav = SettingsNav {
            inside: true,
            ..Default::default()
        };
        // A choice at the right edge, and under it a row of two buttons.
        let at = [(500., 0.), (300., 60.), (420., 60.)];
        let id = |i: usize| Id::unique(("stop", i));
        let frame = |nav: &mut SettingsNav, key: Option<Key>| {
            let press = |key| egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            };
            let input = egui::RawInput {
                events: key.map(press).into_iter().collect(),
                ..Default::default()
            };
            let _ = crate::run_headless(&ctx, input, |ui| {
                tvnav::page_layer(ui.ctx(), ui.layer_id());
                nav.follow(ui.ctx(), true);
                for (i, (x, y)) in at.into_iter().enumerate() {
                    let r = Rect::from_min_size(pos2(x, y), vec2(90., 40.));
                    tvnav::note(&ui.interact(r, id(i), Sense::click()));
                }
                tvnav::close_frame(ui.ctx());
            });
        };
        let focused = || ctx.memory(|m| m.focused());
        ctx.memory_mut(|m| m.request_focus(id(2)));
        frame(&mut nav, None);
        frame(&mut nav, None);
        frame(&mut nav, Some(Key::ArrowLeft));
        assert_eq!((nav.inside, focused()), (true, Some(id(1))));
        for from in [1, 0] {
            nav.inside = true;
            ctx.memory_mut(|m| m.request_focus(id(from)));
            frame(&mut nav, None);
            frame(&mut nav, Some(Key::ArrowLeft));
            assert_eq!((nav.inside, focused()), (false, None), "from {from}");
        }
        crate::TEST_TV.set(false);
    }
}
