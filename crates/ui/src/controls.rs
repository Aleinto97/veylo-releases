//! What there is on the screen that somebody can point at or press, and what it is that they mean.
//!
//! What a frame knows of the pointer it finds out by the controls of the one before: a press is asked about while its
//! screen is still being made.

use crate::input::Key;
use crate::math::{Pos2, Rect};
use crate::memory::Pressed;
use crate::names::{Id, LayerId};
use crate::quick::{Map, Set};
use crate::state::{InputState, PointerEvent};

/// What a control wants to know of.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Sense(u8);
impl Sense {
    pub const CLICK: Self = Self(1);
    const DRAG: Self = Self(2);
    const FOCUSABLE: Self = Self(4);

    /// Nothing but whether the pointer is over it.
    pub fn hover() -> Self {
        Self(0)
    }
    pub fn click() -> Self {
        Self::CLICK | Self::FOCUSABLE
    }
    pub fn drag() -> Self {
        Self::DRAG | Self::FOCUSABLE
    }
    pub fn click_and_drag() -> Self {
        Self::CLICK | Self::DRAG | Self::FOCUSABLE
    }
    pub fn focusable_noninteractive() -> Self {
        Self::FOCUSABLE
    }
    fn has(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }
    pub fn senses_click(self) -> bool {
        self.has(Self::CLICK)
    }
    pub fn senses_drag(self) -> bool {
        self.has(Self::DRAG)
    }
    pub fn is_focusable(self) -> bool {
        self.has(Self::FOCUSABLE)
    }
    pub fn interactive(self) -> bool {
        self.has(Self::CLICK | Self::DRAG)
    }
    pub(crate) fn without_focus(self) -> Self {
        Self(self.0 & !Self::FOCUSABLE.0)
    }
}
impl std::ops::BitOr for Sense {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// One control.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Control {
    pub id: Id,
    pub layer: LayerId,
    pub rect: Rect,
    /// The part of it that is seen, and can be pressed.
    pub seen: Rect,
    pub sense: Sense,
    pub enabled: bool,
}
impl Control {
    #[cfg(test)]
    pub fn new(id: Id, layer: LayerId, rect: Rect, sense: Sense) -> Self {
        Self {
            id,
            layer,
            rect,
            seen: rect,
            sense,
            enabled: true,
        }
    }
}
/// All of a frame, in the order in which they came: what comes later lies over it.
#[derive(Default)]
pub(crate) struct Controls {
    all: Vec<Control>,
    by_id: Map<Id, usize>,
    /// Where the focus finds one that is not where it can be pressed.
    boxes: Map<Id, Rect>,
}
impl Controls {
    pub fn clear(&mut self) {
        self.all.clear();
        self.by_id.clear();
        self.boxes.clear();
    }
    /// The same one again only tells better how large it is.
    pub fn add(&mut self, its: Control) {
        match self.by_id.get(&its.id) {
            Some(at) => {
                let known = &mut self.all[*at];
                known.rect = its.rect;
                known.seen = its.seen;
                known.sense = known.sense | its.sense;
                known.enabled |= its.enabled;
            }
            None => {
                self.by_id.insert(its.id, self.all.len());
                self.all.push(its);
            }
        }
    }
    pub fn get(&self, id: Id) -> Option<&Control> {
        self.by_id.get(&id).map(|at| &self.all[*at])
    }
    pub fn set_box(&mut self, id: Id, rect: Rect) {
        self.boxes.insert(id, rect);
    }
    /// Where the focus finds it. None for what cannot be pressed and has no box either.
    pub fn box_of(&self, id: Id) -> Option<Rect> {
        let its = self.get(id).filter(|its| its.sense != Sense::hover());
        self.boxes.get(&id).copied().or(its.map(|its| its.rect))
    }
    pub fn focusable(&self) -> impl Iterator<Item = Id> + '_ {
        let can = |its: &&Control| its.enabled && its.sense.is_focusable();
        self.all.iter().filter(can).map(|its| its.id)
    }
}

