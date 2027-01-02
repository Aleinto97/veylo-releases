//! A television page with nothing to show: what is missing, in a line, and the buttons that
//! fix it (the first focused). Home and Picks with no titles send the viewer to Settings ›
//! Providers; an empty Library back to Home.
use super::tv_home::{tv_glass_pill, tv_pill_width, unit, LEFT};
use super::tv_kit::TvKey;
use super::*;

/// What an empty page offers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) enum Fix {
    Providers,
    Retry,
    Home,
    /// The Library again without its filter.
    Everything,
}
impl Fix {
    fn label(self) -> &'static str {
        match self {
            Fix::Providers => tr!("Open Providers"),
            Fix::Retry => tr!("Try again"),
            Fix::Home => tr!("Browse Home"),
            Fix::Everything => tr!("Show everything"),
        }
    }
}
/// What the empty `page` says and offers; `loading` while the catalogs are still arriving,
/// `filtered` when the Library shows only films or only series.
pub(in crate::app) fn copy(
    page: Page,
    loading: bool,
    filtered: bool,
) -> (&'static str, &'static str, &'static [Fix]) {
    match page {
        Page::Library if filtered => (
            tr!("Nothing here with this filter"),
            tr!("Your Library shows only films or only series now."),
            &[Fix::Everything, Fix::Home],
        ),
        Page::Library => (
            tr!("Your Library is empty"),
            tr!("Titles you save, like, watch or download gather here."),
            &[Fix::Home],
        ),
        _ if loading => (tr!("Loading your catalogs\u{2026}"), "", &[]),
        _ => (
            tr!("No titles yet"),
            tr!("Add a provider in Settings \u{203a} Providers to see titles, or check your connection."),
            &[Fix::Providers, Fix::Retry],
        ),
    }
}
/// The place among `n` buttons after `key`; `None` asks for the spine (Left from the first).
pub(in crate::app) fn step(at: usize, n: usize, key: TvKey) -> Option<usize> {
    match key {
        TvKey::Left if at == 0 => None,
        TvKey::Left => Some(at - 1),
        TvKey::Right => Some((at + 1).min(n.saturating_sub(1))),
        _ => Some(at),
    }
}
impl App {
    /// Settings, on Providers.
    pub(super) fn tv_open_providers(&mut self) {
        self.go(Page::Settings);
        self.tv.settings.cat = tv_settings::CATS
            .iter()
            .position(|(name, _)| *name == "Providers")
            .unwrap_or(0);
        self.tv.settings.inside = false;
    }
    /// Draw the empty page. `keys` is false while something else has the remote.
    pub(super) fn tv_empty(&mut self, ui: &mut Ui, screen: Rect, keys: bool) {
        let ctx = ui.ctx().clone();
        let u = unit(&ctx);
        let loading = self.loading_since.elapsed() < Duration::from_secs(12);
        let (title, line, fixes) = copy(
            self.page,
            loading,
            self.tv.library.kind != tv_library::Kind::All,
        );
        if loading && self.page != Page::Library {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        let id = Id::unique(("tv-empty", self.page));
        let mut at = ctx
            .data(|d| d.get_temp::<usize>(id))
            .unwrap_or(0)
            .min(fixes.len().saturating_sub(1));
        let mut go = None;
        if let Some(i) = (0..fixes.len()).find(|i| self.tv_dropped(&ctx, id.with(i))) {
            at = i;
        }
        let pointing = self.tv_pointing(&ctx);
        if keys {
            // The page reads the remote itself; no widget holds the focus (so the spine opens
            // only from here).
            self.tv.keys.claim();
            if let Some(f) = ctx.memory(|m| m.focused()) {
                ctx.memory_mut(|m| m.surrender_focus(f));
            }
            for k in self.tv.keys.take_fresh(&ctx) {
                if fixes.is_empty() {
                    if k == TvKey::Left {
                        self.tv.channels.open_spine = true;
                    }
                    continue;
                }
                if k == TvKey::Ok {
                    go = fixes.get(at).copied();
                    continue;
                }
                match step(at, fixes.len(), k) {
                    Some(i) => at = i,
                    None => self.tv.channels.open_spine = true,
                }
            }
        }
        let mut p = ui.painter_at(screen);
        if loading && self.page != Page::Library {
            p.multiply_opacity(self.loading_seen(&ctx));
        }
        let at_px = |x: f32, y: f32| pos2(screen.left() + x * u, screen.top() + y * u);
        p.text(
            at_px(LEFT, 380.),
            Align2::LEFT_CENTER,
            title,
            head(52. * u),
            WHITE,
        );
        if !line.is_empty() {
            let g = p.layout(line.to_owned(), strong(28. * u), white(0.72), 1100. * u);
            p.galley(at_px(LEFT, 430.), g, white(0.72));
        }
        let mut x = LEFT;
        for (i, fix) in fixes.iter().enumerate() {
            let w = tv_pill_width(&p, fix.label(), u) / u;
            let r = Rect::from_min_size(at_px(x, 540.), vec2(w, 72.) * u);
            let resp = ui.interact(r, id.with(i), Sense::click());
            resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, fix.label()));
            let on = keys && at == i && !pointing;
            tv_glass_pill(&p, r, fix.label(), on, pointing && resp.hovered(), u);
            if resp.clicked_by(PointerButton::Primary) {
                go = Some(*fix);
                at = i;
            }
            x += w + 24.;
        }
        ctx.data_mut(|d| d.insert_temp(id, at));
        match go {
            Some(Fix::Providers) => self.tv_open_providers(),
            Some(Fix::Retry) => self.refresh(),
            Some(Fix::Home) => self.go(Page::Home),
            Some(Fix::Everything) => self.tv.library.kind = tv_library::Kind::All,
            None => {}
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_empty_page_says_what_fixes_it_and_left_from_the_first_button_is_the_spine() {
        let (_, line, fixes) = copy(Page::Home, false, false);
        assert!(line.contains("Settings \u{203a} Providers"));
        assert_eq!(fixes[0], Fix::Providers);
        // While loading there is nothing to press.
        assert!(copy(Page::Picks, true, false).2.is_empty());
        assert_eq!(copy(Page::Library, true, false).2, &[Fix::Home]);
        // A filter that leaves nothing never locks the Library.
        assert_eq!(copy(Page::Library, false, true).2[0], Fix::Everything);
        assert_eq!(step(0, 2, TvKey::Left), None);
        assert_eq!(step(0, 2, TvKey::Right), Some(1));
        assert_eq!(step(1, 2, TvKey::Right), Some(1));
        assert_eq!(step(1, 2, TvKey::Up), Some(1));
    }
}
