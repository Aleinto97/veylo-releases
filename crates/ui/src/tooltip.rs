//! A few words beside a control, for as long as the pointer rests on it.

use crate::area::Area;
use crate::context::Context;
use crate::frame::Frame;
use crate::math::{pos2, vec2, Align, Align2, Rect, Vec2};
use crate::names::{Id, LayerId, Order};
use crate::response::Response;
use crate::ui::Ui;

/// Free between them, in points.
const FREE: f32 = 4.;

/// The one that is shown: whose it is, and in which frame it was seen last and when.
#[derive(Clone, Copy)]
struct Shown {
    of: Id,
    frame: u64,
    time: f64,
}
fn key() -> Id {
    Id::unique("the tooltip")
}
fn layer(of: Id) -> LayerId {
    LayerId::new(Order::Tooltip, of.with("tooltip"))
}
pub(crate) fn was_open(ctx: &Context, of: Id) -> bool {
    ctx.memory(|memory| memory.areas().was_visible(layer(of)))
}
/// Whether it is time for the words of this control.
fn is_time(its: &Response) -> bool {
    let ctx = &its.ctx;
    let is_open = was_open(ctx, its.id);
    let last = ctx.data(|data| data.get_temp::<Shown>(key()));
    let (frame, look) = (ctx.cumulative_pass_nr(), ctx.global_style());
    let look = &look.interaction;
    let (time, scrolled, clicked, moved, is_still, is_dragging) = ctx.input(|input| {
        let pointer = &input.pointer;
        (
            input.time,
            input.since_wheel(),
            pointer.time_since_last_click(),
            pointer.time_since_last_movement(),
            pointer.is_still() && !input.is_scrolling(),
            pointer.any_down() && !pointer.could_be_click(),
        )
    });
    let wait = |seconds: f32| {
        ctx.request_repaint_after_secs(seconds);
        false
    };
    if !its.enabled() || is_dragging {
        return false;
    }
    if scrolled < look.tooltip_delay {
        return its.hovered() && wait(look.tooltip_delay - scrolled);
    }
    // Whoever has just clicked knows what it is.
    if clicked < moved + 0.1 {
        return false;
    }
    if is_open && its.hover_pos().is_some_and(|at| its.rect.contains(at)) {
        return true;
    }
    if !its.hovered() || last.is_some_and(|last| last.of != its.id && last.frame + 1 >= frame) {
        return false;
    }
    let was_there = last.is_some_and(|last| ((time - last.time) as f32) < look.tooltip_grace_time);
    if was_there || is_open {
        return true;
    }
    if look.show_tooltips_only_when_still && !is_still {
        return wait(0.);
    }
    let rests = moved.min(clicked).min(scrolled);
    rests >= look.tooltip_delay || wait(look.tooltip_delay - rests)
}
/// Below it, above it or beside it: the first place where there is room for this size.
fn place(of: Rect, size: Vec2, screen: Rect) -> (Align2, crate::Pos2) {
    let (left, right) = (Align::Min, Align::Max);
    let (up, down) = (Align::Min, Align::Max);
    let places = [
        (Align2([left, up]), pos2(of.left(), of.bottom() + FREE)),
        (Align2([right, up]), pos2(of.right(), of.bottom() + FREE)),
        (Align2([left, down]), pos2(of.left(), of.top() - FREE)),
        (Align2([right, down]), pos2(of.right(), of.top() - FREE)),
        (Align2([left, up]), pos2(of.right() + FREE, of.top())),
        (Align2([left, down]), pos2(of.right() + FREE, of.bottom())),
        (Align2([right, up]), pos2(of.left() - FREE, of.top())),
        (Align2([right, down]), pos2(of.left() - FREE, of.bottom())),
    ];
    let fits =
        |(pivot, at): &(Align2, crate::Pos2)| screen.contains_rect(pivot.anchor_size(*at, size));
    places.into_iter().find(fits).unwrap_or(places[0])
}
pub(crate) fn show(its: &Response, contents: impl FnOnce(&mut Ui)) {
    if !is_time(its) {
        return;
    }
    let ctx = &its.ctx;
    let layer = layer(its.id);
    let wide = ctx.global_style().spacing.tooltip_width;
    let known = ctx.memory(|memory| memory.areas().get(layer).map(|area| area.size));
    let (pivot, at) = place(
        its.rect,
        known.unwrap_or(vec2(wide, 0.)),
        ctx.content_rect(),
    );
    let area = Area::new(layer.id)
        .order(layer.order)
        .fixed_pos(at)
        .pivot(pivot);
    let area = area.interactable(false).first_width(wide).measured_anew();
    area.show(ctx, |ui| {
        ui.style_mut().interaction.selectable_labels = false;
        let frame = Frame::popup(ui.style());
        frame.show(ui, contents);
    });
    let shown = Shown {
        of: its.id,
        frame: ctx.cumulative_pass_nr(),
        time: ctx.input(|input| input.time),
    };
    ctx.data_mut(|data| data.insert_temp(key(), shown));
}
