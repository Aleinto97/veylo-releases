//! Something that has more in it than there is room for: by the wheel, by a finger, by its bar, or because somebody
//! wants a part of it to be seen.
//!
//! It goes one way, down or to the side. A finger that lets go of it leaves it going, and beyond its ends it is held
//! as by a rubber band.

use std::hash::Hash;
use std::ops::Range;

use crate::color::Color32;
use crate::context::Context;
use crate::controls::Sense;
use crate::frame::Frame;
use crate::input::MouseWheelSource;
use crate::math::{easing, lerp, remap, remap_clamp, GuiRounding, Rangef, Rect, Vec2};
use crate::names::Id;
use crate::response::Response;
use crate::shape::{Ends, Margin, Mesh, Shape};
use crate::ui::{Ui, UiBuilder};

/// Where it is, between two frames.
#[derive(Clone, Copy, Default, Debug)]
pub struct State {
    way: usize,
    /// How far it is scrolled, and how fast it goes by itself: points, and points a second.
    offset: f32,
    speed: f32,
    /// Where somebody wants it to be, and between which times it goes there.
    to: Option<(f32, [f64; 2])>,
    most: f32,
    is_too_large: bool,
    /// Where it was seen.
    place: Option<Rect>,
    is_on_bar: bool,
    /// Where on its handle the bar is held.
    held: Option<f32>,
    has_bounced: bool,
}
impl State {
    /// How far it is scrolled, without what a finger pulls it beyond its end.
    pub fn clamped_offset(&self) -> Vec2 {
        along(self.way, self.offset.clamp(0., self.most.max(0.)))
    }
}
fn along(way: usize, far: f32) -> Vec2 {
    let mut its = Vec2::ZERO;
    its[way] = far;
    its
}
pub struct ScrollAreaOutput<R> {
    pub inner: R,
    pub state: State,
    pub content_size: Vec2,
    /// Where what is in it is seen.
    pub inner_rect: Rect,
}
#[derive(Clone, Copy, Debug)]
pub struct ScrollArea {
    /// 0: to the side, 1: down.
    way: usize,
    /// For each way: it takes no more room than what is in it.
    shrinks: [bool; 2],
    most: Vec2,
    /// It takes this much where less is left.
    least: f32,
    name: Option<Id>,
    offset: Option<f32>,
    /// It has a bar, and a finger can take it.
    has_bar: bool,
    glides: bool,
    margin: Margin,
}
impl ScrollArea {
    fn new(way: usize) -> Self {
        Self {
            way,
            shrinks: [true; 2],
            most: Vec2::INFINITY,
            least: 64.,
            name: None,
            offset: None,
            has_bar: true,
            glides: true,
            margin: Margin::ZERO,
        }
    }
    pub fn vertical() -> Self {
        Self::new(1)
    }
    pub fn horizontal() -> Self {
        Self::new(0)
    }
    #[must_use]
    pub fn id_salt(mut self, name: impl Hash) -> Self {
        self.name = Some(Id::unique(name));
        self
    }
    #[must_use]
    pub fn max_width(mut self, wide: f32) -> Self {
        self.most.x = wide;
        self
    }
    #[must_use]
    pub fn max_height(mut self, high: f32) -> Self {
        self.most.y = high;
        self
    }
    #[must_use]
    pub fn min_scrolled_height(mut self, high: f32) -> Self {
        self.least = high;
        self
    }
    /// Free around what is in it, within what is scrolled.
    #[must_use]
    pub fn content_margin(mut self, margin: impl Into<Margin>) -> Self {
        self.margin = margin.into();
        self
    }
    /// Without a bar, and no finger takes it: somebody else moves it by those.
    #[must_use]
    pub fn bare(mut self) -> Self {
        self.has_bar = false;
        self
    }
    /// Whether it goes to where somebody wants it in a while, or at once.
    #[must_use]
    pub fn animated(mut self, glides: bool) -> Self {
        self.glides = glides;
        self
    }
    #[must_use]
    pub fn auto_shrink(mut self, shrinks: impl Into<Shrinks>) -> Self {
        self.shrinks = shrinks.into().0;
        self
    }
    /// It is scrolled so far now.
    #[must_use]
    pub fn vertical_scroll_offset(mut self, offset: f32) -> Self {
        self.offset = (self.way == 1).then_some(offset);
        self
    }
    #[must_use]
    pub fn horizontal_scroll_offset(mut self, offset: f32) -> Self {
        self.offset = (self.way == 0).then_some(offset);
        self
    }

