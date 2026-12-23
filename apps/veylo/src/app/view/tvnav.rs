//! Deterministic Up/Down travel for a remote, and the early seat for the Search field.
//!
//! Why this exists (HANDOFF 6B.6). egui steers arrows by a 90 degree cone from the centre
//! of the focused widget. A poster on the right of a shelf whose neighbour above is shorter
//! (or scrolled) has no poster inside that cone, but the header's right-hand orbs sit
//! straight above it, so Up jumped to the bar instead of the section above. On a
//! television Up and Down are therefore taken from egui for any focus that sits on the page:
//! the page notes every focus stop it lays out (see [`note`]), and a vertical press goes to
//! the nearest ROW above or below, then to the stop in that row closest to the same column.
//! Only from the top-most row does Up go on to the bar. Left and Right stay egui's.
use egui::{Context, Event, Id, Key, LayerId, RawInput, Rect, Response};

/// A control the remote can land on, as it was laid out last frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) struct Stop {
    pub id: Id,
    pub rect: Rect,
}
/// Stops being collected this frame, and the finished list of the frame before.
#[derive(Clone, Default)]
struct Book {
    last: Vec<Stop>,
    building: Vec<Stop>,
}
const BOOK: &str = "tv-stops";
/// The layer the scrolling page is drawn on: dialogs and the bar keep egui's own travel.
const PAGE: &str = "tv-page-layer";
/// The vertical presses taken from egui in `raw_input_hook` (`true` for Up), in order, and
/// the pass they were taken for (see [`Want`]).
const WANT: &str = "tv-vertical";
/// Presses taken for one pass. A pass that does not act on them (a sheet opened, the player
/// took the screen) must not have them acted on later, when they would move the focus
/// out of nowhere.
#[derive(Clone, Default)]
struct Want {
    pass: u64,
    presses: Vec<bool>,
}

