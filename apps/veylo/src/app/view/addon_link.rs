//! "Install add-on?": the confirmation a `stremio://` or `veylo://install?url=…` link opens (the
//! installers register both schemes; desktop gets the link as an argument, Android as the
//! intent's data). Any web page can fire such a link, so nothing is fetched until the viewer asks
//! to inspect the add-on, and nothing is installed until they press Install. Settings' add-on
//! directory opens it too, already asked to inspect.
use super::*;

/// The link waiting for an answer and what is known about its add-on so far.
pub(crate) struct AddonLink {
    /// The normalized https manifest URL (`addons::parse_deep_link`). Never shown or logged:
    /// configured add-on links can carry keys. The dialog names only its host.
    pub(crate) url: String,
    host: String,
    phase: Phase,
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
    SetUp,
    Install,
}

/// The card: its head with the title, the space under each paragraph, and its foot with the
/// buttons.
const HEAD: f32 = 66.;
const GAP: f32 = 8.;
const FOOT: f32 = 66.;

impl AddonLink {
    /// What the dialog says, laid out in paragraphs of this width.
    fn said(&self, p: &Painter, wide: f32) -> Vec<Arc<egui::Galley>> {
        let mut out = vec![];
        let mut say = |text: &str, font: FontId, colour: C, rows: usize| {
            let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, colour, wide);
            job.wrap.max_rows = rows;
            out.push(p.layout_job(job));
        };
        let plain = FontId::proportional;
        let wrong = DANGER.lerp_to_gamma(WHITE, 0.35);
        let host = &self.host;
        match &self.phase {
            Phase::Ask => {
                let asks = tr!("An external link asked Veylo to add an add-on from {host}.");
                say(&asks, plain(14.), SYNOPSIS, 6);
                let look = tr!("Inspect the add-on before deciding whether to install it.");
                say(look, plain(14.), GREY, 4);
            }
            Phase::Reading => {
                let reads = tr!("Reading the add-on from {host}\u{2026}");
                say(&reads, plain(14.), GREY, 4);
            }
            Phase::Unreadable(why) => {
                say(&tr!("Host: {host}"), plain(14.), GREY, 2);
                say(why, plain(14.), wrong, 8);
            }
            Phase::Read(info, _) | Phase::Installing(info) => {
                let version = info.version.trim_start_matches('v');
                let title = if version.is_empty() {
                    info.name.clone()
                } else {
                    format!("{}  v{version}", info.name)
                };
                say(&title, strong(15.5), WHITE, 1);
                let host = &info.host;
                let mut about = tr!("Host: {host}");
                if !info.offers.is_empty() {
                    about.push_str(&format!(" \u{b7} {}", info.offers));
                }
                say(&about, plain(13.), GREY, 2);
                if !info.description.is_empty() {
                    say(&clip(&info.description, 160), plain(13.5), SYNOPSIS, 5);
                }
                if info.set_up.is_some() {
                    let first = tr!("This add-on has to be set up first, on its own page. Then install the link it gives you.");
                    say(first, plain(14.), WHITE, 6);
                }
                if let Phase::Read(_, Some(why)) = &self.phase {
                    say(why, plain(14.), wrong, 8);
                }
            }
        }
        out
    }
}