    pub fn show<R>(self, ui: &mut Ui, contents: impl FnOnce(&mut Ui) -> R) -> ScrollAreaOutput<R> {
        let (way, other) = (self.way, 1 - self.way);
        let ctx = ui.ctx().clone();
        let id = ui.make_persistent_id(self.name.unwrap_or(Id::NULL));
        let mut state = ctx
            .data(|data| data.get_temp::<State>(id))
            .unwrap_or_default();
        state.way = way;
        state.offset = self.offset.unwrap_or(state.offset);

        let look = ui.spacing().scroll;
        // What is kept free for the bar, which lies over everything otherwise.
        let kept = along(
            other,
            if state.is_too_large && self.has_bar {
                look.floating_allocated_width
            } else {
                0.
            },
        );
        let start = ui.available_rect_before_wrap();
        let mut size = start.size().min(self.most) - kept;
        size[way] = size[way].max(self.least);
        let place = Rect::from_min_size(start.min, size);
        let frame = ctx.input(|input| input.stable_dt).min(0.1);
        let mut rubber = Rubber {
            most: state.most.max(0.),
            room: size[way],
            is_on: state.is_too_large,
        };
        let drag = self.drag(ui, id, &state);
        if drag.as_ref().is_some_and(Response::dragged) {
            let by = -ctx.input(|input| input.pointer.delta())[way];
            state.offset = rubber.pull(state.offset, by, Rubber::FINGER);
            state.to = None;
        } else {
            if drag.as_ref().is_some_and(Response::drag_stopped) {
                state.speed = -ctx.input(|input| input.pointer.velocity())[way];
            }
            let by_fingers = ctx.input(|input| {
                input.is_scrolling() && input.wheel_source() == MouseWheelSource::Trackpad
            });
            let is_held = by_fingers && ui.rect_contains_pointer(place);
            if rubber.go(&mut state.offset, &mut state.speed, frame, is_held) {
                ctx.request_repaint();
            }
        }
        let mut is_beyond = rubber.is_beyond(state.offset);
        let time = ctx.input(|input| input.time);
        if let Some((to, [from, end])) = state.to {
            state.speed = 0.;
            let left = if (to - state.offset).abs() < 1. {
                0.
            } else {
                left_to_go([from, end], time, frame)
            };
            state.offset = lerp(to..=state.offset, left);
            if left > 0. {
                ctx.request_repaint();
            } else {
                state.to = None;
            }
        }

        // What is in it lies further up (or to the left), and is seen only here.
        let at = Rect::from_min_size(place.min - along(way, state.offset), size);
        let at = at.round_to_pixels(ctx.pixels_per_point()).round_ui();
        let mut part = ui.new_child(UiBuilder::new().max_rect(at));
        let mut clip = ui.clip_rect();
        clip.max[other] -= kept[other];
        (clip.min[way], clip.max[way]) = (place.min[way], place.max[way]);
        part.set_clip_rect(clip.intersect(ui.clip_rect()));
        part.scrolls = true;
        let first = ui.painter().many();
        let wanted = ctx.now(|now| std::mem::take(&mut now.scroll_to));
        let inner = Frame::NONE
            .inner_margin(self.margin)
            .show(&mut part, contents)
            .inner;
        let content = part.min_rect().size();

        let delta = asked(&part, way, state.offset);
        ctx.now(|now| {
            for (before, now) in wanted.into_iter().zip(&mut now.scroll_to) {
                *now = before;
            }
        });
        drop(part);
        if let Some((by, how)) = delta {
            let to = state.offset + by;
            match &mut state.to {
                _ if !self.glides => state.offset = to,
                Some((target, _)) => *target = to,
                None => {
                    let Rangef { min, max } = how.duration;
                    let seconds = (by.abs() / how.points_per_second).max(min).min(max);
                    state.to = Some((to, [time, time + f64::from(seconds)]));
                }
            }
            ctx.request_repaint();
        }

        let mut size = place.size();
        size[way] = if self.shrinks[way] {
            size[way].min(content[way])
        } else {
            size[way]
        };
        size[other] = if self.shrinks[other] {
            content[other]
        } else {
            size[other].max(content[other])
        };
        let inner_rect = Rect::from_min_size(place.min, size);
        let whole = Rect::from_min_size(place.min, size + kept);
        let is_too_large = whole.size()[way].ceil() < content[way];
        let most = content[way] - size[way];
        rubber.most = most.max(0.);

        let is_dragged = drag.is_some_and(|drag| drag.dragged());
        let is_under = ui.rect_contains_pointer(whole);
        let mut is_turned = false;
        if ui.is_enabled() && (is_under || is_dragged) {
            let (by, source, frame) = ctx.input(|input| {
                let source = input.is_scrolling().then(|| input.wheel_source());
                (
                    -input.smooth_scroll_delta[way],
                    source,
                    input.stable_dt.min(0.1),
                )
            });
            is_turned = rubber.turn(&mut state, by, source, ui.scrolls, frame);
            if is_turned {
                is_beyond = rubber.is_beyond(state.offset);
                ctx.input_mut(|input| input.smooth_scroll_delta[way] = 0.);
                state.to = None;
            }
        }
        ui.advance_cursor_after_rect(whole);
        if way == 0 {
            let beyond = [state.offset, most - state.offset];
            end_softly(ui, inner_rect, beyond, first..ui.painter().many());
        } else {
            shade(ui, inner_rect, way, state.offset, most);
        }
        let is_hovered = is_under && ctx.dragged_id().is_none();
        let is_near = glow(&ctx, id.with("near"), is_hovered, is_dragged || is_turned);
        if is_too_large && self.has_bar {
            let shown = ctx.animate_bool_with_time_and_easing(
                id,
                true,
                ui.style().animation_time,
                easing::cubic_out,
            );
            self.bar(
                ui,
                id,
                &mut state,
                inner_rect,
                content[way],
                shown.max(f32::MIN_POSITIVE),
                is_near,
            );
        } else {
            ctx.animate_bool_with_time(id, false, ui.style().animation_time);
            state.is_on_bar = false;
        }
        if !is_beyond {
            let before = state.offset;
            state.offset = state.offset.clamp(0., rubber.most);
            if before != state.offset {
                state.speed = 0.;
            }
        }
        if is_too_large != state.is_too_large {
            ctx.request_repaint();
        }
        state.most = most;
        state.is_too_large = is_too_large;
        state.place = Some(inner_rect);
        ctx.data_mut(|data| data.insert_temp(id, state));
        ScrollAreaOutput {
            inner,
            state,
            content_size: content,
            inner_rect,
        }
    }
    /// A finger can take it anywhere. (The mouse has its wheel, and the bar.)
    fn drag(&self, ui: &Ui, id: Id, state: &State) -> Option<Response> {
        let has_fingers = self.has_bar && ui.ctx().input(|input| input.has_fingers);
        let place = state
            .place
            .filter(|_| has_fingers && ui.is_enabled() && state.is_too_large)?;
        Some(ui.interact(place, id.with("drag"), Sense::drag().without_focus()))
    }
    #[allow(clippy::too_many_arguments)]
    fn bar(
        &self,
        ui: &Ui,
        id: Id,
        state: &mut State,
        place: Rect,
        content: f32,
        shown: f32,
        is_near: f32,
    ) {
        let (way, other) = (self.way, 1 - self.way);
        let look = ui.spacing().scroll;
        let most = state_most(content, place.size()[way]);
        let edge = place.max[other].min(ui.clip_rect().max[other]) - shown * look.bar_outer_margin;
        let across = |wide: f32| {
            let mut rect = place;
            (rect.min[other], rect.max[other]) = (edge - wide, edge);
            rect
        };
        let sense = if ui.is_enabled() {
            Sense::click_and_drag().without_focus()
        } else {
            Sense::hover()
        };
        let its = ui.interact(across(look.bar_width), id.with("bar"), sense);
        let is_held = its.is_pointer_button_down_on() || its.dragged();
        let is_on = glow(ui.ctx(), its.id, its.hovered() || state.is_on_bar, is_held);
        state.is_on_bar = its.hovered() || its.dragged();
        let track = across(shown * lerp(look.floating_width..=look.bar_width, is_on));

        let (first, last) = (place.min[way], place.max[way]);
        let long =
            ((last - first) * (place.size()[way] / content).min(1.)).max(look.handle_min_length);
        let handle = |offset: f32| {
            let start = remap_clamp(offset, 0.0..=most, first..=last - long);
            let mut rect = track;
            (rect.min[way], rect.max[way]) = (start, start + long);
            rect
        };
        if let Some(at) = its.interact_pointer_pos() {
            // Held where it was taken; beside the handle it comes to the pointer with its middle.
            let there = handle(state.offset);
            let held = *state.held.get_or_insert_with(|| match there.contains(at) {
                true => at[way] - there.min[way],
                false => at[way] - (at[way] - 0.5 * long).min(last - long).max(first),
            });
            let travel = first..=last - long;
            state.offset = match travel.start() == travel.end() {
                true => 0.,
                false => remap(at[way] - held, travel, 0.0..=most),
            };
            state.offset = state.offset.clamp(0., most);
            state.to = None;
        } else {
            state.held = None;
        }
        if !ui.is_rect_visible(track) {
            return;
        }
        let there = handle(state.offset);
        let looks = &ui.visuals().widgets;
        let pointer = ui.ctx().input(|input| input.pointer.latest_pos());
        let is_on_handle = its.hovered() && pointer.is_some_and(|at| there.contains(at));
        let (corners, color) = if its.is_pointer_button_down_on() {
            (looks.active.corner_radius, looks.active.fg_stroke.color)
        } else if is_on_handle {
            let (from, to) = (
                looks.inactive.fg_stroke.color,
                looks.hovered.fg_stroke.color,
            );
            (looks.hovered.corner_radius, from.lerp_to_gamma(to, is_on))
        } else {
            (looks.inactive.corner_radius, looks.inactive.fg_stroke.color)
        };
        let much =
            |[rests, moves, used]: [f32; 3]| lerp(lerp(rests..=moves, is_near)..=used, is_on);
        let ground = much([
            look.dormant_background_opacity,
            look.active_background_opacity,
            look.interact_background_opacity,
        ]);
        let front = much([
            look.dormant_handle_opacity,
            look.active_handle_opacity,
            look.interact_handle_opacity,
        ]);
        let below = ui.visuals().extreme_bg_color.gamma_multiply(ground);
        ui.painter().rect_filled(track, corners, below);
        ui.painter()
            .rect_filled(there, corners, color.gamma_multiply(front));
    }
}
fn state_most(content: f32, room: f32) -> f32 {
    (content - room).max(0.)
}
/// Which ways something is no larger than it has to be.
pub struct Shrinks([bool; 2]);
impl From<bool> for Shrinks {
    fn from(both: bool) -> Self {
        Self([both; 2])
    }
}
impl From<[bool; 2]> for Shrinks {
    fn from(each: [bool; 2]) -> Self {
        Self(each)
    }
}