/// Say which layer the page is drawn on. Called once per frame before the page is laid out.
pub(in crate::app) fn page_layer(ctx: &Context, layer: LayerId) {
    ctx.data_mut(|d| d.insert_temp(Id::unique(PAGE), layer));
}
/// A page control that took part in this frame's layout. Anything that goes through
/// `reveal`/`activate`, and the Search field, lands here.
pub(crate) fn note(resp: &Response) {
    if !crate::is_tv() || !resp.sense.is_focusable() || !resp.enabled() {
        return;
    }
    note_at(&resp.ctx, resp.id, resp.rect, resp.layer_id);
}
fn note_at(ctx: &Context, id: Id, rect: Rect, layer: LayerId) {
    if ctx.data(|d| d.get_temp::<LayerId>(Id::unique(PAGE))) != Some(layer) {
        return;
    }
    ctx.data_mut(|d| {
        let book = d.get_temp_mut_or_default::<Book>(Id::unique(BOOK));
        book.building.push(Stop { id, rect });
    });
}
/// The frame is laid out: what was collected becomes what the next key press is read against.
pub(in crate::app) fn close_frame(ctx: &Context) {
    ctx.data_mut(|d| {
        let book = d.get_temp_mut_or_default::<Book>(Id::unique(BOOK));
        book.last = std::mem::take(&mut book.building);
    });
}
fn last(ctx: &Context) -> Vec<Stop> {
    ctx.data(|d| d.get_temp::<Book>(Id::unique(BOOK)))
        .map(|b| b.last)
        .unwrap_or_default()
}
/// The page's focus stops as the last frame laid them out.
pub(in crate::app) fn stops(ctx: &Context) -> Vec<Stop> {
    last(ctx)
}
/// The stop a remote starts from on a page: the top row's left-most.
pub(in crate::app) fn first(stops: &[Stop]) -> Option<Id> {
    stops
        .iter()
        .min_by(|a, b| {
            (a.rect.top().round(), a.rect.left())
                .partial_cmp(&(b.rect.top().round(), b.rect.left()))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|s| s.id)
}
/// The stop under a point (where pointer mode was put away).
pub(in crate::app) fn at(stops: &[Stop], pos: egui::Pos2) -> Option<Id> {
    stops.iter().find(|s| s.rect.contains(pos)).map(|s| s.id)
}
/// Take plain Up/Down presses away from egui while the focus sits on a page stop, so egui
/// does not also travel; they are acted on by [`step`] in the same frame. Returns whether
/// one was taken. Runs in `raw_input_hook`, before egui reads the input.
pub(in crate::app) fn swallow(ctx: &Context, raw: &mut RawInput) -> bool {
    let Some(focused) = ctx.memory(|m| m.focused()) else {
        return false;
    };
    if !last(ctx).iter().any(|s| s.id == focused) {
        return false;
    }
    let mut presses = Vec::new();
    let mut taken = false;
    raw.events.retain(|e| match e {
        Event::Key {
            key: key @ (Key::ArrowUp | Key::ArrowDown),
            pressed,
            modifiers,
            ..
        } if modifiers.is_none() => {
            taken = true;
            // Every press counts: a remote's quick double press can land in one frame.
            if *pressed {
                presses.push(*key == Key::ArrowUp);
            }
            false
        }
        _ => true,
    });
    if !presses.is_empty() {
        let want = Want {
            pass: ctx.cumulative_pass_nr(),
            presses,
        };
        ctx.data_mut(|d| d.insert_temp(Id::unique(WANT), want));
        ctx.request_repaint();
    }
    taken
}
/// Act on a vertical press taken by [`swallow`]. `bar` is where Up goes from the top-most
/// row. Returns the stop that now has focus, if it moved.
pub(in crate::app) fn step(ctx: &Context, bar: Id) -> Option<Id> {
    let want = ctx.data_mut(|d| d.remove_temp::<Want>(Id::unique(WANT)))?;
    // Taken for an earlier pass that never acted on it: dropped, not replayed now.
    if want.pass != ctx.cumulative_pass_nr() {
        return None;
    }
    let focused = ctx.memory(|m| m.focused())?;
    if turn_page(ctx, focused, &want.presses) {
        return None;
    }
    let target = walk(&last(ctx), focused, &want.presses, bar)?;
    // A switch is entered on the word that is chosen, wherever it lies.
    let target = ctx.data(|d| d.get_temp(lands(target))).unwrap_or(target);
    ctx.memory_mut(|m| m.request_focus(target));
    ctx.request_repaint();
    Some(target)
}
fn lands(word: Id) -> Id {
    word.with("tv-lands")
}
/// Up and Down that reach `word`, one of a switch's, go to its `chosen` one instead.
pub(crate) fn land_on(ctx: &Context, word: Id, chosen: Id) {
    if crate::is_tv() {
        ctx.data_mut(|d| d.insert_temp(lands(word), chosen));
    }
}
/// Whether a reading box can still turn up and down.
#[derive(Clone, Copy)]
struct Pages {
    up: bool,
    down: bool,
}
/// Up and Down on a reading box turn its pages while it has more that way.
fn turn_page(ctx: &Context, focused: Id, presses: &[bool]) -> bool {
    let (Some(pages), Some(&up)) = (ctx.data(|d| d.get_temp::<Pages>(focused)), presses.first())
    else {
        return false;
    };
    let turns = if up { pages.up } else { pages.down };
    if turns {
        ctx.data_mut(|d| d.insert_temp(focused, if up { 1.0_f32 } else { -1. }));
        ctx.request_repaint();
    }
    turns
}
/// A long text in a scroller of its own, up to `height` tall. A television has no other control
/// in it to scroll to, so there the box is one: Up and Down turn its pages, then go on.
pub(in crate::app) fn reading_box(
    ui: &mut egui::Ui,
    name: &str,
    height: f32,
    add: impl FnOnce(&mut egui::Ui),
) {
    let id = Id::unique(name);
    let turn = ui.data_mut(|d| d.remove_temp::<f32>(id)).unwrap_or(0.);
    let area = egui::ScrollArea::vertical();
    let area = if crate::is_tv() {
        crate::glass::scroller(ui, area)
    } else {
        area
    };
    let out = area.id_salt(id).max_height(height).show(ui, |ui| {
        if turn != 0. {
            ui.scroll_with_delta(egui::vec2(0., turn * height * 0.85));
        }
        add(ui);
    });
    if !crate::is_tv() {
        return;
    }
    let resp = ui.interact(out.inner_rect, id, egui::Sense::focusable_noninteractive());
    note(&resp);
    let y = out.state.clamped_offset().y;
    let pages = Pages {
        up: y > 1.,
        down: y + out.inner_rect.height() < out.content_size.y - 1.,
    };
    ui.data_mut(|d| d.insert_temp(id, pages));
    if resp.has_focus() {
        crate::glass::ring(ui.painter(), out.inner_rect.expand(6.), 10.);
    }
}
/// Where `presses` (true for Up) lead from `from`, one row each. Up from the top-most row
/// goes to `bar` and ends the walk there (the bar is egui's); Down from the last row stays.
/// `None` when the focus does not move.
fn walk(stops: &[Stop], from: Id, presses: &[bool], bar: Id) -> Option<Id> {
    let mut at = from;
    for &up in presses {
        match neighbour(stops, at, up) {
            Some(next) => at = next,
            None if up => {
                at = bar;
                break;
            }
            None => {}
        }
    }
    (at != from).then_some(at)
}
/// The stop a vertical press from `from` lands on: the nearest row above (or below), and in
/// it the stop closest to `from`'s column. `None` when nothing lies in that direction.
pub(in crate::app) fn neighbour(stops: &[Stop], from: Id, up: bool) -> Option<Id> {
    let cur = stops.iter().find(|s| s.id == from)?.rect;
    // Beside the focus, not above or below it: the same row, whatever its height.
    let slack = (cur.height() * 0.5).max(8.);
    let ahead = |r: &Rect| {
        if up {
            r.center().y < cur.center().y - slack
        } else {
            r.center().y > cur.center().y + slack
        }
    };
    let near = stops
        .iter()
        .filter(|s| s.id != from && ahead(&s.rect))
        .min_by(|a, b| {
            let (da, db) = (
                (a.rect.center().y - cur.center().y).abs(),
                (b.rect.center().y - cur.center().y).abs(),
            );
            da.total_cmp(&db)
        })?;
    // Everything level with the nearest stop is one row.
    let level = (near.rect.height() * 0.5).max(8.);
    // A wide control (the Search field) is read from its left end, so Down finds the first
    // control under it rather than whichever happens to sit under its middle.
    let column = cur.center().x.min(cur.left() + 16.);
    stops
        .iter()
        .filter(|s| {
            s.id != from
                && ahead(&s.rect)
                && (s.rect.center().y - near.rect.center().y).abs() <= level
        })
        .min_by(|a, b| {
            let gap = |r: &Rect| (r.left() - column).max(column - r.right()).max(0.);
            gap(&a.rect)
                .total_cmp(&gap(&b.rect))
                .then(a.rect.left().total_cmp(&b.rect.left()))
        })
        .map(|s| s.id)
}
/// Give `id` the keyboard focus before its widget is shown this frame, so text that arrives
/// in the very frame the field is opened (or the app is launched into Search) is typed into
/// it. Requesting focus after `show` is a frame too late: egui reads the keys while the
/// field is still unfocused and drops them. `pending` is cleared once claimed; returns
/// whether it was, so the caller can seat the focus again after the widget is shown when a
/// pointer press in the same frame took it away (see `search_view`).
pub(in crate::app) fn claim_focus(ctx: &Context, id: Id, pending: &mut bool) -> bool {
    let claim = std::mem::take(pending);
    if claim {
        ctx.memory_mut(|m| m.request_focus(id));
    }
    claim
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{pos2, vec2, Modifiers, TextEdit};

    fn stop(n: u32, x: f32, y: f32, w: f32, h: f32) -> Stop {
        Stop {
            id: Id::unique(n),
            rect: Rect::from_min_size(pos2(x, y), vec2(w, h)),
        }
    }
    /// Two shelves: the upper one is short (three posters), the lower one runs on to the right.
    fn shelves() -> Vec<Stop> {
        let mut v = vec![];
        for i in 0..3 {
            v.push(stop(10 + i, 40. + i as f32 * 172., 200., 156., 234.));
        }
        for i in 0..8 {
            v.push(stop(20 + i, 40. + i as f32 * 172., 520., 156., 234.));
        }
        v
    }
    #[test]
    fn up_from_a_right_hand_poster_stays_on_the_shelf_above() {
        let s = shelves();
        // Poster 27 sits at x 1244; the shelf above ends near x 540, far outside egui's cone,
        // and nothing on the page is taller than the bar: the section above still wins.
        assert_eq!(
            neighbour(&s, Id::unique(27u32), true),
            Some(Id::unique(12u32))
        );
        assert_eq!(
            neighbour(&s, Id::unique(21u32), true),
            Some(Id::unique(11u32))
        );
    }
    #[test]
    fn up_from_the_top_row_has_nowhere_but_the_bar() {
        let s = shelves();
        assert_eq!(neighbour(&s, Id::unique(11u32), true), None);
        let ctx = Context::default();
        page_layer(&ctx, LayerId::background());
        for st in &s {
            note_at(&ctx, st.id, st.rect, LayerId::background());
        }
        close_frame(&ctx);
        let pass = ctx.cumulative_pass_nr();
        ctx.data_mut(|d| {
            d.insert_temp(
                Id::unique(WANT),
                Want {
                    pass,
                    presses: vec![true],
                },
            )
        });
        ctx.memory_mut(|m| m.request_focus(Id::unique(11u32)));
        let bar = Id::unique(("navigation", "Home"));
        assert_eq!(step(&ctx, bar), Some(bar));
        assert_eq!(ctx.memory(|m| m.focused()), Some(bar));
    }
    #[test]
    fn down_takes_the_next_row_not_a_neighbour_in_the_same_row() {
        let s = shelves();
        assert_eq!(
            neighbour(&s, Id::unique(11u32), false),
            Some(Id::unique(21u32))
        );
        assert_eq!(
            neighbour(&s, Id::unique(12u32), false),
            Some(Id::unique(22u32))
        );
        assert_eq!(neighbour(&s, Id::unique(27u32), false), None);
    }
    #[test]
    fn down_from_the_search_field_lands_on_the_first_control_below() {
        // A wide field, then a row of filters, then results.
        let mut s = vec![stop(1, 40., 120., 900., 56.)];
        for i in 0..4 {
            s.push(stop(30 + i, 40. + i as f32 * 110., 200., 100., 40.));
        }
        s.push(stop(50, 40., 300., 156., 234.));
        assert_eq!(
            neighbour(&s, Id::unique(1u32), false),
            Some(Id::unique(30u32))
        );
        // And Up from a filter returns to the field.
        assert_eq!(
            neighbour(&s, Id::unique(31u32), true),
            Some(Id::unique(1u32))
        );
    }
    /// Regression: only the last of several presses in one frame was kept, so a quick double
    /// Down moved one row.
    #[test]
    fn every_press_in_a_frame_moves_a_row() {
        // Three shelves.
        let mut s = shelves();
        for i in 0..3 {
            s.push(stop(40 + i, 40. + i as f32 * 172., 840., 156., 234.));
        }
        let bar = Id::unique("bar");
        assert_eq!(
            walk(&s, Id::unique(11u32), &[false, false], bar),
            Some(Id::unique(41u32))
        );
        assert_eq!(
            walk(&s, Id::unique(41u32), &[true, true], bar),
            Some(Id::unique(11u32))
        );
        // Up past the top row ends on the bar; Down past the last row stays put.
        assert_eq!(
            walk(&s, Id::unique(21u32), &[true, true, true], bar),
            Some(bar)
        );
        assert_eq!(walk(&s, Id::unique(41u32), &[false], bar), None);
        assert_eq!(
            walk(&s, Id::unique(21u32), &[false, false, false], bar),
            Some(Id::unique(41u32))
        );
        // Down then Up is back where it began: no move.
        assert_eq!(walk(&s, Id::unique(21u32), &[false, true], bar), None);
    }
    /// Regression: only the first page of the licences could be read with a remote.
    #[test]
    fn up_and_down_turn_a_reading_box_and_go_on_past_its_ends() {
        crate::TEST_TV.set(true);
        let ctx = Context::default();
        let layer = LayerId::background();
        let below = Id::unique("below");
        let offset = std::cell::Cell::new(0.);
        // One frame, with the vertical presses `swallow` took for it.
        let frame = |presses: &[bool]| {
            let _ = crate::run_headless(&ctx, RawInput::default(), |ui| {
                let ctx = &ui.ctx().clone();
                page_layer(ctx, layer);
                if !presses.is_empty() {
                    let want = Want {
                        pass: ctx.cumulative_pass_nr(),
                        presses: presses.to_vec(),
                    };
                    ctx.data_mut(|d| d.insert_temp(Id::unique(WANT), want));
                    step(ctx, Id::unique("bar"));
                }
                egui::CentralPanel::default().show(ui, |ui| {
                    reading_box(ui, "box", 200., |ui| {
                        offset.set(ui.clip_rect().top() - ui.min_rect().top());
                        ui.allocate_space(vec2(100., 500.));
                    });
                    let r = Rect::from_min_size(pos2(10., 400.), vec2(80., 30.));
                    note(&ui.interact(r, below, egui::Sense::click()));
                });
                close_frame(ctx);
            });
        };
        frame(&[]);
        ctx.memory_mut(|m| m.request_focus(Id::unique("box")));
        let press = |up: bool| {
            frame(&[up]);
            // The turn glides.
            for _ in 0..60 {
                frame(&[]);
            }
            (offset.get(), ctx.memory(|m| m.focused()))
        };
        let on_box = Some(Id::unique("box"));
        let (one, at) = press(false);
        assert!(one > 100. && at == on_box, "{one}");
        let (two, at) = press(false);
        assert!(two > one && at == on_box, "{two}");
        assert_eq!(press(false), (two, Some(below)));
        ctx.memory_mut(|m| m.request_focus(Id::unique("box")));
        assert!(press(true).0 < two);
        crate::TEST_TV.set(false);
    }
    /// Regression: a press taken in a frame that never acted on it (the player opened, a
    /// sheet took the keys) was replayed whenever the page next stepped.
    #[test]
    fn a_press_left_from_an_earlier_frame_is_dropped() {
        let ctx = Context::default();
        let layer = LayerId::background();
        let s = shelves();
        // One frame of the page: its stops are real focusable widgets, noted for the remote.
        let page = |ctx: &Context, act: bool| {
            let mut moved = None;
            let _ = crate::run_headless(ctx, RawInput::default(), |ui| {
                let ctx = &ui.ctx().clone();
                page_layer(ctx, layer);
                egui::CentralPanel::default().show(ui, |ui| {
                    for st in &s {
                        let _ = ui.interact(st.rect, st.id, egui::Sense::click());
                        note_at(ctx, st.id, st.rect, layer);
                    }
                });
                if act {
                    moved = step(ctx, Id::unique("bar"));
                }
                close_frame(ctx);
            });
            moved
        };
        page(&ctx, true);
        ctx.memory_mut(|m| m.request_focus(Id::unique(11u32)));
        page(&ctx, true);
        let mut raw = RawInput {
            events: vec![arrow(Key::ArrowDown, Modifiers::NONE)],
            ..Default::default()
        };
        assert!(swallow(&ctx, &mut raw), "taken before the frame");
        // That frame does not step (a sheet is open, or the player took the screen)...
        assert_eq!(page(&ctx, false), None);
        // ...so the next one, with no press of its own, must not move.
        assert_eq!(page(&ctx, true), None);
        assert_eq!(ctx.memory(|m| m.focused()), Some(Id::unique(11u32)));
        // A press taken for the frame that steps still moves.
        let mut raw = RawInput {
            events: vec![arrow(Key::ArrowDown, Modifiers::NONE)],
            ..Default::default()
        };
        assert!(swallow(&ctx, &mut raw));
        assert_eq!(page(&ctx, true), Some(Id::unique(21u32)));
    }
    fn arrow(key: Key, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }
    #[test]
    fn vertical_arrows_are_taken_only_from_a_page_stop() {
        let ctx = Context::default();
        let layer = LayerId::background();
        page_layer(&ctx, layer);
        note_at(
            &ctx,
            Id::unique("poster"),
            Rect::from_min_size(pos2(0., 0.), vec2(10., 10.)),
            layer,
        );
        close_frame(&ctx);
        let mut raw = RawInput {
            events: vec![
                arrow(Key::ArrowDown, Modifiers::NONE),
                arrow(Key::ArrowLeft, Modifiers::NONE),
            ],
            ..Default::default()
        };
        // Nothing focused: egui keeps both.
        assert!(!swallow(&ctx, &mut raw));
        assert_eq!(raw.events.len(), 2);
        ctx.memory_mut(|m| m.request_focus(Id::unique("poster")));
        assert!(swallow(&ctx, &mut raw));
        assert_eq!(raw.events.len(), 1, "Left stays egui's");
        let mut shifted = RawInput {
            events: vec![arrow(Key::ArrowUp, Modifiers::SHIFT)],
            ..Default::default()
        };
        assert!(!swallow(&ctx, &mut shifted));
        // A stop drawn on another layer (a dialog) is not a page stop.
        let other = LayerId::new(egui::Order::Foreground, Id::unique("dialog"));
        note_at(&ctx, Id::unique("dialog-button"), Rect::ZERO, other);
        close_frame(&ctx);
        assert!(last(&ctx).is_empty());
    }
    /// One frame of a one-line field fed `events`, seated the given way.
    fn frame(
        ctx: &Context,
        text: &mut String,
        pending: &mut bool,
        early: bool,
        events: Vec<Event>,
    ) {
        let id = Id::unique("field");
        let _ = crate::run_headless(
            ctx,
            RawInput {
                events,
                ..Default::default()
            },
            |ui| {
                let ctx = &ui.ctx().clone();
                egui::CentralPanel::default().show(ui, |ui| {
                    if early {
                        claim_focus(ctx, id, pending);
                    }
                    let resp = ui.add(TextEdit::singleline(text).id(id));
                    if !early && std::mem::take(pending) {
                        resp.request_focus();
                    }
                });
            },
        );
    }
    #[test]
    fn letters_typed_in_the_frame_search_opens_are_kept() {
        let (mut early, mut late) = (String::new(), String::new());
        let (mut a, mut b) = (true, true);
        let (ca, cb) = (Context::default(), Context::default());
        // Warm up both contexts so the field exists, then open it and type in the same frame.
        frame(&ca, &mut early, &mut false, true, vec![]);
        frame(&cb, &mut late, &mut false, false, vec![]);
        frame(
            &ca,
            &mut early,
            &mut a,
            true,
            vec![Event::Text("ab".into())],
        );
        frame(
            &cb,
            &mut late,
            &mut b,
            false,
            vec![Event::Text("ab".into())],
        );
        assert_eq!(
            early, "ab",
            "claiming focus first keeps the opening letters"
        );
        assert_eq!(late, "", "the old order dropped them");
    }
    /// Regression: a click on the bar's Search orb arrives as a press and a release in one
    /// frame, and the bar is laid out before the page, so the field is claimed in the frame
    /// that carries the press. egui then took the focus away (the press was not on the field)
    /// and typing went nowhere until the field itself was clicked.
    #[test]
    fn a_click_that_opens_the_field_does_not_take_its_focus_away() {
        let id = Id::unique("field");
        let orb = Rect::from_min_size(pos2(600., 10.), vec2(40., 40.));
        let run = |ctx: &Context, text: &mut String, pending: &mut bool, events: Vec<Event>| {
            let _ = crate::run_headless(
                ctx,
                RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    let ctx = &ui.ctx().clone();
                    egui::CentralPanel::default().show(ui, |ui| {
                        // The orb, laid out first: clicking it opens the field in this same frame.
                        if ui
                            .interact(orb, Id::unique("orb"), egui::Sense::click())
                            .clicked()
                        {
                            *pending = true;
                        }
                        let claimed = claim_focus(ctx, id, pending);
                        let resp = ui.add(TextEdit::singleline(text).id(id));
                        if claimed && !resp.has_focus() {
                            resp.request_focus();
                        }
                    });
                },
            );
        };
        let ctx = Context::default();
        let (mut text, mut pending) = (String::new(), false);
        run(&ctx, &mut text, &mut pending, vec![]);
        let at = orb.center();
        let button = |pressed| Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        run(&ctx, &mut text, &mut pending, vec![Event::PointerMoved(at)]);
        run(
            &ctx,
            &mut text,
            &mut pending,
            vec![button(true), button(false)],
        );
        assert_eq!(
            ctx.memory(|m| m.focused()),
            Some(id),
            "the field keeps the caret"
        );
        run(
            &ctx,
            &mut text,
            &mut pending,
            vec![Event::Text("blade".into())],
        );
        assert_eq!(text, "blade");
    }
    /// Click near the left end of whatever `draw` lays out first, and return the labels of
    /// the controls egui reported as clicked (what a screen reader would be told).
    fn clicked_labels(draw: &dyn Fn(&mut egui::Ui)) -> Vec<String> {
        let ctx = Context::default();
        super::super::setup(&ctx);
        let origin = std::cell::Cell::new(egui::Pos2::ZERO);
        let run = |events: Vec<Event>| {
            crate::run_headless(
                &ctx,
                RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        origin.set(ui.next_widget_position());
                        draw(ui);
                    });
                },
            )
        };
        run(vec![]);
        let at = origin.get() + vec2(24., 20.);
        let press = |pressed| Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        run(vec![Event::PointerMoved(at)]);
        let down = run(vec![press(true)]);
        let up = run(vec![press(false)]);
        down.platform_output
            .events
            .iter()
            .chain(up.platform_output.events.iter())
            .filter_map(|o| match o {
                egui::output::OutputEvent::Clicked(i) => i.label.clone(),
                _ => None,
            })
            .collect()
    }
    #[test]
    fn custom_controls_report_widget_info() {
        use crate::app::view::MIST;
        use crate::glass::{orb, pill, segmented, Orb, Pill};
        assert_eq!(
            clicked_labels(&|ui| drop(pill(ui, MIST, Pill::new("Play now")))),
            ["Play now"]
        );
        let close = |ui: &mut egui::Ui| {
            drop(orb(
                ui,
                MIST,
                &crate::icons::CLOSE,
                "Close sheet",
                Orb::default(),
            ))
        };
        assert_eq!(clicked_labels(&close), ["Close sheet"]);
        // The second word of a segmented switch is a radio button of its own.
        let seg = |ui: &mut egui::Ui| {
            let _ = segmented(ui, "tv", &["Title", "Vibe"], 1, false);
        };
        assert_eq!(clicked_labels(&seg), ["Title"]);
    }
}
