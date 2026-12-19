//! The window's DirectComposition tree on Windows.
//!
//! The app's interface is drawn by wgpu on Direct3D 12 and the picture by
//! [`super::d3d11`] on the decoder's Direct3D 11 device. Each has its own
//! swap chain; this module owns the tree that stacks them in one window:
//!
//! ```text
//! window target
//!   root
//!     video   (bottom) the picture's swap chain: SDR, or HDR10 with metadata
//!     ui      (top)    the interface's swap chain, premultiplied alpha
//! ```
//!
//! The desktop compositor blends the two, so the interface over an HDR
//! picture is shown at the Windows SDR white level without any work here,
//! the picture can be promoted to a hardware overlay, and a new picture
//! does not repaint the interface.
//!
//! `dcomp.dll` is loaded at run time from System32 (it is not a static
//! import of the package). Everything here can fail: the callers then keep
//! the plain window swap chain and the copy path.

use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};

use windows::core::{Interface, GUID, HRESULT};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::DirectComposition::{
    IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain1;
use windows::Win32::Graphics::Gdi::{GetStockObject, BLACK_BRUSH};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::UI::WindowsAndMessaging::{IsWindow, SetClassLongPtrW, GCLP_HBRBACKGROUND};

type CreateDeviceFn =
    unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT;

/// `DCompositionCreateDevice2` (Windows 8.1) and `DCompositionCreateDevice`.
struct Entry {
    create2: Option<CreateDeviceFn>,
    create: Option<CreateDeviceFn>,
}

static ENTRY: OnceLock<Option<Entry>> = OnceLock::new();

fn entry() -> Option<&'static Entry> {
    ENTRY
        .get_or_init(|| {
            // SAFETY: a Microsoft system DLL from System32 only, kept loaded
            // for the process lifetime; the prototypes are the documented ones.
            unsafe {
                let lib = LoadLibraryExW(
                    windows::core::w!("dcomp.dll"),
                    None,
                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
                .ok()?;
                let get = |name: &[u8]| {
                    GetProcAddress(lib, windows::core::PCSTR(name.as_ptr())).map(|f| {
                        std::mem::transmute::<unsafe extern "system" fn() -> isize, CreateDeviceFn>(
                            f,
                        )
                    })
                };
                let e = Entry {
                    create2: get(b"DCompositionCreateDevice2\0"),
                    create: get(b"DCompositionCreateDevice\0"),
                };
                (e.create2.is_some() || e.create.is_some()).then_some(e)
            }
        })
        .as_ref()
}

struct Tree {
    hwnd: isize,
    device: IDCompositionDevice,
    _target: IDCompositionTarget,
    _root: IDCompositionVisual,
    video: IDCompositionVisual,
    ui: IDCompositionVisual,
    /// The interface's swap chain is the `ui` visual's content.
    ui_attached: bool,
    /// The picture's swap chain is the `video` visual's content.
    video_attached: bool,
}

// SAFETY: DirectComposition objects are free-threaded; every use goes
// through `TREES`' mutex anyway.
unsafe impl Send for Tree {}

static TREES: Mutex<Vec<Tree>> = Mutex::new(Vec::new());
/// Why the last tree could not be made (for the diagnostics).
static REFUSED: Mutex<Option<String>> = Mutex::new(None);

fn trees() -> std::sync::MutexGuard<'static, Vec<Tree>> {
    TREES.lock().unwrap_or_else(|e| e.into_inner())
}

fn refuse(why: String) {
    log::warn!("DirectComposition: {why}; the window keeps its own swap chain");
    *REFUSED.lock().unwrap_or_else(|e| e.into_inner()) = Some(why);
}

fn build(hwnd: isize) -> std::result::Result<Tree, String> {
    let entry = entry().ok_or("dcomp.dll is not available")?;
    // SAFETY: DirectComposition calls with owned results; `hwnd` is the
    // caller's live window.
    unsafe {
        let mut raw = std::ptr::null_mut();
        let mut made = false;
        let mut last = HRESULT(0);
        for f in [entry.create2, entry.create].into_iter().flatten() {
            last = f(std::ptr::null_mut(), &IDCompositionDevice::IID, &mut raw);
            if last.is_ok() && !raw.is_null() {
                made = true;
                break;
            }
            raw = std::ptr::null_mut();
        }
        if !made {
            return Err(format!("no composition device ({last:?})"));
        }
        let device = IDCompositionDevice::from_raw(raw);
        let window = HWND(hwnd as *mut c_void);
        let target = device
            .CreateTargetForHwnd(window, true)
            .map_err(|e| format!("CreateTargetForHwnd: {e}"))?;
        let visual = || {
            device
                .CreateVisual()
                .map_err(|e| format!("CreateVisual: {e}"))
        };
        let (root, video, ui) = (visual()?, visual()?, visual()?);
        root.AddVisual(&video, true, None::<&IDCompositionVisual>)
            .map_err(|e| format!("AddVisual(video): {e}"))?;
        // In front of the picture, by reference: no reliance on what a
        // missing reference visual means.
        root.AddVisual(&ui, true, &video)
            .map_err(|e| format!("AddVisual(ui): {e}"))?;
        target.SetRoot(&root).map_err(|e| format!("SetRoot: {e}"))?;
        // What shows beside a swap chain that is smaller than the window
        // for a moment (a resize in progress) is the window's own surface:
        // keep it black instead of the class default.
        SetClassLongPtrW(
            window,
            GCLP_HBRBACKGROUND,
            GetStockObject(BLACK_BRUSH).0 as isize,
        );
        Ok(Tree {
            hwnd,
            device,
            _target: target,
            _root: root,
            video,
            ui,
            ui_attached: false,
            video_attached: false,
        })
    }
}

