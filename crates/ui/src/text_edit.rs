//! A field to write in: in one line, or in as many as it takes.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};

use crate::chosen::{byte, word_after, word_before, Chosen, Step};
use crate::color::Color32;
use crate::context::Context;
use crate::controls::Sense;
use crate::frame::Frame;
use crate::input::{Event, EventFilter, ImeEvent, Key, Modifiers};
use crate::math::{pos2, vec2, Align2, GuiRounding, Rect, Vec2};
use crate::names::Id;
use crate::output::{CursorIcon, IMEOutput, IMEPurpose, OutputCommand, Role, WidgetInfo};
use crate::response::Response;
use crate::shape::{Margin, Shape};
use crate::style::TextStyle;
use crate::text::{CCursor, FontId, Galley, LayoutJob, TextWrapMode, TextWrapping};
use crate::ui::{Ui, Widget};
use crate::widgets::WidgetText;

/// What was written before, to go back to it.
#[derive(Default)]
struct Undo {
    before: VecDeque<(Chosen, String)>,
    after: Vec<(Chosen, String)>,
    /// What is being written: since when, when it changed last, and what it was then.
    writing: Option<[f64; 2]>,
    last: String,
}
impl Undo {
    /// Whoever pauses for this long, in seconds, or writes for that long, can go back to there.
    const PAUSE: f64 = 1.;
    const LONG: f64 = 30.;
    const MOST: usize = 100;

    fn see(&mut self, time: f64, chosen: Chosen, text: &str) {
        let Some((known, same)) = self.before.back_mut() else {
            return self.keep(chosen, text);
        };
        if same == text {
            *known = chosen;
            self.writing = None;
            return;
        }
        self.after.clear();
        let [since, changed] = self.writing.unwrap_or([time; 2]);
        let changed = if self.last == text { changed } else { time };
        if time - changed >= Self::PAUSE || time - since >= Self::LONG {
            return self.keep(chosen, text);
        }
        self.writing = Some([since, changed]);
        text.clone_into(&mut self.last);
    }
    fn keep(&mut self, chosen: Chosen, text: &str) {
        self.before.push_back((chosen, text.to_owned()));
        if self.before.len() > Self::MOST {
            self.before.pop_front();
        }
        self.writing = None;
    }
    fn back(&mut self, chosen: Chosen, text: &str) -> Option<(Chosen, String)> {
        if self.before.back().is_some_and(|(_, last)| last == text) {
            if self.before.len() < 2 {
                return None;
            }
            self.before.pop_back();
        }
        let its = self.before.back()?.clone();
        self.after.push((chosen, text.to_owned()));
        self.writing = None;
        Some(its)
    }
    fn forth(&mut self, text: &str) -> Option<(Chosen, String)> {
        if self.before.back().is_none_or(|(_, last)| last != text) {
            self.after.clear();
        }
        let its = self.after.pop()?;
        self.before.push_back(its.clone());
        Some(its)
    }
}
/// What is kept of a field from frame to frame.
#[derive(Clone, Default)]
pub struct TextEditState {
    /// Where the cursor is, and what is chosen. None before anybody was there.
    pub chosen: Option<Chosen>,
    /// What the first press took, if that was more than a place.
    first: Option<(Step, Chosen)>,
    /// How far the text is moved to the side, so that the cursor is seen.
    aside: f32,
    /// What is chosen is not written yet (Chinese, for one); and which letters of it are worked on.
    composing: Option<Option<Range<usize>>>,
    undo: Arc<Mutex<Undo>>,
    /// When something was done last: the cursor does not blink then.
    touched: f64,
    /// Which choice was told of.
    told: Option<Chosen>,
}
impl TextEditState {
    pub fn load(ctx: &Context, id: Id) -> Option<Self> {
        ctx.data(|data| data.get_temp(id))
    }
}

