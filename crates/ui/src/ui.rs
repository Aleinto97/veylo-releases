//! A part of the screen that controls are put into, one after the other.

use std::hash::Hash;
use std::ops::Deref;
use std::sync::Arc;

use crate::color::Color32;
use crate::context::Context;
use crate::controls::{Control, Sense};
use crate::layout::{Direction, Layout, Placer};
use crate::math::{vec2, Align, GuiRounding, Pos2, Rect, Vec2};
use crate::names::{Id, LayerId};
use crate::painter::Painter;
use crate::response::{InnerResponse, Response};
use crate::style::{ScrollAnimation, Spacing, Style, Visuals};
use crate::text::TextWrapMode;
use crate::widgets::{Button, Label, WidgetText};

/// Something that can be put there.
pub trait Widget {
    fn ui(self, ui: &mut Ui) -> Response;
}

/// How a part of a part is to be.
#[derive(Clone, Default)]
pub struct UiBuilder {
    salt: Option<Id>,
    layer: Option<LayerId>,
    room: Option<Rect>,
    layout: Option<Layout>,
    sense: Option<Sense>,
}
impl UiBuilder {
    pub fn new() -> Self {
        Self::default()
    }
    /// A name that no other part beside it has: the names in it stay what they are, whatever comes before it.
    #[must_use]
    pub fn id_salt(mut self, salt: impl Hash) -> Self {
        self.salt = Some(Id::unique(salt));
        self
    }
    #[must_use]
    pub fn layer_id(mut self, layer: LayerId) -> Self {
        self.layer = Some(layer);
        self
    }
    #[must_use]
    pub fn max_rect(mut self, room: Rect) -> Self {
        self.room = Some(room);
        self
    }
    #[must_use]
    pub fn layout(mut self, layout: Layout) -> Self {
        self.layout = Some(layout);
        self
    }
    /// The part itself can be pressed.
    #[must_use]
    pub fn sense(mut self, sense: Sense) -> Self {
        self.sense = Some(sense);
        self
    }
}

pub struct Ui {
    /// What the names in it are made with; and its own, which no other has.
    scope: Id,
    own: Id,
    /// For controls without a name: they are counted.
    next: u64,
    painter: Painter,
    style: Arc<Style>,
    placer: Placer,
    enabled: bool,
    sense: Sense,
    is_told: bool,
    /// The colour of the frames around it.
    pub(crate) behind: Color32,
    /// Something scrolls around it.
    pub(crate) scrolls: bool,
}
impl Deref for Ui {
    type Target = Context;
    fn deref(&self) -> &Context {
        self.ctx()
    }
}
/// How large it was is known when it goes.
impl Drop for Ui {
    fn drop(&mut self) {
        if !self.is_told {
            self.tell();
        }
    }
}
impl Ui {
    pub(crate) fn new(ctx: Context, id: Id, layer: LayerId, builder: UiBuilder) -> Self {
        let room = builder.room.unwrap_or_else(|| ctx.content_rect());
        let its = Self {
            scope: id,
            own: id,
            next: 0,
            style: ctx.global_style(),
            painter: Painter::new(ctx, layer, room),
            placer: Placer::new(room, builder.layout.unwrap_or_default()),
            enabled: true,
            sense: builder.sense.unwrap_or(Sense::hover()),
            is_told: false,
            behind: Color32::TRANSPARENT,
            scrolls: false,
        };
        its.is_there();
        its
    }
    /// A part of it, whose size changes nothing here.
    pub fn new_child(&mut self, builder: UiBuilder) -> Self {
        let room = builder
            .room
            .unwrap_or_else(|| self.available_rect_before_wrap());
        let scope = self.scope.with(builder.salt.unwrap_or(Id::NULL));
        // (Its parents too are counted in it: rows that are made alike hold parts of the same names.)
        let own = scope.with((self.next_id(), "own"));
        let mut painter = self.painter.clone();
        if let Some(layer) = builder.layer {
            painter = painter.with_layer_id(layer);
        }
        let its = Self {
            scope,
            own,
            next: 0,
            painter,
            style: self.style.clone(),
            placer: Placer::new(room, builder.layout.unwrap_or(self.placer.layout)),
            enabled: self.enabled,
            sense: builder.sense.unwrap_or(Sense::hover()),
            is_told: false,
            behind: self.behind,
            scrolls: self.scrolls,
        };
        its.is_there();
        its
    }
    /// (It lies below all that comes into it.)
    fn is_there(&self) {
        self.ctx()
            .add_control(self.control(self.own, Rect::NOTHING, self.sense), true);
    }
    fn tell(&mut self) -> Response {
        self.is_told = true;
        self.ctx()
            .add_control(self.control(self.own, self.min_rect(), self.sense), false)
    }
    fn control(&self, id: Id, rect: Rect, sense: Sense) -> Control {
        Control {
            id,
            layer: self.layer_id(),
            rect,
            seen: self.clip_rect().intersect(rect),
            sense,
            enabled: self.enabled,
        }
    }
    fn next_number(&mut self) -> u64 {
        self.next += 1;
        self.next
    }
    fn next_id(&mut self) -> Id {
        let number = self.next_number();
        self.own.with(number)
    }
    /// Which name a control will have that has none of its own: the next one (0), or one after it.
    pub fn id_ahead(&self, many: usize) -> Id {
        self.own.with(self.next + 1 + many as u64)
    }
    /// So many controls are left out here: those after them keep their names.
    pub fn skip_ids(&mut self, many: usize) {
        self.next += many as u64;
    }

