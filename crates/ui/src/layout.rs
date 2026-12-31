//! Where the next control goes: below the last one, or beside it.

use crate::math::{pos2, vec2, Align, Align2, GuiRounding, Pos2, Rect, Vec2};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Direction {
    LeftToRight,
    RightToLeft,
    TopDown,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Layout {
    pub(crate) way: Direction,
    /// What has no room in a row goes to the next one.
    pub(crate) wraps: bool,
    /// Where each stands across the way.
    pub(crate) across: Align,
    /// Each takes all the room there is.
    pub(crate) fills: bool,
}
impl Default for Layout {
    fn default() -> Self {
        Self::top_down(Align::LEFT)
    }
}
impl Layout {
    const fn new(way: Direction, across: Align) -> Self {
        Self {
            way,
            wraps: false,
            across,
            fills: false,
        }
    }
    pub fn left_to_right(across: Align) -> Self {
        Self::new(Direction::LeftToRight, across)
    }
    pub fn right_to_left(across: Align) -> Self {
        Self::new(Direction::RightToLeft, across)
    }
    pub fn top_down(across: Align) -> Self {
        Self::new(Direction::TopDown, across)
    }
    #[must_use]
    pub fn with_main_wrap(mut self, wraps: bool) -> Self {
        self.wraps = wraps;
        self
    }
    /// For a single control that takes all there is, and stands in the middle of it.
    pub(crate) fn filled(way: Direction) -> Self {
        Self {
            fills: true,
            ..Self::new(way, Align::Center)
        }
    }
    pub fn main_wrap(&self) -> bool {
        self.wraps
    }
    /// Words go on in the next row, as in a paragraph.
    pub(crate) fn flows(&self) -> bool {
        self.wraps && self.way == Direction::LeftToRight
    }
    pub(crate) fn is_beside(&self) -> bool {
        self.way != Direction::TopDown
    }
    pub(crate) fn goes_to_the_left(&self) -> bool {
        self.way == Direction::RightToLeft || !self.is_beside() && self.across == Align::Max
    }
    /// Where a text begins that is set in it.
    pub(crate) fn text_align(&self) -> Align {
        match self.way {
            Direction::LeftToRight => Align::LEFT,
            Direction::RightToLeft => Align::RIGHT,
            Direction::TopDown => self.across,
        }
    }
    /// Where something smaller stands in its room.
    fn align(&self) -> Align2 {
        match self.is_beside() {
            true => Align2([Align::Center, self.across]),
            false => Align2([self.across, Align::Center]),
        }
    }
}

/// What is taken of the room there is, and what is still free.
#[derive(Clone, Debug)]
pub(crate) struct Placer {
    pub layout: Layout,
    /// All that has been placed so far.
    pub taken: Rect,
    pub room: Rect,
    /// What is free from here on; without an end the way it goes.
    pub free: Rect,
}
impl Placer {
    pub fn new(room: Rect, layout: Layout) -> Self {
        let mut free = room;
        match layout.way {
            Direction::LeftToRight => free.max.x = f32::INFINITY,
            Direction::RightToLeft => free.min.x = f32::NEG_INFINITY,
            Direction::TopDown => free.max.y = f32::INFINITY,
        }
        let mut its = Self {
            layout,
            taken: Rect::NOTHING,
            room,
            free,
        };
        its.taken = Rect::from_center_size(its.next_place(), Vec2::ZERO);
        its
    }
    /// What is left of the room, in this row.
    pub fn left(&self) -> Rect {
        let Rect { mut min, mut max } = self.room;
        match self.layout.way {
            Direction::LeftToRight => {
                min.x = self.free.min.x;
                max.x = max.x.max(min.x);
            }
            Direction::RightToLeft => {
                max.x = self.free.max.x;
                min.x = min.x.min(max.x);
            }
            Direction::TopDown => {
                min.y = self.free.min.y;
                max.y = max.y.max(min.y);
            }
        }
        let mut left =
            Rect::from_min_max(min, pos2(max.x.max(min.x), max.y.max(min.y))).intersect(self.free);
        // (There may be none.)
        for side in 0..2 {
            if left.max[side] < left.min[side] {
                let middle = 0.5 * (left.min[side] + left.max[side]);
                (left.min[side], left.max[side]) = (middle, middle);
            }
        }
        left
    }
    /// How much a control may take: where rows are wrapped, a whole one.
    pub fn left_size(&self) -> Vec2 {
        if self.layout.wraps && self.layout.is_beside() {
            vec2(self.room.width(), self.free.height())
        } else {
            self.left().size()
        }
    }
    /// The room that something of this size gets next.
    pub fn next(&self, size: Vec2, spacing: Vec2) -> Rect {
        let is_first = match self.layout.way {
            Direction::LeftToRight => self.free.left() <= self.room.left(),
            Direction::RightToLeft => self.free.right() >= self.room.right(),
            Direction::TopDown => true,
        };
        if !self.layout.wraps || is_first || size.x <= self.left().width() {
            return self.next_here(size);
        }
        // It goes into a new row, which is as high as the last one at least.
        let top = self.taken.bottom() + spacing.y;
        let high = self.free.height().max(size.y);
        let mut row = self.clone();
        row.free = Rect::from_x_y_ranges(self.room.x_range(), top..=top + high);
        match self.layout.way {
            Direction::LeftToRight => row.free.max.x = f32::INFINITY,
            _ => row.free.min.x = f32::NEG_INFINITY,
        }
        row.room.max.y = row.room.max.y.max(row.free.max.y);
        row.next_here(size)
    }
    fn next_here(&self, size: Vec2) -> Rect {
        let Layout {
            wraps,
            across,
            fills,
            ..
        } = self.layout;
        let left = self.left();
        let is_beside = self.layout.is_beside();
        let mut room = size;
        // What stands in the middle needs to know of how much.
        if fills || !is_beside && across == Align::Center {
            room.x = room.x.max(if wraps {
                self.free.width()
            } else {
                left.width()
            });
        }
        if fills || is_beside && across == Align::Center {
            room.y = room.y.max(if wraps {
                self.free.height()
            } else {
                left.height()
            });
        }
        let Align2([mut x, mut y]) = self.layout.align();
        match self.layout.way {
            Direction::LeftToRight => x = Align::LEFT,
            Direction::RightToLeft => x = Align::RIGHT,
            Direction::TopDown => y = Align::TOP,
        }
        let mut rect = Align2([x, y]).align_size_within_rect(room, left).round_ui();
        if is_beside && rect.top() < self.free.top() {
            rect = rect.translate(vec2(0., self.free.top() - rect.top()));
        }
        rect.round_ui()
    }
    /// Where something of this size stands in its room.
    pub fn within(&self, size: Vec2, room: Rect) -> Rect {
        self.layout
            .align()
            .align_size_within_rect(size, room)
            .round_ui()
    }
    pub fn within_or_all(&self, size: Vec2, room: Rect) -> Rect {
        let size = if self.layout.fills {
            size.max(room.size())
        } else {
            size
        };
        self.within(size, room)
    }
    pub fn next_place(&self) -> Pos2 {
        self.within(Vec2::ZERO, self.next_here(Vec2::ZERO)).center()
    }
    /// So much stays free.
    pub fn skip(&mut self, by: f32) {
        let to = match self.layout.way {
            Direction::LeftToRight => &mut self.free.min.x,
            Direction::RightToLeft => {
                self.free.max.x -= by;
                let to = self.free.max.x;
                return self.include_x(to);
            }
            Direction::TopDown => &mut self.free.min.y,
        };
        *to += by;
        let to = *to;
        match self.layout.is_beside() {
            true => self.include_x(to),
            false => {
                self.taken.extend_with_y(to);
                self.room.extend_with_y(to);
                self.free.extend_with_y(to);
            }
        }
    }
    fn include_x(&mut self, x: f32) {
        self.taken.extend_with_x(x);
        self.room.extend_with_x(x);
        self.free.extend_with_x(x);
    }
    /// Something was placed into its room.
    pub fn placed(&mut self, room: Rect, its: Rect, spacing: Vec2) {
        let free = &mut self.free;
        if !self.layout.wraps {
            match self.layout.is_beside() {
                true => {
                    (free.min.y, free.max.y) =
                        (free.min.y.min(room.min.y), free.max.y.max(room.max.y))
                }
                false => {
                    (free.min.x, free.max.x) =
                        (free.min.x.min(room.min.x), free.max.x.max(room.max.x))
                }
            }
        } else if free.intersects(room.shrink(1.)) {
            // The row is as high as the highest in it.
            *free |= room;
        } else {
            *free = Rect::from_x_y_ranges(f32::NEG_INFINITY..=f32::INFINITY, room.y_range());
        }
        match self.layout.way {
            Direction::LeftToRight => free.min.x = its.max.x + spacing.x,
            Direction::RightToLeft => free.max.x = its.min.x - spacing.x,
            Direction::TopDown => free.min.y = its.max.y + spacing.y,
        }
        self.taken |= room;
        self.room |= room;
    }
    /// What comes next begins a new row.
    pub fn end_row(&mut self, spacing: Vec2) {
        if self.layout.wraps && self.layout.is_beside() {
            let top = self.free.bottom() + spacing.y;
            self.free = Rect::from_x_y_ranges(self.room.x_range(), top..=top);
            match self.layout.way {
                Direction::LeftToRight => self.free.max.x = f32::INFINITY,
                _ => self.free.min.x = f32::NEG_INFINITY,
            }
        }
    }
    fn space(&self, size: Vec2) -> Rect {
        self.within(size, self.next_here(size))
    }
    pub fn set_max(&mut self, wide: Option<f32>, high: Option<f32>) {
        if let Some(wide) = wide {
            let rect = self.space(vec2(wide, 0.));
            (self.room.min.x, self.room.max.x) = (rect.min.x, rect.max.x);
            self.room |= self.taken;
            (self.free.min.x, self.free.max.x) = (self.room.min.x, self.room.max.x);
        }
        if let Some(high) = high {
            let rect = self.space(vec2(0., high));
            (self.room.min.y, self.room.max.y) = (rect.min.y, rect.max.y);
            self.room |= self.taken;
            (self.free.min.y, self.free.max.y) = (self.room.min.y, self.room.max.y);
        }
    }
    pub fn set_min(&mut self, wide: f32) {
        if wide > 0. {
            let rect = self.space(vec2(wide, 0.));
            self.include_x(rect.min.x);
            self.include_x(rect.max.x);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(placer: &mut Placer, size: Vec2) -> Rect {
        let room = placer.next(size, vec2(5., 5.));
        let its = placer.within_or_all(size, room);
        placer.placed(room, its, vec2(5., 5.));
        its
    }
    fn room() -> Rect {
        Rect::from_min_size(pos2(10., 10.), vec2(100., 50.))
    }

    #[test]
    fn things_go_below_each_other() {
        let mut placer = Placer::new(room(), Layout::top_down(Align::Center));
        assert_eq!(
            place(&mut placer, vec2(20., 10.)),
            Rect::from_min_size(pos2(50., 10.), vec2(20., 10.))
        );
        placer.skip(3.);
        assert_eq!(place(&mut placer, vec2(40., 10.)).min, pos2(40., 28.));
        assert_eq!(
            placer.left(),
            Rect::from_min_max(pos2(10., 43.), pos2(110., 60.))
        );
    }
    #[test]
    fn a_row_is_wrapped_when_it_is_full() {
        let row = Rect::from_min_size(pos2(10., 10.), vec2(100., 10.));
        let mut placer = Placer::new(
            row,
            Layout::left_to_right(Align::Center).with_main_wrap(true),
        );
        let at: Vec<_> = [40., 40., 40., 90.]
            .map(|wide| place(&mut placer, vec2(wide, 10.)).min)
            .into();
        assert_eq!(
            at,
            [
                pos2(10., 10.),
                pos2(55., 10.),
                pos2(10., 25.),
                pos2(10., 40.)
            ]
        );
        placer.end_row(vec2(5., 5.));
        assert_eq!(place(&mut placer, vec2(5., 5.)).min, pos2(10., 55.));
    }
    #[test]
    fn from_the_right_and_all_that_is_left() {
        let mut placer = Placer::new(room(), Layout::right_to_left(Align::Min));
        assert_eq!(place(&mut placer, vec2(20., 10.)).min, pos2(90., 10.));
        assert_eq!(place(&mut placer, vec2(20., 10.)).min, pos2(65., 10.));
        let mut placer = Placer::new(room(), Layout::filled(Direction::TopDown));
        assert_eq!(place(&mut placer, vec2(20., 10.)), room());
    }
}