/// How much of the way that is left now is still left after this frame, on a way that begins and ends gently.
fn left_to_go([from, end]: [f64; 2], time: f64, frame: f32) -> f32 {
    let gone = |time: f64| {
        let t = ((time - from) / (end - from)) as f32;
        let t = if t.is_nan() { 1. } else { t.clamp(0., 1.) };
        t * t * (3. - 2. * t)
    };
    let (before, now) = (gone(time - f64::from(frame)), gone(time));
    if now < 1. {
        (1. - now) / (1. - before)
    } else {
        0.
    }
}
/// How far somebody within wants it to go, and how.
fn asked(part: &Ui, way: usize, offset: f32) -> Option<(f32, crate::style::ScrollAnimation)> {
    let (target, by, mut how) = part.ctx().now(|now| {
        let all = std::mem::take(&mut now.scroll_to);
        (
            all[way],
            std::mem::take(&mut now.scroll_by[way]),
            now.scroll_how,
        )
    });
    let mut delta = -by;
    if let Some(target) = target {
        let Rangef { min, max } = target.range;
        let clip = part.clip_rect();
        let (first, last) = (clip.min[way], clip.max[way]);
        // (With as much free beside it as there is between two controls.)
        let free = part.spacing().item_spacing[way];
        delta += match target.align {
            Some(align) => {
                let at = align.to_factor();
                let start = part.min_rect().min[way];
                let there = lerp(min..=max, at) - lerp(start..=start + last - first, at);
                there + free * (2. * at - 1.) - offset
            }
            None if min < first && max < last => -(first - min + free).min(last - max - free),
            None if max > last && min > first => (max - last + free).min(min - first - free),
            None => 0.,
        };
        how = target.how;
    }
    (delta != 0.).then_some((delta, how))
}
/// A row that goes on beyond an edge goes away towards it, these shapes of its layer. (Not where the
/// window ends: that is no edge of it.)
fn end_softly(ui: &Ui, place: Rect, beyond: [f32; 2], shapes: Range<usize>) {
    /// How long before the edge.
    const WIDE: f32 = 28.;
    let window = ui.ctx().content_rect();
    let is_within = [
        place.min.x > window.min.x + 0.5,
        place.max.x < window.max.x - 0.5,
    ];
    let gone = [0, 1].map(|end| match is_within[end] {
        true => (beyond[end] / WIDE).clamp(0., 1.),
        false => 0.,
    });
    if gone == [0.; 2] {
        return;
    }
    let ends = Ends {
        at: [place.min.x, place.max.x],
        wide: WIDE,
        gone,
    };
    ui.painter().end_softly(shapes, ends);
}
/// Darker where it goes on beyond the edge.
fn shade(ui: &Ui, place: Rect, way: usize, offset: f32, most: f32) {
    let [strength, wide] = ui.spacing().scroll.fade;
    let seen = place.intersect(ui.min_rect());
    for (is_end, beyond) in [(false, offset), (true, most - offset)] {
        if beyond <= 0. || strength <= 0. {
            continue;
        }
        let color = ui.behind.gamma_multiply((beyond / wide).min(1.) * strength);
        let mut rect = seen;
        if is_end {
            rect.min[way] = rect.max[way] - wide;
        } else {
            rect.max[way] = rect.min[way] + wide;
        }
        let mut mesh = Mesh::default();
        for corner in [
            rect.left_top(),
            rect.right_top(),
            rect.left_bottom(),
            rect.right_bottom(),
        ] {
            let edge = if is_end { rect.max[way] } else { rect.min[way] };
            let color = if corner[way] == edge {
                color
            } else {
                Color32::TRANSPARENT
            };
            mesh.colored_vertex(corner, color);
        }
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(2, 1, 3);
        ui.painter().add(Shape::mesh(mesh));
    }
}
/// From 0 to 1 while the pointer is on something, at once when it is used, and slowly back.
fn glow(ctx: &Context, id: Id, is_on: bool, is_used: bool) -> f32 {
    /// How much there is, since when the pointer is on it, and in which frame it was asked.
    #[derive(Clone, Copy, Default)]
    struct Glow(f32, Option<f64>, u64);
    let id = id.with("glow");
    let (time, frame) = ctx.input(|input| (input.time, input.stable_dt));
    let (whole, now) = (ctx.global_style().animation_time, ctx.cumulative_frame_nr());
    let known = ctx
        .data(|data| data.get_temp::<Glow>(id))
        .unwrap_or_default();
    let Glow(before, since, asked) = known;
    let (before, since) = if now <= asked + 1 {
        (before, since)
    } else {
        (0., None)
    };
    let since = (is_on || is_used).then(|| since.unwrap_or(time));
    let much = match since {
        _ if is_used => 1.,
        Some(since) => {
            let gone = (time - since) as f32;
            if gone < whole {
                ctx.request_repaint();
            }
            (gone / whole).min(1.).powi(2).max(before)
        }
        None => {
            let left = (before - frame / whole).max(0.);
            if left > 0. {
                ctx.request_repaint();
            }
            left
        }
    };
    if since.is_some() || much > 0. {
        ctx.data_mut(|data| data.insert_temp(id, Glow(much, since, now)));
    }
    much
}

