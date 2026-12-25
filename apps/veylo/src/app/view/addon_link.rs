//! "Install add-on?": the confirmation a `stremio://` or `veylo://install?url=…` link opens (the
//! installers register both schemes; desktop gets the link as an argument, Android as the
//! intent's data). Any web page can fire such a link, so nothing is fetched until the viewer asks
//! to inspect the add-on, and nothing is installed until they press Install.
use super::*;

/// The link waiting for an answer and what is known about its add-on so far.
pub(crate) struct AddonLink {
    /// The normalized https manifest URL (`addons::parse_deep_link`). Never shown or logged:
    /// configured add-on links can carry keys. The dialog names only its host.
    pub(crate) url: String,
    host: String,
    phase: Phase,
    /// Whether the dialog's first button has had the focus (TV remotes start there).
    focused: bool,
}

#[derive(Clone, PartialEq)]
enum Phase {
    /// Nothing fetched yet.
    Ask,
    Reading,
    Unreadable(String),
    Read(addons::ManifestPreview, Option<String>),
    Installing(addons::ManifestPreview),
}

impl AddonLink {
    pub(crate) fn new(url: String) -> Self {
        let host = addons::host_of(&url);
        Self {
            url,
            host,
            phase: Phase::Ask,
            focused: false,
        }
    }
    pub(in crate::app) fn previewed(&mut self, preview: Result<addons::ManifestPreview, String>) {
        if self.phase == Phase::Reading {
            self.phase = match preview {
                Ok(p) => Phase::Read(p, None),
                Err(e) => Phase::Unreadable(e),
            };
        }
    }
    pub(in crate::app) fn failed(&mut self, error: String) {
        if let Phase::Installing(p) = &self.phase {
            self.phase = Phase::Read(p.clone(), Some(error));
        }
    }
}

/// What was pressed in the dialog.
enum Act {
    Cancel,
    Inspect,
    Install,
}

