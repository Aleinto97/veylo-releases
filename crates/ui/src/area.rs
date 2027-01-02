//! A part of the window that lies over the rest of it, wherever somebody puts it; and one that has to be done with
//! before anything else goes on.

use crate::color::Color32;
use crate::context::Context;
use crate::controls::{Control, Sense};
use crate::frame::Frame;
use crate::input::{Key, Modifiers};
use crate::layout::Layout;
use crate::math::{remap_clamp, vec2, Align2, GuiRounding, Pos2, Rect, Vec2};
use crate::memory::AreaState;
use crate::names::{Id, LayerId, Order};
use crate::response::{InnerResponse, Response};
use crate::ui::{Ui, UiBuilder};

pub struct Area {
    layer: LayerId,
    at: Option<Pos2>,
    /// It lies at an edge or in the middle of the window.
    anchor: Option<Align2>,
    /// Which corner, edge or middle of it is there.
    pivot: Align2,
    interactable: bool,
    within: Within,
    sense: Option<Sense>,
    fades_in: bool,
    layout: Layout,
    wide: Option<f32>,
    anew: bool,
}
/// How far it may go.
#[derive(Clone, Copy)]
enum Within {
    Anywhere,
    Window,
    Room(Rect),
}
/// How large something may be that has never been seen.
const FIRST: Vec2 = vec2(600., 400.);

impl Area {
    pub fn new(id: Id) -> Self {
        Self {
            layer: LayerId::new(Order::Middle, id),
            at: None,
            anchor: None,
            pivot: Align2::LEFT_TOP,
            interactable: true,
            within: Within::Window,
            sense: None,
            fades_in: true,
            layout: Layout::default(),
            wide: None,
            anew: false,
        }
    }
    #[must_use]
    pub fn order(mut self, order: Order) -> Self {
        self.layer.order = order;
        self
    }
    #[must_use]
    pub fn fixed_pos(mut self, at: impl Into<Pos2>) -> Self {
        self.at = Some(at.into());
        self
    }
    #[must_use]
    pub fn pivot(mut self, pivot: Align2) -> Self {
        self.pivot = pivot;
        self
    }
    /// Whether it takes the pointer, or lets it through to what lies below.
    #[must_use]
    pub fn interactable(mut self, takes: bool) -> Self {
        self.interactable = takes;
        self
    }
    /// It goes no further than the window does.
    #[must_use]
    pub fn constrain(mut self, constrain: bool) -> Self {
        self.within = if constrain {
            Within::Window
        } else {
            Within::Anywhere
        };
        self
    }
    #[must_use]
    pub fn constrain_to(mut self, room: Rect) -> Self {
        self.within = Within::Room(room);
        self
    }
    #[must_use]
    pub(crate) fn anchor(mut self, anchor: Align2) -> Self {
        self.anchor = Some(anchor);
        self
    }
    /// What it does itself, where nothing in it does something.
    #[must_use]
    pub(crate) fn sense(mut self, sense: Sense) -> Self {
        self.sense = Some(sense);
        self
    }
    #[must_use]
    pub fn fade_in(mut self, fades: bool) -> Self {
        self.fades_in = fades;
        self
    }
    /// How wide it may be before it is known how wide it is.
    #[must_use]
    pub(crate) fn first_width(mut self, wide: f32) -> Self {
        self.wide = Some(wide);
        self
    }
    /// What is in it may be something else than when it was seen last: it is measured before it is shown.
    #[must_use]
    pub(crate) fn measured_anew(mut self) -> Self {
        self.anew = true;
        self
    }
    pub fn show<R>(self, ctx: &Context, contents: impl FnOnce(&mut Ui) -> R) -> InnerResponse<R> {
        let Self { layer, pivot, .. } = self;
        let room = match self.within {
            Within::Room(room) => room,
            _ => ctx.content_rect(),
        };
        let is_held = !matches!(self.within, Within::Anywhere);
        let (time, frame) = ctx.input(|input| (input.time, input.predicted_dt));
        let (known, was_visible) = ctx.memory(|memory| {
            let areas = memory.areas();
            (areas.get(layer).copied(), areas.was_visible(layer))
        });
        // The first time nobody sees it: it is made to know how large it is.
        let known = known.filter(|_| was_visible || !self.anew);
        let is_first = known.is_none();
        let first = || {
            let size = vec2(self.wide.unwrap_or(FIRST.x), FIRST.y);
            if is_held {
                size.min(room.size())
            } else {
                size
            }
        };
        let size = known.map_or_else(first, |known| known.size);
        let mut rect = match self.anchor {
            Some(anchor) => anchor.align_size_within_rect(size, room),
            None => pivot.anchor_size(self.at.unwrap_or(room.min), size),
        };
        if is_held {
            rect = within(rect, room);
        }
        rect =
            rect.translate(rect.min.round_to_pixels(ctx.pixels_per_point()).round_ui() - rect.min);
        let since = known
            .and_then(|known| known.since)
            .filter(|_| was_visible)
            .unwrap_or(time);

        let plain = if self.interactable {
            Sense::CLICK
        } else {
            Sense::hover()
        };
        let sense = self.sense.unwrap_or(plain);
        let itself = Control {
            id: layer.id.with("itself"),
            layer,
            rect,
            seen: rect.intersect(room),
            sense,
            enabled: true,
        };
        let mut response = ctx.add_control(itself, false);
        let is_pressed = ctx.input(|input| input.pointer.any_pressed()) && {
            let at = ctx.input(|input| input.pointer.interact_pos());
            at.and_then(|at| ctx.memory(|memory| memory.areas().at(at))) == Some(layer)
        };
        if !was_visible || is_pressed {
            ctx.memory_mut(|memory| memory.areas_mut().raise(layer));
            ctx.request_repaint();
        }

        let mut ui = Ui::new(
            ctx.clone(),
            layer.id,
            layer,
            UiBuilder::new().max_rect(rect).layout(self.layout),
        );
        ui.set_clip_rect(room);
        if is_first {
            ui.hide();
            ctx.request_repaint();
        }
        if self.fades_in {
            let age = (time - since) as f32 + 0.5 * frame;
            let left = 1. - remap_clamp(age, 0.0..=ctx.global_style().animation_time, 0.0..=1.0);
            ui.multiply_opacity(1. - left * left);
            if left > 0. {
                ctx.request_repaint();
            }
        }
        let inner = contents(&mut ui);
        let size = ui.min_rect().size();
        drop(ui);
        if !is_first && matches!(layer.order, Order::Foreground | Order::Tooltip) {
            ctx.now(|now| now.over.push(layer));
        }
        // (Held where it is held, it can become larger to any side.)
        let state = AreaState {
            at: pivot.anchor_size(pivot.pos_in_rect(&rect), size).min,
            size,
            interactable: self.interactable && !is_first,
            since: Some(since),
        };
        ctx.memory_mut(|memory| memory.areas_mut().set(layer, state));
        response.rect = state.rect();
        response.interact_rect = state.rect();
        InnerResponse { inner, response }
    }
}