impl App {
    /// Reads the manifest behind the waiting link.
    pub(super) fn inspect_link(&mut self) {
        let Some(link) = self.addon_link.as_mut() else {
            return;
        };
        link.phase = Phase::Reading;
        let url = link.url.clone();
        self.jobs.run(async move {
            let preview = addons::preview_manifest(&url)
                .await
                .map_err(|e| backend::redact_diagnostic(&e.to_string()));
            Msg::LinkPreview(url, preview)
        });
    }
    /// The dialog over everything but the player, while a link waits.
    pub(super) fn addon_link_modal(&mut self, ctx: &Context, screen: Rect) {
        let Some(link) = self.addon_link.as_mut() else {
            return;
        };
        let mut act = None;
        // A remote or keyboard always has a button of the dialog in hand, the first that can be
        // pressed: also once an install has failed, after both were out of reach.
        let mut ours = vec![];
        egui::Area::new(Id::unique("addon-link-modal"))
            .order(Order::Foreground)
            .fixed_pos(screen.min)
            .constrain(false)
            .show(ctx, |ui| {
                ui.set_clip_rect(screen);
                // The scrim takes every click and tap: the page under it is out of reach.
                let _ = chrome::scrim(ui, screen, "addon-link-scrim");
                ui.painter()
                    .rect_filled(screen, 0., C::from_black_alpha(170));
                let w = (screen.width() - 32.).min(520.);
                let inner = w - 44.;
                // As tall as what it says, a long reason included.
                let said = link.said(ui.painter(), inner);
                let tall: f32 = said.iter().map(|g| g.size().y + GAP).sum();
                let h = HEAD + tall + FOOT;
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

                let mut y = card.top() + HEAD;
                for galley in said {
                    let row = Rect::from_min_size(pos2(card.left() + 22., y), galley.size());
                    y = row.bottom() + GAP;
                    let text = galley.text().to_owned();
                    p.galley(row.min, galley, WHITE);
                    // (Said to who listens to the screen, as a label of its own.)
                    ui.interact(row, Id::unique(("addon-link", &text)), Sense::hover())
                        .widget_info(|| WidgetInfo::labeled(Role::Label, true, &text));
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
                    // It finds nothing before it was set up: that is where the link to install is.
                    Phase::Read(info, _) if info.set_up.is_some() => {
                        Some((tr!("Open its page"), &icons::GLOBE, Act::SetUp))
                    }
                    Phase::Read(..) => Some((tr!("Install"), &icons::PLUS, Act::Install)),
                    Phase::Installing(_) => {
                        Some((tr!("Installing\u{2026}"), &icons::PLUS, Act::Install))
                    }
                    Phase::Reading | Phase::Unreadable(_) => None,
                };
                if let Some((label, icon, what)) = primary {
                    let it = Pill::new(label)
                        .icon(icon)
                        .size(Size::Small)
                        .look(Look::Accent);
                    let resp = row.add_enabled_ui(!busy, |ui| pill(ui, lamp, it)).inner;
                    ours.extend((!busy).then_some(resp.id));
                    if activate(resp) {
                        act = Some(what);
                    }
                }
                let cancel_word = if matches!(link.phase, Phase::Unreadable(_)) {
                    tr!("Close")
                } else {
                    tr!("Cancel")
                };
                let installing = matches!(link.phase, Phase::Installing(_));
                let cancel = row
                    .add_enabled_ui(!installing, |ui| {
                        pill(ui, lamp, Pill::new(cancel_word).size(Size::Small))
                    })
                    .inner;
                ours.extend((!installing).then_some(cancel.id));
                if activate(cancel) {
                    act = Some(Act::Cancel);
                }
            });
        let focused = ctx.memory(|m| m.focused());
        if let Some(first) = ours
            .first()
            .filter(|_| !focused.is_some_and(|f| ours.contains(&f)))
        {
            ctx.memory_mut(|m| m.request_focus(*first));
        }
        let installing = matches!(link.phase, Phase::Installing(_));
        if !installing && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            act = Some(Act::Cancel);
        }
        match act {
            Some(Act::Cancel) => self.addon_link = None,
            Some(Act::Inspect) => self.inspect_link(),
            Some(Act::SetUp) => {
                let page = match &link.phase {
                    Phase::Read(info, _) => info.set_up.clone().map(|url| (info.name.clone(), url)),
                    _ => None,
                };
                self.addon_link = None;
                if let Some((name, url)) = page {
                    self.open_page(&name, &url);
                }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: on a phone the last lines of the question, and the reason of a failure, were
    /// under the buttons.
    #[test]
    fn the_card_is_as_tall_as_what_it_says() {
        let ctx = Context::default();
        setup(&ctx);
        let mut link = AddonLink::new("https://aiostreams.elfhosted.com/manifest.json".into());
        let info = addons::ManifestPreview {
            url: String::new(),
            host: "aiostreams.elfhosted.com".into(),
            name: "AIOStreams".into(),
            version: "2.0".into(),
            description: "word ".repeat(60),
            offers: "stream, subtitles".into(),
            set_up: None,
        };
        let long = "That add-on couldn't be installed. Check the link and your connection.";
        for phase in [
            Phase::Ask,
            Phase::Unreadable(long.repeat(3)),
            Phase::Read(info, Some(long.repeat(2))),
        ] {
            link.phase = phase;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(360., 640.))),
                ..Default::default()
            };
            let mut said = vec![];
            crate::run_headless(&ctx, input, |ui| said = link.said(ui.painter(), 284.));
            let tall: f32 = said.iter().map(|g| g.size().y + GAP).sum();
            assert!(said
                .iter()
                .all(|g| g.size().x <= 285. && !g.elided || g.rows.len() >= 5));
            assert!(tall > 60. && HEAD + tall + FOOT < 640., "{tall}");
        }
    }
}
