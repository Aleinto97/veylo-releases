//! Words chosen on the screen, to be copied: from where the pointer was pressed to where it is, over as many texts as
//! lie between. The texts are known in the order in which they are drawn.

use std::sync::Arc;

use crate::chosen::{Chosen, Step};
use crate::color::Color32;
use crate::context::Context;
use crate::input::{Event, Key};
use crate::math::{Pos2, Rect};
use crate::names::{Id, LayerId};
use crate::output::{CursorIcon, OutputCommand};
use crate::response::Response;
use crate::shape::TextShape;
use crate::text::{CCursor, Galley};
use crate::ui::Ui;

/// A place in one of the texts.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Spot {
    text: Id,
    at: CCursor,
}
#[derive(Clone, Copy, Debug)]
struct Marks {
    layer: LayerId,
    /// What the first press took, and where the pointer is.
    first: [Spot; 2],
    to: [Spot; 2],
    step: Step,
}
/// What is known of it in this frame.
#[derive(Clone, Default, Debug)]
struct Marked {
    marks: Option<Marks>,
    /// The pointer is still down that chooses.
    is_held: bool,
    /// How many of its ends have been drawn: between them everything is chosen.
    ends: usize,
    is_hovered: bool,
    /// The nearest text to the pointer.
    nearest: Option<(f32, [Spot; 2])>,
    /// What is chosen, and where the last of it was.
    text: String,
    last: Option<Rect>,
    /// Nobody has been told yet.
    is_new: bool,
}
fn key() -> Id {
    Id::unique("marked words")
}
fn with<R>(ctx: &Context, change: impl FnOnce(&mut Marked) -> R) -> R {
    ctx.data_mut(|data| change(data.get_temp_mut_or_default(key())))
}
impl Marks {
    fn ends(&self) -> [Spot; 4] {
        let [a, b] = self.first;
        let [c, d] = self.to;
        [a, b, c, d]
    }
    fn has(&self, text: Id) -> bool {
        self.ends().iter().any(|spot| spot.text == text)
    }
}
impl Marked {
    /// Which part of a text is chosen, which is the next one to be drawn.
    fn part(&mut self, text: Id, galley: &Galley) -> Option<Chosen> {
        let marks = self.marks?;
        let its = marks
            .ends()
            .into_iter()
            .filter(|spot| spot.text == text)
            .map(|spot| spot.at.index);
        let (least, most) = (its.clone().min(), its.max());
        // (Of the two ends each has a text, or one has both.)
        let of = |ends: [Spot; 2]| ends[0].text == text;
        let here = usize::from(of(marks.first)) + usize::from(of(marks.to));
        let before = self.ends;
        self.ends += here;
        let end = galley.end().index;
        match (before, here) {
            (0 | 2, 0) => None,
            (_, 0) => Some(Chosen::two(0, end)),
            (0, 1) => Some(Chosen::two(least?, end)),
            (_, 1) => Some(Chosen::two(0, most?)),
            _ => Some(Chosen::two(least?, most?)),
        }
    }
    /// More of the text, which lies here.
    fn add(&mut self, text: &str, rect: Rect, high: f32) {
        if text.is_empty() {
            return;
        }
        if let Some(last) = self.last {
            if last.bottom() <= rect.top() {
                self.text.push('\n');
                if rect.top() - last.bottom() > 0.5 * high {
                    self.text.push('\n');
                }
            } else {
                let is_apart = |c: char| c.is_whitespace() || c.is_ascii_punctuation();
                let is_free =
                    self.text.ends_with(char::is_whitespace) || text.starts_with(is_apart);
                self.text.extend((!is_free).then_some(' '));
            }
        }
        self.text.push_str(text);
        self.last = Some(rect);
    }
}
/// Draws the words of a label, and lets them be chosen.
pub(crate) fn label(ui: &Ui, its: &Response, at: Pos2, mut galley: Arc<Galley>, color: Color32) {
    let ctx = ui.ctx();
    let (pointer, is_pressed, clicks, shift) = ctx.input(|input| {
        let pointer = &input.pointer;
        (
            pointer.interact_pos(),
            pointer.any_pressed(),
            pointer.presses,
            input.modifiers.shift,
        )
    });
    if its.hovered() {
        ctx.set_cursor_icon(CursorIcon::Text);
    }
    let spots = |chosen: Chosen| chosen.sorted().map(|at| Spot { text: its.id, at });
    let taken = with(ctx, |all| {
        all.is_hovered |= its.hovered();
        let there = pointer.map(|pointer| galley.cursor_from_pos(pointer - at));
        // (A finger that moves scrolls: it takes a word by two taps.)
        let can_go = its.sense.senses_drag();
        let step = Step::of(clicks);
        let begins = its.hovered() && is_pressed && (can_go || step != Step::Letter);
        if let Some(there) = there.filter(|_| begins) {
            let now = spots(Chosen::step(galley.text(), there, step));
            let known = all
                .marks
                .filter(|marks| shift && marks.layer == its.layer_id);
            all.marks = Some(Marks {
                layer: its.layer_id,
                first: known.map_or(now, |marks| marks.first),
                to: now,
                step,
            });
            all.is_held = can_go;
            all.is_new = true;
        }
        let marks = all.marks.filter(|marks| marks.layer == its.layer_id)?;
        if let (true, Some(pointer), Some(there)) = (all.is_held, pointer, there) {
            let far = its.interact_rect.distance_to_pos(pointer);
            if all.nearest.is_none_or(|(nearest, _)| far < nearest) {
                all.nearest = Some((far, spots(Chosen::step(galley.text(), there, marks.step))));
            }
        }
        if marks.has(its.id) || all.ends == 1 {
            let part = all.part(its.id, &galley)?.within(&galley);
            let high = galley.rows.first().map_or(0., |row| row.height());
            all.add(part.text(galley.text()), its.rect, high);
            return Some(part);
        }
        None
    });
    if let Some(part) = taken {
        part.paint(Arc::make_mut(&mut galley), ui.painter(), at, ui.visuals());
    }
    ui.painter().add(TextShape::new(at, galley, color));
}
/// A frame is over: what is chosen is told, and copied if that is asked for.
pub(crate) fn end(ctx: &Context) {
    let is_known = ctx.data(|data| data.get_temp::<Marked>(key())).is_some();
    if !is_known {
        return;
    }
    let (is_pressed, is_down, copies, escapes) = ctx.input(|input| {
        (
            input.pointer.any_pressed(),
            input.pointer.any_down(),
            input.events.contains(&Event::Copy),
            input.key_pressed(Key::Escape),
        )
    });
    let (text, is_settled, is_held) = with(ctx, |all| {
        let mut next = Marked {
            is_held: all.is_held && is_down,
            is_new: all.is_new,
            marks: all.marks,
            ..Marked::default()
        };
        if let (true, Some(marks), Some((_, there))) = (all.is_held, &mut next.marks, all.nearest) {
            marks.to = there;
        }
        // Whoever presses elsewhere has done with it; and what has gone cannot be chosen.
        let is_gone = all.ends < 2 && !is_pressed;
        if is_gone || escapes || is_pressed && !all.is_hovered {
            next.marks = None;
        }
        let is_settled = all.is_new && !is_down;
        next.is_new &= !is_settled;
        let text = std::mem::take(&mut all.text);
        let is_held = next.is_held;
        *all = next;
        (text, is_settled, is_held)
    });
    if is_held {
        ctx.set_cursor_icon(CursorIcon::Text);
        ctx.request_repaint();
    }
    if text.is_empty() {
        return;
    }
    if copies {
        ctx.copy_text(text.clone());
    }
    if is_settled {
        let settled = OutputCommand::TextSelectionSettled(text);
        ctx.output_mut(|output| output.commands.push(settled));
    }
}