pub struct TextEdit<'a> {
    text: &'a mut String,
    id: Option<Id>,
    has_lines: bool,
    font: Option<FontId>,
    color: Option<Color32>,
    hint: Option<WidgetText>,
    is_secret: bool,
    frame: Option<Frame>,
    margin: Option<Margin>,
    align: Option<Align2>,
    wide: Option<f32>,
    rows: usize,
}
impl<'a> TextEdit<'a> {
    fn new(text: &'a mut String, has_lines: bool) -> Self {
        Self {
            text,
            id: None,
            has_lines,
            font: None,
            color: None,
            hint: None,
            is_secret: false,
            frame: None,
            margin: None,
            align: None,
            wide: None,
            rows: if has_lines { 4 } else { 1 },
        }
    }
    pub fn singleline(text: &'a mut String) -> Self {
        Self::new(text, false)
    }
    pub fn multiline(text: &'a mut String) -> Self {
        Self::new(text, true)
    }
    #[must_use]
    pub fn id(mut self, id: Id) -> Self {
        self.id = Some(id);
        self
    }
    #[must_use]
    pub fn font(mut self, font: FontId) -> Self {
        self.font = Some(font);
        self
    }
    #[must_use]
    pub fn text_color(mut self, color: Color32) -> Self {
        self.color = Some(color);
        self
    }
    /// It stands there as long as nothing is written.
    #[must_use]
    pub fn hint_text(mut self, hint: impl Into<WidgetText>) -> Self {
        self.hint = Some(hint.into());
        self
    }
    /// Points in place of letters.
    #[must_use]
    pub fn password(mut self, is_secret: bool) -> Self {
        self.is_secret = is_secret;
        self
    }
    #[must_use]
    pub fn frame(mut self, frame: Frame) -> Self {
        self.frame = Some(frame);
        self
    }
    #[must_use]
    pub fn margin(mut self, margin: impl Into<Margin>) -> Self {
        self.margin = Some(margin.into());
        self
    }
    #[must_use]
    pub fn align(mut self, align: Align2) -> Self {
        self.align = Some(align);
        self
    }
    #[must_use]
    pub fn desired_width(mut self, wide: f32) -> Self {
        self.wide = Some(wide);
        self
    }
    #[must_use]
    pub fn desired_rows(mut self, rows: usize) -> Self {
        self.rows = rows;
        self
    }
}
/// How the text of a field is set.
struct Look {
    font: FontId,
    color: Color32,
    line: f32,
    align: Align2,
    is_secret: bool,
    has_lines: bool,
}
impl Look {
    fn set(&self, ctx: &Context, text: &str, wide: f32) -> Arc<Galley> {
        let shown = match self.is_secret {
            true => "•".repeat(text.chars().count()),
            false => text.to_owned(),
        };
        let mut job = match self.has_lines {
            true => LayoutJob::simple(shown, self.font.clone(), self.color, wide),
            false => LayoutJob::simple_singleline(shown, self.font.clone(), self.color),
        };
        job.halign = self.align.x();
        job.keep_trailing_whitespace = true;
        job.sections[0].format.line_height = Some(self.line);
        ctx.fonts_mut(|fonts| fonts.layout_job(job))
    }
}
/// Something in place of what is chosen, and the cursor after it.
fn write(text: &mut String, chosen: Chosen, new: &str) -> Chosen {
    let [from, to] = chosen.sorted().map(|at| at.index);
    text.replace_range(byte(text, from)..byte(text, to), new);
    Chosen::one(CCursor {
        index: from + new.chars().count(),
        prefer_next_row: true,
    })
}
/// The keys and words that came: what they change in the text, and where the cursor is then.
struct Writing<'a> {
    text: &'a mut String,
    state: &'a mut TextEditState,
    chosen: Chosen,
    is_secret: bool,
    has_lines: bool,
}
impl Writing<'_> {
    /// A line break has no place in a single line.
    fn insert(&mut self, new: &str) {
        self.chosen = match self.has_lines {
            true => write(self.text, self.chosen, new),
            false => write(self.text, self.chosen, &new.replace(['\r', '\n'], " ")),
        };
        self.state.composing = None;
    }
    /// What is chosen goes, or if that is nothing everything up to there.
    fn erase(&mut self, to: usize) {
        if self.chosen.is_empty() {
            self.chosen = Chosen::two(self.chosen.at.index, to);
        }
        self.insert("");
    }
    fn copy(&self, ctx: &Context) {
        if !self.chosen.is_empty() && !self.is_secret {
            ctx.copy_text(self.chosen.text(self.text).to_owned());
        }
    }
    /// Whether the text is another one then.
    fn take(&mut self, ctx: &Context, event: &Event, galley: &Galley, id: Id) -> bool {
        match event {
            Event::Copy => self.copy(ctx),
            Event::Cut if !self.chosen.is_empty() => {
                self.copy(ctx);
                self.insert("");
                return true;
            }
            Event::Paste(new) if !new.is_empty() => {
                self.insert(new);
                return true;
            }
            Event::Text(new) if !new.is_empty() && new != "\n" && new != "\r" => {
                self.chosen = write(self.text, self.chosen, new);
                self.state.composing = None;
                return true;
            }
            Event::Ime(its) => return self.compose(its),
            &Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } => return self.key(ctx, key, modifiers, galley, id),
            _ => {}
        }
        false
    }
    fn key(&mut self, ctx: &Context, key: Key, held: Modifiers, galley: &Galley, id: Id) -> bool {
        if self.chosen.key(galley, key, held) {
            return false;
        }
        let at = self.chosen.at;
        let by_word = held.alt || held.ctrl;
        let shown = galley.text();
        let start = |of: &str| {
            let before: Vec<char> = of.chars().take(at.index).collect();
            before.iter().rposition(|c| *c == '\n').map_or(0, |i| i + 1)
        };
        let end = |of: &str| {
            let after = of.chars().skip(at.index).position(|c| c == '\n');
            after.map_or(of.chars().count(), |i| at.index + i)
        };
        let to = match key {
            Key::Enter if held.is_none() || held == Modifiers::SHIFT => {
                if self.has_lines {
                    self.insert("\n");
                    return true;
                }
                ctx.memory_mut(|memory| memory.surrender_focus(id));
                return false;
            }
            Key::Tab if self.has_lines && !held.shift => {
                self.insert("\t");
                return true;
            }
            Key::Z | Key::Y if held.command => {
                let is_forth = key == Key::Y || held.shift;
                let mut undo = self
                    .state
                    .undo
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let known = match is_forth {
                    true => undo.forth(self.text),
                    false => undo.back(self.chosen, self.text),
                };
                drop(undo);
                let Some((chosen, text)) = known else {
                    return false;
                };
                *self.text = text;
                self.chosen = chosen;
                self.state.composing = None;
                return true;
            }
            Key::Backspace if held.mac_cmd => start(self.text),
            Key::Backspace if by_word => word_before(shown, at.index),
            Key::Backspace => at.index.saturating_sub(1),
            Key::H if held.ctrl => at.index.saturating_sub(1),
            // (With Shift it cuts there.)
            Key::Delete if held.shift && cfg!(windows) => return false,
            Key::Delete if held.mac_cmd => end(self.text),
            Key::Delete if by_word => word_after(shown, at.index),
            Key::Delete => at.index + 1,
            Key::K if held.ctrl => end(self.text),
            Key::U if held.ctrl => start(self.text),
            Key::W if held.ctrl => word_before(shown, at.index),
            _ => return false,
        };
        self.erase(to);
        true
    }
    fn compose(&mut self, its: &ImeEvent) -> bool {
        let is_composing = self.state.composing.is_some();
        match its {
            ImeEvent::Preedit { text, .. } | ImeEvent::Commit(text)
                if text == "\n" || text == "\r" || text.is_empty() && !is_composing =>
            {
                return false;
            }
            ImeEvent::Preedit {
                text,
                active_range_chars,
            } => {
                let from = self.chosen.sorted()[0].index;
                self.chosen = write(self.text, self.chosen, text);
                self.state.composing = None;
                if !text.is_empty() {
                    self.chosen = Chosen::two(from, self.chosen.at.index);
                    self.state.composing = Some(active_range_chars.clone());
                }
            }
            ImeEvent::Commit(text) => {
                self.chosen = write(self.text, self.chosen, text);
                self.state.composing = None;
            }
            ImeEvent::DeleteSurrounding {
                before_chars,
                after_chars,
            } => {
                let [from, to] = self.chosen.sorted().map(|at| at.index);
                write(self.text, Chosen::two(to, to + after_chars), "");
                let before = from.min(*before_chars);
                write(self.text, Chosen::two(from - before, from), "");
                self.chosen = Chosen::two(from - before, to - before);
            }
        }
        true
    }
}

