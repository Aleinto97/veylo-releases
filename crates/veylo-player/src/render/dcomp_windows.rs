//! The window's DirectComposition layer for the picture on Windows.
//!
//! The app's interface is drawn by wgpu on Direct3D 12 and the picture by
//! [`super::d3d11`] on the decoder's Direct3D 11 device. Each has its own
//! swap chain, on one of the window's two composition targets:
//!
//! ```text
//! topmost target   the interface's swap chain, premultiplied alpha
//!                  (egui-wgpu's `present_above_child_windows`)
//! lower target     video: the picture's swap chain, SDR or HDR10 with metadata
//! ```
//!
//! The desktop compositor blends the two, so the interface over an HDR
//! picture is shown at the Windows SDR white level without any work here,
//! the picture can be promoted to a hardware overlay, and a new picture
//! does not repaint the interface.
//!
//! `dcomp.dll` is loaded at run time from System32 (it is not a static
//! import of the package). Everything here can fail: the callers then keep
//! the copy path, the picture drawn by the interface's renderer.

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

/// `DCOMPOSITION_ERROR_WINDOW_ALREADY_COMPOSED`: the window already has a
/// target of that kind (here: the interface's topmost one).
const ALREADY_COMPOSED: HRESULT = HRESULT(0x8898_0800_u32 as i32);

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
    video: IDCompositionVisual,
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
    log::warn!("DirectComposition: {why}; the interface draws the picture itself");
    *REFUSED.lock().unwrap_or_else(|e| e.into_inner()) = Some(why);
}

fn device() -> std::result::Result<IDCompositionDevice, String> {
    let entry = entry().ok_or("dcomp.dll is not available")?;
    // SAFETY: the documented prototypes; a null rendering device makes a
    // device that hosts swap chains.
    unsafe {
        let mut last = HRESULT(0);
        for f in [entry.create2, entry.create].into_iter().flatten() {
            let mut raw = std::ptr::null_mut();
            last = f(std::ptr::null_mut(), &IDCompositionDevice::IID, &mut raw);
            if last.is_ok() && !raw.is_null() {
                return Ok(IDCompositionDevice::from_raw(raw));
            }
        }
        Err(format!("no composition device ({last:?})"))
    }
}

fn build(hwnd: isize) -> std::result::Result<Tree, String> {
    let device = device()?;
    let window = HWND(hwnd as *mut c_void);
    // SAFETY: DirectComposition calls with owned results; `hwnd` is the
    // caller's live window.
    unsafe {
        // A window has one topmost target: when it is taken, it is the
        // interface's. When it is free the interface presents some other way
        // (OpenGL, or egui-wgpu could not), and a picture underneath would be
        // hidden by it.
        match device.CreateTargetForHwnd(window, true) {
            Err(e) if e.code() == ALREADY_COMPOSED => {}
            Ok(_) => return Err("the interface is not drawn by Direct3D 12".into()),
            Err(e) => return Err(format!("CreateTargetForHwnd(topmost): {e}")),
        }
        let target = device
            .CreateTargetForHwnd(window, false)
            .map_err(|e| format!("CreateTargetForHwnd: {e}"))?;
        let video = device
            .CreateVisual()
            .map_err(|e| format!("CreateVisual: {e}"))?;
        target
            .SetRoot(&video)
            .map_err(|e| format!("SetRoot: {e}"))?;
        device.Commit().map_err(|e| format!("Commit: {e}"))?;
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
            video,
            video_attached: false,
        })
    }
}

/// Makes the picture's layer under the interface of `hwnd`, once the
/// interface's renderer has its surface (egui presents into the window's
/// topmost composition target). False, with the reason in [`refusal`], when
/// the window cannot have one.
///
/// # Safety
/// `hwnd` is a live top-level window of this process.
pub unsafe fn adopt(hwnd: *mut c_void) -> bool {
    let key = hwnd as isize;
    let mut trees = trees();
    // SAFETY: `IsWindow` accepts any value.
    trees.retain(|t| {
        t.hwnd != key && unsafe { IsWindow(Some(HWND(t.hwnd as *mut c_void))) }.as_bool()
    });
    match build(key) {
        Ok(tree) => {
            trees.push(tree);
            *REFUSED.lock().unwrap_or_else(|e| e.into_inner()) = None;
            true
        }
        Err(why) => {
            drop(trees);
            refuse(why);
            false
        }
    }
}

/// The window with a picture layer under its interface, if any.
pub fn composed_window() -> Option<isize> {
    trees().iter().next().map(|t| t.hwnd)
}

/// `hwnd` has a picture layer under its interface.
pub fn is_composed(hwnd: isize) -> bool {
    trees().iter().any(|t| t.hwnd == hwnd)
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
        .find(|t| t.hwnd == hwnd)
        .ok_or("the window has no picture layer")?;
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