/// What lies under the pointer, or near it.
#[derive(Default)]
pub(crate) struct Hits {
    /// From the lowest to the highest.
    near: Vec<Control>,
    at: Set<Id>,
    click: Option<Control>,
    drag: Option<Control>,
}
impl Hits {
    /// `order`: the layers that take the pointer, from the lowest to the highest. What is a little beside a button is
    /// on the button, unless something else is there.
    pub fn find(controls: &Controls, order: &[LayerId], pos: Pos2) -> Self {
        /// So far beside it, in points.
        const NEAR: f32 = 5.;
        let far = |its: &Control| its.seen.distance_to_pos(pos);
        let is_near =
            |its: &&Control| !its.seen.is_negative() && !its.rect.any_nan() && far(its) <= NEAR;
        let place = |its: &Control| order.iter().position(|layer| *layer == its.layer);
        let all = controls.all.iter().filter(is_near);
        let mut near: Vec<_> = all.filter_map(|its| Some((place(its)?, *its))).collect();
        near.sort_by_key(|(place, _)| *place);

        // A layer covers what lies below it where something of it is all around the pointer; and a control that lies
        // behind another one as a whole is not there.
        let covers = |its: &Control| its.seen.shrink(NEAR).contains(pos);
        let lowest = near
            .iter()
            .rfind(|(_, its)| covers(its))
            .map_or(0, |(place, _)| *place);
        near.retain(|(place, _)| *place >= lowest);
        let mut near: Vec<_> = near.into_iter().map(|(_, its)| its).collect();
        let is_behind = |i: usize, its: &Control| {
            let over =
                |other: &Control| other.layer != its.layer && other.seen.contains_rect(its.seen);
            near[i + 1..].iter().any(over)
        };
        let behind: Vec<_> = near
            .iter()
            .enumerate()
            .map(|(i, its)| is_behind(i, its))
            .collect();
        let mut behind = behind.into_iter();
        near.retain(|_| !behind.next().unwrap_or(false));

        let nearest = |most: f32, wants: &dyn Fn(Sense) -> bool| {
            let able = near
                .iter()
                .filter(|its| its.enabled && wants(its.sense) && far(its) <= most);
            // (Of two as near, the one that lies over the other.)
            able.min_by(|a, b| far(a).total_cmp(&far(b)).then(std::cmp::Ordering::Greater))
                .copied()
        };
        let click = nearest(0., &Sense::senses_click);
        let drag = nearest(0., &Sense::senses_drag);
        let (click, drag) = match (click, drag) {
            (None, None) => {
                let its = nearest(NEAR, &Sense::interactive);
                (
                    its.filter(|its| its.sense.senses_click()),
                    its.filter(|its| its.sense.senses_drag()),
                )
            }
            (Some(click), None) => (Some(click), None),
            (None, Some(drag)) => {
                // Something that scrolls, and maybe a small button in it.
                let is_inside = |its: &Control| drag.seen.contains_rect(its.seen);
                match nearest(NEAR, &Sense::senses_click) {
                    Some(its) if !is_inside(&its) => (None, Some(drag)),
                    Some(its) if its.sense.senses_drag() => (Some(its), Some(its)),
                    Some(its) => (Some(its), Some(drag)),
                    None => {
                        let others = near
                            .iter()
                            .filter(|its| its.enabled && its.sense.senses_drag());
                        let others = others.filter(|its| its.id != drag.id && is_inside(its));
                        let other = others.min_by(|a, b| {
                            far(a).total_cmp(&far(b)).then(std::cmp::Ordering::Greater)
                        });
                        (None, Some(other.copied().unwrap_or(drag)))
                    }
                }
            }
            (Some(click), Some(drag)) => {
                let place = |id: Id| near.iter().position(|its| its.id == id);
                if place(drag.id) < place(click.id) {
                    let drags = if click.sense.senses_drag() {
                        click
                    } else {
                        drag
                    };
                    (Some(click), Some(drags))
                } else {
                    (
                        Some(drag).filter(|its| its.sense.senses_click()),
                        Some(drag),
                    )
                }
            }
        };
        let at = near.iter().filter(|its| its.seen.contains(pos));
        Self {
            at: at.map(|its| its.id).collect(),
            click,
            drag,
            near,
        }
    }
}
/// What the pointer does, and to which control.
#[derive(Clone, Default)]
pub(crate) struct Doing {
    pub clicked: Option<Id>,
    /// By a finger that was held.
    pub long_touched: Option<Id>,
    pub drag_started: Option<Id>,
    pub dragged: Option<Id>,
    pub drag_stopped: Option<Id>,
    pub hovered: Set<Id>,
    /// Those that are under it, whatever else is.
    pub under: Set<Id>,
}
impl Doing {
    pub fn next(
        &self,
        controls: &Controls,
        hits: &Hits,
        input: &InputState,
        pressed: &mut Pressed,
    ) -> Self {
        let there = |id: Option<Id>| id.and_then(|id| controls.get(id));
        let pointer = &input.pointer;
        pressed.click = there(pressed.click).map(|its| its.id);
        let mut now = Self {
            dragged: self.dragged,
            ..Self::default()
        };
        if input.key_pressed(Key::Escape) {
            (now.dragged, pressed.drag) = (None, None);
        }
        if input.is_long_touch() && pressed.click.is_some() {
            now.clicked = pressed.click;
            now.long_touched = pressed.click;
            now.dragged = None;
            *pressed = Pressed::default();
        }
        for event in &pointer.events {
            match event {
                PointerEvent::Moved => {}
                PointerEvent::Pressed(_) => {
                    pressed.click = pressed.click.or(hits.click.map(|its| its.id));
                    pressed.drag = pressed.drag.or(hits.drag.map(|its| its.id));
                }
                PointerEvent::Released(_, click) => {
                    if click.is_some() {
                        now.clicked = pressed.click.or(now.clicked);
                    }
                    now.dragged = None;
                    *pressed = Pressed::default();
                }
            }
        }
        if let Some(its) = there(pressed.drag).filter(|its| now.dragged.is_none() && its.enabled) {
            // What can be clicked too is dragged only once it is no click any more.
            let is_on_it =
                hits.at.contains(&its.id) || hits.click.is_some_and(|hit| hit.id == its.id);
            let may_be_click =
                its.sense.senses_click() && is_on_it && !pointer.is_decidedly_dragging();
            if its.sense.senses_drag() && !may_be_click {
                now.dragged = Some(its.id);
            }
        }
        if !pointer.could_be_click() {
            pressed.click = None;
        }
        if !pointer.any_down() || pointer.latest_pos().is_none() {
            *pressed = Pressed::default();
        }
        if now.dragged != self.dragged {
            now.drag_stopped = self.dragged;
            now.drag_started = now.dragged;
        }
        let hit = [hits.click, hits.drag].into_iter().flatten();
        now.under = hits
            .at
            .iter()
            .copied()
            .chain(hit.clone().map(|its| its.id))
            .collect();
        let busy: Set<_> = [now.clicked, now.dragged, now.long_touched]
            .into_iter()
            .flatten()
            .collect();
        now.hovered = if busy.is_empty() {
            // What is pressed by a press here, and what lies over it and only shows something.
            let place = |id: Id| hits.near.iter().position(|its| its.id == id).unwrap_or(0);
            let top = hit.clone().map(|its| place(its.id)).max().unwrap_or(0);
            let shows = hits.near.iter().enumerate().skip(top);
            let shows = shows.filter(|(_, its)| {
                let is_quiet = !(its.enabled && its.sense.interactive());
                is_quiet && hits.at.contains(&its.id)
            });
            hit.map(|its| its.id)
                .chain(shows.map(|(_, its)| its.id))
                .collect()
        } else {
            busy
        };
        now
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::{pos2, vec2};
    use crate::names::Order;

    fn control(name: &str, order: Order, at: [f32; 4], sense: Sense) -> Control {
        let rect = Rect::from_min_size(pos2(at[0], at[1]), vec2(at[2], at[3]));
        Control::new(
            Id::unique(name),
            LayerId::new(order, Id::unique(order)),
            rect,
            sense,
        )
    }
    fn find(all: &[Control], at: Pos2) -> [Option<Id>; 2] {
        let mut controls = Controls::default();
        all.iter().for_each(|its| controls.add(*its));
        let order = [Order::Background, Order::Foreground]
            .map(|order| LayerId::new(order, Id::unique(order)));
        let hits = Hits::find(&controls, &order, at);
        [hits.click, hits.drag].map(|its| its.map(|its| its.id))
    }

    #[test]
    fn what_lies_on_top_is_meant() {
        let page = control(
            "page",
            Order::Background,
            [0., 0., 200., 200.],
            Sense::drag(),
        );
        let button = control(
            "button",
            Order::Background,
            [50., 50., 40., 20.],
            Sense::click(),
        );
        let other = control(
            "other",
            Order::Background,
            [92., 50., 40., 20.],
            Sense::click(),
        );
        let cover = control(
            "cover",
            Order::Foreground,
            [0., 0., 100., 100.],
            Sense::hover(),
        );
        let [page_id, button_id, other_id] = [page, button, other].map(|its| Some(its.id));
        let all = [page, button, other];
        assert_eq!(find(&all, pos2(60., 60.)), [button_id, page_id]);
        assert_eq!(
            find(&all, pos2(48., 60.)),
            [button_id, page_id],
            "a little beside it"
        );
        assert_eq!(
            find(&all, pos2(91.5, 60.)),
            [other_id, page_id],
            "the nearer one"
        );
        assert_eq!(find(&all, pos2(20., 150.)), [None, page_id]);
        assert_eq!(
            find(&[page, button, other, cover], pos2(60., 60.)),
            [None, None]
        );
        assert_eq!(
            find(&[page, button, other, cover], pos2(120., 60.)),
            [other_id, page_id]
        );
    }
    #[test]
    fn a_disabled_one_is_there_but_does_nothing() {
        let button = control(
            "button",
            Order::Background,
            [50., 50., 40., 20.],
            Sense::click(),
        );
        let off = Control {
            enabled: false,
            ..button
        };
        assert_eq!(find(&[off], pos2(60., 60.)), [None, None]);
    }
}
