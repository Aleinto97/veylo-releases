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
    /// Give one of the rows' controls the focus once they are laid out.
    enter: bool,
    /// Where the focused control of each category was: to find it again when a changed value
    /// redraws it anew, and when the remote comes back from the list (each keeps its scroll too).
    at: [Option<Pos2>; CATS.len()],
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
    /// From the rows back to the categories.
    pub(super) fn leave(&mut self, ctx: &Context) {
        self.inside = false;
        ctx.memory_mut(|m| {
            if let Some(f) = m.focused() {
                m.surrender_focus(f);
            }
        });
        ctx.request_repaint();
    }
    /// From the categories into the rows on show: on where the remote was in them, or at the first
    /// control the page laid out.
    fn go_in(&mut self, ctx: &Context) {
        let stops = tvnav::stops(ctx);
        let there = self.at[self.cat].and_then(|p| tvnav::near(&stops, p));
        match there.or_else(|| tvnav::first(&stops)) {
            Some(id) => {
                ctx.memory_mut(|m| m.request_focus(id));
                // (The page follows the focus from the next frame on.)
                ctx.request_repaint();
            }
            None => self.inside = false,
        }
    }
    /// Keep the remote on a control of the rows, or give it back to the categories.
    fn follow(&mut self, ctx: &Context) {
        let stops = tvnav::stops(ctx);
        match ctx.memory(|m| m.focused()) {
            // Out of a field that was typed in, egui's own travel can go on to a category's name.
            Some(f) if (0..CATS.len()).any(|i| cat_id(i) == f) => self.leave(ctx),
            // (A field that has just opened is no stop yet: it keeps the remote.)
            Some(f) => {
                if let Some(s) = stops.iter().find(|s| s.id == f) {
                    self.at[self.cat] = Some(s.rect.center());
                }
            }
            // A row whose value changed can come back as a new control, and a button that was
            // pressed may be greyed out for now: the remote stays on whatever stands there or
            // nearest. With nothing left to press, the list has it again.
            None => match self.at[self.cat].and_then(|p| tvnav::near(&stops, p)) {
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
        // The pointer went from over a category, or from over a row's control.
        if let Some(i) = (0..CATS.len()).find(|i| self.tv_dropped(&ctx, cat_id(*i))) {
            self.tv.settings.cat = i;
            self.tv.settings.inside = false;
        } else if let Some(at) = self.tv.pointer.dropped_at {
            if let Some(id) = tvnav::at(&tvnav::stops(&ctx), at) {
                self.tv.settings.inside = true;
                ctx.memory_mut(|m| m.request_focus(id));
            }
        }
        if std::mem::take(&mut self.tv.settings.enter) {
            self.tv.settings.go_in(&ctx);
        }
        if self.tv.settings.inside {
            self.tv.settings.follow(&ctx);
        } else {
            // While the list has the remote no row wears a focus ring (one the spine handed
            // back would also take OK).
            if keys {
                if let Some(f) = ctx.memory(|m| m.focused()) {
                    ctx.memory_mut(|m| m.surrender_focus(f));
                }
            }
        }
        let inside = self.tv.settings.inside;
        let pointing = self.tv_pointing(&ctx);
        if keys && !inside {
            let was = self.tv.settings.cat;
            for (k, again) in self.tv.keys.take_all(&ctx) {
                // (Held on from the rows, or down the list, Left goes no further than here.)
                if step(&mut self.tv.settings, k) == Ask::Spine && !again {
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
            let on = chosen && keys && !inside && !pointing;
            let lit = f32::from(u8::from(on || (pointing && resp.hovered())));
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
        let keys = self.tv.keys.take(ctx);
        self.tv.keys.claim();
        let out = panel.show(ctx, Id::unique("tv-choice"), &keys, self.accent);
        if let Some(out) = out {
            if let super::tv_kit::PanelOut::Chosen(i) = out {
                if let Some((k, _)) = ask.options.get(i) {
                    super::tv_kit::choose(ctx, &ask.key, k.clone());
                }
            }
            self.tv.choice = None;
            ctx.request_repaint();
        }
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
        nav.follow(&ctx);
        assert!(nav.inside);
        ctx.memory_mut(|m| m.request_focus(cat_id(3)));
        nav.follow(&ctx);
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
            let mut input = egui::RawInput {
                events: key.map(press).into_iter().collect(),
                ..Default::default()
            };
            tvnav::swallow(&ctx, &mut input);
            let _ = crate::run_headless(&ctx, input, |ui| {
                tvnav::page_layer(ui.ctx(), ui.layer_id());
                if tvnav::step(ui.ctx(), Id::unique("bar")) == Some(tvnav::Step::Out) {
                    nav.leave(ui.ctx());
                }
                if nav.inside {
                    nav.follow(ui.ctx());
                }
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

    /// Regression: Left to the categories and Right again lit nothing until the next press, and
    /// then the first control, far above where the remote had been.
    #[test]
    fn the_remote_goes_back_into_the_rows_where_it_was() {
        crate::TEST_TV.set(true);
        let ctx = Context::default();
        let mut nav = SettingsNav {
            inside: true,
            cat: 2,
            ..Default::default()
        };
        let id = |i: usize| Id::unique(("stop", i));
        // A page scrolled down: its first control is out of sight. Tells whether another frame comes.
        let frame = |nav: &mut SettingsNav| {
            let out = crate::run_headless(&ctx, egui::RawInput::default(), |ui| {
                tvnav::page_layer(ui.ctx(), ui.layer_id());
                if std::mem::take(&mut nav.enter) {
                    nav.go_in(ui.ctx());
                }
                if nav.inside {
                    nav.follow(ui.ctx());
                }
                for (i, y) in [-300., 60., 120.].into_iter().enumerate() {
                    let r = Rect::from_min_size(pos2(0., y), vec2(90., 40.));
                    tvnav::note(&ui.interact(r, id(i), Sense::click()));
                }
                tvnav::close_frame(ui.ctx());
            });
            out.viewport_output[&egui::ViewportId::ROOT]
                .repaint_delay
                .is_zero()
        };
        let focused = || ctx.memory(|m| m.focused());
        ctx.memory_mut(|m| m.request_focus(id(2)));
        for _ in 0..4 {
            frame(&mut nav);
        }
        assert!(!frame(&mut nav), "nothing moves");
        nav.leave(&ctx);
        frame(&mut nav);
        assert_eq!(focused(), None);
        step(&mut nav, TvKey::Right);
        assert!(frame(&mut nav), "the page has yet to follow");
        assert_eq!(focused(), Some(id(2)));
        // Another category has a place of its own, the first time its first control.
        nav.leave(&ctx);
        step(&mut nav, TvKey::Down);
        step(&mut nav, TvKey::Right);
        frame(&mut nav);
        assert_eq!(focused(), Some(id(0)));
        crate::TEST_TV.set(false);
    }

    /// Regression: a button that greyed itself out when it was pressed (Check updates) threw the
    /// remote back to the list of categories.
    #[test]
    fn a_control_that_greys_out_leaves_the_remote_near_it() {
        crate::TEST_TV.set(true);
        let ctx = Context::default();
        let mut nav = SettingsNav {
            inside: true,
            ..Default::default()
        };
        let id = |i: usize| Id::unique(("stop", i));
        let frame = |nav: &mut SettingsNav, busy: bool| {
            let _ = crate::run_headless(&ctx, egui::RawInput::default(), |ui| {
                tvnav::page_layer(ui.ctx(), ui.layer_id());
                nav.follow(ui.ctx());
                for (i, y) in [0., 60., 300.].into_iter().enumerate() {
                    let r = Rect::from_min_size(pos2(0., y), vec2(90., 40.));
                    let ours = UiBuilder::new().max_rect(r);
                    let ours = if busy && i == 0 {
                        ours.disabled()
                    } else {
                        ours
                    };
                    let ui = ui.new_child(ours);
                    tvnav::note(&ui.interact(r, id(i), Sense::click()));
                }
                tvnav::close_frame(ui.ctx());
            });
        };
        ctx.memory_mut(|m| m.request_focus(id(0)));
        frame(&mut nav, false);
        frame(&mut nav, false);
        for _ in 0..3 {
            frame(&mut nav, true);
        }
        assert_eq!(
            (nav.inside, ctx.memory(|m| m.focused())),
            (true, Some(id(1)))
        );
        crate::TEST_TV.set(false);
    }
}