/// Hook for the interface's renderer: the visual its swap chain for `hwnd`
/// becomes the content of (one reference handed to the caller), or null to
/// keep the window swap chain. Makes the tree on first use.
///
/// # Safety
/// `hwnd` is a live top-level window of this process.
pub unsafe fn ui_visual_for(hwnd: *mut c_void) -> *mut c_void {
    let key = hwnd as isize;
    let mut trees = trees();
    // SAFETY: `IsWindow` accepts any value.
    trees.retain(|t| {
        t.hwnd == key || unsafe { IsWindow(Some(HWND(t.hwnd as *mut c_void))) }.as_bool()
    });
    if !trees.iter().any(|t| t.hwnd == key) {
        match build(key) {
            Ok(tree) => trees.push(tree),
            Err(why) => {
                refuse(why);
                return std::ptr::null_mut();
            }
        }
    }
    let Some(tree) = trees.iter_mut().find(|t| t.hwnd == key) else {
        return std::ptr::null_mut();
    };
    tree.ui_attached = false;
    tree.ui.clone().into_raw()
}

/// Hook for the interface's renderer: its swap chain is now (`ok`) the
/// content of the visual from [`ui_visual_for`], or could not be and the
/// window swap chain is used.
///
/// # Safety
/// `hwnd` as in [`ui_visual_for`].
pub unsafe fn ui_attached(hwnd: *mut c_void, ok: bool) {
    let key = hwnd as isize;
    let mut trees = trees();
    if !ok {
        // The window swap chain would be hidden under an empty tree.
        trees.retain(|t| t.hwnd != key);
        drop(trees);
        refuse("the interface's composition swap chain was refused".into());
        return;
    }
    if let Some(tree) = trees.iter_mut().find(|t| t.hwnd == key) {
        // SAFETY: a live composition device.
        match unsafe { tree.device.Commit() } {
            Ok(()) => tree.ui_attached = true,
            Err(e) => log::warn!("DirectComposition: Commit failed: {e}"),
        }
    }
}

/// The window whose interface is shown through a composition tree, if any:
/// only there can a picture go underneath.
pub fn composed_window() -> Option<isize> {
    trees().iter().find(|t| t.ui_attached).map(|t| t.hwnd)
}

/// The interface of `hwnd` is shown through the tree.
pub fn is_composed(hwnd: isize) -> bool {
    trees().iter().any(|t| t.hwnd == hwnd && t.ui_attached)
}

/// Why no tree exists, when one was tried and refused.
pub fn refusal() -> Option<String> {
    REFUSED.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Puts the picture's swap chain under the interface of `hwnd` (`None`
/// takes it away again).
pub(crate) fn set_video(
    hwnd: isize,
    swap_chain: Option<&IDXGISwapChain1>,
) -> std::result::Result<(), String> {
    let mut trees = trees();
    let tree = trees
        .iter_mut()
        .find(|t| t.hwnd == hwnd && t.ui_attached)
        .ok_or("the window has no composition tree")?;
    // SAFETY: live composition objects; the swap chain is the caller's.
    unsafe {
        match swap_chain {
            Some(sc) => tree.video.SetContent(sc),
            None => tree.video.SetContent(None::<&windows::core::IUnknown>),
        }
        .map_err(|e| format!("SetContent: {e}"))?;
        tree.device.Commit().map_err(|e| format!("Commit: {e}"))?;
    }
    tree.video_attached = swap_chain.is_some();
    Ok(())
}

/// A picture swap chain is under the interface of `hwnd`.
pub fn video_attached(hwnd: isize) -> bool {
    trees().iter().any(|t| t.hwnd == hwnd && t.video_attached)
}
