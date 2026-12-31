//! The window's DirectComposition layer for the picture on Windows.
//!
//! The app's interface is drawn by its window (`crates/window`) and the picture by
//! [`super::d3d11`] on the decoder's Direct3D 11 device. Each has its own
//! swap chain, on one of the window's two composition targets:
//!
//! ```text
//! topmost target   the interface's swap chain, premultiplied alpha
//! lower target     video: the picture's swap chain, SDR or HDR10 with metadata
//! ```
//!
//! The desktop compositor blends the two, so the interface over an HDR
//! picture is shown at the Windows SDR white level without any work here,
//! the picture can be promoted to a hardware overlay, and a new picture
//! does not repaint the interface.
//!
//! `dcomp.dll` is loaded at run time from System32 (it is not a static
//! import of the package). Everything here can fail: the callers then have
//! the picture converted on the processor, and the interface shows it.

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::Mutex;

use veylo_base::com::{check, Failed};
use veylo_base::graphics::{self, Chain, Desk, Leaf};
use veylo_base::log;

use crate::system_windows as system;

/// `DCOMPOSITION_ERROR_WINDOW_ALREADY_COMPOSED`: the window already has a
/// target of that kind (here: the interface's topmost one).
const ALREADY_COMPOSED: Failed = Failed(0x8898_0800_u32 as i32);

struct Tree {
    hwnd: isize,
    device: Desk,
    _target: graphics::Tree,
    video: Leaf,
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

fn build(hwnd: isize) -> std::result::Result<Tree, String> {
    let device = Desk::open()?;
    let window = hwnd as *mut c_void;
    // SAFETY: DirectComposition calls with owned results; `hwnd` is the
    // caller's live window.
    unsafe {
        // A window has one topmost target: when it is taken, it is the
        // interface's. When it is free the interface presents some other way,
        // and a picture underneath would be hidden by it.
        match device.hang(window, true) {
            Err(ALREADY_COMPOSED) => {}
            Ok(_) => return Err("the interface is on no layer".into()),
            Err(e) => return Err(format!("CreateTargetForHwnd(topmost): {e}")),
        }
        let target = device
            .hang(window, false)
            .map_err(|e| format!("CreateTargetForHwnd: {e}"))?;
        let video = device
            .new_leaf()
            .map_err(|e| format!("CreateVisual: {e}"))?;
        check(target.root(video.raw())).map_err(|e| format!("SetRoot: {e}"))?;
        check(device.commit()).map_err(|e| format!("Commit: {e}"))?;
        // What shows beside a swap chain that is smaller than the window
        // for a moment (a resize in progress) is the window's own surface:
        // keep it black instead of the class default.
        const GCLP_HBRBACKGROUND: i32 = -10;
        const BLACK_BRUSH: i32 = 4;
        let black = system::GetStockObject(BLACK_BRUSH) as isize;
        system::SetClassLongPtrW(window, GCLP_HBRBACKGROUND, black);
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
/// interface has its own (it is presented into the window's
/// topmost composition target). False, with the reason in [`refusal`], when
/// the window cannot have one.
///
/// # Safety
/// `hwnd` is a live top-level window of this process.
pub unsafe fn adopt(hwnd: *mut c_void) -> bool {
    let key = hwnd as isize;
    let mut trees = trees();
    // SAFETY: `IsWindow` accepts any value.
    trees.retain(|t| t.hwnd != key && unsafe { system::IsWindow(t.hwnd as *mut c_void) } != 0);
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
    swap_chain: Option<&Chain>,
) -> std::result::Result<(), String> {
    let mut trees = trees();
    let tree = trees
        .iter_mut()
        .find(|t| t.hwnd == hwnd)
        .ok_or("the window has no picture layer")?;
    // SAFETY: live composition objects; the swap chain is the caller's.
    unsafe {
        let its = swap_chain.map_or(null_mut(), Chain::raw);
        check(tree.video.shows(its)).map_err(|e| format!("SetContent: {e}"))?;
        check(tree.device.commit()).map_err(|e| format!("Commit: {e}"))?;
    }
    tree.video_attached = swap_chain.is_some();
    Ok(())
}

/// A picture swap chain is under the interface of `hwnd`.
pub fn video_attached(hwnd: isize) -> bool {
    trees().iter().any(|t| t.hwnd == hwnd && t.video_attached)
}
