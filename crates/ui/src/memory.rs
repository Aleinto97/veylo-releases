//! What is kept from frame to frame: who has the focus, what is pressed, where the areas are, and whatever somebody
//! puts there for later.

use std::any::{Any, TypeId};

use crate::controls::Controls;
use crate::input::{Event, EventFilter, Key, Modifiers};
use crate::math::{vec2, Pos2, Rangef, Rect, Vec2};
use crate::names::{Id, LayerId};
use crate::quick::{Map, Set};
use crate::state::InputOptions;
use crate::style::Style;

/// Things of any kind by a name.
#[derive(Default)]
pub struct IdTypeMap(Map<(Id, TypeId), Box<dyn Any + Send + Sync>>);
impl IdTypeMap {
    pub fn insert_temp<T: Any + Send + Sync>(&mut self, id: Id, its: T) {
        self.0.insert((id, TypeId::of::<T>()), Box::new(its));
    }
    pub fn get_temp<T: Any + Clone>(&self, id: Id) -> Option<T> {
        self.0
            .get(&(id, TypeId::of::<T>()))?
            .downcast_ref::<T>()
            .cloned()
    }
    pub fn get_temp_mut_or_insert_with<T: Any + Send + Sync>(
        &mut self,
        id: Id,
        new: impl FnOnce() -> T,
    ) -> &mut T {
        let its = self
            .0
            .entry((id, TypeId::of::<T>()))
            .or_insert_with(|| Box::new(new()));
        its.downcast_mut().expect("it lies under its own kind")
    }
    pub fn get_temp_mut_or_default<T: Any + Send + Sync + Default>(&mut self, id: Id) -> &mut T {
        self.get_temp_mut_or_insert_with(id, T::default)
    }
    pub fn remove<T: Any>(&mut self, id: Id) {
        self.0.remove(&(id, TypeId::of::<T>()));
    }
    pub fn remove_temp<T: Any>(&mut self, id: Id) -> Option<T> {
        let its = self.0.remove(&(id, TypeId::of::<T>()))?;
        its.downcast().ok().map(|its| *its)
    }
}