/// What holds it at its ends.
#[derive(Clone, Copy, Debug)]
struct Rubber {
    /// How far it can be scrolled.
    most: f32,
    /// How much of it is seen.
    room: f32,
    /// (Else it stops there.)
    is_on: bool,
}
impl Rubber {
    /// How easily it goes beyond, and how far: as parts of what is seen.
    const FINGER: [f32; 2] = [0.55, 1.];
    const TRACKPAD: [f32; 2] = [0.3, 1. / 3.];
    /// How fast it comes back, in seconds.
    const BACK: f32 = 0.1;
    /// How fast it stops by itself, and when it stands still: in seconds, and points.
    const STOPS: f32 = 0.5;
    const STILL: f32 = 0.5;

    fn within(&self, offset: f32) -> f32 {
        offset.clamp(0., self.most)
    }
    fn is_beyond(&self, offset: f32) -> bool {
        self.is_on && self.within(offset) != offset
    }
    /// Somebody pulls at it: beyond its end it follows less and less.
    fn pull(&self, offset: f32, by: f32, [easy, far]: [f32; 2]) -> f32 {
        if !self.is_on {
            return offset + by;
        }
        // Up to the end it goes along; what is left pulls at the rubber.
        let start = if self.within(offset) == offset {
            self.within(offset + by)
        } else {
            offset
        };
        let left = offset + by - start;
        if left == 0. {
            return start;
        }
        let edge = self.within(start);
        let beyond = start - edge;
        let part = (beyond.abs() / (self.room * far)).min(1.);
        let follows = easy * (1. - part).powi(2);
        let to = beyond + left * follows;
        if beyond != 0. && to * beyond < 0. {
            // Back again, and further.
            self.within(edge + left + beyond / follows)
        } else {
            edge + to
        }
    }
    /// It goes by itself. Whether it still does.
    fn go(&self, offset: &mut f32, speed: &mut f32, frame: f32, is_held: bool) -> bool {
        if self.is_beyond(*offset) {
            if is_held {
                return false;
            }
            // (As a spring that comes to rest as soon as it can without going beyond it.)
            let edge = self.within(*offset);
            let (far, fast) = (*offset - edge, 1. / Self::BACK);
            let left = (-fast * frame).exp();
            let push = *speed + fast * far;
            let (far, now) = (
                (far + push * frame) * left,
                (*speed - push * fast * frame) * left,
            );
            let is_still = far.abs() < Self::STILL && (now * Self::BACK).abs() < Self::STILL;
            (*offset, *speed) = if is_still {
                (edge, 0.)
            } else {
                (edge + far, now)
            };
            return !is_still;
        }
        let far = speed.abs() * Self::STOPS;
        if far < Self::STILL || !far.is_finite() {
            *speed = 0.;
            return false;
        }
        let now = *speed * (-frame / Self::STOPS).exp();
        *offset += Self::STOPS * (*speed - now);
        *speed = now;
        true
    }
    /// The wheel is turned, or two fingers move. Whether that was for this one. `is_within`: something else scrolls
    /// around it, and can have what this one has no use for.
    fn turn(
        &self,
        state: &mut State,
        by: f32,
        source: Option<MouseWheelSource>,
        is_within: bool,
        frame: f32,
    ) -> bool {
        let goes_on = source == Some(MouseWheelSource::Momentum);
        let by_fingers = goes_on || source == Some(MouseWheelSource::Trackpad);
        if !goes_on {
            state.has_bounced = false;
        }
        if by == 0. {
            return false;
        }
        let can = by < 0. && state.offset > 0. || by > 0. && state.offset < self.most;
        let is_beyond = self.within(state.offset) != state.offset;
        let pulls =
            self.is_on && by_fingers && (can || is_beyond || !is_within || state.has_bounced);
        if !pulls && !can {
            return false;
        }
        let to = state.offset + by;
        if !pulls {
            state.offset = self.within(to);
        } else if (state.offset - self.within(state.offset)) * by < 0. {
            // Back from beyond the end.
            state.offset = to;
            state.speed = 0.;
        } else if !goes_on {
            state.offset = self.pull(state.offset, by, Self::TRACKPAD);
            state.speed = 0.;
        } else if !state.has_bounced {
            if self.within(to) == to {
                state.offset = to;
            } else {
                // It arrives at the end still going: once, it goes a little beyond it.
                if !is_beyond {
                    state.offset = self.within(to);
                }
                let far = (state.offset - self.within(state.offset)).abs();
                let most = (self.room * Self::TRACKPAD[1] - far).max(0.) * std::f32::consts::E
                    / Self::BACK;
                let speed = if frame > 0. { by.abs() / frame } else { 0. };
                state.speed = speed.min(most).copysign(by);
                state.has_bounced = true;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{Event, Modifiers, MouseWheelUnit, RawInput, TouchPhase};
    use crate::math::{pos2, vec2, Align};

    const RUBBER: Rubber = Rubber {
        most: 100.,
        room: 300.,
        is_on: true,
    };
    #[test]
    fn beyond_its_end_it_follows_less_and_comes_back() {
        assert_eq!(RUBBER.pull(50., 20., Rubber::FINGER), 70.);
        let mut offset = RUBBER.pull(90., 30., Rubber::FINGER);
        assert!((offset - 111.).abs() < 0.01, "{offset}");
        let further = RUBBER.pull(offset, 30., Rubber::FINGER);
        assert!(further - offset < 16.);
        let back = RUBBER.pull(further, -40., Rubber::FINGER);
        assert!(back < further && back > 80.);
        let mut speed = 0.;
        let mut frames = 0;
        while RUBBER.go(&mut offset, &mut speed, 1. / 60., false) {
            assert!((100. ..=112.).contains(&offset));
            frames += 1;
        }
        assert!(offset == 100. && (10..60).contains(&frames), "{frames}");
        let stiff = Rubber {
            is_on: false,
            ..RUBBER
        };
        assert_eq!(stiff.pull(90., 30., Rubber::FINGER), 120.);
    }
    #[test]
    fn let_go_it_goes_on_as_far_whatever_the_frames_are() {
        let far = |frame: f32| {
            let (mut offset, mut speed) = (0., 1000.);
            let long = Rubber {
                most: 1e6,
                ..RUBBER
            };
            while long.go(&mut offset, &mut speed, frame, false) {}
            offset
        };
        assert!((far(1. / 60.) - 500.).abs() < 1.);
        assert!((far(1. / 60.) - far(1. / 20.)).abs() < 1.);
    }

    fn frame(ctx: &Context, i: u32, events: Vec<Event>, to: Option<usize>) -> (f32, Rect) {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0., 0.), vec2(200., 100.))),
            time: Some(f64::from(i) / 60.),
            events,
            ..RawInput::default()
        };
        let mut seen = None;
        let _ = ctx.run_ui(input, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let out = ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                for row in 0..20 {
                    let (rect, _) = ui.allocate_exact_size(vec2(200., 20.), Sense::hover());
                    if to == Some(row) {
                        ui.scroll_to_rect(rect, Some(Align::Min));
                    }
                }
            });
            assert_eq!(out.content_size.y, 400.);
            seen = Some((out.state.clamped_offset().y, out.inner_rect));
        });
        seen.unwrap()
    }
    #[test]
    fn the_wheel_and_a_wish_scroll_it() {
        let ctx = Context::default();
        frame(&ctx, 0, vec![Event::PointerMoved(pos2(50., 50.))], None);
        let notch = Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            delta: vec2(0., -1.),
            phase: TouchPhase::Move,
            source: MouseWheelSource::Wheel,
            modifiers: Modifiers::NONE,
        };
        let frames = |all: std::ops::Range<u32>| {
            all.fold(None, |_, i| Some(frame(&ctx, i, vec![], None)))
                .unwrap()
        };
        frame(&ctx, 1, vec![notch], None);
        let (offset, place) = frames(2..40);
        assert!((offset - 40.).abs() < 0.01, "{offset}");
        assert_eq!(place, Rect::from_min_size(pos2(0., 0.), vec2(200., 100.)));
        frame(&ctx, 40, vec![], Some(10));
        let (offset, _) = frames(41..80);
        assert_eq!(offset, 200.);
        frame(&ctx, 80, vec![], Some(19));
        let (offset, _) = frames(81..120);
        assert_eq!(offset, 300., "no further than its end");
    }
}
