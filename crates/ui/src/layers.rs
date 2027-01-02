//! What is drawn in each layer, until the frame is over.

use crate::math::{Rect, TSTransform};
use crate::names::LayerId;
use crate::quick::Map;
use crate::shape::{ClippedShape, Shape};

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