/// Where the focus goes.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum FocusDirection {
    Up,
    Right,
    Down,
    Left,
    Previous,
    Next,
    #[default]
    None,
}
/// Who has the focus.
#[derive(Clone, Copy, Debug)]
struct Holder {
    id: Id,
    /// Which keys they keep for themselves.
    keeps: EventFilter,
}
impl Holder {
    fn new(id: Id) -> Self {
        Self {
            id,
            keeps: EventFilter::default(),
        }
    }
}
#[derive(Clone, Default, Debug)]
struct Focus {
    holder: Option<Holder>,
    /// Who had it in the last frame, and in the one before.
    before: [Option<Id>; 2],
    /// Who gets it with the next frame.
    next: Option<Id>,
    /// Whoever comes now gets it: Tab was pressed on the one before.
    goes_to_next: bool,
    last_seen: Option<Id>,
    way: FocusDirection,
}
impl Focus {
    fn id(&self) -> Option<Id> {
        self.holder.map(|holder| holder.id)
    }
    fn begin(&mut self, events: &[Event]) {
        self.before = [self.id(), self.before[0]];
        if let Some(next) = self.next.take() {
            self.holder = Some(Holder::new(next));
        }
        self.way = FocusDirection::None;
        let keeps = self.holder.map(|holder| holder.keeps).unwrap_or_default();
        for event in events {
            let &Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } = event
            else {
                continue;
            };
            let is_back = key == Key::Tab && modifiers == Modifiers::SHIFT;
            if keeps.keeps(key) || modifiers.any() && !is_back {
                continue;
            }
            self.way = match key {
                Key::ArrowUp => FocusDirection::Up,
                Key::ArrowRight => FocusDirection::Right,
                Key::ArrowDown => FocusDirection::Down,
                Key::ArrowLeft => FocusDirection::Left,
                Key::Tab if is_back => FocusDirection::Previous,
                Key::Tab => FocusDirection::Next,
                Key::Escape => {
                    self.holder = None;
                    FocusDirection::None
                }
                _ => continue,
            };
        }
    }
    /// Somebody who can have it is there. They come one after the other, and so does Tab go.
    fn is_there(&mut self, id: Id) {
        let is_tab = matches!(self.way, FocusDirection::Next | FocusDirection::Previous);
        if self.goes_to_next && self.before[0] != Some(id) {
            self.holder = Some(Holder::new(id));
            self.goes_to_next = false;
        } else if is_tab && self.id() == Some(id) {
            if self.way == FocusDirection::Next {
                self.holder = None;
                self.goes_to_next = true;
            } else {
                // (The one before is drawn already: it has it in the next frame.)
                self.next = self.last_seen;
            }
            self.way = FocusDirection::None;
        } else if is_tab && self.holder.is_none() && !self.goes_to_next {
            let its = match self.way {
                FocusDirection::Next => Some(id),
                _ => self.last_seen,
            };
            self.holder = its.map(Holder::new);
            self.way = FocusDirection::None;
        }
        self.last_seen = Some(id);
    }
    fn end(&mut self, controls: &Controls) {
        let way = match self.way {
            FocusDirection::Up => vec2(0., -1.),
            FocusDirection::Right => vec2(1., 0.),
            FocusDirection::Down => vec2(0., 1.),
            FocusDirection::Left => vec2(-1., 0.),
            _ => Vec2::ZERO,
        };
        if let Some(from) = self.id().filter(|_| way != Vec2::ZERO) {
            if let Some(to) = nearest(controls, from, way) {
                self.holder = Some(Holder::new(to));
            }
        }
        // Whoever is not there any more does not have it any more.
        let is_gone = |id: Id| self.before[0] == Some(id) && controls.box_of(id).is_none();
        if self.id().is_some_and(is_gone) {
            self.holder = None;
        }
    }
}
/// The nearest of the controls that lie in a direction from this one.
fn nearest(controls: &Controls, from: Id, way: Vec2) -> Option<Id> {
    /// How far apart, unless they lie next to each other.
    fn apart(a: Rangef, b: Rangef) -> f32 {
        let shared = a.intersection(b).span();
        if shared >= 0.5 * a.span().min(b.span()) {
            0.
        } else {
            a.center() - b.center()
        }
    }
    let start = controls.box_of(from)?;
    let far = |id: Id| {
        let rect = controls.box_of(id)?;
        let to = vec2(
            apart(rect.x_range(), start.x_range()),
            apart(rect.y_range(), start.y_range()),
        );
        // How much it lies in the direction, and how far: what lies aside counts as further.
        let straight = to.normalized().dot(way);
        (straight >= 0.5_f32.sqrt()).then(|| (id, to.length() / (straight * straight)))
    };
    let others = controls.focusable().filter(|id| *id != from);
    let nearest = others
        .filter_map(far)
        .min_by(|(_, a), (_, b)| a.total_cmp(b));
    nearest.map(|(id, _)| id)
}

