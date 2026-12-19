//! Veylo patch (not part of upstream wgpu-hal; see `VEYLO-PATCH.md`).
//!
//! Lets the application host a window's swap chain in a DirectComposition
//! visual it owns, with premultiplied alpha, instead of binding the swap
//! chain to the window itself. Upstream 24.0.4 can only do the former for a
//! surface created from a visual, always with `DXGI_ALPHA_MODE_IGNORE`, and
//! `egui-wgpu` always creates its surface from the window handle.
//!
//! Nothing changes unless a hook is installed: without one, or when the hook
//! declines, or when any step fails, the caller creates the usual
//! `CreateSwapChainForHwnd` swap chain.

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::{
    core::Interface,
    Win32::{
        Foundation,
        Graphics::{Direct3D12, DirectComposition, Dxgi},
    },
};

use crate::auxil::dxgi::factory::DxgiFactory;

/// The application's side of the patch.
#[derive(Clone, Copy)]
pub struct Hook {
    /// Called when a swap chain is about to be created for `hwnd`. Returns an
    /// `IDCompositionVisual` with one reference owned by the caller, or null
    /// to keep the window swap chain.
    pub visual_for: unsafe fn(hwnd: *mut c_void) -> *mut c_void,
    /// Called once per swap chain creation that asked for a visual: `true`
    /// when the swap chain is now the visual's content (the application
    /// commits its composition device), `false` when it could not be and
    /// the window swap chain is used instead.
    pub attached: unsafe fn(hwnd: *mut c_void, ok: bool),
}

static HOOK: OnceLock<Hook> = OnceLock::new();

/// Installs the hook for the rest of the process. Returns `false` when one
/// was installed already (the first stays).
pub fn install(hook: Hook) -> bool {
    HOOK.set(hook).is_ok()
}

/// A premultiplied-alpha composition swap chain set as the content of the
/// application's visual for `hwnd`, or `None` to use the window swap chain.
pub(super) unsafe fn create(
    factory: &DxgiFactory,
    queue: &Direct3D12::ID3D12CommandQueue,
    hwnd: Foundation::HWND,
    desc: &Dxgi::DXGI_SWAP_CHAIN_DESC1,
) -> Option<Dxgi::IDXGISwapChain1> {
    let hook = HOOK.get()?;
    let raw = unsafe { (hook.visual_for)(hwnd.0) };
    if raw.is_null() {
        return None;
    }
    // Takes over the reference the hook handed out.
    let visual = unsafe { DirectComposition::IDCompositionVisual::from_raw(raw) };
    let desc = Dxgi::DXGI_SWAP_CHAIN_DESC1 {
        AlphaMode: Dxgi::Common::DXGI_ALPHA_MODE_PREMULTIPLIED,
        ..*desc
    };
    let made = unsafe { factory.CreateSwapChainForComposition(queue, &desc, None) }
        .and_then(|swap_chain| unsafe { visual.SetContent(&swap_chain) }.map(|()| swap_chain));
    match made {
        Ok(swap_chain) => {
            unsafe { (hook.attached)(hwnd.0, true) };
            Some(swap_chain)
        }
        Err(err) => {
            log::warn!("composition swap chain unavailable ({err}); using the window swap chain");
            unsafe { (hook.attached)(hwnd.0, false) };
            None
        }
    }
}
