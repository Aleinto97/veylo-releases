//! Android: the interface's window onto the video layer under it (`video_layer_android.rs`).
//!
//! While the decoder renders straight into that layer, nothing of the picture is drawn here.
//! The player screen paints black as always and then clears the picture's rectangle to fully
//! transparent, so the display shows the layer there; everything painted afterwards (the dim
//! layer, subtitles, the controls, the stats) blends over it with its own alpha, because egui
//! paints premultiplied colours and the window's pixels carry alpha.

use egui_glow::glow::{self, HasContext};
use std::sync::Arc;

/// A paint callback that clears `rect` (points, inside the window) to transparent. A painted
/// shape cannot do this: blending only ever adds to what is there.
pub fn window_onto_layer(rect: egui::Rect) -> egui::PaintCallback {
    let callback = egui_glow::CallbackFn::new(move |info, painter| {
        let v = info.viewport_in_pixels();
        if v.width_px <= 0 || v.height_px <= 0 {
            return;
        }
        let gl = painter.gl();
        // SAFETY: plain state and clear calls on egui's context, current on this thread;
        // egui_glow sets its own state again after every callback.
        unsafe {
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(v.left_px, v.from_bottom_px, v.width_px, v.height_px);
            gl.color_mask(true, true, true, true);
            gl.clear_color(0.0, 0.0, 0.0, 0.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
        }
    });
    egui::PaintCallback {
        rect,
        callback: Arc::new(callback),
    }
}