/// Where an area is, and how large it was.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct AreaState {
    pub at: Pos2,
    pub size: Vec2,
    pub interactable: bool,
    /// When it came.
    pub since: Option<f64>,
}
impl AreaState {
    pub fn rect(&self) -> Rect {
        Rect::from_min_size(self.at, self.size)
    }
}
/// All layers there are, from the lowest to the highest.
#[derive(Clone, Default)]
pub struct Areas {
    all: Map<LayerId, AreaState>,
    order: Vec<LayerId>,
    /// Those of the last frame, and of this one so far.
    seen: [Set<LayerId>; 2],
    /// They lie over the others of their kind from the next frame on.
    raised: Set<LayerId>,
    /// Nothing below it can be used: in the last frame, and in this one so far.
    modal: [Option<LayerId>; 2],
}
impl Areas {
    pub(crate) fn get(&self, layer: LayerId) -> Option<&AreaState> {
        self.all.get(&layer)
    }
    pub(crate) fn set(&mut self, layer: LayerId, state: AreaState) {
        self.seen[1].insert(layer);
        self.all.insert(layer, state);
        self.add(layer);
    }
    fn add(&mut self, layer: LayerId) {
        if !self.order.contains(&layer) {
            self.order.push(layer);
            // (Stable: a new one lies over the others of its kind.)
            self.order.sort_by_key(|layer| layer.order);
        }
    }
    pub(crate) fn order(&self) -> &[LayerId] {
        &self.order
    }
    pub(crate) fn was_visible(&self, layer: LayerId) -> bool {
        self.seen[0].contains(&layer)
    }
    pub fn is_visible(&self, layer: &LayerId) -> bool {
        self.seen.iter().any(|seen| seen.contains(layer))
    }
    pub(crate) fn raise(&mut self, layer: LayerId) {
        self.add(layer);
        self.raised.insert(layer);
    }
    fn is_covered(&self, layer: LayerId) -> bool {
        let place = |layer: LayerId| (layer.order, self.order.iter().position(|its| *its == layer));
        self.modal[0].is_some_and(|modal| place(layer) < place(modal))
    }
    /// The highest one at a place that takes the pointer.
    pub(crate) fn at(&self, pos: Pos2) -> Option<LayerId> {
        let is_there = |layer: &&LayerId| {
            let state = self.all.get(layer).filter(|state| state.interactable);
            self.is_visible(layer) && state.is_some_and(|state| state.rect().contains(pos))
        };
        let its = self.order.iter().rev().find(is_there).copied()?;
        if self.is_covered(its) {
            self.modal[0]
        } else {
            Some(its)
        }
    }
    fn end(&mut self) {
        self.seen.swap(0, 1);
        self.seen[1].clear();
        self.modal = [self.modal[1], None];
        let raised = std::mem::take(&mut self.raised);
        self.order
            .sort_by_key(|layer| (layer.order, raised.contains(layer)));
    }
}

