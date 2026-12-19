//! Windows: the interface's swap chain inside the window's DirectComposition tree.
//!
//! eframe's wgpu painter creates its Direct3D 12 swap chain from the window handle. With the hook
//! installed here (a small addition to wgpu-hal, `vendor/wgpu-hal/VEYLO-PATCH.md`) that swap chain
//! becomes the top visual of a tree the player owns (`veylo_player::render::dcomp_windows`), with
//! premultiplied alpha: the picture then goes in a swap chain of its own underneath, straight from
//! the hardware decoder and in HDR10 when the display is. Anything that fails leaves the window
//! swap chain exactly as before.

use veylo_player::hwdec::direct_output::VideoOutputPref;
use veylo_player::render::dcomp_windows;

/// `VEYLO_VIDEO_OUTPUT`: `gpu` keeps one swap chain and the copy path, as before this existed.
pub fn output_pref() -> VideoOutputPref {
    std::env::var("VEYLO_VIDEO_OUTPUT")
        .ok()
        .and_then(|v| VideoOutputPref::parse(&v))
        .unwrap_or_default()
}

/// Before the first window: lets the interface's swap chain join the composition tree.
pub fn install() {
    let pref = output_pref();
    // The decoder reads the same choice (`direct` lets a software adapter hand out textures).
    veylo_player::hwdec::direct_output::set_video_output_pref(pref);
    if pref == VideoOutputPref::Gpu {
        eprintln!("veylo: VEYLO_VIDEO_OUTPUT=gpu: the window keeps one swap chain");
        return;
    }
    wgpu::hal::dx12::veylo_composition::install(wgpu::hal::dx12::veylo_composition::Hook {
        visual_for: dcomp_windows::ui_visual_for,
        attached: dcomp_windows::ui_attached,
    });
}
