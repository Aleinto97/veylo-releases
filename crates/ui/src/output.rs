//! What the window is told when a frame is over.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::math::Rect;
use crate::picture::{ColorImage, TexturesDelta};
use crate::shape::ClippedShape;

/// What a control is, for whoever cannot see it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Label,
    Link,
    Button,
    CheckBox,
    RadioButton,
    RadioGroup,
    Slider,
    TextInput,
    Image,
    ProgressIndicator,
}
#[derive(Clone, PartialEq, Debug)]
pub struct WidgetInfo {
    pub role: Role,
    pub enabled: bool,
    pub label: Option<String>,
    /// What is written in it, and what was before.
    pub current_text_value: Option<String>,
    pub prev_text_value: Option<String>,
    pub selected: Option<bool>,
    pub value: Option<f64>,
}
impl WidgetInfo {
    pub fn new(role: Role) -> Self {
        Self {
            role,
            enabled: true,
            label: None,
            current_text_value: None,
            prev_text_value: None,
            selected: None,
            value: None,
        }
    }
    pub fn labeled(role: Role, enabled: bool, label: impl ToString) -> Self {
        Self {
            enabled,
            label: Some(label.to_string()),
            ..Self::new(role)
        }
    }
    pub fn selected(role: Role, enabled: bool, selected: bool, label: impl ToString) -> Self {
        Self {
            selected: Some(selected),
            ..Self::labeled(role, enabled, label)
        }
    }
}
#[derive(Clone, PartialEq, Debug)]
pub enum OutputEvent {
    Clicked(WidgetInfo),
    FocusGained(WidgetInfo),
    ValueChanged(WidgetInfo),
}
#[derive(Clone, PartialEq, Debug)]
pub enum OutputCommand {
    CopyText(String),
    /// Somebody has chosen a part of a text and let go: some systems paste that by the middle button.
    TextSelectionSettled(String),
}
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash, Debug)]
pub enum CursorIcon {
    #[default]
    Default,
    None,
    PointingHand,
    Text,
    ResizeEast,
    ResizeSouthEast,
    ResizeSouth,
    ResizeSouthWest,
    ResizeWest,
    ResizeNorthWest,
    ResizeNorth,
    ResizeNorthEast,
}
/// What is written, for a keyboard on the screen.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash, Debug)]
pub enum IMEPurpose {
    #[default]
    Normal,
    Password,
    Terminal,
}
/// Somebody is writing: where the field is, and the cursor in it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct IMEOutput {
    pub purpose: IMEPurpose,
    pub rect: Rect,
    pub cursor_rect: Rect,
    /// What was begun is not to be finished: the writing goes on elsewhere.
    pub should_interrupt_composition: bool,
}
#[derive(Clone, Default, PartialEq, Debug)]
pub struct PlatformOutput {
    pub commands: Vec<OutputCommand>,
    pub cursor_icon: CursorIcon,
    pub events: Vec<OutputEvent>,
    pub mutable_text_under_cursor: bool,
    pub ime: Option<IMEOutput>,
    /// How often the frame was made: twice when something had to be measured first.
    pub num_completed_passes: usize,
}
impl PlatformOutput {
    pub(crate) fn append(&mut self, newer: Self) {
        self.commands.extend(newer.commands);
        self.events.extend(newer.events);
        self.cursor_icon = newer.cursor_icon;
        self.mutable_text_under_cursor = newer.mutable_text_under_cursor;
        self.ime = newer.ime.or(self.ime);
        self.num_completed_passes += newer.num_completed_passes;
    }
}

/// Is given a picture of the window, once.
#[derive(Clone)]
pub struct ScreenshotCallback(Arc<Mutex<Option<Wants>>>);
type Wants = Box<dyn FnOnce(Arc<ColorImage>) + Send>;
impl ScreenshotCallback {
    pub fn new(wants: impl FnOnce(Arc<ColorImage>) + Send + 'static) -> Self {
        Self(Arc::new(Mutex::new(Some(Box::new(wants)))))
    }
    pub fn complete(&self, picture: Arc<ColorImage>) {
        let wants = self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(wants) = wants {
            wants(picture);
        }
    }
}
impl std::fmt::Debug for ScreenshotCallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ScreenshotCallback")
    }
}
impl PartialEq for ScreenshotCallback {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UserAttentionType {
    Critical,
    Informational,
    Reset,
}
/// What the window is asked for.
#[derive(Clone, PartialEq, Debug)]
pub enum ViewportCommand {
    Close,
    Focus,
    Fullscreen(bool),
    Maximized(bool),
    Minimized(bool),
    RequestUserAttention(UserAttentionType),
    Screenshot(ScreenshotCallback),
}
#[derive(Clone, Debug)]
pub struct FullOutput {
    pub platform_output: PlatformOutput,
    pub textures_delta: TexturesDelta,
    pub shapes: Vec<ClippedShape>,
    pub pixels_per_point: f32,
    pub commands: Vec<ViewportCommand>,
    /// When the next frame is wanted, if nothing happens before.
    pub repaint_delay: Duration,
}
/// The same for a frame that nobody sees.
#[derive(Clone, Default, Debug)]
pub struct LogicOutput {
    pub platform_output: PlatformOutput,
    pub commands: Vec<ViewportCommand>,
}