    pub fn ctx(&self) -> &Context {
        self.painter.ctx()
    }
    pub fn painter(&self) -> &Painter {
        &self.painter
    }
    pub fn painter_at(&self, rect: Rect) -> Painter {
        self.painter.with_clip_rect(rect)
    }
    pub fn layer_id(&self) -> LayerId {
        self.painter.layer_id()
    }
    /// Nothing is seen outside of it.
    pub fn clip_rect(&self) -> Rect {
        self.painter.clip_rect()
    }
    pub fn set_clip_rect(&mut self, clip: Rect) {
        self.painter.set_clip_rect(clip);
    }
    pub fn is_rect_visible(&self, rect: Rect) -> bool {
        !self.painter.is_unseen() && rect.intersects(self.clip_rect())
    }
    pub fn multiply_opacity(&mut self, opacity: f32) {
        self.painter.multiply_opacity(opacity);
    }
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }
    /// Nothing that comes from here on can be used now.
    pub fn disable(&mut self) {
        self.enabled = false;
        self.painter
            .multiply_opacity(self.style.visuals.disabled_alpha);
    }

    /// It is only measured: nothing of it is seen, and nothing can be used.
    pub(crate) fn hide(&mut self) {
        self.painter.hide();
        self.enabled = false;
    }
    /// All its room is taken, whatever comes.
    pub(crate) fn take_all(&mut self) {
        self.placer.taken |= self.placer.room;
    }

    pub fn style(&self) -> &Arc<Style> {
        &self.style
    }
    pub fn style_mut(&mut self) -> &mut Style {
        Arc::make_mut(&mut self.style)
    }
    pub fn spacing(&self) -> &Spacing {
        &self.style.spacing
    }
    pub fn spacing_mut(&mut self) -> &mut Spacing {
        &mut self.style_mut().spacing
    }
    pub fn visuals(&self) -> &Visuals {
        &self.style.visuals
    }
    pub fn visuals_mut(&mut self) -> &mut Visuals {
        &mut self.style_mut().visuals
    }
    /// What becomes of a text that has no room.
    pub(crate) fn wrap_mode(&self) -> TextWrapMode {
        let Layout { wraps, .. } = self.placer.layout;
        let is_wrapped = wraps || !self.placer.layout.is_beside();
        self.style.wrap_mode.unwrap_or(match is_wrapped {
            true => TextWrapMode::Wrap,
            false => TextWrapMode::Extend,
        })
    }

    pub fn layout(&self) -> &Layout {
        &self.placer.layout
    }
    /// All that has been put into it.
    pub fn min_rect(&self) -> Rect {
        self.placer.taken
    }
    /// All the room it has.
    pub fn max_rect(&self) -> Rect {
        self.placer.room
    }
    /// What is free from here on.
    pub fn cursor(&self) -> Rect {
        self.placer.free
    }
    pub fn next_widget_position(&self) -> Pos2 {
        self.placer.next_place()
    }
    pub fn available_width(&self) -> f32 {
        self.placer.left_size().x
    }
    pub fn available_height(&self) -> f32 {
        self.placer.left_size().y
    }
    pub fn available_size(&self) -> Vec2 {
        self.placer.left_size()
    }
    pub fn available_rect_before_wrap(&self) -> Rect {
        self.placer.left().round_ui()
    }
    pub fn available_size_before_wrap(&self) -> Vec2 {
        self.available_rect_before_wrap().size()
    }
    pub fn set_max_width(&mut self, wide: f32) {
        self.placer.set_max(Some(wide), None);
    }
    pub fn set_max_height(&mut self, high: f32) {
        self.placer.set_max(None, Some(high));
    }
    pub fn set_min_width(&mut self, wide: f32) {
        self.placer.set_min(wide);
    }
    pub fn set_width(&mut self, wide: f32) {
        self.set_min_width(wide);
        self.set_max_width(wide);
    }

    /// The name of it, which the names in it are made with.
    pub fn scope_id(&self) -> Id {
        self.scope
    }
    pub fn make_persistent_id(&self, name: impl Hash) -> Id {
        self.scope.with(name)
    }
    /// Asks how something is done with a place that has been drawn.
    pub fn interact(&self, rect: Rect, id: Id, sense: Sense) -> Response {
        self.ctx().add_control(self.control(id, rect, sense), true)
    }
    pub fn rect_contains_pointer(&self, rect: Rect) -> bool {
        self.ctx()
            .has_pointer(self.layer_id(), self.clip_rect().intersect(rect))
    }

    /// Room for something of this size; it can be more in one direction.
    pub fn allocate_space(&mut self, size: Vec2) -> (Id, Rect) {
        let spacing = self.spacing().item_spacing;
        let room = self.placer.next(size, spacing);
        let its = self.placer.within_or_all(size, room);
        self.placer.placed(room, its, spacing);
        (self.next_id(), its)
    }
    pub(crate) fn allocate_response(&mut self, size: Vec2, sense: Sense) -> Response {
        let (id, rect) = self.allocate_space(size);
        self.interact(rect, id, sense)
    }
    /// The same, and where in it something of just this size goes.
    pub fn allocate_exact_size(&mut self, size: Vec2, sense: Sense) -> (Rect, Response) {
        let its = self.allocate_response(size, sense);
        (self.placer.within(size, its.rect), its)
    }
    pub(crate) fn allocate_rect(&mut self, rect: Rect, sense: Sense) -> Response {
        let id = self.advance_cursor_after_rect(rect);
        self.interact(rect.round_ui(), id, sense)
    }
    /// This much was taken, by whomever.
    pub fn advance_cursor_after_rect(&mut self, rect: Rect) -> Id {
        let rect = rect.round_ui();
        let spacing = self.spacing().item_spacing;
        self.placer.placed(rect, rect, spacing);
        self.next_id()
    }
    pub fn add_space(&mut self, by: f32) {
        self.placer.skip(by.round_ui());
    }
    pub fn end_row(&mut self) {
        let spacing = self.spacing().item_spacing;
        self.placer.end_row(spacing);
    }

    pub fn add(&mut self, its: impl Widget) -> Response {
        its.ui(self)
    }
    /// It takes all of this.
    pub fn add_sized(&mut self, size: impl Into<Vec2>, its: impl Widget) -> Response {
        let layout = Layout::filled(self.placer.layout.way);
        self.allocate_ui_with_layout(size.into(), layout, |ui| ui.add(its))
            .inner
    }
    /// It goes there, wherever that is.
    pub fn put(&mut self, at: Rect, its: impl Widget) -> Response {
        let builder = UiBuilder::new()
            .max_rect(at)
            .layout(Layout::filled(Direction::TopDown));
        self.scope_builder(builder, |ui| ui.add(its)).inner
    }
    pub fn add_enabled(&mut self, enabled: bool, its: impl Widget) -> Response {
        if enabled || !self.enabled {
            return self.add(its);
        }
        let painter = self.painter.clone();
        self.disable();
        let answer = self.add(its);
        self.enabled = true;
        self.painter = painter;
        answer
    }
    pub fn label(&mut self, text: impl Into<WidgetText>) -> Response {
        Label::new(text).ui(self)
    }
    pub fn button(&mut self, text: impl Into<WidgetText>) -> Response {
        Button::new(text).ui(self)
    }

    /// A part of it; as large as it becomes, so much is taken here.
    pub fn scope_builder<R>(
        &mut self,
        builder: UiBuilder,
        contents: impl FnOnce(&mut Self) -> R,
    ) -> InnerResponse<R> {
        let mut part = self.new_child(builder);
        let inner = contents(&mut part);
        let response = part.tell();
        drop(part);
        self.advance_cursor_after_rect(response.rect);
        InnerResponse { inner, response }
    }
    pub fn scope<R>(&mut self, contents: impl FnOnce(&mut Self) -> R) -> InnerResponse<R> {
        self.scope_builder(UiBuilder::new(), contents)
    }
    pub fn push_id<R>(
        &mut self,
        salt: impl Hash,
        contents: impl FnOnce(&mut Self) -> R,
    ) -> InnerResponse<R> {
        self.scope_builder(UiBuilder::new().id_salt(salt), contents)
    }
    pub fn add_enabled_ui<R>(
        &mut self,
        enabled: bool,
        contents: impl FnOnce(&mut Self) -> R,
    ) -> InnerResponse<R> {
        self.scope(|ui| {
            if !enabled {
                ui.disable();
            }
            contents(ui)
        })
    }
    pub fn with_layout<R>(
        &mut self,
        layout: Layout,
        contents: impl FnOnce(&mut Self) -> R,
    ) -> InnerResponse<R> {
        self.scope_builder(UiBuilder::new().layout(layout), contents)
    }
    pub fn allocate_ui_with_layout<R>(
        &mut self,
        size: Vec2,
        layout: Layout,
        contents: impl FnOnce(&mut Self) -> R,
    ) -> InnerResponse<R> {
        let room = self.placer.next(size, self.spacing().item_spacing);
        let room = self.placer.within_or_all(size, room);
        self.scope_builder(UiBuilder::new().max_rect(room).layout(layout), contents)
    }
    fn beside<R>(
        &mut self,
        size: Vec2,
        wraps: bool,
        across: Align,
        contents: impl FnOnce(&mut Self) -> R,
    ) -> InnerResponse<R> {
        let layout = match self.placer.layout.goes_to_the_left() {
            true => Layout::right_to_left(across),
            false => Layout::left_to_right(across),
        };
        self.allocate_ui_with_layout(size, layout.with_main_wrap(wraps), contents)
    }
    /// What comes is beside each other, in the middle of the row.
    pub fn horizontal<R>(&mut self, contents: impl FnOnce(&mut Self) -> R) -> InnerResponse<R> {
        let size = vec2(
            self.available_size_before_wrap().x,
            self.spacing().interact_size.y,
        );
        self.beside(size, false, Align::Center, contents)
    }
    /// The same, in as many rows as it takes.
    pub fn horizontal_wrapped<R>(
        &mut self,
        contents: impl FnOnce(&mut Self) -> R,
    ) -> InnerResponse<R> {
        let size = vec2(
            self.available_size_before_wrap().x,
            self.spacing().interact_size.y,
        );
        self.beside(size, true, Align::Center, contents)
    }
    pub fn horizontal_top<R>(&mut self, contents: impl FnOnce(&mut Self) -> R) -> InnerResponse<R> {
        self.beside(
            self.available_size_before_wrap(),
            false,
            Align::Min,
            contents,
        )
    }
    pub fn vertical<R>(&mut self, contents: impl FnOnce(&mut Self) -> R) -> InnerResponse<R> {
        self.with_layout(Layout::top_down(Align::Min), contents)
    }
    pub fn vertical_centered<R>(
        &mut self,
        contents: impl FnOnce(&mut Self) -> R,
    ) -> InnerResponse<R> {
        self.with_layout(Layout::top_down(Align::Center), contents)
    }

    /// Whatever scrolls around it scrolls to where this is seen: at its beginning, its middle, its end, or as near
    /// as it is.
    pub fn scroll_to_rect(&self, rect: Rect, align: Option<Align>) {
        self.scroll_to_rect_animation(rect, align, self.style.scroll_animation);
    }
    pub fn scroll_to_rect_animation(&self, rect: Rect, align: Option<Align>, how: ScrollAnimation) {
        self.ctx().scroll_to(rect, align, how);
    }
    /// So much further. (Down is less, as a finger does it.)
    pub fn scroll_with_delta(&self, by: Vec2) {
        let how = self.style.scroll_animation;
        self.ctx().now(|now| {
            now.scroll_by += by;
            now.scroll_how = how;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::RawInput;
    use crate::math::vec2;

    #[test]
    fn a_control_keeps_its_name_when_those_before_it_are_left_out() {
        let ctx = Context::default();
        let size = vec2(20., 10.);
        let row = |from: usize| {
            let mut out = (Vec::new(), Id::NULL);
            let _ = ctx.run_ui(RawInput::default(), |ui| {
                ui.horizontal(|ui| {
                    out.1 = ui.id_ahead(5);
                    if from > 0 {
                        ui.allocate_space(size);
                        ui.skip_ids(from - 1);
                    }
                    let its = (from..8).map(|_| ui.allocate_response(size, Sense::click()).id);
                    out.0 = its.collect();
                });
            });
            out
        };
        let (whole, fifth) = row(0);
        assert_eq!(whole[3..], row(3).0);
        assert_eq!(whole[5], fifth);
    }

    /// (Shelves of films are such rows. Named alike, the last one's cards took the pointer from all the others'.)
    #[test]
    fn rows_that_are_made_alike_hold_controls_of_their_own() {
        let ctx = Context::default();
        let mut names = Vec::new();
        let _ = ctx.run_ui(RawInput::default(), |ui| {
            names.clear();
            for _ in 0..3 {
                let mut row = ui.new_child(UiBuilder::new());
                let mut within = row.new_child(UiBuilder::new());
                let mut deeper = within.new_child(UiBuilder::new().id_salt("cards"));
                for _ in 0..2 {
                    names.push(deeper.allocate_response(vec2(20., 20.), Sense::click()).id);
                }
            }
        });
        let all: std::collections::HashSet<_> = names.iter().copied().collect();
        assert_eq!((names.len(), all.len()), (6, 6));
    }
}
