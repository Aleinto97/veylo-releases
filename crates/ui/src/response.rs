//! What a control answers: is the pointer on it, was it clicked, has it the focus.

use crate::context::Context;
use crate::controls::{Control, Sense};
use crate::input::PointerButton;
use crate::math::{Align, Pos2, Rect, Vec2};
use crate::names::{Id, LayerId};
use crate::output::{CursorIcon, OutputEvent, WidgetInfo};
use crate::tooltip;
use crate::ui::Ui;

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Flags {
    pub enabled: bool,
    pub under_pointer: bool,
    pub hovered: bool,
    /// By a button of the mouse, or a finger.
    pub clicked: bool,
    /// By Enter or Space.
    pub chosen: bool,
    pub long_touched: bool,
    pub drag_started: bool,
    pub dragged: bool,
    pub drag_stopped: bool,
    pub held: bool,
    pub changed: bool,
}
#[derive(Clone, Debug)]
pub struct Response {
    pub ctx: Context,
    pub layer_id: LayerId,
    pub id: Id,
    pub rect: Rect,
    /// The part of it that can be pressed.
    pub interact_rect: Rect,
    pub sense: Sense,
    pub(crate) flags: Flags,
    /// Where the pointer is that does something with it.
    pub(crate) pointer: Option<Pos2>,
}
impl Response {
    pub fn enabled(&self) -> bool {
        self.flags.enabled
    }
    /// (Also by Enter and Space, when it has the focus.)
    pub fn clicked(&self) -> bool {
        self.flags.chosen || self.clicked_by(PointerButton::Primary)
    }
    pub fn clicked_by(&self, button: PointerButton) -> bool {
        self.flags.clicked
            && self
                .ctx
                .input(|input| input.pointer.click(button).is_some())
    }
    /// (A finger that is held does it too.)
    pub fn secondary_clicked(&self) -> bool {
        self.flags.long_touched || self.clicked_by(PointerButton::Secondary)
    }
    pub fn double_clicked(&self) -> bool {
        self.clicks() == 2
    }
    /// So many times in a row.
    pub(crate) fn clicks(&self) -> u32 {
        let click = || {
            self.ctx
                .input(|input| input.pointer.click(PointerButton::Primary))
        };
        self.flags
            .clicked
            .then(click)
            .flatten()
            .map_or(0, |click| click.count)
    }
    /// The pointer is on it, and holds nothing else.
    pub fn hovered(&self) -> bool {
        self.flags.hovered
    }
    pub(crate) fn contains_pointer(&self) -> bool {
        self.flags.under_pointer
    }
    pub fn hover_pos(&self) -> Option<Pos2> {
        let pos = || self.ctx.input(|input| input.pointer.hover_pos());
        self.hovered().then(pos).flatten()
    }
    pub fn has_focus(&self) -> bool {
        self.ctx.input(|input| input.focused) && self.ctx.memory(|memory| memory.has_focus(self.id))
    }
    pub fn gained_focus(&self) -> bool {
        self.ctx
            .memory(|memory| !memory.had_focus(self.id) && memory.has_focus(self.id))
    }
    pub fn lost_focus(&self) -> bool {
        self.ctx.memory(|memory| memory.lost_focus(self.id))
    }
    pub fn request_focus(&self) {
        self.ctx.memory_mut(|memory| memory.request_focus(self.id));
    }
    pub fn surrender_focus(&self) {
        self.ctx
            .memory_mut(|memory| memory.surrender_focus(self.id));
    }
    pub fn drag_started(&self) -> bool {
        self.flags.drag_started
    }
    pub fn dragged(&self) -> bool {
        self.flags.dragged
    }
    pub fn drag_stopped(&self) -> bool {
        self.flags.drag_stopped
    }
    /// How far since the last frame.
    pub fn drag_delta(&self) -> Vec2 {
        match self.dragged() {
            true => self.ctx.input(|input| input.pointer.delta()),
            false => Vec2::ZERO,
        }
    }
    pub fn interact_pointer_pos(&self) -> Option<Pos2> {
        self.pointer
    }
    pub fn is_pointer_button_down_on(&self) -> bool {
        self.flags.held
    }
    /// What it shows is not what it was: somebody wrote in it, for one.
    pub fn changed(&self) -> bool {
        self.flags.changed
    }
    pub fn mark_changed(&mut self) {
        self.flags.changed = true;
    }
    #[must_use]
    pub fn on_hover_cursor(self, cursor: CursorIcon) -> Self {
        if self.hovered() {
            self.ctx.set_cursor_icon(cursor);
        }
        self
    }
    /// It can do more than what it was made for.
    #[must_use]
    pub fn interact(&self, sense: Sense) -> Self {
        let its = Control {
            id: self.id,
            layer: self.layer_id,
            rect: self.rect,
            seen: self.interact_rect,
            sense: self.sense | sense,
            enabled: self.enabled(),
        };
        self.ctx.add_control(its, true)
    }
    /// Something beside it, for as long as the pointer rests on it.
    #[must_use]
    pub fn on_hover_ui(self, contents: impl FnOnce(&mut Ui)) -> Self {
        tooltip::show(&self, contents);
        self
    }
    pub fn is_tooltip_open(&self) -> bool {
        tooltip::was_open(&self.ctx, self.id)
    }
    /// Scrolls to where it is seen.
    pub fn scroll_to_me(&self, align: Option<Align>) {
        let how = self.ctx.global_style().scroll_animation;
        self.ctx.scroll_to(self.rect, align, how);
    }
    /// Says what it is, for whoever cannot see it.
    pub fn widget_info(&self, info: impl Fn() -> WidgetInfo) {
        let event = if self.clicked() {
            OutputEvent::Clicked(info())
        } else if self.gained_focus() {
            OutputEvent::FocusGained(info())
        } else if self.changed() {
            OutputEvent::ValueChanged(info())
        } else {
            return;
        };
        self.ctx.output_mut(|output| output.events.push(event));
    }
    /// Both of them as one. (The name is that of the first.)
    #[must_use]
    pub(crate) fn union(self, other: Self) -> Self {
        let (a, b) = (self.flags, other.flags);
        Self {
            rect: self.rect | other.rect,
            interact_rect: self.interact_rect | other.interact_rect,
            sense: self.sense | other.sense,
            flags: Flags {
                enabled: a.enabled | b.enabled,
                under_pointer: a.under_pointer | b.under_pointer,
                hovered: a.hovered | b.hovered,
                clicked: a.clicked | b.clicked,
                chosen: a.chosen | b.chosen,
                long_touched: a.long_touched | b.long_touched,
                drag_started: a.drag_started | b.drag_started,
                dragged: a.dragged | b.dragged,
                drag_stopped: a.drag_stopped | b.drag_stopped,
                held: a.held | b.held,
                changed: a.changed | b.changed,
            },
            pointer: self.pointer.or(other.pointer),
            ..self
        }
    }
}
/// What somebody made, and how the place answers where it was made.
#[derive(Debug)]
pub struct InnerResponse<R> {
    pub inner: R,
    pub response: Response,
}
