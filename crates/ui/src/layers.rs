//! What is drawn in each layer, until the frame is over.

use crate::color::Color32;
use crate::math::{Rect, TSTransform};
use crate::names::LayerId;
use crate::quick::Map;
use crate::shape::{shape_transform, ClippedShape, Shape};

/// Which of the shapes of a layer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ShapeIdx(pub usize);
#[derive(Clone, Default)]
pub struct PaintList(Vec<ClippedShape>);
impl PaintList {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn next_idx(&self) -> ShapeIdx {
        ShapeIdx(self.0.len())
    }
    pub fn add(&mut self, clip_rect: Rect, shape: Shape) -> ShapeIdx {
        let at = self.next_idx();
        self.0.push(ClippedShape { clip_rect, shape });
        at
    }
    pub fn extend(&mut self, clip_rect: Rect, shapes: impl IntoIterator<Item = Shape>) {
        let shapes = shapes.into_iter();
        self.0
            .extend(shapes.map(|shape| ClippedShape { clip_rect, shape }));
    }
    /// Something else in place of one of them.
    pub fn set(&mut self, at: ShapeIdx, clip_rect: Rect, shape: Shape) {
        if let Some(its) = self.0.get_mut(at.0) {
            *its = ClippedShape { clip_rect, shape };
        }
    }
    pub fn mutate_shape(&mut self, at: ShapeIdx, how: impl FnOnce(&mut ClippedShape)) {
        self.0.get_mut(at.0).map(how);
    }
    pub fn transform(&mut self, to: TSTransform) {
        self.0.iter_mut().for_each(|its| its.transform(to));
    }
    pub fn transform_range(&mut self, start: ShapeIdx, end: ShapeIdx, to: TSTransform) {
        self.0[start.0..end.0]
            .iter_mut()
            .for_each(|its| its.transform(to));
    }
    pub fn all_entries(&self) -> impl ExactSizeIterator<Item = &ClippedShape> {
        self.0.iter()
    }
}
/// What lay over the page in the last frame, and lies there no more: it goes away in a moment, as it came.
#[derive(Clone, Default)]
pub(crate) struct Leaving(Map<LayerId, Left>);
#[derive(Clone, Default)]
struct Left {
    shapes: Vec<ClippedShape>,
    /// Since when it is no longer there. (None: it is.)
    since: Option<f64>,
}
impl Leaving {
    /// Once all of a frame is drawn. `here`: the layers that go away so, and are there now. `long`: for how many
    /// seconds they do. Whether another frame is needed for it.
    pub fn end(&mut self, here: &[LayerId], all: &mut GraphicLayers, time: f64, long: f32) -> bool {
        for layer in here {
            let its = self.0.entry(*layer).or_default();
            its.since = None;
            its.shapes.clear();
            if let Some(list) = all.get(*layer) {
                // (A film's picture goes at once.)
                let drawn = |its: &&ClippedShape| {
                    !matches!(
                        its.shape,
                        Shape::Noop | Shape::Callback(_) | Shape::Clear(_)
                    )
                };
                its.shapes.extend(list.0.iter().filter(drawn).cloned());
            }
        }
        let mut goes_on = false;
        self.0.retain(|layer, its| {
            if here.contains(layer) {
                return true;
            }
            let since = *its.since.get_or_insert(time);
            let left = 1. - (time - since) as f32 / long;
            if long <= 0. || left <= 0. || its.shapes.is_empty() {
                return false;
            }
            goes_on = true;
            let list = all.entry(*layer);
            for its in &its.shapes {
                let mut its = its.clone();
                fade(&mut its.shape, left * left);
                list.0.push(its);
            }
            true
        });
        goes_on
    }
}
/// So much of a shape. A text keeps its letters shared: only how much of it is seen is written.
pub(crate) fn fade(shape: &mut Shape, much: f32) {
    match shape {
        Shape::Text(its) => its.opacity_factor *= much,
        Shape::Vec(all) => all.iter_mut().for_each(|its| fade(its, much)),
        Shape::Ending(its) => fade(&mut its.0, much),
        its => shape_transform::adjust_colors(its, |color| {
            if *color != Color32::PLACEHOLDER {
                *color = color.gamma_multiply(much);
            }
        }),
    }
}
#[derive(Clone, Default)]
pub struct GraphicLayers(Map<LayerId, PaintList>);
impl GraphicLayers {
    pub fn entry(&mut self, layer: LayerId) -> &mut PaintList {
        self.0.entry(layer).or_default()
    }
    pub fn get(&self, layer: LayerId) -> Option<&PaintList> {
        self.0.get(&layer)
    }
    pub fn get_mut(&mut self, layer: LayerId) -> Option<&mut PaintList> {
        self.0.get_mut(&layer)
    }
    /// The layers that have anything in them, by what they are for.
    pub fn in_order(&self) -> Vec<(LayerId, &PaintList)> {
        let all = self.0.iter().filter(|(_, list)| !list.is_empty());
        let mut all: Vec<_> = all.map(|(layer, list)| (*layer, list)).collect();
        all.sort_by_key(|(layer, _)| layer.order);
        all
    }
    /// All shapes from the lowest to the highest. `order`: of the layers that are known.
    pub(crate) fn take(&mut self, order: &[LayerId]) -> Vec<ClippedShape> {
        self.0.retain(|_, list| !list.is_empty());
        let mut all: Vec<_> = self.0.iter_mut().collect();
        // (One that nobody told of lies over the others of its kind.)
        let place = |layer: &LayerId| {
            order
                .iter()
                .position(|its| its == layer)
                .unwrap_or(usize::MAX)
        };
        all.sort_by_key(|(layer, _)| (layer.order, place(layer)));
        all.into_iter()
            .flat_map(|(_, list)| list.0.drain(..))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::Context;
    use crate::input::RawInput;
    use crate::math::{pos2, Pos2};
    use crate::names::Id;
    use crate::{Area, Order};

    #[test]
    fn what_lay_over_the_page_goes_away_in_a_moment() {
        let ctx = Context::default();
        let red = Color32::from_rgb(200, 0, 0);
        let frame = |time: f64, is_open: bool| {
            let input = RawInput {
                time: Some(time),
                ..RawInput::default()
            };
            let out = ctx.run_ui(input, |ui| {
                if is_open {
                    let over = Area::new(Id::unique("over")).order(Order::Foreground);
                    over.fixed_pos(Pos2::ZERO).show(ui.ctx(), |ui| {
                        let place = Rect::from_min_max(pos2(0., 0.), pos2(40., 40.));
                        ui.painter().rect_filled(place, 0, red);
                        ui.allocate_space(place.size());
                    });
                }
            });
            let much = out.shapes.iter().filter_map(|its| match &its.shape {
                Shape::Rect(its) if its.fill.r() > 0 => Some(its.fill.a()),
                _ => None,
            });
            (much.collect::<Vec<_>>(), out.repaint_delay.is_zero())
        };
        for i in 0..10 {
            frame(f64::from(i), true);
        }
        assert_eq!(frame(10., true).0, [255]);
        // As it was, then less and less of it, and nothing.
        assert_eq!(frame(10.01, false), (vec![255], true));
        let half = frame(10.05, false);
        assert!(
            half.0.len() == 1 && (40..250).contains(&half.0[0]) && half.1,
            "{half:?}"
        );
        assert!(frame(11., false).0.is_empty());
        assert!(frame(11.1, false).0.is_empty());
        // Opened again while it goes: it is there once.
        frame(12., true);
        frame(13., true);
        frame(13.01, false);
        assert_eq!(frame(13.02, true).0.len(), 1);
    }
}