impl App {
    /// The dialog over everything but the player, while a link waits.
    pub(super) fn addon_link_modal(&mut self, ctx: &Context, screen: Rect) {
        let Some(link) = self.addon_link.as_mut() else {
            return;
        };
        let mut act = None;
        let first_focus = !std::mem::replace(&mut link.focused, true);
        egui::Area::new(Id::unique("addon-link-modal"))
            .order(Order::Foreground)
            .fixed_pos(screen.min)
            .constrain(false)
            .show(ctx, |ui| {
                ui.set_clip_rect(screen);
                // The scrim takes every click and tap: the page under it is out of reach.
                let _ = ui.interact(screen, Id::unique("addon-link-scrim"), Sense::click());
                ui.painter()
                    .rect_filled(screen, 0., C::from_black_alpha(170));
                let w = (screen.width() - 32.).min(520.);
                let inner = w - 44.;
                let body_lines = match &link.phase {
                    Phase::Read(p, _) | Phase::Installing(p) if !p.description.is_empty() => 3.,
                    _ => 1.,
                };
                let h = 64. + 24. + 26. * body_lines + 30. + 56.;
                let card = Rect::from_center_size(screen.center(), vec2(w, h));
                let _ = ui.interact(card, Id::unique("addon-link-card"), Sense::click());
                let p = ui.painter();
                shadow(p, card, 26., C::from_black_alpha(140), 32, 12);
                p.rect_filled(card, 26., C::from_rgba_unmultiplied(18, 19, 24, 248));
                rim(p, card, 26., edge(), sheen(), 1.);
                let badge = pos2(card.left() + 37., card.top() + 34.);
                p.circle_filled(badge, 17., white(0.08));
                icons::paint(
                    p,
                    Rect::from_center_size(badge, Vec2::splat(18.)),
                    &icons::STACK,
                    WHITE,
                    false,
                );
                p.text(
                    pos2(badge.x + 29., badge.y),
                    Align2::LEFT_CENTER,
                    tr!("Install add-on?"),
                    head(18.),
                    WHITE,
                );

                let mut col = ui.new_child(
                    UiBuilder::new()
                        .max_rect(Rect::from_min_size(
                            pos2(card.left() + 22., card.top() + 66.),
                            vec2(inner, h - 66. - 14.),
                        ))
                        .layout(Layout::top_down(Align::Min)),
                );
                col.spacing_mut().item_spacing.y = 8.;
                let line = |ui: &mut Ui, text: &str, colour: C| {
                    ui.add(Label::new(RichText::new(text).size(14.).color(colour)).wrap());
                };
                match &link.phase {
                    Phase::Ask => {
                        line(
                            &mut col,
                            &tr!(
                                "An external link asked Veylo to add an add-on from {}.",
                                link.host
                            ),
                            SYNOPSIS,
                        );
                        line(
                            &mut col,
                            tr!("Inspect the add-on before deciding whether to install it."),
                            GREY,
                        );
                    }
                    Phase::Reading => line(
                        &mut col,
                        &tr!("Reading the add-on from {}\u{2026}", link.host),
                        GREY,
                    ),
                    Phase::Unreadable(e) => {
                        line(&mut col, &tr!("Host: {}", link.host), GREY);
                        line(&mut col, e, DANGER.lerp_to_gamma(WHITE, 0.35));
                    }
                    Phase::Read(info, _) | Phase::Installing(info) => {
                        let error = match &link.phase {
                            Phase::Read(_, e) => e.clone(),
                            _ => None,
                        };
                        let version = info.version.trim_start_matches('v');
                        let title = if version.is_empty() {
                            info.name.clone()
                        } else {
                            format!("{}  v{version}", info.name)
                        };
                        col.add(
                            Label::new(RichText::new(title).font(strong(15.5)).color(WHITE))
                                .truncate(),
                        );
                        let mut about = tr!("Host: {}", info.host);
                        if !info.offers.is_empty() {
                            about.push_str(&format!(" \u{b7} {}", info.offers));
                        }
                        col.add(Label::new(RichText::new(about).size(13.).color(GREY)).truncate());
                        if !info.description.is_empty() {
                            col.add(
                                Label::new(
                                    RichText::new(clip(&info.description, 160))
                                        .size(13.5)
                                        .color(SYNOPSIS),
                                )
                                .wrap(),
                            );
                        }
                        if let Some(e) = error {
                            line(&mut col, &e, DANGER.lerp_to_gamma(WHITE, 0.35));
                        }
                    }
                }

                let actions = Rect::from_min_max(
                    pos2(card.left() + 22., card.bottom() - 58.),
                    pos2(card.right() - 22., card.bottom() - 14.),
                );
                let mut row = ui.new_child(
                    UiBuilder::new()
                        .max_rect(actions)
                        .layout(Layout::right_to_left(Align::Center)),
                );
                row.spacing_mut().item_spacing.x = 10.;
                let lamp = self.accent;
                let busy = matches!(link.phase, Phase::Reading | Phase::Installing(_));
                let primary = match &link.phase {
                    Phase::Ask => Some((tr!("Inspect add-on"), &icons::SEARCH, Act::Inspect)),
                    Phase::Read(..) => Some((tr!("Install"), &icons::PLUS, Act::Install)),
                    Phase::Installing(_) => {
                        Some((tr!("Installing\u{2026}"), &icons::PLUS, Act::Install))
                    }
                    Phase::Reading | Phase::Unreadable(_) => None,
                };
                let has_primary = primary.is_some();
                if let Some((label, icon, what)) = primary {
                    let it = Pill::new(label)
                        .icon(icon)
                        .size(Size::Small)
                        .look(Look::Accent);
                    let resp = row.add_enabled_ui(!busy, |ui| pill(ui, lamp, it)).inner;
                    if first_focus {
                        resp.request_focus();
                    }
                    if activate(resp) {
                        act = Some(what);
                    }
                }
                let cancel_word = if matches!(link.phase, Phase::Unreadable(_)) {
                    tr!("Close")
                } else {
                    tr!("Cancel")
                };
                let cancel = row
                    .add_enabled_ui(!matches!(link.phase, Phase::Installing(_)), |ui| {
                        pill(ui, lamp, Pill::new(cancel_word).size(Size::Small))
                    })
                    .inner;
                if first_focus && !has_primary {
                    cancel.request_focus();
                }
                if activate(cancel) {
                    act = Some(Act::Cancel);
                }
            });
        let installing = matches!(link.phase, Phase::Installing(_));
        if !installing && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            act = Some(Act::Cancel);
        }
        match act {
            Some(Act::Cancel) => self.addon_link = None,
            Some(Act::Inspect) => {
                link.phase = Phase::Reading;
                let url = link.url.clone();
                self.jobs.run(async move {
                    let preview = addons::preview_manifest(&url)
                        .await
                        .map_err(|e| backend::redact_diagnostic(&e.to_string()));
                    Msg::LinkPreview(url, preview)
                });
            }
            Some(Act::Install) => {
                if let Phase::Read(info, _) = &link.phase {
                    let info = info.clone();
                    let (key, target) = (link.url.clone(), info.url.clone());
                    link.phase = Phase::Installing(info);
                    self.jobs.run(async move {
                        let done = addons::install_custom(target)
                            .await
                            .map(|_| ())
                            .map_err(|e| backend::redact_diagnostic(&e.to_string()));
                        Msg::LinkInstalled(key, done)
                    });
                }
            }
            None => {}
        }
    }
}
