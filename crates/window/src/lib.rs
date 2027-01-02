//! Veylo's windows: what the app and its window ask of each other, the same on every system, and what draws the
//! interface in it.

#[cfg(target_os = "android")]
pub mod android;
pub mod due;
#[cfg(any(target_os = "linux", target_os = "android"))]
pub mod egl;
pub mod gl;
pub mod input;
#[cfg(all(target_os = "linux", not(target_abi = "eabi")))]
mod linux;
#[cfg(target_os = "macos")]
pub mod mac;
pub mod paint;
#[cfg(any(all(target_os = "linux", not(target_abi = "eabi")), windows, test))]
mod places;
pub mod stage;
#[cfg(any(target_os = "android", test))]
mod typed;
#[cfg(windows)]
mod windows;

use std::sync::Arc;

/// What is shown in a window, and hears of all that happens to it.
pub trait App {
    /// Before a frame: all that came in since the one before. It may be changed.
    fn raw_input_hook(&mut self, _ctx: &egui::Context, _input: &mut egui::RawInput) {}
    /// In each frame, and also when one is due while nobody can see the window.
    fn logic(&mut self, _ctx: &egui::Context, _frame: &mut Frame) {}
    /// What is to be seen.
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut Frame);
    /// The colour of the window where nothing is drawn, its transparency worked into it.
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0., 0., 0., 1.]
    }
    /// What draws in the window is gone: its driver was replaced, or fell over. Nothing can be shown any more.
    fn lost(&mut self) {}
    /// The window goes; what draws in it is still there.
    fn on_exit(&mut self, _gl: Option<&gl::Gl>) {}
}
/// The window, for whom a frame is made in it.
#[derive(Default)]
pub struct Frame(());

/// What the app is made with: the window is there, and its context is current.
pub struct CreationContext<'a> {
    pub egui_ctx: egui::Context,
    pub gl: Option<&'a Arc<gl::Gl>>,
    /// The window, and what draws in it.
    #[cfg(any(windows, target_os = "macos"))]
    pub graphics: Option<&'a Graphics>,
}
/// What draws in a window of Windows' or a Mac's.
#[cfg(any(windows, target_os = "macos"))]
#[derive(Clone, Debug)]
pub struct Graphics {
    /// (On a Mac what is in it: its view.)
    pub window: *mut std::ffi::c_void,
    pub name: String,
    /// The processor does it.
    pub is_software: bool,
    /// What lies under the interface is seen where that is clear.
    pub is_clear: bool,
}
/// Makes the app, once there is a window.
pub type Create<'a> = Box<dyn FnOnce(&CreationContext<'_>) -> Result<Box<dyn App>, String> + 'a>;

/// How the window is to look when it opens.
#[derive(Clone, Default)]
pub struct Look {
    pub title: String,
    /// What the system knows the app by.
    pub id: String,
    /// In points.
    pub size: [f32; 2],
    pub least: [f32; 2],
    pub icon: Option<Icon>,
    /// A Mac's menu: hide it, hide the others, show all, quit.
    pub menu: [String; 4],
}
/// Four bytes a point: red, green, blue, and how much of it is to be seen.
#[derive(Clone)]
pub struct Icon {
    pub wide: u32,
    pub high: u32,
    pub points: Vec<u8>,
}

/// Why there is no window, or none any more.
#[derive(Debug)]
pub enum Failed {
    /// None could be opened.
    None(String),
    /// What draws in it is gone: its driver was replaced, or fell over.
    Lost(String),
    /// Whoever showed it is gone.
    Gone(String),
}
impl From<String> for Failed {
    fn from(why: String) -> Self {
        Self::None(why)
    }
}
impl From<&str> for Failed {
    fn from(why: &str) -> Self {
        Self::None(why.to_owned())
    }
}

#[cfg(target_os = "android")]
pub use android::run;
#[cfg(all(target_os = "linux", not(target_abi = "eabi")))]
pub use linux::run;
#[cfg(target_os = "macos")]
pub use mac::run;
#[cfg(windows)]
pub use windows::run;
