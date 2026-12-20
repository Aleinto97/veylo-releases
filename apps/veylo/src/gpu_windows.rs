//! Windows: the picture on a DirectComposition layer of its own under the interface.
//!
//! eframe's wgpu painter presents the interface into the window's topmost composition target
//! (egui-wgpu's `present_above_child_windows`, see `gpu::wgpu_setup::configuration`), with
//! premultiplied alpha. Once the window is up, [`adopt`] gives the player a lower target for
//! the picture (`veylo_player::render::dcomp_windows`): straight from the hardware decoder, and
//! in HDR10 when the display is. Anything that fails leaves the picture to the interface's
//! renderer, as before this existed.

use veylo_player::hwdec::direct_output::VideoOutputPref;
use veylo_player::render::dcomp_windows;
use wgpu::rwh::{HasWindowHandle, RawWindowHandle};

/// `VEYLO_VIDEO_OUTPUT`: `gpu` keeps one swap chain and the copy path, as before this existed.
pub fn output_pref() -> VideoOutputPref {
    std::env::var("VEYLO_VIDEO_OUTPUT")
        .ok()
        .and_then(|v| VideoOutputPref::parse(&v))
        .unwrap_or_default()
}

/// Whether the interface presents above a picture layer at all.
pub fn layered() -> bool {
    output_pref() != VideoOutputPref::Gpu
}

/// Before the first window: tells the decoder the output choice.
pub fn install() {
    let pref = output_pref();
    // The decoder reads the same choice (`direct` lets a software adapter hand out textures).
    veylo_player::hwdec::direct_output::set_video_output_pref(pref);
    if pref == VideoOutputPref::Gpu {
        eprintln!("veylo: VEYLO_VIDEO_OUTPUT=gpu: the window keeps one swap chain");
    }
}

/// With the window and the interface's surface made: the picture's layer under it.
pub fn adopt(window: &impl HasWindowHandle) {
    if !layered() {
        return;
    }
    let Ok(handle) = window.window_handle() else {
        return;
    };
    if let RawWindowHandle::Win32(h) = handle.as_raw() {
        // SAFETY: eframe's own live window, on the thread that made it.
        unsafe { dcomp_windows::adopt(h.hwnd.get() as *mut std::ffi::c_void) };
    }
}