#[derive(Clone, Debug)]
pub struct Options {
    /// Everything so many times as large as the system has it.
    pub zoom_factor: f32,
    pub input_options: InputOptions,
    /// So much of the pictures that come gently ([`crate::Context::load_texture_gently`]) goes to the graphics with
    /// each frame.
    pub picture_bytes_a_frame: usize,
    pub(crate) style: std::sync::Arc<Style>,
}
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Pressed {
    /// What a click would be on, and what would be dragged.
    pub click: Option<Id>,
    pub drag: Option<Id>,
}
pub struct Memory {
    pub options: Options,
    pub data: IdTypeMap,
    pub(crate) pressed: Pressed,
    focus: Focus,
    areas: Areas,
    /// What somebody is in the midst of writing (Chinese, for one) is not theirs any more.
    pub(crate) breaks_writing: bool,
}
impl Default for Memory {
    fn default() -> Self {
        Self {
            options: Options {
                zoom_factor: 1.,
                input_options: InputOptions::default(),
                picture_bytes_a_frame: 3 << 20,
                style: std::sync::Arc::default(),
            },
            data: IdTypeMap::default(),
            pressed: Pressed::default(),
            focus: Focus::default(),
            areas: Areas::default(),
            breaks_writing: false,
        }
    }
}
impl Memory {
    pub(crate) fn begin(&mut self, events: &[Event]) {
        self.breaks_writing = false;
        self.focus.begin(events);
    }
    pub(crate) fn end(&mut self, controls: &Controls) {
        self.areas.end();
        self.focus.end(controls);
    }
    pub fn areas(&self) -> &Areas {
        &self.areas
    }
    pub(crate) fn areas_mut(&mut self) -> &mut Areas {
        &mut self.areas
    }
    pub fn focused(&self) -> Option<Id> {
        self.focus.id()
    }
    pub fn has_focus(&self, id: Id) -> bool {
        self.focused() == Some(id)
    }
    pub(crate) fn had_focus(&self, id: Id) -> bool {
        self.focus.before[0] == Some(id)
    }
    pub(crate) fn lost_focus(&self, id: Id) -> bool {
        self.focus.before.contains(&Some(id)) && !self.has_focus(id)
    }
    pub fn request_focus(&mut self, id: Id) {
        if !self.has_focus(id) {
            self.breaks_writing = true;
        }
        self.focus.holder = Some(Holder::new(id));
    }
    pub fn surrender_focus(&mut self, id: Id) {
        if self.has_focus(id) {
            self.focus.holder = None;
        }
    }
    pub fn stop_text_input(&mut self) {
        self.focus.holder = None;
    }
    /// Instead of the way that the keys said.
    pub fn move_focus(&mut self, way: FocusDirection) {
        self.focus.way = way;
    }
    /// Whoever has the focus keeps these keys. (Not in the first frame: the key that brought it is still there.)
    pub fn set_focus_lock_filter(&mut self, id: Id, keeps: EventFilter) {
        if self.had_focus(id) {
            if let Some(holder) = self.focus.holder.as_mut().filter(|holder| holder.id == id) {
                holder.keeps = keeps;
            }
        }
    }
    pub(crate) fn can_have_focus(&mut self, id: Id, layer: LayerId, can: bool) {
        if can && !self.areas.is_covered(layer) {
            self.focus.is_there(id);
        } else {
            self.surrender_focus(id);
        }
    }
    /// Nothing below this layer can be used now. Whether nothing like it lies over it.
    pub(crate) fn set_modal(&mut self, layer: LayerId) -> bool {
        self.areas.modal[1] = Some(layer);
        self.areas.modal[0] == Some(layer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controls::{Control, Sense};
    use crate::math::pos2;

    fn key(key: Key, modifiers: Modifiers) -> Vec<Event> {
        vec![Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }]
    }
    /// Three beside each other, and a wide one below.
    fn frame(memory: &mut Memory, events: &[Event]) -> Option<Id> {
        memory.begin(events);
        let mut controls = Controls::default();
        let at = [
            (0., 0., 10.),
            (20., 0., 10.),
            (40., 0., 10.),
            (0., 20., 50.),
        ];
        for (i, (x, y, wide)) in at.into_iter().enumerate() {
            let id = Id::unique(i);
            let rect = Rect::from_min_size(pos2(x, y), vec2(wide, 10.));
            controls.add(Control::new(
                id,
                LayerId::background(),
                rect,
                Sense::click(),
            ));
            memory.can_have_focus(id, LayerId::background(), true);
        }
        memory.end(&controls);
        memory.focused()
    }

    #[test]
    fn tab_goes_around_and_back() {
        let mut memory = Memory::default();
        let tab = key(Key::Tab, Modifiers::NONE);
        let back = key(Key::Tab, Modifiers::SHIFT);
        let seen: Vec<_> = (0..3).map(|_| frame(&mut memory, &tab)).collect();
        assert_eq!(seen, [0, 1, 2].map(|i| Some(Id::unique(i))));
        frame(&mut memory, &back);
        assert_eq!(frame(&mut memory, &[]), Some(Id::unique(1)));
        assert_eq!(frame(&mut memory, &key(Key::Escape, Modifiers::NONE)), None);
    }
    #[test]
    fn arrows_go_to_the_nearest_that_way() {
        let mut memory = Memory::default();
        memory.request_focus(Id::unique(1));
        let mut go = |to| frame(&mut memory, &key(to, Modifiers::NONE));
        assert_eq!(go(Key::ArrowLeft), Some(Id::unique(0)));
        assert_eq!(go(Key::ArrowLeft), Some(Id::unique(0)));
        assert_eq!(go(Key::ArrowDown), Some(Id::unique(3)));
        assert!(go(Key::ArrowUp).is_some_and(|id| id != Id::unique(3)));
        memory.request_focus(Id::unique(9));
        frame(&mut memory, &[]);
        assert_eq!(frame(&mut memory, &[]), None, "nobody is there who has it");
        assert!(memory.lost_focus(Id::unique(9)));
    }
    #[test]
    fn things_lie_by_name_and_kind() {
        let mut data = IdTypeMap::default();
        let id = Id::unique("a");
        data.insert_temp(id, 3_u32);
        data.insert_temp(id, "x");
        *data.get_temp_mut_or_default::<u32>(id) += 1;
        assert_eq!(
            (data.get_temp::<u32>(id), data.get_temp::<&str>(id)),
            (Some(4), Some("x"))
        );
        assert_eq!(
            (data.remove_temp::<u32>(id), data.get_temp::<u32>(id)),
            (Some(4), None)
        );
    }
}