/// Moved to where it is seen as a whole, or as much of it as there is room for.
fn within(rect: Rect, room: Rect) -> Rect {
    let mut at = rect.min;
    for side in 0..2 {
        let over = (rect.size()[side] - room.size()[side]).max(0.);
        let most = room.max[side] + over - rect.size()[side];
        at[side] = at[side].min(most).max(room.min[side] - over);
    }
    Rect::from_min_size(at, rect.size()).round_ui()
}

/// It lies over everything, and nothing below it can be used until it is closed.
pub struct Modal {
    area: Area,
    behind: Color32,
    frame: Option<Frame>,
}
pub struct ModalResponse<R> {
    pub inner: R,
    pub response: Response,
    behind: Response,
    is_on_top: bool,
}
impl Modal {
    /// `at`: at which edge of the window it lies, or in its middle.
    pub fn new(id: Id, at: Align2) -> Self {
        Self {
            area: Area::new(id)
                .order(Order::Foreground)
                .anchor(at)
                .sense(Sense::hover()),
            behind: Color32::from_black_alpha(100),
            frame: None,
        }
    }
    #[must_use]
    pub fn frame(mut self, frame: Frame) -> Self {
        self.frame = Some(frame);
        self
    }
    /// What the rest of the window is seen through.
    #[must_use]
    pub fn backdrop_color(mut self, color: Color32) -> Self {
        self.behind = color;
        self
    }
    pub fn show<R>(self, ctx: &Context, contents: impl FnOnce(&mut Ui) -> R) -> ModalResponse<R> {
        let layer = self.area.layer;
        let is_on_top = ctx.memory_mut(|memory| memory.set_modal(layer));
        let its = self.area.show(ctx, |ui| {
            let all = ctx.content_rect();
            let holds = Sense::click_and_drag().without_focus();
            let behind = ui.interact(all, layer.id.with("behind"), holds);
            ui.painter().rect_filled(all, 0., self.behind);
            let frame = self.frame.unwrap_or_else(|| Frame::popup(ui.style()));
            let part = UiBuilder::new().sense(holds);
            let inner = ui
                .scope_builder(part, |ui| frame.show(ui, contents).inner)
                .inner;
            (inner, behind)
        });
        let (inner, behind) = its.inner;
        ModalResponse {
            inner,
            response: its.response,
            behind,
            is_on_top,
        }
    }
}
impl<R> ModalResponse<R> {
    /// By a press beside it, or by Escape.
    pub fn should_close(&self) -> bool {
        let escapes = || {
            let ctx = &self.response.ctx;
            ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape))
        };
        self.behind.clicked() || self.is_on_top && escapes()
    }
}
