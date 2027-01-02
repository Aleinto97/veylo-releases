//! The viewer's own frame: on Continue watching a film shows where it was left, not its poster
//! (see `backend/trail.rs`).
use super::*;
use egui::TextureHandle;

/// Seconds a frame takes to come up over the one it follows.
const COMES_UP: f32 = 0.45;
/// How long one stays at hand after it was last drawn.
const KEPT: Duration = Duration::from_secs(3);

/// The frame of a card.
#[derive(Clone)]
pub(in crate::app) struct LeftAt {
    url: String,
    pub picture: TextureHandle,
    pub light: Option<C>,
    /// The one it comes up over, and since when it does.
    under: Option<TextureHandle>,
    since: f64,
    drawn: Instant,
}
impl LeftAt {
    /// Covers `r` with it, `dim` (0..1) of its light gone.
    pub fn paint(&self, p: &Painter, r: Rect, round: u8, dim: f32) {
        let ctx = p.ctx();
        let t = if still(ctx) {
            1.
        } else {
            (ctx.input(|i| i.time) - self.since) as f32 / COMES_UP
        };
        let Some(under) = self.under.as_ref().filter(|_| t < 1.) else {
            return art::cover_dim(p, r, &self.picture, round, dim);
        };
        art::cover_dim(p, r, under, round, dim);
        let mut p = p.clone();
        p.multiply_opacity(motion::smooth(t));
        art::cover_dim(&p, r, &self.picture, round, dim);
        ctx.request_repaint();
    }
}
impl App {
    /// The frame `m` was left at, once it is here; `size` as [`art::Cache::get`] takes it.
    pub(super) fn left_at(&mut self, ctx: &Context, m: &Media, size: u32) -> Option<LeftAt> {
        let url = if backend::in_progress(m) {
            backend::trail_frame(m)?
        } else if going::slept_through(m, backend::now_secs()) {
            backend::trail_last(m)?
        } else {
            return None;
        };
        let now = Instant::now();
        let film = m.key();
        if let Some(shown) = self.left_at.get_mut(&film) {
            shown.drawn = now;
            if shown.url == url {
                return Some(shown.clone());
            }
        }
        let Some((picture, _)) = self.art.get(ctx, &url, size) else {
            // The last one until then, if there was any.
            return self.left_at.get(&film).cloned();
        };
        self.left_at.retain(|_, l| l.drawn.elapsed() < KEPT);
        let shown = LeftAt {
            url,
            light: self.art.scene(&picture).lamp,
            picture,
            under: self.left_at.remove(&film).map(|l| l.picture),
            since: ctx.input(|i| i.time),
            drawn: now,
        };
        self.left_at.insert(film, shown.clone());
        Some(shown)
    }
}
