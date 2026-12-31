//! How things look and how far apart they are, for all controls that do not say so themselves.

use std::collections::BTreeMap;

use crate::color::Color32;
use crate::math::{vec2, Align, Rangef, Vec2};
use crate::response::Response;
use crate::shape::{CornerRadius, Margin, Shadow, Stroke};
use crate::text::{FontId, TextWrapMode};

/// What a text is for.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum TextStyle {
    Body,
    Button,
}
/// How a control looks.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct WidgetVisuals {
    pub weak_bg_fill: Color32,
    pub bg_stroke: Stroke,
    pub corner_radius: CornerRadius,
    pub fg_stroke: Stroke,
}
/// The same for each thing that can be with it.
#[derive(Clone, PartialEq, Debug)]
pub struct Widgets {
    /// It does nothing.
    pub noninteractive: WidgetVisuals,
    pub inactive: WidgetVisuals,
    pub hovered: WidgetVisuals,
    /// Pressed, or with the focus.
    pub active: WidgetVisuals,
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Selection {
    pub bg_fill: Color32,
    pub stroke: Stroke,
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct TextCursorStyle {
    pub stroke: Stroke,
    pub blink: bool,
}
#[derive(Clone, PartialEq, Debug)]
pub struct Visuals {
    /// The colour of every text, whatever else is said.
    pub override_text_color: Option<Color32>,
    pub widgets: Widgets,
    pub selection: Selection,
    pub hyperlink_color: Color32,
    pub faint_bg_color: Color32,
    /// Behind what is written into a field.
    pub extreme_bg_color: Color32,
    pub window_corner_radius: CornerRadius,
    pub window_fill: Color32,
    pub window_stroke: Stroke,
    pub menu_corner_radius: CornerRadius,
    pub panel_fill: Color32,
    pub popup_shadow: Shadow,
    pub text_cursor: TextCursorStyle,
    /// How much is left of what cannot be used now.
    pub disabled_alpha: f32,
}
impl Visuals {
    pub fn dark() -> Self {
        let gray = Color32::from_gray;
        let look = |fill: u8, line: Stroke, wide: f32, text: u8, corners: u8| WidgetVisuals {
            weak_bg_fill: gray(fill),
            bg_stroke: line,
            corner_radius: CornerRadius::same(corners),
            fg_stroke: Stroke::new(wide, gray(text)),
        };
        Self {
            override_text_color: None,
            widgets: Widgets {
                noninteractive: look(27, Stroke::new(1., gray(60)), 1., 140, 4),
                inactive: look(50, Stroke::NONE, 1., 215, 6),
                hovered: look(64, Stroke::new(1., gray(150)), 1.5, 245, 6),
                active: look(40, Stroke::new(1., Color32::WHITE), 2., 255, 6),
            },
            selection: Selection {
                bg_fill: Color32::from_rgb(0, 92, 128),
                stroke: Stroke::new(1., Color32::from_rgb(192, 222, 255)),
            },
            hyperlink_color: Color32::from_rgb(90, 170, 255),
            faint_bg_color: Color32::from_rgba_premultiplied(5, 5, 5, 0),
            extreme_bg_color: gray(10),
            window_corner_radius: CornerRadius::same(6),
            window_fill: gray(27),
            window_stroke: Stroke::new(1., gray(60)),
            menu_corner_radius: CornerRadius::same(6),
            panel_fill: gray(27),
            popup_shadow: Shadow {
                offset: [6, 10],
                blur: 8,
                spread: 0,
                color: Color32::from_black_alpha(96),
            },
            text_cursor: TextCursorStyle {
                stroke: Stroke::new(2., Color32::from_rgb(192, 222, 255)),
                blink: true,
            },
            disabled_alpha: 0.5,
        }
    }
    pub fn text_color(&self) -> Color32 {
        self.override_text_color
            .unwrap_or(self.widgets.noninteractive.fg_stroke.color)
    }
    /// Of what is not as important.
    pub(crate) fn weak_text_color(&self) -> Color32 {
        self.text_color().gamma_multiply(0.6)
    }
}

/// Bars that show how far something is scrolled. They lie over it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct ScrollStyle {
    /// Under the pointer, and otherwise.
    pub bar_width: f32,
    pub floating_width: f32,
    /// What is kept free for them beside what is scrolled.
    pub floating_allocated_width: f32,
    pub handle_min_length: f32,
    pub bar_inner_margin: f32,
    pub bar_outer_margin: f32,
    /// How much is seen of the bar and of what it moves in: when nobody is near, when it is scrolled, and when the
    /// pointer is on it.
    pub dormant_background_opacity: f32,
    pub active_background_opacity: f32,
    pub interact_background_opacity: f32,
    pub dormant_handle_opacity: f32,
    pub active_handle_opacity: f32,
    pub interact_handle_opacity: f32,
    /// How dark what is scrolled becomes where it goes on beyond the edge, and over how many points.
    pub fade: [f32; 2],
}
impl ScrollStyle {
    pub fn floating() -> Self {
        Self {
            bar_width: 10.,
            floating_width: 2.,
            floating_allocated_width: 0.,
            handle_min_length: 12.,
            bar_inner_margin: 4.,
            bar_outer_margin: 0.,
            dormant_background_opacity: 0.,
            active_background_opacity: 0.4,
            interact_background_opacity: 0.7,
            dormant_handle_opacity: 0.,
            active_handle_opacity: 0.6,
            interact_handle_opacity: 1.,
            fade: [0.5, 20.],
        }
    }
}
/// How something is scrolled to: so many points a second, and as long as this at least and at most.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct ScrollAnimation {
    pub points_per_second: f32,
    pub duration: Rangef,
}
impl Default for ScrollAnimation {
    fn default() -> Self {
        Self::new(1000., Rangef::new(0.1, 0.3))
    }
}
impl ScrollAnimation {
    pub fn new(points_per_second: f32, duration: Rangef) -> Self {
        Self {
            points_per_second,
            duration,
        }
    }
    /// At once.
    pub fn none() -> Self {
        Self::duration(0.)
    }
    pub fn duration(seconds: f32) -> Self {
        Self::new(f32::INFINITY, Rangef::point(seconds))
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Spacing {
    /// Between two controls.
    pub item_spacing: Vec2,
    pub button_padding: Vec2,
    pub menu_margin: Margin,
    /// How large something is at least that can be pressed.
    pub interact_size: Vec2,
    pub tooltip_width: f32,
    pub text_edit_width: f32,
    pub scroll: ScrollStyle,
}
#[derive(Clone, PartialEq, Debug)]
pub struct Interaction {
    /// Tooltips come when the pointer lies still.
    pub show_tooltips_only_when_still: bool,
    /// For so long, in seconds.
    pub tooltip_delay: f32,
    /// The next one comes at once if there was one so short a time ago.
    pub(crate) tooltip_grace_time: f32,
    /// The words of labels can be chosen, and copied.
    pub(crate) selectable_labels: bool,
}
#[derive(Clone, PartialEq, Debug)]
pub struct Style {
    pub text_styles: BTreeMap<TextStyle, FontId>,
    pub wrap_mode: Option<TextWrapMode>,
    pub spacing: Spacing,
    pub interaction: Interaction,
    pub visuals: Visuals,
    /// How long something takes that goes from one look to another, in seconds.
    pub animation_time: f32,
    pub scroll_animation: ScrollAnimation,
}
impl Default for Style {
    fn default() -> Self {
        let font = FontId::proportional(13.);
        Self {
            text_styles: [(TextStyle::Body, font.clone()), (TextStyle::Button, font)].into(),
            wrap_mode: None,
            spacing: Spacing {
                item_spacing: vec2(8., 4.),
                button_padding: vec2(8., 2.),
                menu_margin: Margin::same(6),
                interact_size: vec2(40., 20.),
                tooltip_width: 500.,
                text_edit_width: 280.,
                scroll: ScrollStyle::floating(),
            },
            interaction: Interaction {
                show_tooltips_only_when_still: true,
                tooltip_delay: 0.5,
                tooltip_grace_time: 0.2,
                selectable_labels: true,
            },
            visuals: Visuals::dark(),
            animation_time: 0.2,
            scroll_animation: ScrollAnimation::default(),
        }
    }
}
impl Style {
    /// Where a text stands beside something higher.
    pub(crate) const TEXT_ALIGN: Align = Align::Center;

    pub fn interact(&self, its: &Response) -> &WidgetVisuals {
        let all = &self.visuals.widgets;
        if !its.sense.interactive() {
            &all.noninteractive
        } else if its.is_pointer_button_down_on() || its.has_focus() || its.clicked() {
            &all.active
        } else if its.hovered() {
            &all.hovered
        } else {
            &all.inactive
        }
    }
    pub(crate) fn font(&self, which: TextStyle) -> FontId {
        self.text_styles.get(&which).cloned().unwrap_or_default()
    }
}
