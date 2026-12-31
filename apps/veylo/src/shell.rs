//! Where the app and its window meet: our own (`crates/window`) on the systems that have it, eframe's elsewhere.

use std::sync::Arc;

#[cfg(eframe)]
mod own {
    use egui_glow::glow::{self, HasContext};

    pub use eframe::{App, CreationContext, Frame};
    pub type Gl = glow::Context;

    pub fn callback(
        draw: impl Fn(egui::PaintCallbackInfo, &Gl) + Send + Sync + 'static,
    ) -> egui_glow::CallbackFn {
        egui_glow::CallbackFn::new(move |info, painter| draw(info, painter.gl()))
    }
    /// # Safety
    /// The context is current.
    pub unsafe fn names(gl: &Gl) -> [String; 2] {
        // SAFETY: the caller's.
        [glow::VENDOR, glow::RENDERER].map(|what| unsafe { gl.get_parameter_string(what) })
    }
    /// # Safety
    /// The context is current.
    #[cfg(target_os = "android")]
    pub unsafe fn empty(gl: &Gl, at: egui::epaint::ViewportInPixels) {
        // SAFETY: the caller's.
        unsafe {
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(at.left_px, at.from_bottom_px, at.width_px, at.height_px);
            gl.color_mask(true, true, true, true);
            gl.clear_color(0.0, 0.0, 0.0, 0.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
        }
    }
}
#[cfg(not(eframe))]
mod own {
    use veylo_window::{gl::is, paint::Callback};

    pub use veylo_window::{gl::Gl, App, CreationContext, Frame};

    pub fn callback(
        draw: impl Fn(egui::PaintCallbackInfo, &Gl) + Send + Sync + 'static,
    ) -> Callback {
        Callback::new(move |info, painter| draw(info, painter.gl()))
    }
    /// # Safety
    /// The context is current.
    pub unsafe fn names(gl: &Gl) -> [String; 2] {
        // SAFETY: the caller's.
        [is::VENDOR, is::RENDERER].map(|what| unsafe { gl.text(what) })
    }
    /// # Safety
    /// The context is current.
    #[cfg(feature = "webos")]
    pub unsafe fn empty(gl: &Gl, at: egui::epaint::ViewportInPixels) {
        // SAFETY: the caller's.
        unsafe {
            gl.enable(is::SCISSOR_TEST);
            gl.scissor(at.left_px, at.from_bottom_px, at.width_px, at.height_px);
            gl.color_mask(1, 1, 1, 1);
            gl.clear_color(0.0, 0.0, 0.0, 0.0);
            gl.clear(is::COLOR_BUFFER_BIT);
        }
    }
}
/// Who made the graphics of this context, and what they are called.
///
/// # Safety
/// The context is current.
pub use own::names;
pub use own::{App, CreationContext, Frame, Gl};

/// Something drawn with OpenGL in the midst of the interface, whose context is current then, and which sets its own
/// ways again afterwards.
pub fn drawn(
    rect: egui::Rect,
    draw: impl Fn(egui::PaintCallbackInfo, &Gl) + Send + Sync + 'static,
) -> egui::PaintCallback {
    egui::PaintCallback {
        rect,
        callback: Arc::new(own::callback(draw)),
    }
}
/// A hole in the window (in points, inside of it): what lies under it is seen there. (No shape can do this: they only
/// ever add to what is there.) What is painted afterwards lies over it with its own transparency.
#[cfg(any(target_os = "android", feature = "webos"))]
pub fn hole(rect: egui::Rect) -> egui::PaintCallback {
    drawn(rect, |info, gl| {
        let at = info.viewport_in_pixels();
        if at.width_px > 0 && at.height_px > 0 {
            // SAFETY: the interface's context is current while it is painted.
            unsafe { own::empty(gl, at) };
        }
    })
}