impl Widget for TextEdit<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let Self {
            text,
            has_lines,
            is_secret,
            rows,
            ..
        } = self;
        let ctx = ui.ctx().clone();
        let id = self.id.unwrap_or_else(|| ui.make_persistent_id("text"));
        let looks = ui.visuals().clone();
        let font = self
            .font
            .unwrap_or_else(|| ui.style().font(TextStyle::Body));
        let look = Look {
            line: ctx.fonts_mut(|fonts| fonts.row_height(&font)),
            font,
            color: self
                .color
                .or(looks.override_text_color)
                .unwrap_or(looks.text_color()),
            align: self.align.unwrap_or(Align2::LEFT_TOP),
            is_secret,
            has_lines,
        };
        let mut state = TextEditState::load(&ctx, id).unwrap_or_default();
        let has_focus = ctx.memory(|memory| memory.has_focus(id));
        if !has_focus {
            state.composing = None;
            state.chosen = state.chosen.map(|chosen| Chosen::one(chosen.at));
        }

        // How large it is.
        let answer = ctx.read_response(id);
        let state_of_it = answer
            .as_ref()
            .map_or(looks.widgets.inactive, |its| *ui.style().interact(its));
        let stroke = if has_focus {
            looks.selection.stroke
        } else {
            state_of_it.bg_stroke
        };
        let plain = Frame {
            // (The line lies within the room that is kept, so that nothing moves when it becomes thicker.)
            inner_margin: self.margin.unwrap_or(ui.spacing().button_padding.into()),
            fill: looks.extreme_bg_color,
            corner_radius: state_of_it.corner_radius,
            ..Frame::NONE
        };
        let frame = self.frame.map(|frame| Frame {
            inner_margin: self.margin.unwrap_or(frame.inner_margin),
            ..frame
        });
        let is_plain = frame.is_none();
        let frame = frame.unwrap_or(plain);
        let wide = self.wide.unwrap_or(ui.spacing().text_edit_width);
        let wide = wide.min(ui.available_width().max(24.));
        let free = frame.inner_margin.sum() + Vec2::splat(2. * frame.stroke.width);
        let room = (wide - free.x).max(0.);
        let mut galley = look.set(&ctx, text, room);

        // What was written comes first.
        let had = state.chosen.map(|chosen| chosen.within(&galley));
        let mut is_changed = false;
        let time = ctx.input(|input| input.time);
        if has_focus && ui.is_enabled() {
            let keeps = EventFilter {
                tab: false,
                horizontal_arrows: true,
                vertical_arrows: true,
                escape: false,
            };
            ctx.memory_mut(|memory| memory.set_focus_lock_filter(id, keeps));
            let events = ctx.input(|input| input.events.clone());
            let chosen = had.unwrap_or(Chosen::one(galley.end()));
            let see = |state: &TextEditState, chosen: Chosen, text: &str| {
                let mut undo = state.undo.lock().unwrap_or_else(PoisonError::into_inner);
                undo.see(time, chosen, text);
            };
            see(&state, chosen, text);
            let mut writing = Writing {
                text: &mut *text,
                state: &mut state,
                chosen,
                is_secret,
                has_lines,
            };
            for event in &events {
                let is_kept = |key: Key| keeps.keeps(key);
                if matches!(event, Event::Key { key, .. } if !is_kept(*key)) {
                    continue;
                }
                if writing.take(&ctx, event, &galley, id) {
                    is_changed = true;
                    galley = look.set(&ctx, writing.text, room);
                    writing.chosen = writing.chosen.within(&galley);
                }
                if !ctx.memory(|memory| memory.has_focus(id)) {
                    // (Enter ends it.)
                    break;
                }
            }
            let chosen = writing.chosen;
            state.chosen = Some(chosen);
            see(&state, chosen, text);
        }

        let hint = self.hint.filter(|_| text.is_empty()).map(|hint| {
            let mut job = hint.job(ui.style());
            for section in &mut job.sections {
                if section.format.color == Color32::PLACEHOLDER {
                    section.format.color = looks.weak_text_color();
                }
            }
            let mode = if has_lines {
                TextWrapMode::Wrap
            } else {
                TextWrapMode::Truncate
            };
            job.wrap = TextWrapping::from_wrap_mode_and_width(mode, room);
            job.halign = look.align.x();
            ctx.fonts_mut(|fonts| fonts.layout_job(job))
        });
        let shown = hint.as_ref().unwrap_or(&galley);
        let high = shown.size().y.max(rows.max(1) as f32 * look.line);
        let size = vec2(wide, (high + free.y).max(ui.spacing().interact_size.y));
        let (_, whole) = ui.allocate_space(size);
        // (With a finger the page is scrolled, until somebody writes in it.)
        let can_drag = has_focus || !ctx.input(|input| input.has_fingers);
        let sense = if can_drag {
            Sense::click_and_drag()
        } else {
            Sense::click()
        };
        let mut response = ui.interact(whole, id, sense);
        response.flags.chosen = false;

        let inside = frame.inner_margin.inside(whole.shrink(frame.stroke.width));
        let place = look
            .align
            .align_size_within_rect(vec2(inside.width(), high.min(inside.height())), inside);
        let origin = |galley: &Galley, aside: f32| {
            let size = galley.size().min(place.size());
            let at = look.align.align_size_within_rect(size, place).min
                - vec2(aside + galley.rect.left(), 0.);
            at.round_to_pixels(ctx.pixels_per_point())
        };
        let at = origin(&galley, state.aside);

        if let Some(pointer) = response.interact_pointer_pos().filter(|_| ui.is_enabled()) {
            let there = galley.cursor_from_pos(pointer - at);
            let shown = galley.text();
            let (is_pressed, clicks, shift) = ctx.input(|input| {
                (
                    input.pointer.any_pressed(),
                    input.pointer.presses,
                    input.modifiers.shift,
                )
            });
            let before = state.chosen.filter(|_| shift);
            let is_taken = if response.clicks() > 1 && !sense.senses_drag() {
                state.chosen = Some(Chosen::step(shown, there, Step::of(response.clicks())));
                true
            } else if response.hovered() && is_pressed && sense.senses_drag() {
                let step = Step::of(clicks);
                let first = before.map_or_else(
                    || Chosen::step(shown, there, step),
                    |its| Chosen::one(its.from),
                );
                state.first = Some((step, first));
                state.chosen = Some(if before.is_some() {
                    first.up_to(shown, there, step)
                } else {
                    first
                });
                true
            } else if response.dragged() {
                if let Some((step, first)) = state.first {
                    state.chosen = Some(first.up_to(shown, there, step));
                }
                true
            } else {
                false
            };
            if is_taken || response.clicked() {
                ctx.memory_mut(|memory| {
                    memory.request_focus(id);
                    memory.breaks_writing |= is_pressed;
                });
                state.composing = None;
                state.touched = time;
            }
        }
        // What was chosen elsewhere is pasted where the middle button is pressed.
        let pasted = ctx.input(|input| {
            input.events.iter().find_map(|event| match event {
                Event::MiddleClickPaste { pos, text } => Some((*pos, text.clone())),
                _ => None,
            })
        });
        if let Some((pointer, new)) =
            pasted.filter(|_| ui.is_enabled() && response.contains_pointer())
        {
            let there = galley.cursor_from_pos(pointer - at);
            let mut writing = Writing {
                text: &mut *text,
                state: &mut state,
                chosen: Chosen::one(there),
                is_secret,
                has_lines,
            };
            writing.insert(&new);
            let chosen = writing.chosen;
            state.chosen = Some(chosen);
            state.touched = time;
            is_changed = true;
            galley = look.set(&ctx, text, room);
            ctx.memory_mut(|memory| {
                memory.request_focus(id);
                memory.breaks_writing = true;
            });
            ctx.request_repaint();
        }
        if response.hovered() {
            ctx.set_cursor_icon(CursorIcon::Text);
            ctx.output_mut(|output| output.mutable_text_under_cursor = true);
        }
        if is_changed {
            response.mark_changed();
        }

        let has_focus = ctx.memory(|memory| memory.has_focus(id));
        let chosen = state
            .chosen
            .map(|chosen| chosen.within(&galley))
            .filter(|_| has_focus);
        let is_moved = is_changed || chosen.is_some() && had.is_some() && chosen != had;
        if is_moved {
            state.touched = time;
        }
        if !has_lines {
            // The cursor is always seen.
            let x = chosen.map_or(0., |chosen| {
                galley.pos_from_cursor(chosen.at).left() - galley.rect.left()
            });
            let most = (galley.size().x - place.width()).max(0.);
            state.aside = state.aside.max(x - place.width()).min(x).clamp(0., most);
        }
        let at = origin(&galley, state.aside);
        if ui.is_rect_visible(whole) {
            let contents = frame.inner_margin.inside(whole.shrink(frame.stroke.width));
            if is_plain {
                let shape = crate::shape::RectShape::new(
                    whole,
                    frame.corner_radius,
                    frame.fill,
                    stroke,
                    crate::shape::StrokeKind::Inside,
                );
                ui.painter().add(shape);
            } else if frame != Frame::NONE {
                ui.painter().add(frame.paint(contents));
            }
            let painter = ui.painter_at(place.expand(1.));
            let is_composing = state.composing.is_some();
            let mut drawn = (*galley).clone();
            if let Some(chosen) = chosen.filter(|_| !is_composing) {
                chosen.paint(&mut drawn, &painter, at, &looks);
            }
            painter.galley(at, Arc::new(drawn), look.color);
            if let Some(hint) = hint {
                let start = origin(&hint, 0.);
                painter.galley(start, hint, looks.weak_text_color());
            }
            if let Some(chosen) = chosen {
                self::cursor(
                    ui,
                    &painter,
                    &galley,
                    &state,
                    chosen,
                    at,
                    look.line,
                    is_moved,
                    [id, id],
                );
                let rect = caret(&galley, chosen.at, look.line).translate(at.to_vec2());
                ctx.output_mut(|output| {
                    output.ime = Some(IMEOutput {
                        purpose: if is_secret {
                            IMEPurpose::Password
                        } else {
                            IMEPurpose::Normal
                        },
                        rect: place,
                        cursor_rect: rect,
                        should_interrupt_composition: false,
                    });
                });
            }
        }
        let is_held = ctx.input(|input| input.pointer.any_down());
        let choice = chosen.filter(|chosen| !chosen.is_empty());
        if choice != state.told && !is_held {
            state.told = choice;
            if let Some(choice) = choice.filter(|_| !is_secret) {
                let settled = OutputCommand::TextSelectionSettled(choice.text(text).to_owned());
                ctx.output_mut(|output| output.commands.push(settled));
            }
        }
        ctx.data_mut(|data| data.insert_temp(id, state));
        let said = match is_secret {
            true => "•".repeat(text.chars().count()),
            false => text.clone(),
        };
        response.widget_info(|| WidgetInfo {
            enabled: ui.is_enabled(),
            current_text_value: Some(said.clone()),
            ..WidgetInfo::new(Role::TextInput)
        });
        response
    }
}
/// The line that stands where somebody writes: a little higher than the letters.
fn caret(galley: &Galley, at: CCursor, line: f32) -> Rect {
    let mut rect = galley.pos_from_cursor(at);
    rect.max.y = rect.max.y.max(rect.min.y + line);
    rect.expand(1.5)
}
#[allow(clippy::too_many_arguments)]
fn cursor(
    ui: &Ui,
    painter: &crate::Painter,
    galley: &Galley,
    state: &TextEditState,
    chosen: Chosen,
    at: crate::Pos2,
    line: f32,
    is_moved: bool,
    _: [Id; 2],
) {
    let ctx = ui.ctx();
    let look = ui.visuals().text_cursor;
    let mut there = Some(chosen.at);
    if let Some(active) = &state.composing {
        // What is not written yet has a line below it, a stronger one below what is worked on.
        let [from, to] = chosen.sorted().map(|at| at.index);
        let active = active
            .clone()
            .map(|its| from + its.start..(from + its.end).min(to));
        let below = |range: Range<usize>, wide: f32| {
            let [from, to] = [range.start, range.end].map(CCursor::new);
            for rect in galley.between(from, to).into_iter().filter(|_| from != to) {
                let rect = rect.translate(at.to_vec2());
                let y = rect.bottom();
                painter.add(Shape::hline(rect.x_range(), y, (wide, look.stroke.color)));
            }
        };
        match active.clone().filter(|active| !active.is_empty()) {
            Some(active) => {
                below(from..active.start, 1.);
                below(active.clone(), 2.);
                below(active.end..to, 1.);
            }
            None => below(from..to, 1.),
        }
        there = active
            .filter(Range::is_empty)
            .map(|active| CCursor::new(active.start));
    }
    let rect = caret(galley, chosen.at, line).translate(at.to_vec2());
    if is_moved {
        ui.scroll_to_rect(rect, None);
    }
    let (time, is_active) = ctx.input(|input| (input.time, input.focused));
    let Some(there) = there.filter(|_| is_active) else {
        return;
    };
    let mut is_on = true;
    if look.blink {
        // Half a second on, and half a second off.
        let gone = (time - state.touched).rem_euclid(1.) as f32;
        is_on = gone < 0.5;
        ctx.request_repaint_after_secs(if is_on { 0.5 - gone } else { 1. - gone });
    }
    if is_on {
        let rect = caret(galley, there, line).translate(at.to_vec2());
        let x = rect.center().x;
        painter.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], look.stroke);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{PointerButton, RawInput};
    use crate::math::Pos2;

    struct Field {
        ctx: Context,
        text: String,
        time: f64,
        has_lines: bool,
    }
    impl Field {
        fn new(text: &str, has_lines: bool) -> Self {
            let its = Self {
                ctx: Context::default(),
                text: text.into(),
                time: 0.,
                has_lines,
            };
            its.ctx
                .memory_mut(|memory| memory.request_focus(Id::unique("field")));
            its
        }
        fn does(&mut self, events: Vec<Event>) -> crate::FullOutput {
            self.time += 0.1;
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(300., 200.))),
                time: Some(self.time),
                events,
                ..RawInput::default()
            };
            let (text, has_lines) = (&mut self.text, self.has_lines);
            self.ctx.run_ui(input, |ui| {
                ui.add(TextEdit::new(text, has_lines).id(Id::unique("field")));
            })
        }
        fn key(&mut self, key: Key, modifiers: Modifiers) {
            self.does(vec![Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers,
            }]);
        }
        fn at(&self) -> [usize; 2] {
            let state = TextEditState::load(&self.ctx, Id::unique("field")).unwrap();
            state.chosen.unwrap().sorted().map(|at| at.index)
        }
    }
    const COMMAND: Modifiers = Modifiers {
        ctrl: true,
        command: true,
        ..Modifiers::NONE
    };

    #[test]
    fn letters_are_written_where_the_cursor_is() {
        let mut its = Field::new("città", false);
        its.does(vec![Event::Text("!".into())]);
        assert_eq!((its.text.as_str(), its.at()), ("città!", [6, 6]));
        its.key(Key::ArrowLeft, Modifiers::NONE);
        its.key(Key::ArrowLeft, Modifiers::SHIFT);
        its.does(vec![Event::Text("è".into())]);
        assert_eq!((its.text.as_str(), its.at()), ("cittè!", [5, 5]));
        its.key(Key::Backspace, Modifiers::NONE);
        its.key(Key::Home, Modifiers::NONE);
        its.key(Key::Delete, Modifiers::NONE);
        assert_eq!((its.text.as_str(), its.at()), ("itt!", [0, 0]));
        its.does(vec![Event::Paste("a\nb".into())]);
        assert_eq!(its.text, "a bitt!", "one line stays one");
    }
    #[test]
    fn all_is_chosen_cut_and_undone() {
        let mut its = Field::new("one two", false);
        its.does(vec![]);
        its.key(Key::A, COMMAND);
        assert_eq!(its.at(), [0, 7]);
        let out = its.does(vec![Event::Cut]);
        assert!(out
            .platform_output
            .commands
            .contains(&OutputCommand::CopyText("one two".into())));
        assert_eq!(its.text, "");
        its.key(Key::Z, COMMAND);
        assert_eq!(its.text, "one two");
        its.key(Key::Y, COMMAND);
        assert_eq!(its.text, "");
    }
    #[test]
    fn lines_go_up_and_down() {
        let mut its = Field::new("abcdef\nx\nabcdef", true);
        its.does(vec![]);
        its.key(Key::ArrowLeft, Modifiers::NONE);
        its.key(Key::ArrowUp, Modifiers::NONE);
        assert_eq!(its.at(), [8, 8]);
        its.key(Key::ArrowUp, Modifiers::NONE);
        assert_eq!(its.at(), [5, 5], "as far to the right as before");
        its.key(Key::Enter, Modifiers::NONE);
        assert_eq!(its.text, "abcde\nf\nx\nabcdef");
    }
    #[test]
    fn what_is_composed_is_replaced_until_it_is_written() {
        let mut its = Field::new("a", false);
        its.does(vec![]);
        let preedit = |text: &str| {
            Event::Ime(ImeEvent::Preedit {
                text: text.into(),
                active_range_chars: None,
            })
        };
        its.does(vec![preedit("ni")]);
        its.does(vec![preedit("nih")]);
        assert_eq!((its.text.as_str(), its.at()), ("anih", [1, 4]));
        its.does(vec![Event::Ime(ImeEvent::Commit("你好".into()))]);
        assert_eq!((its.text.as_str(), its.at()), ("a你好", [3, 3]));
    }
    #[test]
    fn a_word_is_taken_by_two_clicks() {
        let mut its = Field::new("one two three", false);
        its.does(vec![]);
        let place = its.ctx.read_response(Id::unique("field")).unwrap().rect;
        let at = place.left_center() + vec2(8. + 40., 0.);
        for pressed in [true, false, true, false] {
            its.does(vec![Event::PointerButton {
                pos: at,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }
        let [from, to] = its.at();
        assert_eq!(&its.text[from..to], "two");
    }
}
