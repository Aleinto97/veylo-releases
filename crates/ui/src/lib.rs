//! What the screens are made of: shapes, text, controls, and what becomes of a press or a key.
//!
//! Everything is made anew in every frame: a screen says what is there, is told at once what is done with it, and
//! what is to be drawn comes out at the end. The calls are those of egui, whose place this has taken; what is behind
//! them is our own, and no more than Veylo needs.

mod area;
mod chosen;
mod color;
mod context;
mod controls;
mod draw;
mod frame;
mod input;
pub mod layers;
mod layout;
mod marked;
mod math;
mod memory;
mod names;
pub mod output;
mod painter;
mod picture;
mod quick;
mod response;
mod scroll;
mod shape;
mod state;
pub mod style;
pub mod text;
pub mod text_edit;
mod tooltip;
mod ui;
mod widgets;

pub use area::{Area, Modal, ModalResponse};
pub use color::Color32;
pub use context::{Context, RequestRepaintInfo};
pub use controls::Sense;
pub use frame::{CentralPanel, Frame};
pub use input::*;
pub use layout::Layout;
pub use math::{
    lerp, pos2, remap, remap_clamp, vec2, Align, Align2, NumExt, Pos2, Rangef, Rect, Vec2,
};
pub use memory::{Areas, FocusDirection, IdTypeMap, Memory, Options};
pub use names::{Id, LayerId, Order};
pub use output::{
    CursorIcon, FullOutput, IMEPurpose, LogicOutput, OutputCommand, PlatformOutput, Role,
    ScreenshotCallback, UserAttentionType, ViewportCommand, WidgetInfo,
};
pub use painter::Painter;
pub use picture::{
    ColorImage, ImageData, ImageDelta, TextureFilter, TextureHandle, TextureId, TextureManager,
    TextureOptions, TextureWrapMode, TexturesDelta,
};
pub use response::{InnerResponse, Response};
pub use scroll::{ScrollArea, ScrollAreaOutput};
pub use shape::{
    CornerRadius, Margin, Mesh, PaintCallback, PaintCallbackInfo, Shape, Stroke, StrokeKind,
};
pub use state::{InputOptions, InputState, PointerState};
pub use style::{Style, TextStyle, Visuals};
pub use text::{FontData, FontDefinitions, FontFamily, FontId, Galley, TextFormat, TextWrapMode};
pub use text_edit::TextEdit;
pub use ui::{Ui, UiBuilder, Widget};
pub use widgets::{Button, Label, RichText, Spinner, WidgetText};

/// What whoever draws is given for a screen of these shapes. (Its letters are in the picture of `fonts` by then.)
pub(crate) fn triangles(
    fonts: &text::Fonts,
    shapes: Vec<epaint::ClippedShape>,
) -> Vec<epaint::ClippedPrimitive> {
    let letters = fonts.font_image_resolution();
    draw::Drawer::new(fonts.pixels_per_point, letters, fonts.discs()).all(shapes)
}
#[doc(hidden)]
pub mod compared {
    //! (For a comparison with what was in its place before.)
    pub fn drawn(
        fonts: &mut crate::text::Fonts,
        shapes: Vec<crate::epaint::ClippedShape>,
    ) -> (Vec<crate::epaint::ClippedPrimitive>, crate::TexturesDelta) {
        let mut changes = crate::TexturesDelta::default();
        if let Some(change) = fonts.take_change() {
            changes.push(crate::TextureId::default(), change);
        }
        (crate::triangles(fonts, shapes), changes)
    }
    pub fn begin(fonts: &mut crate::text::Fonts, side: usize, pixels_per_point: f32) {
        fonts.begin(side, pixels_per_point);
    }
}

pub mod emath {
    pub use crate::math::{
        easing, exponential_smooth_factor, lerp, pos2, remap, remap_clamp, vec2, Align, Align2,
        GuiRounding, NumExt, Pos2, Rangef, Rect, Rot2, TSTransform, Vec2,
    };
}
pub mod epaint {
    pub use crate::color::Color32;
    pub use crate::math::{pos2, vec2, Pos2, Rect, Vec2};
    pub use crate::picture::{
        ColorImage, ImageData, ImageDelta, TextureFilter, TextureId, TextureManager,
        TextureOptions, TextureWrapMode, TexturesDelta,
    };
    pub use crate::shape::{
        shape_transform, CircleShape, ClippedPrimitive, ClippedShape, CornerRadius, Margin, Mesh,
        PaintCallback, PaintCallbackInfo, PathShape, Primitive, RectShape, Shadow, Shape, Stroke,
        StrokeKind, TextShape, Vertex, ViewportInPixels, WHITE_UV,
    };
    pub use crate::text;
}
